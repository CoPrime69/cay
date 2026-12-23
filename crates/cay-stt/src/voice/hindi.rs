//! Hindi words as sounds, written in Devanagari or in English letters. Both become the same list of
//! beats, a consonant and the vowel after it, and share the rules for which vowels are silent and which
//! beat is stressed.

/// A vowel by its Devanagari sign, short `a` being the one with none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Vowel {
    A,
    Aa,
    I,
    Ii,
    U,
    Uu,
    Ri,
    E,
    Ai,
    O,
    Au,
    /// The vowel of "call", from English.
    Aw,
}

use Vowel::*;

impl Vowel {
    fn long(self) -> bool {
        !matches!(self, A | I | U | Ri)
    }
}

#[derive(Clone, Copy, Debug)]
struct Beat {
    onset: &'static str,
    vowel: Option<Vowel>,
    /// The vowel is said through the nose.
    nasal: bool,
    /// Had a vowel that is not said.
    dropped: bool,
}

impl Beat {
    fn new(onset: &'static str, vowel: Option<Vowel>) -> Beat {
        Beat {
            onset,
            vowel,
            nasal: false,
            dropped: false,
        }
    }
}

/// Words that lean on their neighbours and carry no stress.
const LIGHT: &[&str] = &[
    "है",
    "हैं",
    "हूँ",
    "हूं",
    "हो",
    "था",
    "थी",
    "थे",
    "के",
    "का",
    "की",
    "को",
    "से",
    "ने",
    "में",
    "मैं",
    "और",
    "ये",
    "वो",
    "यह",
    "वह",
    "तो",
    "भी",
    "ही",
    "कि",
    "क्या",
    "रहा",
    "रही",
    "रहे",
];

pub fn is_devanagari(c: char) -> bool {
    ('\u{0900}'..='\u{097f}').contains(&c)
}

fn consonant(c: char) -> Option<&'static str> {
    Some(match c {
        'क' => "k",
        'ख' => "kʰ",
        'ग' => "ɡ",
        'घ' => "ɡʰ",
        'ङ' => "ŋ",
        'च' => "c",
        'छ' => "cʰ",
        'ज' => "ɟ",
        'झ' => "ɟʰ",
        'ञ' => "ɲ",
        'ट' => "ʈ",
        'ठ' => "ʈʰ",
        'ड' => "ɖ",
        'ढ' => "ɖʰ",
        'ण' => "ɳ",
        'त' => "t",
        'थ' => "tʰ",
        'द' => "d",
        'ध' => "dʰ",
        'न' => "n",
        'प' => "p",
        'फ' => "pʰ",
        'ब' => "b",
        'भ' => "bʰ",
        'म' => "m",
        'य' => "j",
        'र' => "ɾ",
        'ल' | 'ळ' => "l",
        'व' => "ʋ",
        'श' => "ʃ",
        'ष' => "ʂ",
        'स' => "s",
        'ह' => "h",
        '\u{0958}' => "k",
        '\u{0959}' => "x",
        '\u{095a}' => "ɣ",
        '\u{095b}' => "z",
        '\u{095c}' => "ɽ",
        '\u{095d}' => "ɽʰ",
        '\u{095e}' => "f",
        '\u{095f}' => "j",
        _ => return None,
    })
}

/// What a dot below makes of a consonant.
fn dotted(onset: &str) -> Option<&'static str> {
    Some(match onset {
        "kʰ" => "x",
        "ɡ" => "ɣ",
        "ɟ" => "z",
        "ɖ" => "ɽ",
        "ɖʰ" => "ɽʰ",
        "pʰ" => "f",
        _ => return None,
    })
}

