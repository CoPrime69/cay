//! Files told by what they are and when they came, such as "the second latest zip I downloaded on 2
//! November", rather than by name. Pure: it reads the words, and the file skills look on the disk.

use std::ops::RangeInclusive;

/// Where the user's own things are, by the names people say.
const PLACES: &[&str] = &["downloads", "desktop", "documents", "projects"];

/// Kinds of files by the words for one and for several, with their extensions.
const TYPES: &[(&[&str], &[&str], &[&str])] = &[
    (&["pdf"], &["pdfs"], &["pdf"]),
    (&["zip"], &["zips"], &["zip", "7z", "rar"]),
    (
        &["image", "photo", "picture", "screenshot"],
        &["images", "photos", "pictures", "screenshots"],
        &["png", "jpg", "jpeg", "webp", "gif", "bmp", "heic"],
    ),
    (
        &["video"],
        &["videos"],
        &["mp4", "mkv", "mov", "avi", "webm"],
    ),
    (&["text"], &[], &["txt", "md"]),
    (&["word"], &[], &["doc", "docx"]),
    (
        &["excel", "spreadsheet"],
        &["spreadsheets"],
        &["xls", "xlsx", "csv"],
    ),
    (
        &["powerpoint", "presentation"],
        &["presentations"],
        &["ppt", "pptx"],
    ),
    (&["installer"], &["installers"], &["exe", "msi"]),
];

/// Words that only join the others.
const FILLER: &[&str] = &[
    "the", "my", "a", "an", "me", "i", "it", "is", "was", "are", "were", "that", "which", "have",
    "ive", "had", "just", "there", "present", "of", "one", "ones", "called", "named", "se", "ka",
    "ki", "ke", "mein", "wala", "wali", "wale", "jo", "maine", "mera", "meri", "mere",
];
/// Verbs that say it came to this PC.
const CAME: &[&str] = &["saved", "got", "received", "added", "created", "made"];
const NEWEST: &[&str] = &["latest", "newest", "recent", "recently"];
const MONTHS: &[&str] = &[
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const DAYS: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];
const ORDINALS: &[&str] = &[
    "first",
    "second",
    "third",
    "fourth",
    "fifth",
    "sixth",
    "seventh",
    "eighth",
    "ninth",
    "tenth",
    "eleventh",
    "twelfth",
    "thirteenth",
    "fourteenth",
    "fifteenth",
    "sixteenth",
    "seventeenth",
    "eighteenth",
    "nineteenth",
    "twentieth",
];
const NUMBERS: &[&str] = &[
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

/// What the words say about a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Described {
    /// Its extensions; empty for any.
    pub types: Vec<&'static str>,
    /// Only folders, or only files.
    pub folders: Option<bool>,
    /// Words its name holds.
    pub name: Vec<String>,
    /// The folder it is in, as said.
    pub place: Option<String>,
    /// It was downloaded, so it is in Downloads if no place was said.
    pub downloaded: bool,
    pub when: Option<When>,
    /// Which one by age, from 1.
    pub nth: Option<usize>,
    /// Counted from the oldest, not the newest.
    pub oldest: bool,
    /// Every one that fits.
    pub all: bool,
}

/// Which days, as said on some later day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// From this many days ago to that many.
    Ago(i64, i64),
    /// The last one that was: a day of a month, a month or a day of the week, from 1.
    Date {
        year: Option<i64>,
        month: i64,
        day: i64,
    },
    Month(i64),
    DayOfMonth(i64),
    Weekday(i64),
    /// This week or month is 0, the one before it 1.
    Weeks(i64),
    Months(i64),
}

impl When {
    /// The days it means, each counted from 1 January 1970. `None` for a date that does not exist.
    pub fn days(self, today: i64) -> Option<RangeInclusive<i64>> {
        let (year, month, _) = date_of(today);
        let whole = |y: i64, m: i64| {
            let next = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            day_number(y, m, 1)..=day_number(next.0, next.1, 1) - 1
        };
        let real = |y: i64, m: i64, d: i64| {
            let n = day_number(y, m, d);
            (date_of(n) == (y, m, d)).then_some(n)
        };
        let months_ago = |n: i64| {
            let m = year * 12 + month - 1 - n;
            (m.div_euclid(12), m.rem_euclid(12) + 1)
        };
        Some(match self {
            When::Ago(from, to) => today - from..=today - to,
            When::Date {
                year: y,
                month,
                day,
            } => {
                let n = match y {
                    Some(y) => real(y, month, day)?,
                    None => (0..5)
                        .filter_map(|back| real(year - back, month, day))
                        .find(|n| *n <= today)?,
                };
                n..=n
            }
            When::Month(m) => whole(if m > month { year - 1 } else { year }, m),
            When::DayOfMonth(d) => {
                let n = (0..3)
                    .filter_map(|back| {
                        let (y, m) = months_ago(back);
                        real(y, m, d)
                    })
                    .find(|n| *n <= today)?;
                n..=n
            }
            When::Weekday(d) => {
                let n = today - (weekday(today) - d).rem_euclid(7);
                n..=n
            }
            When::Weeks(n) => {
                let monday = today - (weekday(today) - 1) - 7 * n;
                monday..=monday + 6
            }
            When::Months(n) => {
                let (y, m) = months_ago(n);
                whole(y, m)
            }
        })
    }
}

