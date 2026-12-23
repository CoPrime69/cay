//! A line of text as the sounds the voice model knows: numbers and signs as words, English words from the
//! dictionary, Hindi ones by rule.

use super::VoiceError;
use super::hindi;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    /// Hindi in either script, or a mix with English.
    Hindi,
}

/// Nothing is heard of a piece until all of it is made, so a long sentence is said in pieces: past this many
/// sounds it is cut at a pause or before a word that joins two parts, and past `LONGEST` between any words
/// (both est.). The model itself takes 510.
const LONG: usize = 30;
const LONGEST: usize = 90;
/// Words that join two parts of a sentence.
const JOINS: &str = " and but or because so then which that while when aur lekin ya kyunki phir jo jab और लेकिन या क्योंकि फिर जो जब ";

/// The model's own number for each sound: runs of them, with the first one's number.
const NUMBERS: &[(i64, &str)] = &[
    (1, ";:,.!?ʕħ—…\"()“” \u{0303}ʣʥʦʨᵝꭧAIˤʑʏʉ"),
    (31, "O"),
    (33, "Q"),
    (35, "ST"),
    (39, "W"),
    (41, "Yᵊabcdef"),
    (50, "hijklmnopqrstuvwxyzɑɐɒæ"),
    (75, "βɔɕç"),
    (80, "ɖðʤə"),
    (85, "ɚɛɜ"),
    (90, "ɟ"),
    (92, "ɡ"),
    (99, "ɥ"),
    (101, "ɨɪʝ"),
    (110, "ɯɰŋɳɲɴø"),
    (118, "ɸθœ"),
    (123, "ɹ"),
    (125, "ɾɻ"),
    (128, "ʁɽʂʃʈʧ"),
    (135, "ʊʋ"),
    (138, "ʌɣɤ"),
    (142, "χʎ"),
    (147, "ʒʔ"),
    (156, "ˈˌː"),
    (162, "ʰ"),
    (164, "ʲ"),
    (169, "↓"),
    (171, "→↗↘"),
    (177, "ᵻ"),
];

/// The model's input for one sentence, with its marks for the start and the end.
pub fn ids(sounds: &str) -> Vec<i64> {
    let number = |c: char| {
        NUMBERS.iter().find_map(|(first, run)| {
            let at = run.chars().position(|r| r == c)?;
            Some(first + at as i64)
        })
    };
    let mut ids = vec![0];
    ids.extend(sounds.chars().filter_map(number));
    ids.extend([10, 0]);
    ids
}

/// The small words, as they are said inside a sentence. The dictionary has each as it is said alone.
const SMALL: &str = "a ɐ|an ɐn|to tə|and ænd|of ʌv|is ɪz|it ɪt|on ˌɔn|your jʊɹ|you've juv|i ˌI|i've ˌIv|\
i'm ˌIm|i'll ˌIl|i'd ˌId|you're jʊɹ|you'll jˌul|it's ɪts|at æt|for fɔɹ|you ju|my mI|me mˌi|we wi|he hi|\
she ʃi|they ðA|them ðˌɛm|this ðɪs|that ðæt|these ðiz|those ðOz|was wʌz|were wɜɹ|are ɑɹ|be bi|been bɪn|\
am ɐm|can kæn|could kʊd|will wɪl|would wʊd|should ʃˌʊd|have hæv|has hæz|had hæd|not nˌɑt|won't wOnt|\
couldn't kˌʊdᵊnt|with wɪð|from fɹʌm|by bI|as æz|or ɔɹ|but bˌʌt|if ɪf|so sˌO|up ˌʌp|there ðɛɹ|what wˌʌt|\
which wˌɪʧ|who hˌu|when wˌɛn|where wˌɛɹ|why wˌI|how hˌW|some sˌʌm|than ðən|its ɪts|his hɪz|her hɜɹ|\
our ˌWəɹ|their ðɛɹ|us ˌʌs|him hˌɪm|there's ðɛɹz|what's wˌʌts|haven't hˈævᵊnt|wasn't wˈʌzᵊnt|aren't ˌɑɹnt|\
the ðə|in ɪn|do dˈu|no nˈO|isn't ˈɪzᵊnt|didn't dˈɪdᵊnt|don't dˈOnt|can't kˈænt";

