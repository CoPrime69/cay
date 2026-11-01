//! Alias snapping: a name as the user said it, matched against their alias table ("Mom" → a WhatsApp
//! chat) with typo-tolerant fuzzy matching (docs/architecture.md, "Rules router").

use std::fmt;

use cay_skill_api::ids::AliasId;

use super::normalise::{Lexicon, normalise};
use crate::memory::seal::wipe_string;
use crate::memory::{DbError, Memory, Sealer};

/// The similarity, 0 to 1, at or above which an alias is a candidate. To be calibrated on the dev
/// split (est.).
pub const SNAP_MIN: f32 = 0.75;
/// How far the best candidate must lead the next one to be taken alone (est.).
pub const SNAP_BAND: f32 = 0.1;
/// A name that matches only some of an alias's words ("rahul" against "rahul bhai") scores this share
/// of that part's similarity, so a whole match ranks above it (est.).
const PART_WEIGHT: f32 = 0.85;
/// Longer names are not snapped: a name is short, and the edit distance is quadratic in length.
pub(crate) const MAX_NAME_CHARS: usize = 64;
/// Shorter needles match only exactly: one or two letters are close to too many names (est.).
const MIN_FUZZY_CHARS: usize = 3;
/// The most candidates a `Several` carries, for numbered guesses.
const MAX_GUESSES: usize = 3;
/// Leading words dropped before snapping, so "the intern app" finds the alias "intern app".
const DETERMINERS: &[&str] = &["the", "my", "a", "an"];

/// One row of the alias tables, decrypted in memory. Its `Debug` hides the spoken and display forms.
#[derive(Clone, PartialEq)]
pub struct Alias {
    pub id: AliasId,
    /// The table it belongs to, one of the manifests' `snap` kinds (`whatsapp_chat`, `folder`, ...).
    pub kind: String,
    /// How the user says it.
    pub spoken: String,
    /// How the island shows it ("Mom ❤").
    pub display: String,
    /// "Not this one": never snapped to.
    pub negative: bool,
}

impl fmt::Debug for Alias {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Alias")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("negative", &self.negative)
            .finish_non_exhaustive()
    }
}

/// How often and how recently an alias was used; the store keeps these in plain columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AliasUsage {
    pub id: AliasId,
    pub uses: u32,
    pub last_used: Option<i64>,
}

/// The alias tables with each spoken form normalised and folded once. Rebuild it when an alias or the
/// lexicon changes.
pub struct Aliases {
    rows: Vec<Row>,
}

struct Row {
    alias: Alias,
    /// The normalised spoken form.
    norm: String,
    /// Its words, folded for matching, and the folded words joined by spaces.
    folded: Vec<Vec<char>>,
    whole: Vec<char>,
    /// Orders close candidates; never decides between them.
    uses: u32,
    last_used: Option<i64>,
}

impl fmt::Debug for Aliases {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Aliases({} rows)", self.rows.len())
    }
}

impl Drop for Aliases {
    fn drop(&mut self) {
        self.zero();
    }
}

/// The outcome of snapping one name.
#[derive(Clone, PartialEq)]
pub enum Snap {
    /// One alias, with its display form.
    One(AliasId, String),
    /// Two to three close candidates, best first: ask with numbered guesses, never pick one.
    Several(Vec<(AliasId, String)>),
    /// Nothing close: the skill searches the app's own contacts or folders with the words as said.
    None,
}

impl fmt::Debug for Snap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Snap::One(id, _) => write!(f, "One({id:?}, ..)"),
            Snap::Several(c) => {
                let ids: Vec<_> = c.iter().map(|(id, _)| id).collect();
                write!(f, "Several({ids:?})")
            }
            Snap::None => f.write_str("None"),
        }
    }
}

