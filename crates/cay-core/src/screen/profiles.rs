//! The profiles Chrome and Edge keep, and which one a person means by "my college profile". Read from
//! the browser's own `Local State` file; nothing is written and no sign-in is touched. Pure but for
//! [`installed`].

use std::fmt;

use cay_platform::{Browser, KnownFolder};
use cay_skill_api::skill::{Ctx, SkillError};
use serde_json::Value;

use super::said;
use crate::perception::names;

/// What Chromium writes for an account that belongs to no organisation.
const NO_DOMAIN: &str = "NO_HOSTED_DOMAIN";
/// The most profiles a question lists.
const LISTED: usize = 8;

/// Words said around an account that don't tell one from another.
const FILLER: &[&str] = &[
    "my",
    "the",
    "profile",
    "account",
    "browser",
    "google",
    "microsoft",
    "wala",
    "wali",
    "mera",
    "meri",
    "mere",
    "id",
];
const STUDY: &[&str] = &[
    "college",
    "university",
    "uni",
    "school",
    "institute",
    "campus",
    "student",
    "academic",
];
const WORK: &[&str] = &["office", "work", "company", "job", "business", "corporate"];
const PERSONAL: &[&str] = &["personal", "private", "home", "own"];

#[derive(Clone, PartialEq, Eq)]
pub struct Profile {
    pub browser: Browser,
    /// Its folder, which is how the browser is told to open it.
    pub folder: String,
    pub name: String,
    pub email: String,
    /// The organisation the account belongs to, if any.
    pub domain: Option<String>,
    /// The browser used it last.
    pub last_used: bool,
}

// Names and emails are the user's.
impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("browser", &self.browser)
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Study,
    Work,
    Personal,
}

impl Profile {
    /// `None` for a profile nobody signed in to.
    fn kind(&self) -> Option<Kind> {
        let Some(d) = &self.domain else {
            return (!self.email.is_empty()).then_some(Kind::Personal);
        };
        let study = d.split('.').any(|l| matches!(l, "edu" | "ac"));
        Some(if study { Kind::Study } else { Kind::Work })
    }

    /// What a card and a question call it.
    pub fn label(&self) -> String {
        let who = if self.email.is_empty() {
            &self.name
        } else {
            &self.email
        };
        match self.browser {
            Browser::Chrome => who.clone(),
            Browser::Edge => format!("{who} in Edge"),
        }
    }
}

/// The profiles in one browser's `Local State`. A file that is not what it should be has none.
pub fn parse(browser: Browser, text: &str) -> Vec<Profile> {
    let Ok(all) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let last = all["profile"]["last_used"].as_str().unwrap_or_default();
    let Some(cache) = all["profile"]["info_cache"].as_object() else {
        return Vec::new();
    };
    cache
        .iter()
        .map(|(folder, v)| {
            let text = |key: &str| v[key].as_str().unwrap_or_default().trim().to_owned();
            let email = text("user_name").to_lowercase();
            let hosted = text("hosted_domain").to_lowercase();
            let domain = (!hosted.is_empty() && hosted != NO_DOMAIN.to_lowercase())
                .then_some(hosted)
                .or_else(|| of_an_organisation(&email));
            Profile {
                browser,
                folder: folder.clone(),
                name: text("name"),
                email,
                domain,
                last_used: folder == last,
            }
        })
        .collect()
}

/// Where the browser doesn't say whose an account is, its address still can.
fn of_an_organisation(email: &str) -> Option<String> {
    const PUBLIC: &[&str] = &[
        "gmail.com",
        "googlemail.com",
        "outlook.com",
        "hotmail.com",
        "live.com",
        "msn.com",
        "yahoo.com",
        "icloud.com",
        "proton.me",
    ];
    let (_, domain) = email.split_once('@')?;
    (!PUBLIC.contains(&domain)).then(|| domain.to_owned())
}

/// Every profile of the browsers on this PC.
pub fn installed(ctx: &Ctx) -> Vec<Profile> {
    let Ok(local) = ctx.platform.shell.known_folder(KnownFolder::LocalAppData) else {
        return Vec::new();
    };
    [
        (Browser::Chrome, "Google/Chrome"),
        (Browser::Edge, "Microsoft/Edge"),
    ]
    .into_iter()
    .filter_map(|(b, dir)| {
        let file = local.join(dir).join("User Data/Local State");
        Some(parse(b, &std::fs::read_to_string(file).ok()?))
    })
    .flatten()
    .collect()
}