const LETTERS: [&str; 26] = [
    "ˈA",
    "bˈi",
    "sˈi",
    "dˈi",
    "ˈi",
    "ˈɛf",
    "ʤˈi",
    "ˈAʧ",
    "ˈI",
    "ʤˈA",
    "kˈA",
    "ˈɛl",
    "ˈɛm",
    "ˈɛn",
    "ˈO",
    "pˈi",
    "kjˈu",
    "ˈɑɹ",
    "ˈɛs",
    "tˈi",
    "jˈu",
    "vˈi",
    "dˈʌbᵊlju",
    "ˈɛks",
    "wˈI",
    "zˈi",
];

/// Hindi words in English letters, `Latin<TAB>Devanagari`.
const HINDI: &str = include_str!("hindi_words.tsv");

/// Words of [`HINDI`] that are everyday English words too, so they say nothing about the language.
const BOTH: &str = " band use din log sun teen tab main do hum door hue char pure fir lag or are in us the \
to me is hi ho mat par das so a pa ha un ne nau ";

/// What comes right after a number, short for a longer word.
const UNITS: &[(&str, &str)] = &[
    ("kb", "kilobytes"),
    ("mb", "megabytes"),
    ("gb", "gigabytes"),
    ("tb", "terabytes"),
    ("km", "kilometers"),
    ("kg", "kilos"),
    ("cm", "centimeters"),
    ("mm", "millimeters"),
    ("min", "minutes"),
    ("mins", "minutes"),
    ("sec", "seconds"),
    ("hrs", "hours"),
];

const MONEY: &[(char, &str)] = &[
    ('₹', "rupees"),
    ('$', "dollars"),
    ('€', "euros"),
    ('£', "pounds"),
];

pub struct Words {
    /// One line of JSON for each word.
    dictionary: String,
}

/// What a line is made of.
#[derive(Debug, PartialEq, Eq)]
enum Piece {
    Word(String),
    /// A comma's pause.
    Pause,
    /// `.`, `!` or `?`.
    End(char),
}

impl Words {
    pub fn new(dictionary: &[u8]) -> Result<Words, VoiceError> {
        let dictionary = String::from_utf8(dictionary.to_vec()).map_err(|_| VoiceError::Model)?;
        Ok(Words { dictionary })
    }

    /// The line's language and its sentences as sounds.
    pub fn sounds(&self, text: &str) -> (Language, Vec<String>) {
        let language = self.language(text);
        let mut out = Vec::new();
        let mut now = String::new();
        let pieces = pieces(text, language);
        for (i, piece) in pieces.iter().enumerate() {
            match piece {
                Piece::Word(w) => {
                    let mut said = self.word(w, language);
                    if w.eq_ignore_ascii_case("the")
                        && let Some(Piece::Word(next)) = pieces.get(i + 1)
                        && language == Language::English
                        && opens(&self.word(next, language))
                    {
                        said = "ði".into();
                    }
                    let long = now.chars().count();
                    let joins = JOINS.contains(&format!(" {} ", w.to_lowercase()));
                    if long + said.chars().count() > LONGEST
                        || long > LONG && (joins || now.ends_with(','))
                    {
                        let now_said = now.trim_end_matches(',').len();
                        now.truncate(now_said);
                        out.push(std::mem::take(&mut now) + ",");
                    }
                    if !now.is_empty() {
                        now.push(' ');
                    }
                    now.push_str(&said);
                }
                Piece::Pause if now.is_empty() || now.ends_with(',') => {}
                Piece::Pause => now.push(','),
                Piece::End(mark) => {
                    let said = std::mem::take(&mut now);
                    let said = said.trim_end_matches(',');
                    if !said.is_empty() {
                        out.push(format!("{said}{mark}"));
                    }
                }
            }
        }
        (language, out)
    }

    /// Hindi when more of its small words are Hindi than English. A name in the middle of a line says
    /// nothing: the film "Kal Ho Naa Ho" is one in an English line too.
    fn language(&self, text: &str) -> Language {
        if text.chars().any(hindi::is_devanagari) {
            return Language::Hindi;
        }
        let (mut hindi, mut english) = (0, 0);
        let mut first = true;
        for word in text.split_whitespace() {
            let ends = word.ends_with(['.', '!', '?', ':']);
            let word = word.trim_matches(|c: char| !c.is_alphanumeric());
            let name = !first && word.starts_with(char::is_uppercase);
            first = ends;
            let word = word.to_lowercase();
            if name || BOTH.contains(&format!(" {word} ")) {
                continue;
            }
            if in_hindi(&word).is_some() {
                hindi += 1;
            } else if small(&word).is_some() || word.ends_with("ing") {
                english += 1;
            }
        }
        if hindi > english {
            Language::Hindi
        } else {
            Language::English
        }
    }

