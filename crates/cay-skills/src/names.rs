//! Finding what a person means by a name: an app, a game, an account.

/// A text's words, lower case, with marks such as "™" and ":" gone.
fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn same(a: &str, b: &str) -> bool {
    words(a) == words(b)
}

fn digit(roman: &str) -> Option<&'static str> {
    const ROMAN: [&str; 9] = ["ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x"];
    const DIGITS: [&str; 9] = ["2", "3", "4", "5", "6", "7", "8", "9", "10"];
    ROMAN.iter().position(|r| *r == roman).map(|i| DIGITS[i])
}

/// Whether `name` holds every word asked for: as a whole word, as a number written the other way
/// ("5" for "V"), or as the first letters of words in a row ("gta", "vs").
pub fn holds(name: &str, asked: &str) -> bool {
    let name = words(name);
    let initials: String = name.iter().filter_map(|w| w.chars().next()).collect();
    let asked = words(asked);
    !asked.is_empty()
        && asked.iter().all(|a| {
            name.contains(a)
                || name
                    .iter()
                    .any(|w| digit(w) == Some(a) || digit(a) == Some(w))
                || (a.chars().count() >= 2
                    && a.chars().all(char::is_alphabetic)
                    && initials.contains(a.as_str()))
        })
}

const FILLER: &[&str] = &[
    "the", "a", "an", "my", "one", "ones", "account", "profile", "please", "on", "with", "use",
    "using", "that", "this", "option", "number", "it", "is", "wala", "wale", "vala", "hai", "se",
    "pe", "par", "karo", "kar", "do",
];
const NOT: &[&str] = &["not", "except", "nahi", "nahin", "mat", "isnt"];
const ORDER: &[&[&str]] = &[
    &["first", "1", "1st", "pehla", "pehle"],
    &["second", "2", "2nd", "doosra", "dusra"],
    &["third", "3", "3rd", "teesra", "tisra"],
    &["fourth", "4", "4th"],
];

/// Which option an answer means, each option being the names it goes by: "the work one", "second",
/// "not the work one". `None` unless exactly one is left.
pub fn pick(answer: &str, options: &[Vec<String>]) -> Option<usize> {
    let answer = answer.to_lowercase().replace("n't", " not");
    let said = words(&answer);
    let no = said.iter().any(|w| NOT.contains(&w.as_str()));
    let said: Vec<&String> = said
        .iter()
        .filter(|w| !NOT.contains(&w.as_str()) && !FILLER.contains(&w.as_str()))
        .collect();
    if said.is_empty() {
        return None;
    }
    let meant = |i: usize, names: &Vec<String>| {
        // A login is often one long word, so a part of one is enough.
        let by_name = names.iter().any(|n| {
            let whole: String = words(n).concat();
            said.iter().all(|w| {
                words(n).contains(w) || (w.chars().count() >= 3 && whole.contains(w.as_str()))
            })
        });
        let by_order =
            matches!(said[..], [w] if ORDER.get(i).is_some_and(|o| o.contains(&w.as_str())));
        (by_name, by_order)
    };
    let hits: Vec<(bool, bool)> = options
        .iter()
        .enumerate()
        .map(|(i, n)| meant(i, n))
        .collect();
    // A name beats a place in the list: "2" may be an account's name.
    let named = hits.iter().any(|h| h.0);
    let hit = |h: &(bool, bool)| if named { h.0 } else { h.1 };
    if !hits.iter().any(hit) {
        return None;
    }
    let mut left = (0..options.len()).filter(|i| hit(&hits[*i]) != no);
    left.next().filter(|_| left.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_found_by_its_words_numbers_and_initials() {
        for (name, asked, found) in [
            ("007 First Light", "007", true),
            ("Grand Theft Auto V Legacy", "gta 5", true),
            ("Visual Studio Code", "vs code", true),
            ("PICO PARK:Classic Edition", "pico park", true),
            ("Hades II", "hades 2", true),
            ("Password Safe", "word", false),
            ("Notepad", "", false),
            ("Microsoft Word", "word pad", false),
        ] {
            assert_eq!(holds(name, asked), found, "{name} / {asked}");
        }
    }

    #[test]
    fn an_answer_picks_the_one_option_it_leaves() {
        let two = [
            vec!["Player One".to_owned(), "workhorse42".to_owned()],
            vec!["Night Owl".to_owned(), "nightowl".to_owned()],
        ];
        for (answer, n) in [
            ("the workhorse one", Some(0)),
            ("not the workhorse one", Some(1)),
            ("workhorse wala nahi", Some(1)),
            ("it isn't night owl", Some(0)),
            ("second", Some(1)),
            ("the first one please", Some(0)),
            ("not the first one", Some(1)),
            ("open notepad", None),
            ("the one", None),
            ("not that", None),
        ] {
            assert_eq!(pick(answer, &two), n, "{answer}");
        }
        let three = [two[0].clone(), two[1].clone(), vec!["Third Eye".into()]];
        assert_eq!(pick("not the workhorse one", &three), None, "two are left");
    }
}
