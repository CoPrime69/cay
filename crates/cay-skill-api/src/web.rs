//! Web addresses as people say them, such as "github.com/x", and searches for anything else. Pure, and
//! it knows no site by name.

use std::fmt::Write as _;

use cay_platform::is_safe_url;

/// Where words go that are no address.
const SEARCH: &str = "https://www.google.com/search?q=";

/// Whether one word is an address such as `github.com/x`, not a name or a file.
pub fn is_address(said: &str) -> bool {
    address(said).is_some()
}

/// The https address `said` is, if it is one. Plain http becomes https.
pub fn address(said: &str) -> Option<String> {
    let said = said.trim().trim_end_matches(['.', ',', '?', '!']);
    if said.contains(char::is_whitespace) {
        return None;
    }
    let lower = said.to_lowercase();
    let start = ["https://", "http://"]
        .iter()
        .find(|p| lower.starts_with(**p))
        .map_or(0, |p| p.len());
    let rest = said.get(start..)?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(host_end);
    let labels: Vec<&str> = host.split('.').collect();
    let label = |l: &&str| {
        !l.is_empty()
            && !l.starts_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let last = labels.last()?;
    // With "https://" or a path it is meant as an address, on a home or office network too.
    let bare = start == 0 && path.is_empty();
    let named = labels.len() >= 2
        && labels.iter().all(label)
        && last.len() >= 2
        && last.chars().all(|c| c.is_ascii_alphabetic())
        && (!bare || is_site_ending(&last.to_lowercase()));
    let url = format!("https://{}{}", host.to_lowercase(), encode(path, PATH));
    (named && is_safe_url(&url)).then_some(url)
}

/// Sites' real endings that name a file far more often.
const FILE_ENDINGS: &[&str] = &["zip", "md", "py", "rs", "java", "mov"];

/// Whether a bare name with this ending is a site: "notes.draft" and "data.parquet" are files.
fn is_site_ending(ending: &str) -> bool {
    // "example" is kept for made-up sites, in tests and in writing.
    let real = || {
        include_str!("tlds.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .flat_map(str::split_whitespace)
            .any(|t| t == ending)
    };
    !FILE_ENDINGS.contains(&ending) && (ending == "example" || real())
}

/// A web search for `words`, with the site's name among them if one was named.
pub fn search_url(site: Option<&str>, words: &str) -> String {
    let words = match site {
        Some(s) => format!("{} {s}", words.trim()),
        None => words.trim().to_owned(),
    };
    format!("{SEARCH}{}", encode(&words, ""))
}

/// What a path may hold as it is, its own escapes too.
const PATH: &str = "/?#&=%+:@!$,;()*[]";

fn encode(s: &str, keep: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let c = char::from(b);
        if c.is_ascii_alphanumeric() || "-_.~".contains(c) || (c.is_ascii() && keep.contains(c)) {
            out.push(c);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_told_from_names_and_files() {
        for (said, want) in [
            ("github.com", "https://github.com"),
            ("GitHub.com/A/b?c=d", "https://github.com/A/b?c=d"),
            ("http://news.example.org", "https://news.example.org"),
            ("example.co.in.", "https://example.co.in"),
            ("shop.example", "https://shop.example"),
            ("allegro.pl", "https://allegro.pl"),
            ("wiki.lan/page", "https://wiki.lan/page"),
            ("https://nas.local", "https://nas.local"),
            ("https://a.dev/x?q=\u{e9}", "https://a.dev/x?q=%C3%A9"),
        ] {
            assert_eq!(address(said).as_deref(), Some(want), "{said}");
        }
        for said in [
            "youtube",
            "a.dev/x y",
            "report.pdf",
            "notes.txt",
            "main.cpp",
            "notes.draft",
            "data.parquet",
            "nas.local",
            "1.5",
            "v1.2",
            "a..com",
            "-x.com",
            "",
            "hi.",
            "javascript:alert(1)",
            "file:///c:/x.com",
            "x@y.com",
        ] {
            assert!(!is_address(said), "{said}");
        }
    }

    #[test]
    fn words_cannot_leave_their_place_in_a_search() {
        assert_eq!(
            search_url(None, "c++ & \"rust\" #1"),
            "https://www.google.com/search?q=c%2B%2B%20%26%20%22rust%22%20%231"
        );
        assert!(search_url(Some("some blog"), "x").ends_with("x%20some%20blog"));
    }
}