    fn in_dictionary(&self, word: &str) -> Option<&str> {
        let line = format!("\n\"{word}\": \"");
        let from = self.dictionary.find(&line)? + line.len();
        self.dictionary[from..].split('"').next()
    }

    fn word(&self, word: &str, language: Language) -> String {
        if word.chars().any(hindi::is_devanagari) {
            return hindi::devanagari(word);
        }
        let small_word = word.to_lowercase();
        let hindi_word = || {
            let mut name = small_word.clone();
            name.get_mut(..1)?.make_ascii_uppercase();
            let written = in_hindi(&small_word).or_else(|| in_hindi(&name));
            written.map(hindi::devanagari)
        };
        if language == Language::Hindi
            && let Some(said) = hindi_word()
        {
            return said;
        }
        let letters = word.chars().filter(|c| c.is_alphabetic()).count();
        let capitals = letters > 1 && !word.contains(char::is_lowercase);
        if capitals && letters < 4 && small_word != "ok" {
            return spell(&small_word);
        }
        if let Some(said) = small(&small_word) {
            return said.into();
        }
        if let Some(said) = self.known(&small_word) {
            return said;
        }
        if let Some(said) = hindi_word() {
            return said;
        }
        if (capitals && letters < 6) || !small_word.contains(['a', 'e', 'i', 'o', 'u', 'y']) {
            return spell(&small_word);
        }
        if let Some(said) = self.joined(&small_word) {
            return said;
        }
        // An English word's last `e` is silent; in a Hindi one every letter is said.
        let silent = small_word.strip_suffix('e').filter(|s| {
            language == Language::English
                && s.ends_with(|c: char| !"aeiou".contains(c))
                && s.contains(['a', 'e', 'i', 'o', 'u'])
        });
        hindi::latin(silent.unwrap_or(&small_word))
    }

    /// A word of the dictionary, or one with an ending.
    fn known(&self, word: &str) -> Option<String> {
        if let Some(said) = self.in_dictionary(word) {
            return Some(said.into());
        }
        let stem = word.strip_suffix("'s").or_else(|| word.strip_suffix('s'))?;
        let said = self.in_dictionary(stem).filter(|_| stem.len() > 2)?;
        let ending = match said.chars().last()? {
            's' | 'z' | 'ʃ' | 'ʒ' | 'ʧ' | 'ʤ' => "ᵻz",
            'p' | 't' | 'k' | 'f' | 'θ' => "s",
            _ => "z",
        };
        Some(format!("{said}{ending}"))
    }

    /// Two words written as one, such as "sidebar", cut where the first is longest.
    fn joined(&self, word: &str) -> Option<String> {
        let cuts = (3..word.len().saturating_sub(2)).rev();
        let mut cuts = cuts.filter(|i| word.is_char_boundary(*i));
        cuts.find_map(|i| {
            let (a, b) = word.split_at(i);
            let (a, b) = (self.in_dictionary(a)?, self.known(b)?);
            Some(format!("{a}{}", b.replace('ˈ', "ˌ")))
        })
    }
}

fn small(word: &str) -> Option<&'static str> {
    let mut all = SMALL.split('|').filter_map(|p| p.split_once(' '));
    all.find(|(w, _)| *w == word).map(|(_, said)| said)
}

fn in_hindi(word: &str) -> Option<&'static str> {
    let mut all = HINDI.lines().filter_map(|l| l.split_once('\t'));
    all.find(|(w, _)| *w == word).map(|(_, said)| said)
}

/// Whether these sounds begin with a vowel.
fn opens(said: &str) -> bool {
    let first = said.chars().find(|c| !matches!(c, 'ˈ' | 'ˌ'));
    first.is_some_and(|c| "AIOQWYaeiouɑɐɒæɔəɛɜɪʊʌᵻ".contains(c))
}

fn spell(word: &str) -> String {
    let letter = |c: char| {
        LETTERS
            .get((c as usize).wrapping_sub('a' as usize))
            .copied()
    };
    let said: Vec<&str> = word.chars().filter_map(letter).collect();
    said.join(" ")
}

/// Names with a capital inside that are read as one word.
const ONE_WORD: &[&str] = &[
    "wifi", "whatsapp", "youtube", "linkedin", "github", "iphone", "ipad",
];