fn vowel(c: char) -> Option<(Vowel, bool)> {
    let (vowel, alone) = match c {
        'अ' => (A, true),
        'आ' => (Aa, true),
        'इ' => (I, true),
        'ई' => (Ii, true),
        'उ' => (U, true),
        'ऊ' => (Uu, true),
        'ऋ' => (Ri, true),
        'ए' | 'ऎ' => (E, true),
        'ऐ' => (Ai, true),
        'ओ' | 'ऒ' => (O, true),
        'औ' => (Au, true),
        'ऑ' | 'ऍ' => (Aw, true),
        'ा' => (Aa, false),
        'ि' => (I, false),
        'ी' => (Ii, false),
        'ु' => (U, false),
        'ू' => (Uu, false),
        'ृ' => (Ri, false),
        'े' | 'ॆ' => (E, false),
        'ै' => (Ai, false),
        'ो' | 'ॊ' => (O, false),
        'ौ' => (Au, false),
        'ॉ' | 'ॅ' => (Aw, false),
        _ => return None,
    };
    Some((vowel, alone))
}

/// The nasal said in the same place as the consonant it comes before.
fn nasal_before(onset: &str) -> &'static str {
    match onset.chars().next() {
        Some('k' | 'ɡ') => "ŋ",
        Some('c' | 'ɟ') => "ɲ",
        Some('ʈ' | 'ɖ') => "ɳ",
        Some('p' | 'b' | 'm') => "m",
        _ => "n",
    }
}

/// A word in Devanagari as sounds.
pub fn devanagari(word: &str) -> String {
    let mut beats: Vec<Beat> = Vec::new();
    // A dot over a letter is a nasal consonant of its own after a short vowel.
    let mut dot = false;
    for c in word.chars() {
        let starts = consonant(c);
        if let Some(onset) = starts.filter(|_| dot) {
            let last = beats
                .last_mut()
                .filter(|b| !b.vowel.is_some_and(Vowel::long));
            if let Some(last) = last {
                last.nasal = false;
                beats.push(Beat::new(nasal_before(onset), None));
            }
        }
        dot = c == 'ं';
        if let Some(onset) = starts {
            beats.push(Beat::new(onset, Some(A)));
        } else if let Some((v, true)) = vowel(c) {
            beats.push(Beat::new("", Some(v)));
        } else if let Some(last) = beats.last_mut() {
            match (c, vowel(c)) {
                (_, Some((v, _))) => last.vowel = Some(v),
                ('्', _) => last.vowel = None,
                ('ं' | 'ँ', _) => last.nasal = true,
                ('़', _) => last.onset = dotted(last.onset).unwrap_or(last.onset),
                _ => {}
            }
        }
    }
    drop_silent(&mut beats);
    write(&beats, !LIGHT.contains(&word))
}

/// The short `a` that is written but not said: at the end of a word, and between two consonants that can
/// each join a neighbour.
fn drop_silent(beats: &mut [Beat]) {
    let joins = |b: &Beat| b.vowel.is_none();
    if let [.., before, last] = beats
        && last.vowel == Some(A)
        && !last.nasal
        && !(joins(before) && matches!(last.onset, "m" | "n" | "ɾ" | "j" | "ʋ" | "l"))
    {
        (last.vowel, last.dropped) = (None, true);
    }
    for i in (1..beats.len().saturating_sub(1)).rev() {
        let said = |b: &Beat| b.vowel.is_some();
        let (before, here, after) = (&beats[i - 1], &beats[i], &beats[i + 1]);
        let between = said(before) && said(after) && !after.onset.is_empty();
        if here.vowel == Some(A) && !here.nasal && here.onset != "h" && between {
            (beats[i].vowel, beats[i].dropped) = (None, true);
        }
    }
}

/// The stressed beat: a last one with a consonant to spare, or else the last heavy one before the end, or
/// else the first. Heavy is long, or closed by a consonant that never had a vowel.
fn stressed(beats: &[Beat]) -> Option<usize> {
    let vowels = || (0..beats.len()).filter(|i| beats[*i].vowel.is_some());
    let long = |i: usize| beats[i].vowel.is_some_and(Vowel::long);
    let closed = |i: usize| {
        let next = beats.get(i + 1);
        next.is_some_and(|b| b.vowel.is_none() && !b.dropped)
    };
    let last = vowels().next_back()?;
    if last + 1 < beats.len() && (long(last) || closed(last)) {
        return Some(last);
    }
    let before = vowels().rev().skip(1).find(|i| long(*i) || closed(*i));
    before.or_else(|| vowels().next())
}