/// The one profile `said` means. `saved` gives the email the user once chose for these words. With no
/// clear answer it asks and says what there is, since a page opened as the wrong person is worse than a
/// question.
pub fn choose<'a>(
    all: &'a [Profile],
    said_as: &str,
    browser: Option<Browser>,
    saved: &dyn Fn(&str) -> Option<String>,
) -> Result<&'a Profile, SkillError> {
    let lower = said_as.to_lowercase();
    let named = |w: &str| match w {
        "chrome" => Some(Browser::Chrome),
        "edge" => Some(Browser::Edge),
        _ => None,
    };
    let browser = browser.or_else(|| lower.split_whitespace().find_map(named));
    let words: Vec<&str> = lower
        .split_whitespace()
        .filter(|w| named(w).is_none() && !FILLER.contains(w))
        .collect();
    let who = words.join(" ");
    let pool: Vec<&Profile> = all
        .iter()
        .filter(|p| browser.is_none_or(|b| p.browser == b))
        .collect();
    if pool.is_empty() {
        return Err(said("I can't find any Chrome or Edge profiles on this PC."));
    }
    if words.is_empty() {
        return match pool[..] {
            [one] => Ok(one),
            _ => pool
                .iter()
                .find(|p| p.last_used)
                .copied()
                .ok_or_else(|| which(&pool)),
        };
    }
    let saved = saved(&who).map(|e| e.to_lowercase());
    let kind = |p: &Profile, table: &[&str], k: Kind| {
        words.iter().all(|w| table.contains(w)) && p.kind() == Some(k)
    };
    let tests: [&dyn Fn(&Profile) -> bool; 4] = [
        &|p| saved.as_deref() == Some(&*p.email),
        &|p| p.email == who || p.name.to_lowercase() == who,
        &|p| names(&p.name, &who) || names(&p.email, &who),
        &|p| {
            kind(p, STUDY, Kind::Study)
                || kind(p, WORK, Kind::Work)
                || kind(p, PERSONAL, Kind::Personal)
        },
    ];
    for test in tests {
        let hits: Vec<&Profile> = pool.iter().filter(|p| test(p)).copied().collect();
        match hits[..] {
            [] => {}
            [one] => return Ok(one),
            // One account signed in to both browsers: the first is Chrome, unless Edge was named.
            [first, second] if same_account(first, second) => return Ok(first),
            _ => return Err(which(&hits)),
        }
    }
    Err(said(&format!(
        "I don't know which profile \"{who}\" is. Say its email: {}.",
        listed(&pool)
    )))
}

fn same_account(a: &Profile, b: &Profile) -> bool {
    !a.email.is_empty() && a.email == b.email && a.browser != b.browser
}

fn which(hits: &[&Profile]) -> SkillError {
    said(&format!("Which one: {}?", listed(hits)))
}

fn listed(of: &[&Profile]) -> String {
    let mut all: Vec<String> = of.iter().take(LISTED).map(|p| p.label()).collect();
    if of.len() > LISTED {
        all.push(format!("{} more", of.len() - LISTED));
    }
    all.join(", ")
}