impl Aliases {
    pub fn new(rows: Vec<Alias>, lexicon: &Lexicon) -> Aliases {
        let rows = rows
            .into_iter()
            .map(|alias| {
                let words = normalise(&alias.spoken, lexicon);
                let folded: Vec<Vec<char>> = words.iter().map(|w| fold(w)).collect();
                Row {
                    whole: folded.join(&' '),
                    folded,
                    norm: words.join(" "),
                    alias,
                    uses: 0,
                    last_used: None,
                }
            })
            .collect();
        Aliases { rows }
    }

    /// Sets the use counts that order close candidates. An alias not listed keeps its counts.
    pub fn set_usage(&mut self, usage: &[AliasUsage]) {
        for u in usage {
            if let Some(row) = self.rows.iter_mut().find(|r| r.alias.id == u.id) {
                row.uses = u.uses;
                row.last_used = u.last_used;
            }
        }
    }

    /// The table as the store holds it, with its use counts.
    pub fn from_store(
        mem: &Memory,
        sealer: &Sealer,
        lexicon: &Lexicon,
    ) -> Result<Aliases, DbError> {
        let mut table = Aliases::new(mem.alias_table(sealer)?, lexicon);
        table.set_usage(&mem.alias_usage()?);
        Ok(table)
    }

    /// Dormant: overwrites the decrypted names and empties the table.
    pub fn zero(&mut self) {
        for mut row in self.rows.drain(..) {
            wipe_string(row.alias.spoken);
            wipe_string(row.alias.display);
            wipe_string(row.norm);
            row.whole.fill('\0');
            std::hint::black_box(&row.whole);
            for word in &mut row.folded {
                word.fill('\0');
                std::hint::black_box(&word);
            }
        }
    }

    pub fn empty() -> Aliases {
        Aliases { rows: Vec::new() }
    }

    /// Snaps `words` (already normalised) to an alias of `kind`, after dropping a leading "the", "my",
    /// "a" or "an". An exact match that no other alias shares wins outright. Otherwise each alias
    /// scores its similarity to the name: one at or above [`SNAP_MIN`] that leads the next by
    /// [`SNAP_BAND`] is `One`, two or more close ones are `Several`.
    pub fn snap(&self, words: &[&str], kind: &str) -> Snap {
        let start = words
            .iter()
            .take_while(|w| DETERMINERS.contains(w))
            .count()
            .min(words.len().saturating_sub(1));
        let words = &words[start..];
        let needle = words.join(" ");
        let chars = needle.chars().count();
        if chars == 0 || chars > MAX_NAME_CHARS {
            return Snap::None;
        }
        let cands = self
            .rows
            .iter()
            .filter(|r| r.alias.kind == kind && !r.alias.negative && !r.norm.is_empty());
        let exact: Vec<&Row> = cands.clone().filter(|r| r.norm == needle).collect();
        let mut ranked: Vec<(&Row, f32)> = match exact.as_slice() {
            [r] => return Snap::One(r.alias.id, r.alias.display.clone()),
            [] if chars < MIN_FUZZY_CHARS => return Snap::None,
            [] => {
                let folded: Vec<Vec<char>> = words.iter().map(|w| fold(w)).collect();
                let name = folded.join(&' ');
                cands
                    .map(|r| (r, score(&name, folded.len(), r)))
                    .filter(|&(_, s)| s >= SNAP_MIN)
                    .collect()
            }
            several => several.iter().map(|&r| (r, 1.0)).collect(),
        };
        ranked.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then(b.0.uses.cmp(&a.0.uses))
                .then(b.0.last_used.cmp(&a.0.last_used))
        });
        match ranked.as_slice() {
            [] => Snap::None,
            [(r, _)] => Snap::One(r.alias.id, r.alias.display.clone()),
            [(r, top), (_, next), ..] if top - next >= SNAP_BAND => {
                Snap::One(r.alias.id, r.alias.display.clone())
            }
            _ => Snap::Several(
                ranked
                    .iter()
                    .take(MAX_GUESSES)
                    .map(|(r, _)| (r.alias.id, r.alias.display.clone()))
                    .collect(),
            ),
        }
    }
}