/// Cuts a line into words, pauses and sentence ends.
fn pieces(text: &str, language: Language) -> Vec<Piece> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut counts = false;
        for chunk in line.split_whitespace() {
            let is_mark = |c: char| {
                matches!(c, '.' | ',' | '!' | '?' | ':' | ';' | '…' | '।' | '—' | '–')
                    || matches!(
                        c,
                        '"' | '\'' | '(' | ')' | '[' | ']' | '“' | '”' | '‘' | '’' | '*'
                    )
            };
            let core = match chunk.trim_matches(is_mark) {
                wifi if wifi.eq_ignore_ascii_case("wi-fi") => "wifi",
                core => core,
            };
            let start = chunk.trim_start_matches(is_mark);
            let marks = start.get(start.trim_end_matches(is_mark).len()..);
            let unit = UNITS
                .iter()
                .find(|(short, _)| *short == core.to_lowercase());
            match unit.filter(|_| counts) {
                Some((_, long)) => say(&mut out, long),
                None => chunk_words(core, language, &mut out),
            }
            counts = core.ends_with(|c: char| c.is_ascii_digit());
            let title = matches!(core, "Mr" | "Mrs" | "Ms" | "Dr" | "St" | "vs");
            for c in marks.unwrap_or_default().chars() {
                match c {
                    '!' | '?' => out.push(Piece::End(c)),
                    '.' | '…' | '।' if !title => out.push(Piece::End('.')),
                    ',' | ':' | ';' | '—' | '–' => out.push(Piece::Pause),
                    _ => {}
                }
            }
            if core.is_empty() && chunk.contains(['—', '–']) {
                out.push(Piece::Pause);
            }
        }
        out.push(Piece::End('.'));
    }
    out
}

/// What one chunk between two spaces is read as.
fn chunk_words(chunk: &str, language: Language, out: &mut Vec<Piece>) {
    let chars: Vec<char> = chunk.chars().map(plain).collect();
    let digit = |i: usize| chars.get(i).is_some_and(char::is_ascii_digit);
    let mut money = None;
    let mut i = 0;
    while i < chars.len() {
        let from = i;
        let c = chars[i];
        if c.is_ascii_digit() {
            while digit(i) || (matches!(chars.get(i), Some(',' | '.' | ':')) && digit(i + 1)) {
                i += 1;
            }
            let number: String = chars[from..i].iter().collect();
            let after = i;
            while chars.get(i).is_some_and(|c| c.is_alphabetic()) {
                i += 1;
            }
            let ending: String = chars[after..i].iter().collect::<String>().to_lowercase();
            let unit = UNITS.iter().find(|(short, _)| *short == ending);
            match (ending.as_str(), money.take()) {
                ("st" | "nd" | "rd" | "th", _) => say(out, &nth(&number, language)),
                (_, Some(money)) => say(out, &amount(&number, money, language)),
                _ => {
                    say(out, &read_number(&number, language));
                    say(out, unit.map_or(ending.as_str(), |(_, long)| long));
                }
            }
        } else if joins_word(c) {
            // A capital after a small letter starts a new word: "OneDrive".
            while let Some(c) = chars.get(i)
                && (joins_word(*c) || *c == '\'')
                && !(i > from && c.is_uppercase() && chars[i - 1].is_lowercase())
            {
                i += 1;
            }
            let rest = chars[from..].iter().take_while(|c| joins_word(**c));
            let whole: String = rest.collect();
            // These have a capital inside and are one word all the same.
            if ONE_WORD.contains(&&*whole.to_lowercase()) {
                i = from + whole.chars().count();
            }
            out.push(Piece::Word(chars[from..i].iter().collect()));
        } else {
            i += 1;
            let inside = from > 0 && i < chars.len();
            match c {
                '%' => say(out, "percent"),
                '&' => say(out, "and"),
                '+' => say(out, "plus"),
                '=' => say(out, "equals"),
                '@' if inside => say(out, "at"),
                '.' if inside => say(out, "dot"),
                _ => {
                    money = MONEY
                        .iter()
                        .find(|(sign, _)| *sign == c)
                        .map(|(_, m)| *m)
                        .or(money)
                }
            }
        }
    }
}

fn say(out: &mut Vec<Piece>, words: &str) {
    let words = words.split(' ').filter(|w| !w.is_empty());
    out.extend(words.map(|w| Piece::Word(w.into())));
}