/// The https address of the one bookmark called `name` in a profile's `Bookmarks` file: the same name,
/// or failing that the only one holding it.
pub fn bookmark(text: &str, name: &str) -> Option<String> {
    fn walk(v: &Value, out: &mut Vec<(String, String)>) {
        if let (Some(n), Some(u)) = (v["name"].as_str(), v["url"].as_str()) {
            out.push((n.trim().to_lowercase(), u.to_owned()));
        }
        for c in v["children"].as_array().into_iter().flatten() {
            walk(c, out);
        }
    }
    let all: Value = serde_json::from_str(text).ok()?;
    let mut marks = Vec::new();
    for root in all["roots"].as_object()?.values() {
        walk(root, &mut marks);
    }
    marks.retain(|(_, u)| cay_platform::is_safe_url(u));
    let name = name.trim().to_lowercase();
    let only = |hits: Vec<&(String, String)>| {
        let first = hits.first()?;
        hits.iter().all(|h| h.1 == first.1).then(|| first.1.clone())
    };
    let same: Vec<_> = marks.iter().filter(|m| m.0 == name).collect();
    if !same.is_empty() {
        return only(same);
    }
    only(marks.iter().filter(|m| names(&m.0, &name)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = r#"{"profile": {"last_used": "Profile 2", "info_cache": {
        "Default": {"name": "Asha", "user_name": "asha@gmail.com", "hosted_domain": "NO_HOSTED_DOMAIN"},
        "Profile 1": {"name": "Uni", "user_name": "A1@college.ac.in", "hosted_domain": "college.ac.in"},
        "Profile 2": {"name": "Acme", "user_name": "asha@acme.example", "hosted_domain": "acme.example"},
        "Profile 3": {"name": "Guest wifi", "user_name": ""},
        "Profile 4": {}
    }}}"#;

    fn all() -> Vec<Profile> {
        let mut v = parse(Browser::Chrome, STATE);
        v.extend(parse(
            Browser::Edge,
            r#"{"profile": {"info_cache": {"Default": {"name": "Profile 1", "user_name": "asha@gmail.com"}}}}"#,
        ));
        v
    }

    fn pick(said: &str) -> Result<String, String> {
        pick_with(said, &|_| None)
    }

    fn pick_with(said: &str, saved: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
        match choose(&all(), said, None, saved) {
            Ok(p) => Ok(format!("{}/{}", p.browser.program(), p.folder)),
            Err(SkillError::Precondition(u)) => Err(u.0),
            Err(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn a_profile_is_found_by_kind_name_domain_or_email() {
        for (said, want) in [
            ("college", "chrome/Profile 1"),
            ("my college account", "chrome/Profile 1"),
            ("a1@college.ac.in", "chrome/Profile 1"),
            ("office", "chrome/Profile 2"),
            ("acme", "chrome/Profile 2"),
            ("guest wifi", "chrome/Profile 3"),
            ("edge", "msedge/Default"),
            ("personal edge", "msedge/Default"),
            ("personal", "chrome/Default"),
            ("asha@gmail.com", "chrome/Default"),
            ("asha@gmail.com edge", "msedge/Default"),
            ("chrome", "chrome/Profile 2"),
        ] {
            assert_eq!(pick(said).as_deref(), Ok(want), "{said}");
        }
    }

    #[test]
    fn an_unclear_one_asks_and_lists_them() {
        let two = r#"{"profile": {"info_cache": {
            "Default": {"user_name": "a@one.example", "hosted_domain": "one.example"},
            "Profile 1": {"user_name": "a@two.example", "hosted_domain": "two.example"}}}}"#;
        let all = parse(Browser::Chrome, two);
        let Err(SkillError::Precondition(u)) = choose(&all, "office", None, &|_| None) else {
            panic!("it must ask");
        };
        assert_eq!(u.0, "Which one: a@one.example, a@two.example?");
        assert!(pick("freelance").unwrap_err().contains("Say its email"));
        assert!(choose(&[], "office", None, &|_| None).is_err());
    }

    #[test]
    fn what_the_user_chose_before_wins() {
        let saved = |w: &str| (w == "office").then(|| "A1@college.ac.in".to_owned());
        assert_eq!(pick_with("my office", &saved).unwrap(), "chrome/Profile 1");
    }

    #[test]
    fn a_broken_file_has_no_profiles() {
        for text in [
            "",
            "[]",
            "{",
            r#"{"profile": 3}"#,
            r#"{"profile": {"info_cache": []}}"#,
        ] {
            assert!(parse(Browser::Chrome, text).is_empty(), "{text}");
        }
    }

    #[test]
    fn debug_hides_who_a_profile_is() {
        assert!(!format!("{:?}", all()).contains("sha"));
    }

    #[test]
    fn a_bookmark_is_found_by_name_if_only_one_fits() {
        let text = r#"{"roots": {"bar": {"children": [
            {"name": "Robotics course", "url": "https://a.example/r"},
            {"name": "Papers", "children": [{"name": "Arxiv", "url": "https://b.example/"},
              {"name": "Old arxiv list", "url": "https://c.example/"}]},
            {"name": "Run", "url": "javascript:alert(1)"}]}, "v": 1}}"#;
        assert_eq!(bookmark(text, "robotics").unwrap(), "https://a.example/r");
        assert_eq!(bookmark(text, "arxiv").unwrap(), "https://b.example/");
        assert_eq!(bookmark(text, "run"), None);
        assert_eq!(bookmark(text, "x"), None);
        assert_eq!(bookmark("{", "x"), None);
    }
}