/// One word in a form where common romanisation variants of a name meet: "ee" -> "i", "oo" -> "u",
/// "w" -> "v", an "h" after a consonant dropped ("bh" -> "b", "sh" -> "s"), doubled letters made
/// single. So "Manaan", "Mannan" and "Manan" fold alike, as do "Preeti" and "Priti".
fn fold(word: &str) -> Vec<char> {
    let word = word.replace("ee", "i").replace("oo", "u");
    let mut out: Vec<char> = Vec::with_capacity(word.len());
    for c in word.chars() {
        let c = if c == 'w' { 'v' } else { c };
        let last = out.last().copied();
        let after_consonant = last.is_some_and(|p| p.is_alphabetic() && !"aeiou".contains(p));
        if last == Some(c) || (c == 'h' && after_consonant) {
            continue;
        }
        out.push(c);
    }
    out
}

/// How close a said name of `words` words is to an alias, 0 to 1: the better of its similarity to the
/// whole alias and, weighted by [`PART_WEIGHT`], to any run of the alias's words as long as the name.
fn score(name: &[char], words: usize, row: &Row) -> f32 {
    let whole = similarity(name, &row.whole);
    if row.folded.len() <= words {
        return whole;
    }
    let part = row
        .folded
        .windows(words)
        .filter(|w| {
            could_reach(
                name.len(),
                w.iter().map(Vec::len).sum::<usize>() + w.len() - 1,
            )
        })
        .map(|w| similarity(name, &w.join(&' ')) * PART_WEIGHT)
        .fold(0.0, f32::max);
    whole.max(part)
}

/// Whether two texts of these lengths could be similar enough to snap; the length gap alone is a
/// lower bound on their edit distance.
fn could_reach(a: usize, b: usize) -> bool {
    let longest = a.max(b);
    longest == 0 || 1.0 - a.abs_diff(b) as f32 / longest as f32 >= SNAP_MIN
}

/// 1 minus the edit distance (insert, delete, substitute, swap two neighbours) over the longer length;
/// 0 when the lengths alone keep it under [`SNAP_MIN`].
fn similarity(a: &[char], b: &[char]) -> f32 {
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 1.0;
    }
    if !could_reach(a.len(), b.len()) {
        return 0.0;
    }
    1.0 - distance(a, b) as f32 / longest as f32
}