fn plain(c: char) -> char {
    match c {
        '\u{2019}' => '\'',
        // Devanagari digits.
        '\u{0966}'..='\u{096f}' => char::from(b'0' + (c as u32 - 0x0966) as u8),
        c => c,
    }
}

/// Letters and the signs written over and under them.
fn joins_word(c: char) -> bool {
    c.is_alphabetic() || hindi::is_devanagari(c)
}

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];
const WESTERN: &[(u64, &str)] = &[
    (1_000_000_000, "billion"),
    (1_000_000, "million"),
    (1000, "thousand"),
    (100, "hundred"),
];
const INDIAN: &[(u64, &str)] = &[
    (10_000_000, "crore"),
    (100_000, "lakh"),
    (1000, "thousand"),
    (100, "hundred"),
];

/// A whole number in English words, which Hinglish uses too.
fn count(n: u64, language: Language) -> String {
    let scales = match language {
        Language::English => WESTERN,
        Language::Hindi => INDIAN,
    };
    if let Some((scale, name)) = scales.iter().find(|(s, _)| n >= *s) {
        let rest = match n % scale {
            0 => String::new(),
            rest => format!(" {}", count(rest, language)),
        };
        return format!("{} {name}{rest}", count(n / scale, language));
    }
    let n = n as usize;
    match (n / 10, n % 10) {
        (0 | 1, _) => ONES[n].into(),
        (tens, 0) => TENS[tens].into(),
        (tens, ones) => format!("{} {}", TENS[tens], ONES[ones]),
    }
}

fn one_by_one(digits: &str) -> String {
    let words = digits.bytes().filter(u8::is_ascii_digit);
    let words: Vec<&str> = words.map(|b| ONES[usize::from(b - b'0')]).collect();
    words.join(" ")
}

/// A number the way it is written: a time, a year, a phone number, a version or just a number.
fn read_number(number: &str, language: Language) -> String {
    if let Some((hour, minutes)) = number.split_once(':') {
        let rest = match minutes {
            "00" => String::new(),
            m if m.starts_with('0') => format!("oh {}", one_by_one(&m[1..])),
            m => read_number(m, language),
        };
        return format!("{} {rest}", read_number(hour, language));
    }
    let parts: Vec<&str> = number.split('.').collect();
    if let [whole, part] = parts[..] {
        return format!(
            "{} point {}",
            read_number(whole, language),
            one_by_one(part)
        );
    }
    if parts.len() > 2 {
        let parts = parts.iter().map(|p| read_number(p, language));
        return parts.collect::<Vec<_>>().join(" dot ");
    }
    let digits = number.replace(',', "");
    let n: u64 = match digits.parse() {
        Ok(n) if digits.len() < 10 && (n == 0 || !digits.starts_with('0')) => n,
        _ => return one_by_one(&digits),
    };
    let year = digits == number && (1100..2100).contains(&n) && !(2000..2010).contains(&n);
    match (n / 100, n % 100) {
        (hundreds, 0) if year => format!("{} hundred", count(hundreds, language)),
        (hundreds, rest @ 1..10) if year => {
            format!("{} oh {}", count(hundreds, language), count(rest, language))
        }
        (hundreds, rest) if year => {
            format!("{} {}", count(hundreds, language), count(rest, language))
        }
        _ => count(n, language),
    }
}

fn amount(number: &str, money: &str, language: Language) -> String {
    let (whole, part) = number.split_once('.').unwrap_or((number, "00"));
    let money = match whole {
        "1" => money.trim_end_matches('s'),
        _ => money,
    };
    let whole: String = whole.chars().filter(char::is_ascii_digit).collect();
    let said = match whole.parse() {
        Ok(n) if whole.len() < 13 => count(n, language),
        _ => one_by_one(&whole),
    };
    match part.parse::<u64>() {
        Ok(n @ 1..100) if part.len() == 2 => format!("{said} {money} {}", count(n, language)),
        Ok(1..) => format!("{said} point {} {money}", one_by_one(part)),
        _ => format!("{said} {money}"),
    }
}

