//! Saved routines: the user's own command lines under a name, in `routines.toml` in Cay's data folder,
//! one `"name" = ["line", "line"]` each, for the user to read and edit. A routine is replayed as words,
//! so every line is routed, checked and confirmed again each time.

use std::fs;
use std::io;
use std::path::Path;

/// What the user said about routines.
#[derive(Debug, PartialEq, Eq)]
pub enum Said {
    /// Keep the last `count` commands under this name.
    Save {
        name: String,
        count: usize,
    },
    Run(String),
    Forget(String),
    List,
}

const MAX_NAME: usize = 40;
const NUMBERS: &[&str] = &[
    "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

/// Reads a line that names a routine. The word "routine" is needed, so "save this as report" and
/// "run the tests" stay what they were.
pub fn parse(text: &str) -> Option<Said> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .collect();
    match words.as_slice() {
        ["what" | "which", "routines", ..] | ["list" | "show", "routines"] => Some(Said::List),
        ["list" | "show", "my", "routines"] => Some(Said::List),
        ["save", "that" | "this", "as", rest @ ..] => Some(Said::Save {
            name: name(rest)?,
            count: 1,
        }),
        ["save", "the", "last", n, "commands", "as", rest @ ..]
        | ["save", "last", n, "commands", "as", rest @ ..] => {
            let spelled = NUMBERS.iter().position(|w| w == n).map(|i| i + 2);
            let count = spelled.or_else(|| n.parse().ok()).filter(|n| *n > 0)?;
            Some(Said::Save {
                name: name(rest)?,
                count,
            })
        }
        ["run" | "start", rest @ ..] => name(rest).map(Said::Run),
        ["forget" | "delete", rest @ ..] => name(rest).map(Said::Forget),
        [rest @ .., "chalao" | "chala"] | [rest @ .., "chala", "do"] => name(rest).map(Said::Run),
        _ => None,
    }
}

/// `my morning routine` is "morning".
fn name(words: &[&str]) -> Option<String> {
    let [words @ .., "routine"] = words else {
        return None;
    };
    let words = match words {
        ["my" | "the" | "a" | "mera" | "meri", rest @ ..] => rest,
        all => all,
    };
    let name = words.join(" ");
    (!name.is_empty() && name.len() <= MAX_NAME).then_some(name)
}

fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Every routine in the file, by name. No file means none.
pub fn load(file: &Path) -> io::Result<Vec<(String, Vec<String>)>> {
    let text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    read(&text)
}

fn read(text: &str) -> io::Result<Vec<(String, Vec<String>)>> {
    let table: toml::Table = toml::from_str(text).map_err(|_| bad())?;
    table
        .into_iter()
        .map(|(name, lines)| {
            let lines = lines.as_array().ok_or_else(bad)?;
            let lines = lines
                .iter()
                .map(|l| l.as_str().map(str::to_owned).ok_or_else(bad))
                .collect::<io::Result<_>>()?;
            Ok((name.to_lowercase(), lines))
        })
        .collect()
}

/// Adds one routine after what the file holds, which stays as it is.
pub fn add(file: &Path, name: &str, lines: &[String]) -> io::Result<()> {
    let mut text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    // A JSON string is also a TOML one.
    let quoted: Vec<String> = lines
        .iter()
        .map(|l| serde_json::json!(l).to_string())
        .collect();
    let key = serde_json::json!(name);
    text.push_str(&format!("{key} = [{}]\n", quoted.join(", ")));
    replace(file, &text)
}

/// Takes one routine out. `InvalidData` if the user wrote it over several lines: that edit is theirs.
pub fn remove(file: &Path, name: &str) -> io::Result<()> {
    let text = fs::read_to_string(file)?;
    let left: String = text
        .split_inclusive('\n')
        .filter(|l| !read(l).is_ok_and(|r| r.iter().any(|(n, _)| n == name)))
        .collect();
    if read(&left)?.iter().any(|(n, _)| n == name) {
        return Err(bad());
    }
    replace(file, &left)
}

/// Never leaves a file that can't be read back, or half of one.
fn replace(file: &Path, text: &str) -> io::Result<()> {
    read(text)?;
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = file.with_extension("toml.new");
    fs::write(&new, text)?;
    fs::rename(new, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lines_that_say_routine_are_read() {
        let save = |name: &str, count| {
            Some(Said::Save {
                name: name.into(),
                count,
            })
        };
        for (text, said) in [
            ("save that as my morning routine", save("morning", 1)),
            (
                "Save the last three commands as Work Setup routine.",
                save("work setup", 3),
            ),
            ("save last 12 commands as my film routine", save("film", 12)),
            ("run my morning routine", Some(Said::Run("morning".into()))),
            (
                "morning routine chala do",
                Some(Said::Run("morning".into())),
            ),
            (
                "forget the morning routine",
                Some(Said::Forget("morning".into())),
            ),
            ("what routines do I have?", Some(Said::List)),
            ("save this as report", None),
            ("save the last 0 commands as my x routine", None),
            ("run the tests", None),
            ("run my routine", None),
            ("open notepad", None),
        ] {
            assert_eq!(parse(text), said, "{text}");
        }
    }

    #[test]
    fn what_the_user_wrote_in_the_file_stays() {
        let dir = std::env::temp_dir().join(format!("cay-routines-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("routines.toml");
        assert!(load(&file).unwrap().is_empty());
        add(&file, "a", &["open \"x\" \\ y".into()]).unwrap();
        let by_hand = format!(
            "# mine\n{}long = [\n  \"volume up\",\n]\n",
            fs::read_to_string(&file).unwrap()
        );
        fs::write(&file, &by_hand).unwrap();
        add(&file, "b", &["one".into(), "two".into()]).unwrap();
        assert_eq!(load(&file).unwrap()[0].1, ["open \"x\" \\ y"]);
        remove(&file, "b").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), by_hand);
        assert!(remove(&file, "long").is_err());
        assert!(add(&file, "a", &["again".into()]).is_err(), "a name twice");
        assert_eq!(fs::read_to_string(&file).unwrap(), by_hand);
        fs::remove_dir_all(&dir).unwrap();
    }
}