fn write(beats: &[Beat], stress: bool) -> String {
    let main = stressed(beats).filter(|_| stress);
    // Every second beat from the stressed one is a little stressed too, silent vowels counted.
    let counted = |i: usize| beats[i].vowel.is_some() || beats[i].dropped;
    let place = |i: usize| (0..i).filter(|j| counted(*j)).count();
    let mut out = String::new();
    for (i, b) in beats.iter().enumerate() {
        let twice = i > 0 && beats[i - 1].vowel.is_none() && beats[i - 1].onset == b.onset;
        match b.onset {
            // ज्ञ is said as ग्य.
            "ɟ" if b.vowel.is_none() && beats.get(i + 1).is_some_and(|n| n.onset == "ɲ") => {
                out.push('ɡ');
            }
            "ɲ" if i > 0 && beats[i - 1].onset == "ɟ" && beats[i - 1].vowel.is_none() => {
                out.push('j');
            }
            // च्छ is one long sound, with its breath from the start.
            "c" if b.vowel.is_none() && beats.get(i + 1).is_some_and(|n| n.onset == "cʰ") => {
                out.push_str("cʰ");
            }
            onset if twice && onset.chars().count() == 1 => out.push('ː'),
            onset => out.push_str(onset),
        }
        let Some(v) = b.vowel else { continue };
        let second = main.is_some_and(|m| place(m).abs_diff(place(i)) % 2 == 0);
        if main == Some(i) {
            out.push('ˈ');
        } else if v.long() && second {
            out.push('ˌ');
        }
        let open_end = i + 1 == beats.len();
        let (sound, long) = match v {
            A if main == Some(i) || i == 0 && b.onset.is_empty() => ("ʌ", false),
            A => ("ə", false),
            Aa => ("a", !b.nasal),
            I => ("ɪ", false),
            Ii => ("i", !open_end && !b.nasal),
            U => ("ʊ", false),
            Uu => ("u", !b.nasal),
            Ri => ("ɾɪ", false),
            E => ("e", true),
            Ai => ("ɛ", !b.nasal),
            O => ("o", !b.nasal),
            Au => ("ɔ", !b.nasal),
            Aw => ("ɔ", false),
        };
        out.push_str(sound);
        if b.nasal {
            out.push('\u{0303}');
        }
        if long {
            out.push('ː');
        }
    }
    out
}

/// Letters and what they stand for, the longest first.
const LATIN: &[(&str, &str)] = &[
    ("chh", "cʰ"),
    ("ch", "c"),
    ("kh", "kʰ"),
    ("gh", "ɡʰ"),
    ("jh", "ɟʰ"),
    ("th", "tʰ"),
    ("dh", "dʰ"),
    ("ph", "f"),
    ("bh", "bʰ"),
    ("sh", "ʃ"),
    ("ck", "k"),
    ("b", "b"),
    ("c", "k"),
    ("d", "d"),
    ("f", "f"),
    ("g", "ɡ"),
    ("h", "h"),
    ("j", "ɟ"),
    ("k", "k"),
    ("l", "l"),
    ("m", "m"),
    ("n", "n"),
    ("p", "p"),
    ("q", "k"),
    ("r", "ɾ"),
    ("s", "s"),
    ("t", "t"),
    ("v", "ʋ"),
    ("w", "ʋ"),
    ("x", "ks"),
    ("y", "j"),
    ("z", "z"),
];

const LATIN_VOWELS: &[(&str, Vowel)] = &[
    ("aa", Aa),
    ("ai", Ai),
    ("au", Au),
    ("ee", Ii),
    ("ei", E),
    ("ii", Ii),
    ("oo", Uu),
    ("ou", Au),
    ("a", A),
    ("e", E),
    ("i", I),
    ("o", O),
    ("u", U),
];