/// Monday is 1. 1 January 1970 was a Thursday.
fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7) + 1
}

/// Days from 1 January 1970 to a date, in years that begin in March so that a leap day ends one.
fn day_number(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + of_year - 719_468
}

/// The year, month and day of such a number.
fn date_of(day: i64) -> (i64, i64, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z.rem_euclid(146_097);
    let y = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * y + y / 4 - y / 100);
    let m = (5 * of_year + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    let year = y + era * 400 + i64::from(month <= 2);
    (year, month, of_year - (153 * m + 2) / 5 + 1)
}

fn place_in(list: &[&str], word: &str) -> Option<i64> {
    let i = list.iter().position(|w| *w == word)?;
    i64::try_from(i + 1).ok()
}

/// "2nd", "second" or "twenty first", and how many words that is.
fn ordinal(w: &[String]) -> Option<(i64, usize)> {
    let first = w.first()?;
    if let Some(n) = place_in(ORDINALS, first) {
        return Some((n, 1));
    }
    let tens = match &**first {
        "twenty" => 20,
        "thirty" => 30,
        "thirtieth" => return Some((30, 1)),
        _ => {
            let end = first.find(|c: char| !c.is_ascii_digit())?;
            let (n, tail) = first.split_at(end);
            let n = n.parse().ok().filter(|n| (1..=99).contains(n))?;
            return ["st", "nd", "rd", "th"].contains(&tail).then_some((n, 1));
        }
    };
    let ones = place_in(&ORDINALS[..9], w.get(1)?)?;
    Some((tens + ones, 2))
}

/// The days that the words begin with, and how many words say so.
fn when(w: &[String]) -> Option<(When, usize)> {
    let at = |i: usize| w.get(i).map_or("", |w| &**w);
    let this = match at(0) {
        "this" => Some(0),
        "last" => Some(1),
        _ => None,
    };
    match (at(0), at(1)) {
        ("today" | "aaj", _) => return Some((When::Ago(0, 0), 1)),
        ("yesterday" | "kal", _) => return Some((When::Ago(1, 1), 1)),
        ("this", "morning" | "afternoon" | "evening") => return Some((When::Ago(0, 0), 2)),
        ("last", "night") => return Some((When::Ago(1, 0), 2)),
        ("the", _) => return when(&w[1..]).map(|(d, n)| (d, n + 1)),
        _ => {}
    }
    if let Some(n) = this {
        return match at(1) {
            "week" => Some((When::Weeks(n), 2)),
            "month" => Some((When::Months(n), 2)),
            day => place_in(DAYS, day).map(|d| (When::Weekday(d), 2)),
        };
    }
    if let Some(d) = place_in(DAYS, at(0)) {
        return Some((When::Weekday(d), 1));
    }
    let count = at(0).parse().ok().or_else(|| place_in(NUMBERS, at(0)));
    if let Some(n) = count
        && ["day", "days"].contains(&at(1))
        && at(2) == "ago"
    {
        return Some((When::Ago(n, n), 3));
    }
    let month = |i: usize| {
        let word = at(i);
        let short = |m: &&str| {
            word.len() == 3 && m.starts_with(word) || word == "sept" && m.starts_with(word)
        };
        place_in(MONTHS, word).or_else(|| {
            let i = MONTHS.iter().position(short)?;
            i64::try_from(i + 1).ok()
        })
    };
    let day = |i: usize| {
        let rest = w.get(i..)?;
        let plain = || {
            at(i)
                .parse()
                .ok()
                .filter(|n| (1..=31).contains(n))
                .map(|n| (n, 1))
        };
        ordinal(rest).or_else(plain)
    };
    let dated = |m: i64, d: i64, n: usize| {
        let year = at(n).parse().ok().filter(|y| (1980..=2200).contains(y));
        let date = When::Date {
            year,
            month: m,
            day: d,
        };
        Some((date, n + usize::from(year.is_some())))
    };
    if let Some(m) = month(0) {
        return match day(1) {
            Some((d, n)) => dated(m, d, 1 + n),
            None => Some((When::Month(m), 1)),
        };
    }
    let (d, n) = day(0)?;
    let of = n + usize::from(at(n) == "of");
    match month(of) {
        Some(m) => dated(m, d, of + 1),
        // "On the 2nd". A bare number says too little.
        None => ordinal(w).map(|_| (When::DayOfMonth(d), n)),
    }
}