/// Optimal-string-alignment distance, in three rolling rows.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut before: Vec<usize> = vec![0; b.len() + 1];
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur: Vec<usize> = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut d = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(before[j - 2] + 1);
            }
            cur[j] = d;
        }
        std::mem::swap(&mut before, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alias(id: i64, kind: &str, spoken: &str) -> Alias {
        Alias {
            id: AliasId(id),
            kind: kind.into(),
            spoken: spoken.into(),
            display: format!("{spoken}!"),
            negative: false,
        }
    }

    fn table(rows: &[(i64, &str)]) -> Aliases {
        let lex = Lexicon::parse("bhaai\tbhai\n").unwrap();
        Aliases::new(
            rows.iter()
                .map(|&(id, s)| alias(id, "whatsapp_chat", s))
                .collect(),
            &lex,
        )
    }

    fn snap(t: &Aliases, said: &str) -> Snap {
        let lex = Lexicon::parse("bhaai\tbhai\n").unwrap();
        let w = normalise(said, &lex);
        let w: Vec<&str> = w.iter().map(String::as_str).collect();
        t.snap(&w, "whatsapp_chat")
    }

    fn one(id: i64) -> Snap {
        let t = table(&[(1, "Manan"), (2, "Mansi"), (3, "Mom"), (4, "Rahul Bhai")]);
        let display = t
            .rows
            .iter()
            .find(|r| r.alias.id == AliasId(id))
            .map(|r| r.alias.display.clone())
            .unwrap();
        Snap::One(AliasId(id), display)
    }

    #[test]
    fn exact_names_snap_whatever_their_case_and_punctuation() {
        let t = table(&[(1, "Manan"), (2, "Mansi"), (3, "Mom"), (4, "Rahul Bhai")]);
        assert_eq!(snap(&t, "manan"), one(1));
        assert_eq!(snap(&t, "MOM!"), one(3));
        assert_eq!(snap(&t, "the mom"), one(3));
    }

    #[test]
    fn typos_and_romanisation_variants_still_snap() {
        let t = table(&[(1, "Manan"), (2, "Mansi"), (3, "Mom"), (4, "Rahul Bhai")]);
        assert_eq!(snap(&t, "manaan"), one(1));
        assert_eq!(snap(&t, "rahul bhaai"), one(4));
        assert_eq!(snap(&t, "rahul"), one(4));
    }

    #[test]
    fn close_names_are_several_never_a_pick() {
        let t = table(&[(1, "Rahul Sharma"), (2, "Rahul Verma"), (3, "Riya")]);
        match snap(&t, "rahul") {
            Snap::Several(c) => {
                let ids: Vec<_> = c.iter().map(|(id, _)| id.0).collect();
                assert_eq!(ids, [1, 2]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_lead_inside_the_band_is_several() {
        // "rahul" scores 0.85 against part of "Rahul Sharma" and 0.8 against "Rahl": too close to pick.
        let t = table(&[(1, "Rahul Sharma"), (2, "Rahl")]);
        assert!(matches!(snap(&t, "rahul"), Snap::Several(c) if c.len() == 2));
    }

    #[test]
    fn the_same_spoken_form_twice_is_several() {
        let t = table(&[(1, "Mom"), (2, "mom")]);
        assert!(matches!(snap(&t, "mom"), Snap::Several(c) if c.len() == 2));
    }

    #[test]
    fn an_exact_match_beats_a_longer_name_it_is_part_of() {
        let t = table(&[(1, "Mom"), (2, "Mom office group")]);
        assert!(matches!(snap(&t, "mom"), Snap::One(AliasId(1), _)));
    }

    #[test]
    fn a_misheard_name_prefers_the_whole_alias_to_one_it_is_part_of() {
        let t = table(&[(1, "Rahul"), (2, "Rahul Sharma")]);
        assert!(matches!(snap(&t, "rahool"), Snap::One(AliasId(1), _)));
        assert!(matches!(
            snap(&t, "rahool sharmaa"),
            Snap::One(AliasId(2), _)
        ));
    }

    #[test]
    fn folding_meets_romanisation_variants() {
        for (a, b) in [
            ("manaan", "manan"),
            ("mannan", "manan"),
            ("preeti", "priti"),
            ("bhushan", "busan"),
            ("pooja", "puja"),
            ("waqar", "vaqar"),
        ] {
            assert_eq!(fold(a), fold(b), "{a} {b}");
        }
        assert_ne!(fold("rahul"), fold("rohit"));
    }

    #[test]
    fn distance_counts_edits_and_neighbour_swaps() {
        let d = |a: &str, b: &str| {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            distance(&a, &b)
        };
        assert_eq!(d("", ""), 0);
        assert_eq!(d("abc", ""), 3);
        assert_eq!(d("", "abc"), 3);
        assert_eq!(d("kitten", "sitting"), 3);
        assert_eq!(d("rahul", "rahlu"), 1);
        assert_eq!(d("manan", "manan"), 0);
    }

    proptest::proptest! {
        #[test]
        fn distance_is_a_bounded_symmetric_measure(a in "[a-e ]{0,12}", b in "[a-e ]{0,12}") {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            let d = distance(&a, &b);
            proptest::prop_assert_eq!(d, distance(&b, &a));
            proptest::prop_assert!(d <= a.len().max(b.len()));
            proptest::prop_assert!(d >= a.len().abs_diff(b.len()));
            proptest::prop_assert_eq!(d == 0, a == b);
            let s = similarity(&a, &b);
            proptest::prop_assert!((0.0..=1.0).contains(&s));
        }

        #[test]
        fn snapping_never_panics(said in "\\PC{0,80}", spoken in proptest::collection::vec("\\PC{0,20}", 0..6)) {
            let rows = spoken.iter().enumerate().map(|(i, s)| alias(i as i64, "folder", s)).collect();
            let t = Aliases::new(rows, &Lexicon::default());
            let w = normalise(&said, &Lexicon::default());
            let w: Vec<&str> = w.iter().map(String::as_str).collect();
            let _ = t.snap(&w, "folder");
        }
    }

    #[test]
    fn unrelated_names_other_kinds_and_negatives_do_not_snap() {
        let t = table(&[(1, "Manan"), (2, "Riya")]);
        assert_eq!(snap(&t, "xyz"), Snap::None);
        assert_eq!(snap(&t, &"manan ".repeat(20)), Snap::None);
        let mut neg = alias(3, "whatsapp_chat", "Mom");
        neg.negative = true;
        let t = Aliases::new(vec![neg, alias(4, "folder", "Mom")], &Lexicon::default());
        assert_eq!(snap(&t, "mom"), Snap::None);
        assert_eq!(Aliases::empty().snap(&["mom"], "whatsapp_chat"), Snap::None);
        assert_eq!(Aliases::empty().snap(&[], "whatsapp_chat"), Snap::None);
    }

    /// The ids of the guesses for "rahul" among equally close names.
    fn guesses(t: &Aliases) -> Vec<i64> {
        match snap(t, "rahul") {
            Snap::Several(c) => c.iter().map(|(id, _)| id.0).collect(),
            other => panic!("{other:?}"),
        }
    }

    fn usage(id: i64, uses: u32, last_used: Option<i64>) -> AliasUsage {
        AliasUsage {
            id: AliasId(id),
            uses,
            last_used,
        }
    }

    const CLOSE: &[(i64, &str)] = &[
        (1, "Rahul Sharma"),
        (2, "Rahul Verma"),
        (3, "Rahul Gupta"),
        (4, "Rahul Singh"),
    ];

    #[test]
    fn use_counts_order_the_guesses_but_a_near_tie_stays_a_question() {
        let mut t = table(CLOSE);
        assert_eq!(guesses(&t), [1, 2, 3]);
        t.set_usage(&[usage(4, 9, None), usage(2, 3, None)]);
        // The most used come first, and the guess list keeps them when it cuts to three.
        assert_eq!(guesses(&t), [4, 2, 1]);
    }

    #[test]
    fn equal_use_counts_fall_to_the_most_recent() {
        let mut t = table(CLOSE);
        t.set_usage(&[
            usage(1, 2, Some(10)),
            usage(3, 2, Some(30)),
            usage(4, 2, None),
        ]);
        assert_eq!(guesses(&t), [3, 1, 4]);
    }

    proptest::proptest! {
        /// However often an alias was used, close names are still asked about, never picked: a
        /// recipient is never chosen by habit.
        #[test]
        fn usage_never_turns_a_question_into_a_pick(uses in proptest::collection::vec(0u32..1000, 4)) {
            let mut t = table(CLOSE);
            let u: Vec<_> = uses.iter().zip(1i64..).map(|(&n, id)| usage(id, n, Some(id))).collect();
            t.set_usage(&u);
            proptest::prop_assert_eq!(guesses(&t).len(), 3);
        }
    }

    #[test]
    fn debug_hides_names() {
        let t = table(&[(1, "Manan")]);
        let s = format!("{t:?} {:?} {:?}", t.rows[0].alias, snap(&t, "manan"));
        assert!(!s.to_lowercase().contains("manan"), "{s}");
        let several = Snap::Several(vec![(AliasId(1), "Manan".into())]);
        assert!(!format!("{several:?}").contains("Manan"));
    }
}