/// A Hindi word or name in small English letters as sounds, by the way people usually write them.
pub fn latin(word: &str) -> String {
    let mut beats: Vec<Beat> = Vec::new();
    let mut rest = word;
    while let Some(c) = rest.chars().next() {
        let after = |s: &str| rest[s.len()..].chars().next();
        if let Some((s, v)) = LATIN_VOWELS.iter().find(|(s, _)| rest.starts_with(s)) {
            let next = after(s);
            // The last vowel of a word is long, and so is an `a` that runs into another vowel.
            let v = match (v, next) {
                (A, None | Some('e' | 'o')) => Aa,
                (I, None) => Ii,
                (U, None) => Uu,
                (v, _) => *v,
            };
            match beats.last_mut().filter(|b| b.vowel.is_none()) {
                Some(last) => last.vowel = Some(v),
                None => beats.push(Beat::new("", Some(v))),
            }
            rest = &rest[s.len()..];
        } else if let Some((s, sound)) = LATIN.iter().find(|(s, _)| rest.starts_with(s)) {
            let left = &rest[s.len()..];
            let vowel = beats.last().and_then(|b| b.vowel);
            let hums = matches!(vowel, Some(E | Ai | O | Uu));
            if *s == "n" && left.is_empty() && hums && beats.len() > 1 {
                // "karen", "kholoon": the vowel is said through the nose.
                beats.last_mut().expect("it has a vowel").nasal = true;
            } else if *s == "n" && !left.is_empty() {
                let next = LATIN.iter().find(|(s, _)| left.starts_with(s));
                let near = next.map_or("n", |(_, next)| nasal_before(next));
                // Without retroflex letters to tell them apart, `t` and `d` are the dental ones.
                beats.push(Beat::new(near, None));
            } else if *s == "y" && left.is_empty() && vowel.is_none() {
                match beats.last_mut() {
                    Some(last) => last.vowel = Some(Ii),
                    None => beats.push(Beat::new("", Some(Ii))),
                }
            } else {
                beats.push(Beat::new(sound, None));
            }
            rest = left;
        } else {
            rest = &rest[c.len_utf8()..];
        }
    }
    // One consonant at the end once had a vowel after it, as in Devanagari.
    if let [.., before, last] = &mut beats[..]
        && before.vowel.is_some()
        && last.vowel.is_none()
    {
        last.dropped = true;
    }
    write(&beats, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devanagari_is_said_as_it_is_spoken() {
        for (word, said) in [
            ("करना", "kˈʌɾnˌaː"),
            ("समझ", "sˈʌməɟʰ"),
            ("बताओ", "bətˈaːoː"),
            ("जनवरी", "ɟˈʌnəʋɾi"),
            ("जानकारी", "ɟˌaːnkˈaːɾi"),
            ("सितंबर", "sɪtˈʌmbəɾ"),
            ("अच्छा", "ˈʌcʰcʰaː"),
            ("पत्ता", "pˈʌtːaː"),
            ("ज्ञान", "ɡjˈaːn"),
            ("लड़का", "lˈʌɽkˌaː"),
            ("लड़का", "lˈʌɽkˌaː"),
            ("ज़रूर", "zəɾˈuːɾ"),
            ("हाँ", "hˈa\u{303}"),
            ("रंग", "ɾˈʌŋɡ"),
            ("खत्म", "kʰˈʌtmə"),
            ("है", "hɛː"),
            ("में", "me\u{303}ː"),
        ] {
            assert_eq!(devanagari(word), said, "{word}");
        }
    }

    #[test]
    fn hindi_in_english_letters_follows_how_people_write_it() {
        for (word, said) in [
            ("prakhar", "pɾˈʌkʰəɾ"),
            ("aarav", "ˈaːɾəʋ"),
            ("bajaoge", "bəɟaːˈoːɡeː"),
            ("dekhoon", "dˈeːkʰu\u{303}"),
            ("rangoli", "ɾəŋɡˈoːli"),
            ("tasveeren", "təsʋˈiːɾe\u{303}ː"),
        ] {
            assert_eq!(latin(word), said, "{word}");
        }
    }

    #[test]
    fn odd_text_is_never_trouble() {
        for word in ["", "्", "ं", "़क", "ािी", "n", "y", "nn", "ñandú", "कं", "अ"]
        {
            devanagari(word);
            latin(word);
        }
    }
}