/// "3rd" as "third".
fn nth(number: &str, language: Language) -> String {
    let said = match number.replace(',', "").parse() {
        Ok(n) if number.len() < 10 => count(n, language),
        _ => return one_by_one(number),
    };
    let (before, last) = said.rsplit_once(' ').unwrap_or(("", &said));
    let last = match last {
        "one" => "first".into(),
        "two" => "second".into(),
        "three" => "third".into(),
        "five" => "fifth".into(),
        "eight" => "eighth".into(),
        "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        tens if tens.ends_with('y') => tens.trim_end_matches('y').to_owned() + "ieth",
        other => format!("{other}th"),
    };
    format!("{before} {last}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DICTIONARY: &str = "{\n\"done\": \"dˈʌn\",\n\"apple\": \"ˈæpəl\",\n\"file\": \"fˈIl\",\n\"side\": \"sˈId\",\n\"bar\": \"bˈɑɹ\",\n\"message\": \"mˈɛsəʤ\"\n}";

    fn words() -> Words {
        Words::new(DICTIONARY.as_bytes()).unwrap()
    }

    fn read(text: &str) -> String {
        let out = pieces(text, Language::English);
        let word = |p: &Piece| match p {
            Piece::Word(w) => w.clone(),
            Piece::Pause => ",".into(),
            Piece::End(c) => c.to_string(),
        };
        out.iter().map(word).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn numbers_and_signs_are_read_as_people_say_them() {
        for (text, said) in [
            ("5:30 pm on 12 March", "five thirty pm on twelve March ."),
            ("at 7:05, or 9:00", "at seven oh five , or nine ."),
            (
                "$45.50, 20% less",
                "forty five dollars fifty , twenty percent less .",
            ),
            ("₹1,50,000", "one hundred fifty thousand rupees ."),
            ("in 2026", "in twenty twenty six ."),
            (
                "1,024 MB, 5GB",
                "one thousand twenty four megabytes , five gigabytes .",
            ),
            (
                "the 21st, 3rd and 12th",
                "the twenty first , third and twelfth .",
            ),
            (
                "call 9876543210",
                "call nine eight seven six five four three two one zero .",
            ),
            (
                "v2.5.1 is 3.5 times",
                "v two dot five dot one is three point five times .",
            ),
            ("report.pdf (new) & \"a_b\"", "report dot pdf new and a b ."),
            ("Dr. Rao's OneDrive", "Dr Rao's One Drive ."),
            ("Which one? 0!", "Which one ? zero ! ."),
        ] {
            assert_eq!(read(text), said, "{text}");
        }
        assert_eq!(count(150_000, Language::Hindi), "one lakh fifty thousand");
    }

    #[test]
    fn the_language_comes_from_the_small_words() {
        for text in [
            "Rahul ko message bhej diya.",
            "Chrome open kiya.",
            "हो गया",
            "Do Rahul mile. Kaunsa wala?",
            "WiFi on kar diya hai",
            "Folder nahi mila.",
        ] {
            assert_eq!(words().language(text), Language::Hindi, "{text}");
        }
        for text in [
            "Done! The latest episode is playing.",
            "Playing Kal Ho Naa Ho on YouTube.",
            "Kal Ho Naa Ho is playing.",
            "Opened the band's page.",
            "WhatsApp",
            "",
        ] {
            assert_eq!(words().language(text), Language::English, "{text}");
        }
    }

    #[test]
    fn a_line_becomes_one_string_of_sounds_for_each_sentence() {
        let (_, all) = words().sounds("Done! The apple's side, the file.");
        assert_eq!(all, ["dˈʌn!", "ði ˈæpəlz sˈId, ðə fˈIl."]);
        assert_eq!(words().sounds("sidebar PDF").1, ["sˈIdbˌɑɹ pˈi dˈi ˈɛf."]);
        let (_, all) = words().sounds("Rahul ko message bhej diya");
        assert_eq!(all, ["ɾˈaːhʊl koː mˈɛsəʤ bʰˈeːɟ dˈɪjaː."]);
        assert_eq!(words().sounds(" ... ").1, Vec::<String>::new());
    }

    #[test]
    fn a_long_sentence_is_cut_between_words() {
        let (_, all) = words().sounds(&"file ".repeat(200));
        assert!(all.len() > 1);
        assert!(all.iter().all(|s| s.chars().count() <= LONGEST + 1));
        let text =
            "I opened your college profile, and the first assignment is due on Friday night.";
        let (_, all) = words().sounds(text);
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[0].ends_with("fɪl,") && all[1].ends_with('.'), "{all:?}");
    }

    #[test]
    fn sounds_have_the_models_own_numbers() {
        assert_eq!(ids(";ᵻ\u{0303}#"), [0, 1, 177, 17, 10, 0]);
        let all: usize = NUMBERS.iter().map(|(_, run)| run.chars().count()).sum();
        assert_eq!(all, 120);
    }
}