fn words(text: &str) -> Vec<String> {
    let clean = |w: &str| {
        let w = w.to_lowercase().replace(['\'', '’'], "");
        w.trim_matches(|c: char| !c.is_alphanumeric()).to_owned()
    };
    text.split_whitespace()
        .map(clean)
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether the words tell of a file rather than name it, so that no file is called all of them.
pub fn tells(text: &str) -> bool {
    let w = words(text);
    let says =
        |x: &String| x == "downloaded" || x == "present" || x == "oldest" || NEWEST.contains(&&**x);
    w.iter().any(says) || (0..w.len()).any(|i| w[i] != "the" && is_day(&w[i..]))
}

/// A day said so that it can't be part of a name, as "may" and "second" can.
fn is_day(w: &[String]) -> bool {
    when(w).is_some_and(|(d, _)| !matches!(d, When::Month(_) | When::DayOfMonth(_)))
}

/// What the words say, if every one of them is understood and they say more than a name does.
pub fn describe(text: &str) -> Option<Described> {
    let w = words(text);
    let mut d = Described::default();
    let (mut kind, mut aged, mut plural) = (false, false, false);
    let mut i = 0;
    while i < w.len() {
        let word = &*w[i];
        let next = w.get(i + 1).map_or("", |w| &**w);
        let rest = &w[i + 1..];
        // A place the user has by name, with or without "in" and "folder".
        let downloads = word == "download" && next == "folder";
        if PLACES.contains(&word) || downloads {
            let name = if downloads { "downloads" } else { word };
            if d.place.replace(name.into()).is_some() {
                return None;
            }
            i += 1 + usize::from(next == "folder");
            continue;
        }
        if [
            "on", "at", "dated", "in", "from", "inside", "within", "since",
        ]
        .contains(&word)
        {
            if let Some((day, n)) = when(rest) {
                // "On second number" is a day misheard, not the second of the month.
                let after = rest.get(n).map_or("", |w| &**w);
                let known = after.is_empty()
                    || FILLER.contains(&after)
                    || PLACES.contains(&after)
                    || ["in", "from", "on", "and"].contains(&after);
                if matches!(day, When::DayOfMonth(_)) && !known || d.when.is_some() {
                    return None;
                }
                d.when = Some(day);
                i += 1 + n;
                continue;
            }
            let skip = rest.iter().take_while(|w| FILLER.contains(&&***w)).count();
            let place = &rest[skip..];
            if place
                .first()
                .is_some_and(|p| PLACES.contains(&&**p) || p == "download")
            {
                i += 1 + skip;
                continue;
            }
            if ["on", "at", "dated", "since"].contains(&word) || d.place.is_some() {
                return None;
            }
            // Any other folder, up to where the words go on about the file.
            let ends = |j: &usize| {
                let x = &*place[*j];
                ["that", "which", "i", "downloaded", "on"].contains(&x)
                    || CAME.contains(&x)
                    || is_day(&place[*j..])
            };
            let end = (0..place.len()).find(ends).unwrap_or(place.len());
            if end == 0 {
                return None;
            }
            d.place = Some(place[..end].join(" "));
            i += 1 + skip + end;
            continue;
        }
        if is_day(&w[i..]) && word != "the" {
            let (day, n) = when(&w[i..])?;
            if d.when.replace(day).is_some() {
                return None;
            }
            i += n;
            continue;
        }
        if let Some((n, used)) = ordinal(&w[i..]) {
            if d.nth.is_some_and(|had| had != 1) {
                return None;
            }
            d.nth = usize::try_from(n).ok();
            i += used;
            continue;
        }
        let one = TYPES.iter().find(|(one, ..)| one.contains(&word));
        let many = TYPES.iter().find(|(_, many, _)| many.contains(&word));
        if let Some((.., exts)) = one.or(many) {
            d.types.extend(*exts);
            kind = true;
            plural |= many.is_some();
            if word.starts_with("screenshot") {
                d.name.push("screenshot".into());
            }
        } else if NEWEST.contains(&word) || word == "last" {
            // "The second latest" and "the most recent".
            d.nth = d.nth.or(Some(1));
            aged |= word != "last";
        } else if word == "oldest" {
            d.nth = d.nth.or(Some(1));
            d.oldest = true;
            aged = true;
        } else if word == "downloaded" {
            d.downloaded = true;
        } else if CAME.contains(&word) {
            aged = true;
        } else if ["file", "files", "document"].contains(&word) {
            d.folders = Some(false);
            kind = true;
            plural |= word == "files";
        } else if ["folder", "folders"].contains(&word) {
            d.folders = Some(true);
            kind = true;
            plural |= word == "folders";
        } else if ["all", "every", "saare", "saari", "sab"].contains(&word) {
            plural = true;
        } else if !(FILLER.contains(&word) || word == "most" && NEWEST.contains(&next)) {
            d.name.push(word.into());
        }
        i += 1;
    }
    aged |= d.downloaded || d.when.is_some();
    d.all = plural && d.nth.is_none();
    // "The zip in downloads" tells enough; "the photos in downloads" may be a folder.
    let only_kind = kind && d.place.is_some() && d.name.is_empty() && !plural;
    // "The second draft" is a name, and "the second pdf" is not.
    let counted = kind && d.nth.is_some();
    ((kind || !d.name.is_empty()) && (aged || counted || only_kind)).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(text: &str) -> Described {
        describe(text).unwrap_or_else(|| panic!("{text}"))
    }

    const NOVEMBER_2: When = When::Date {
        year: None,
        month: 11,
        day: 2,
    };
    const ZIP: &[&str] = &["zip", "7z", "rar"];

    #[test]
    fn a_file_is_told_by_kind_place_day_and_order() {
        for text in [
            "the zip I downloaded on 2 November",
            "zip present in my downloads folder downloaded on 2nd november",
            "the zip downloaded on the second of November in my download folder",
            "a zip that I downloaded on November 2",
        ] {
            let got = d(text);
            assert_eq!(got.types, ZIP, "{text}");
            assert_eq!(got.when, Some(NOVEMBER_2), "{text}");
            assert!(
                got.downloaded && got.nth.is_none() && got.name.is_empty(),
                "{text}"
            );
        }
        let second = d("the second zip file in my downloads folder");
        assert_eq!((second.nth, second.oldest), (Some(2), false));
        assert_eq!(second.place.as_deref(), Some("downloads"));
        assert_eq!(second.when, None);
        assert_eq!(d("the second latest pdf").nth, Some(2));
        assert_eq!(d("the most recent pdf").nth, Some(1));
        assert_eq!(d("last pdf in documents").nth, Some(1));
        assert!(d("the oldest file on my desktop").oldest);
        let invoice = d("the invoice I downloaded yesterday");
        assert_eq!(invoice.name, ["invoice"]);
        assert_eq!(invoice.when, Some(When::Ago(1, 1)));
        let thesis = d("the latest pdf in my thesis folder that I downloaded last week");
        assert_eq!(thesis.place.as_deref(), Some("thesis folder"));
        assert_eq!(thesis.when, Some(When::Weeks(1)));
        assert!(d("all the pdfs I downloaded today").all);
        assert!(!d("the pdf I downloaded today").all);
        assert_eq!(d("downloads mein latest zip").nth, Some(1));
        assert_eq!(d("the zip in downloads").nth, None);
    }

    #[test]
    fn words_that_make_no_sense_or_only_name_are_not_a_description() {
        for text in [
            "me zip present in my downloads folder downloaded at checkin number",
            "a zip I downloaded on second number",
            "the zip I downloaded at 5 pm",
        ] {
            assert!(tells(text) && describe(text).is_none(), "{text}");
        }
        for text in [
            "the weather bot folder",
            "resume.pdf",
            "photos",
            "the photos in documents",
            "the venv in alpha",
            "the second draft",
        ] {
            assert!(!tells(text) && describe(text).is_none(), "{text}");
        }
        assert!(!tells("the second draft") && !tells("the may report"));
    }

    #[test]
    fn days_are_the_last_ones_that_were() {
        let today = day_number(2026, 12, 17);
        let is = |w: When, from: (i64, i64, i64), to: (i64, i64, i64)| {
            let got = w.days(today).unwrap();
            assert_eq!(
                (date_of(*got.start()), date_of(*got.end())),
                (from, to),
                "{w:?}"
            );
        };
        assert_eq!(day_number(1970, 1, 1), 0);
        assert_eq!(weekday(today), 4);
        for n in [-1, 0, 59, 11_016, today] {
            let (y, m, d) = date_of(n);
            assert_eq!(day_number(y, m, d), n);
        }
        is(NOVEMBER_2, (2026, 11, 2), (2026, 11, 2));
        let later = When::Date {
            year: None,
            month: 12,
            day: 20,
        };
        is(later, (2025, 12, 20), (2025, 12, 20));
        is(When::Month(11), (2026, 11, 1), (2026, 11, 30));
        is(When::DayOfMonth(20), (2026, 11, 20), (2026, 11, 20));
        is(When::Weekday(1), (2026, 12, 14), (2026, 12, 14));
        is(When::Weeks(1), (2026, 12, 7), (2026, 12, 13));
        is(When::Months(1), (2026, 11, 1), (2026, 11, 30));
        is(When::Ago(1, 0), (2026, 12, 16), (2026, 12, 17));
        let never = When::Date {
            year: Some(2026),
            month: 2,
            day: 30,
        };
        assert_eq!(never.days(today), None);
    }
}
