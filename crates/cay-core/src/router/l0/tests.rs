use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cay_skill_api::args::{ArgProvenance, ArgValue};
use cay_skill_api::ids::{AliasId, ID_ALPHABET};
use cay_skill_api::manifest::ArgKind;
use cay_skill_api::text::Word;
use proptest::prelude::*;

use super::reply::{CardVerb, MAX_REPLY_WORDS, vocabulary};
use super::*;
use crate::router::alias::Alias;

fn skills_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills")
}

fn skills() -> &'static ManifestSet {
    static SET: OnceLock<ManifestSet> = OnceLock::new();
    SET.get_or_init(|| ManifestSet::load_dir(&skills_dir()).unwrap_or_else(|e| panic!("{e}")))
}

fn rules() -> &'static Rules {
    static R: OnceLock<Rules> = OnceLock::new();
    R.get_or_init(|| Rules::new(skills(), lexicon().clone()))
}

/// The shipped lexicon.
fn lexicon() -> &'static Lexicon {
    static V: OnceLock<Lexicon> = OnceLock::new();
    V.get_or_init(|| {
        Lexicon::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/lexicon.tsv"))
            .unwrap_or_else(|e| panic!("{e}"))
    })
}

/// Nothing pending, with the bridge connected.
const BRIDGE: Context = Context {
    list_pending: false,
    badges_shown: false,
    bridge: true,
};

const ALIASES: &[(i64, &str, &str)] = &[
    (1, "whatsapp_chat", "Mom"),
    (2, "whatsapp_chat", "Manan"),
    (3, "email", "Rahul"),
    (4, "instagram_thread", "Riya"),
    (5, "folder", "intern app"),
    (6, "folder", "project A"),
    (7, "folder", "weather bot"),
    (8, "folder", "old notes folder"),
    (9, "audio_device", "headphones"),
    (10, "notion_page", "roadmap page"),
    (11, "app", "Notion"),
];

fn alias(id: i64, kind: &str, spoken: &str) -> Alias {
    Alias {
        id: AliasId(id),
        kind: kind.into(),
        spoken: spoken.into(),
        display: format!("{spoken} (shown)"),
        negative: false,
    }
}

fn aliases() -> &'static Aliases {
    static A: OnceLock<Aliases> = OnceLock::new();
    A.get_or_init(|| {
        let rows = ALIASES.iter().map(|&(id, k, s)| alias(id, k, s)).collect();
        Aliases::new(rows, lexicon())
    })
}

fn transcript(text: &str) -> Transcript {
    Transcript {
        words: text
            .split_whitespace()
            .map(|w| Word {
                w: w.into(),
                t0: None,
                t1: None,
            })
            .collect(),
        script_share: 1.0,
        utt_id: 1,
    }
}

fn route_with(text: &str, a: &Aliases, ctx: Context) -> L0Result {
    route(&transcript(text), rules(), a, &ctx)
}

fn go(text: &str) -> L0Result {
    route_with(text, aliases(), BRIDGE)
}

fn is_answer(r: &L0Result) -> bool {
    matches!(
        r,
        L0Result::Reply(_) | L0Result::Badge(_) | L0Result::ListPick(_)
    )
}

/// What an argument of a routed plan should hold.
#[derive(Debug)]
enum Want<'a> {
    /// An alias of [`ALIASES`], with alias provenance.
    Alias(i64),
    /// The words as said, with transcript provenance over exactly those words.
    Said(&'a str),
    Enum(&'a str),
    Int(i64),
}

use Want::{Alias as A, Enum as E, Int as I, Said as S};

/// Every manifest example that L0 routes, and what it must route to.
/// An utterance, the skill it routes to, and its arguments.
type Routed = (
    &'static str,
    &'static str,
    &'static [(&'static str, Want<'static>)],
);

const ROUTED: &[Routed] = &[
    ("open Notion", "app.launch", &[("app", A(11))]),
    ("Spotify kholo", "app.launch", &[("app", S("Spotify"))]),
    (
        "switch audio to my headphones",
        "audio.output",
        &[("device", A(9))],
    ),
    (
        "audio headphones pe karo",
        "audio.output",
        &[("device", A(9))],
    ),
    ("set volume to 30", "audio.volume", &[("level", I(30))]),
    ("volume 30 karo", "audio.volume", &[("level", I(30))]),
    (
        "start Claude Code in the intern app",
        "claude_code.open",
        &[("dir", A(5))],
    ),
    (
        "intern app mein Claude Code chalu karo",
        "claude_code.open",
        &[("dir", A(5))],
    ),
    (
        "tell Claude Code fix the login bug",
        "claude_code.prompt",
        &[("text", S("fix the login bug"))],
    ),
    (
        "Claude Code ko bolo login bug theek karo",
        "claude_code.prompt",
        &[("text", S("login bug theek karo"))],
    ),
    (
        "extend my display",
        "display.topology",
        &[("mode", E("extend"))],
    ),
    (
        "screen extend karo",
        "display.topology",
        &[("mode", E("extend"))],
    ),
    ("find project A", "fs.find_project", &[("project", S("A"))]),
    (
        "project A kahan hai",
        "fs.find_project",
        &[("project", S("A"))],
    ),
    (
        "create a project called weather bot",
        "fs.mkdir",
        &[("name", S("weather bot"))],
    ),
    (
        "weather bot naam ka project banao",
        "fs.mkdir",
        &[("name", S("weather bot"))],
    ),
    (
        "delete the old notes folder",
        "fs.recycle",
        &[("target", A(8))],
    ),
    (
        "old notes folder hata do",
        "fs.recycle",
        &[("target", A(8))],
    ),
    ("zip project A", "fs.zip", &[("dir", A(6))]),
    ("project A ko zip karo", "fs.zip", &[("dir", A(6))]),
    ("fetch the intern app", "git.fetch", &[("dir", A(5))]),
    ("intern app fetch karo", "git.fetch", &[("dir", A(5))]),
    (
        "stash my changes in the intern app",
        "git.stash",
        &[("dir", A(5))],
    ),
    (
        "intern app ke changes stash karo",
        "git.stash",
        &[("dir", A(5))],
    ),
    (
        "any uncommitted changes in the intern app",
        "git.status",
        &[("dir", A(5))],
    ),
    (
        "intern app mein kuch uncommitted hai kya",
        "git.status",
        &[("dir", A(5))],
    ),
    (
        "switch the intern app to dev",
        "git.switch",
        &[("dir", A(5)), ("branch", S("dev"))],
    ),
    (
        "intern app ko dev branch pe le jao",
        "git.switch",
        &[("dir", A(5)), ("branch", S("dev"))],
    ),
    (
        "mail Rahul that I'll be late",
        "gmail.send",
        &[("to", A(3)), ("text", S("I'll be late"))],
    ),
    (
        "Rahul ko mail karo ki main late aaunga",
        "gmail.send",
        &[("to", A(3)), ("text", S("main late aaunga"))],
    ),
    (
        "get the latest reel in this thread",
        "instagram.latest_shared",
        &[("kind", E("reel"))],
    ),
    (
        "is chat ki latest reel ka link do",
        "instagram.latest_shared",
        &[("kind", E("reel"))],
    ),
    (
        "open my instagram DMs with Riya",
        "instagram.open_thread",
        &[("thread", A(4))],
    ),
    (
        "instagram pe Riya wali chat kholo",
        "instagram.open_thread",
        &[("thread", A(4))],
    ),
    (
        "DM Riya on Instagram running late",
        "instagram.send",
        &[("thread", A(4)), ("text", S("running late"))],
    ),
    (
        "Riya ko instagram pe bolo late ho raha hoon",
        "instagram.send",
        &[("thread", A(4)), ("text", S("late ho raha hoon"))],
    ),
    ("turn bluetooth on", "net.bluetooth", &[("state", E("on"))]),
    (
        "bluetooth chalu karo",
        "net.bluetooth",
        &[("state", E("on"))],
    ),
    ("turn wifi off", "net.wifi", &[("state", E("off"))]),
    ("wifi band karo", "net.wifi", &[("state", E("off"))]),
    (
        "open the roadmap page in notion",
        "notion.open",
        &[("page", A(10))],
    ),
    (
        "notion mein roadmap page kholo",
        "notion.open",
        &[("page", A(10))],
    ),
    ("show my notion pages", "notion.search", &[]),
    (
        "notion mein projects dhundo",
        "notion.search",
        &[("query", S("projects"))],
    ),
    (
        "find the venvs in project A",
        "py.find_venvs",
        &[("dir", A(6))],
    ),
    (
        "project A mein venv dhundo",
        "py.find_venvs",
        &[("dir", A(6))],
    ),
    (
        "show weather bot in explorer",
        "shell.reveal",
        &[("path", A(7))],
    ),
    (
        "weather bot folder dikhao",
        "shell.reveal",
        &[("path", A(7))],
    ),
    ("show my steam accounts", "steam.accounts", &[]),
    ("mere steam accounts dikhao", "steam.accounts", &[]),
    (
        "is 007 installed on steam",
        "steam.find_game",
        &[("game", S("007"))],
    ),
    (
        "steam pe 007 hai kya",
        "steam.find_game",
        &[("game", S("007"))],
    ),
    ("start 007 on steam", "steam.launch", &[("game", S("007"))]),
    (
        "steam pe 007 start karo",
        "steam.launch",
        &[("game", S("007"))],
    ),
    (
        "switch steam to my other account",
        "steam.switch_account",
        &[("account", S("my other account"))],
    ),
    (
        "open the intern app in VS Code",
        "vscode.open",
        &[("dir", A(5))],
    ),
    (
        "intern app VS Code mein kholo",
        "vscode.open",
        &[("dir", A(5))],
    ),
    (
        "google best mechanical keyboards under 5000",
        "web.search",
        &[("query", S("best mechanical keyboards under 5000"))],
    ),
    (
        "5000 ke under best mechanical keyboard google karo",
        "web.search",
        &[("query", S("5000 ke under best mechanical keyboard"))],
    ),
    (
        "whatsapp mom I'm on my way",
        "whatsapp.send",
        &[("chat", A(1)), ("text", S("I'm on my way"))],
    ),
    (
        "Manan ko WhatsApp pe bolo main aa raha hoon",
        "whatsapp.send",
        &[("chat", A(2)), ("text", S("main aa raha hoon"))],
    ),
    ("like this video", "youtube.like", &[]),
    ("is video ko like karo", "youtube.like", &[]),
    (
        "play the latest episode of the show with the guest on youtube",
        "youtube.play",
        &[("query", S("the latest episode of the show with the guest"))],
    ),
    (
        "youtube pe us show ka latest episode chalao",
        "youtube.play",
        &[("query", S("us show ka latest episode"))],
    ),
    (
        "start Claude Code there and send add a README",
        "claude_code.start",
        &[("text", S("add a README"))],
    ),
    (
        "wahan Claude Code chalu karo aur bolo README add karo",
        "claude_code.start",
        &[("text", S("README add karo"))],
    ),
    (
        "open VS Code on the intern app and pull the latest dev",
        "project.open_latest",
        &[("project", A(5))],
    ),
    (
        "intern app VS Code mein kholo aur latest dev pull karo",
        "project.open_latest",
        &[("project", A(5))],
    ),
    (
        "pull the latest dev in the intern app",
        "git.ff_only",
        &[("dir", A(5)), ("upstream", S("dev"))],
    ),
    (
        "intern app mein latest dev pull karo",
        "git.ff_only",
        &[("dir", A(5)), ("upstream", S("dev"))],
    ),
    (
        "project A ka venv hata ke zip kar do",
        "project.clean_zip",
        &[("project", A(6))],
    ),
    (
        "send Manan the latest reel from my DMs",
        "reel_to_whatsapp",
        &[("to", A(2))],
    ),
    (
        "mere DM wali reel Manan ko bhej do",
        "reel_to_whatsapp",
        &[("to", A(2))],
    ),
];

/// Every manifest example that L0 leaves to the model, and why.
const MISSED: &[(&str, &str)] = &[
    ("go to github.com", "no pattern: the model routes it"),
    ("github.com pe jao", "no pattern: the model routes it"),
    ("read this page", "no phrase: the model routes it"),
    ("is page ko padho", "no phrase: the model routes it"),
    (
        "open assignment 3 in classroom on my college profile",
        "\"open {app}\": an unsaved name of 8 words",
    ),
    (
        "college profile pe classroom ka assignment 3 kholo",
        "\"{app} kholo\": an unsaved name of 7 words",
    ),
    (
        "paste it into Claude and ask it to explain the steps",
        "no pattern",
    ),
    ("isko Claude mein daal ke bolo steps samjhao", "no pattern"),
    ("click send", "labels are not matched by L0"),
    ("projects pe click karo", "labels are not matched by L0"),
    (
        "show the GCP bill for project Y for the last 3 days on my office profile",
        "no pattern",
    ),
    (
        "office profile pe project Y ka pichhle 3 din ka GCP bill dikhao",
        "no pattern",
    ),
    (
        "create a GitHub repo called weather bot and clone it into Projects",
        "the capture holds \"and\"",
    ),
    (
        "weather bot naam ka GitHub repo banao aur clone karo",
        "the pattern ends at \"banao\"",
    ),
    ("click the projects toggle", "labels are not matched by L0"),
    (
        "projects wale toggle pe click karo",
        "labels are not matched by L0",
    ),
    ("steam ka account badlo", "no pattern for this wording"),
    ("turn on dark mode in this app", "no pattern"),
    ("is app mein dark mode on karo", "no pattern"),
    (
        "turn wifi back on in 1 hour",
        "\"back on in 1 hour\" is not an enum value",
    ),
    ("1 ghante baad wifi on karo", "no pattern"),
    (
        "turn wifi back on at 18:30",
        "\"back on at 18 30\" is not an enum value",
    ),
    ("saade chhe baje wifi on karo", "no pattern"),
    (
        "turn wifi back on when the game closes",
        "not an enum value",
    ),
    ("game band ho to wifi on karo", "no pattern"),
    ("turn wifi off when 007 starts", "not an enum value"),
    ("007 start ho to wifi band karo", "no pattern"),
    (
        "send Manan this link on WhatsApp",
        "no pattern for this wording",
    ),
    (
        "launch 007 on not the work account and turn wifi off",
        "the capture holds \"and\"",
    ),
    (
        "007 chalao work wale account pe nahi, aur wifi band karo",
        "the pattern ends at \"chalao\"",
    ),
    (
        "go to project A, delete its venv and zip it",
        "no pattern for this wording",
    ),
];

fn check_plan(text: &str, r: &L0Result, skill: &str, want: &[(&str, Want)]) {
    let L0Result::Plan(p) = r else {
        panic!("{text:?}: {r:?}, want {skill}");
    };
    assert_eq!(p.source, PlanSource::L0, "{text:?}");
    assert_eq!(p.lines.len(), 1, "{text:?}");
    let line = &p.lines[0];
    assert_eq!(&*line.skill.0, skill, "{text:?}");
    let names: Vec<&str> = line.args.0.keys().map(|k| &**k).collect();
    let wanted: Vec<&str> = want.iter().map(|(n, _)| *n).collect();
    let mut wanted_sorted = wanted.clone();
    wanted_sorted.sort_unstable();
    assert_eq!(names, wanted_sorted, "{text:?}");
    for (name, w) in want {
        let arg = line.args.get(name).unwrap();
        match (w, arg.value(), arg.prov()) {
            (Want::Alias(id), ArgValue::Alias(got, display), ArgProvenance::Alias(pid)) => {
                assert_eq!((got.0, pid.0), (*id, *id), "{text:?} {name}");
                assert!(display.ends_with("(shown)"), "{text:?} {name}");
            }
            (Want::Said(s), ArgValue::Text(got), ArgProvenance::Transcript(span)) => {
                assert_eq!(got, s, "{text:?} {name}");
                let words: Vec<&str> = p.transcript.words
                    [usize::from(span.from()) - 1..usize::from(span.to())]
                    .iter()
                    .map(|w| w.w.as_str())
                    .collect();
                assert_eq!(words.join(" "), *s, "{text:?} {name} span");
            }
            (Want::Enum(s), ArgValue::Enum(got), ArgProvenance::Transcript(_)) => {
                assert_eq!(got, s, "{text:?} {name}");
            }
            (Want::Int(n), ArgValue::Int(got), ArgProvenance::Transcript(_)) => {
                assert_eq!(got, n, "{text:?} {name}");
            }
            (w, v, prov) => panic!("{text:?} {name}: want {w:?}, got {v:?} from {prov:?}"),
        }
    }
    assert_eq!(p.transcript, transcript(text));
    assert!(line.refs.is_empty() && !p.wants_draft && p.list_version.is_none());
}

// ---- manifests -------------------------------------------------------------------------------

#[test]
fn every_manifest_example_routes_as_listed_or_is_a_listed_miss() {
    for m in skills().iter() {
        for ex in &m.examples {
            let r = go(ex);
            if let Some((_, skill, want)) = ROUTED.iter().find(|(t, ..)| t == ex) {
                assert_eq!(*skill, &*m.id.0, "{ex:?} is listed under another skill");
                check_plan(ex, &r, skill, want);
            } else if let Some((_, why)) = MISSED.iter().find(|(t, _)| t == ex) {
                assert_eq!(r, L0Result::Miss, "{ex:?} ({why})");
            } else {
                panic!("{ex:?} ({}) is in neither list: {r:?}", m.id.0);
            }
        }
    }
}

#[test]
fn the_example_lists_hold_only_manifest_examples() {
    let all: Vec<&str> = skills()
        .iter()
        .flat_map(|m| m.examples.iter().map(String::as_str))
        .collect();
    for (ex, ..) in ROUTED {
        assert!(all.contains(ex), "{ex:?}");
    }
    for (ex, _) in MISSED {
        assert!(all.contains(ex), "{ex:?}");
    }
}

#[test]
fn every_phrase_routes_to_its_skill_with_no_arguments() {
    let mut n = 0;
    for m in skills().iter() {
        for p in &m.phrases {
            check_plan(p, &go(p), &m.id.0, &[]);
            let shouted = format!("{}!", p.to_uppercase());
            check_plan(&shouted, &go(&shouted), &m.id.0, &[]);
            n += 1;
        }
    }
    assert!(n > 0);
}

#[test]
fn every_pattern_routes_when_its_slots_hold_plain_words() {
    // Each slot holds a value its kind accepts and that no alias or other pattern claims.
    for m in skills().iter() {
        for p in &m.patterns {
            let mut text = p.clone();
            let mut want = Vec::new();
            for (name, spec) in &m.args {
                let slot = format!("{{{name}}}");
                if !text.contains(&slot) {
                    continue;
                }
                let (fill, w) = match spec.kind {
                    ArgKind::Int => ("42".to_string(), Want::Int(42)),
                    ArgKind::Enum => {
                        let v = spec.values.as_ref().unwrap()[0].as_str();
                        (v.to_string(), Want::Enum(v))
                    }
                    _ => ("zorblax".to_string(), Want::Said("zorblax")),
                };
                text = text.replace(&slot, &fill);
                want.push((&**name, w));
            }
            check_plan(&text, &go(&text), &m.id.0, &want);
        }
    }
}

#[test]
fn the_more_specific_pattern_wins() {
    let text = "zip project A without the venv";
    check_plan(text, &go(text), "project.clean_zip", &[("project", A(6))]);
    let text = "switch display to extend";
    check_plan(
        text,
        &go(text),
        "display.topology",
        &[("mode", E("extend"))],
    );
    let text = "fast forward intern app to origin/dev";
    check_plan(
        text,
        &go(text),
        "git.ff_only",
        &[("dir", A(5)), ("upstream", S("origin/dev"))],
    );
}

#[test]
fn a_name_without_an_alias_keeps_the_words_as_said() {
    let text = "fetch the Intern App";
    let r = route_with(text, &Aliases::empty(), Context::default());
    check_plan(text, &r, "git.fetch", &[("dir", S("the Intern App"))]);
}

#[test]
fn adjacent_slots_split_only_where_a_name_snaps() {
    // "whatsapp {chat} {text}": with no aliases every split fits, so the model reads it.
    let r = route_with(
        "whatsapp mom I'm on my way",
        &Aliases::empty(),
        Context::default(),
    );
    assert_eq!(r, L0Result::Miss);
    let text = "whatsapp Mom, I'm on my way";
    check_plan(
        text,
        &go(text),
        "whatsapp.send",
        &[("chat", A(1)), ("text", S("I'm on my way"))],
    );
    let long = format!(
        "whatsapp mom {}",
        "we will see what happens ".repeat(40).trim()
    );
    let message = &long["whatsapp mom ".len()..];
    check_plan(
        &long,
        &go(&long),
        "whatsapp.send",
        &[("chat", A(1)), ("text", S(message))],
    );
}

#[test]
fn an_ambiguous_name_is_a_miss_never_a_pick() {
    let two = Aliases::new(
        vec![
            alias(1, "email", "Rahul Sharma"),
            alias(2, "email", "Rahul Verma"),
        ],
        lexicon(),
    );
    let r = route_with("mail Rahul that I'll be late", &two, Context::default());
    assert_eq!(r, L0Result::Miss);
}

#[test]
fn a_name_that_may_be_an_ambiguous_alias_is_a_miss() {
    // "rahul" is two contacts; "rahul xyzzy" is none. One way of reading it holds an ambiguous name,
    // so L0 does not take the other.
    let two = Aliases::new(
        vec![
            alias(1, "whatsapp_chat", "Rahul Sharma"),
            alias(2, "whatsapp_chat", "Rahul Verma"),
        ],
        lexicon(),
    );
    let r = route_with("whatsapp rahul xyzzy hi", &two, Context::default());
    assert_eq!(r, L0Result::Miss);
}

#[test]
fn typos_and_variant_spellings_snap_to_the_alias() {
    for text in ["fetch the intrn app", "intern ap fetch kro"] {
        check_plan(text, &go(text), "git.fetch", &[("dir", A(5))]);
    }
    let text = "whatsapp manaan kahan ho";
    check_plan(
        text,
        &go(text),
        "whatsapp.send",
        &[("chat", A(2)), ("text", S("kahan ho"))],
    );
}

#[test]
fn a_capture_holding_a_conjunction_is_left_to_the_model() {
    for text in [
        "launch 007 and turn wifi off",
        "whatsapp mom I'm late and stuck",
        "intern app aur weather bot ko zip karo",
        "google cats then open notion",
    ] {
        assert_eq!(go(text), L0Result::Miss, "{text:?}");
    }
}

#[test]
fn a_value_that_does_not_fit_its_kind_is_a_miss() {
    for text in [
        "set volume to loud",
        "set volume to 101",
        "set volume to 007", // the grammar's int has no leading zero
        "volume 30 40",
        "turn wifi sideways",
    ] {
        assert_eq!(go(text), L0Result::Miss, "{text:?}");
    }
}

#[test]
fn value_words_map_to_the_enum_values_they_name() {
    for (text, skill, arg, value) in [
        ("wifi chalu karo", "net.wifi", "state", "on"),
        ("turn bluetooth band", "net.bluetooth", "state", "off"),
        ("mirror my display", "display.topology", "mode", "clone"),
        ("screen mirror karo", "display.topology", "mode", "clone"),
        (
            "switch display to laptop only",
            "display.topology",
            "mode",
            "internal",
        ),
        (
            "switch display to second screen",
            "display.topology",
            "mode",
            "external",
        ),
    ] {
        check_plan(text, &go(text), skill, &[(arg, E(value))]);
    }
    // A value word names only a value its own argument lists.
    for text in [
        "screen chalu karo",
        "turn wifi mirror",
        "wifi second screen",
    ] {
        assert_eq!(go(text), L0Result::Miss, "{text:?}");
    }
}

#[test]
fn a_slot_never_splits_a_word_as_said() {
    // "google:best" and "wifi-off" are one word as said, so no slot may take part of either.
    // "Mom,ko" is one word too, so the chat cannot end inside it before the fixed word "ko".
    for text in [
        "google:best keyboards",
        "wifi-off",
        "Mom,ko whatsapp pe bolo hi",
    ] {
        assert_eq!(go(text), L0Result::Miss, "{text:?}");
    }
    // "mom,hi" is one word: the chat is all of it or none of it, never "mom" with "hi" sent.
    let text = "whatsapp mom,hi there";
    check_plan(
        text,
        &go(text),
        "whatsapp.send",
        &[("chat", S("mom,hi")), ("text", S("there"))],
    );
    let text = "whatsapp mom, hi there";
    check_plan(
        text,
        &go(text),
        "whatsapp.send",
        &[("chat", A(1)), ("text", S("hi there"))],
    );
}

/// Writes manifests to a fresh folder and loads them.
fn temp_set(name: &str, files: &[(String, String)]) -> ManifestSet {
    let dir = std::env::temp_dir().join(format!("cay-l0-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (id, text) in files {
        std::fs::write(dir.join(format!("{id}.toml")), text).unwrap();
    }
    let set = ManifestSet::load_dir(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
    set.unwrap_or_else(|e| panic!("{e}"))
}

fn manifest(id: &str, short: char, phrases: &str, patterns: &str) -> String {
    format!(
        "id = \"{id}\"\nshort = \"{short}\"\nsummary = \"Test skill\"\nexamples = [\"x\"]\n\
         phrases = [{phrases}]\npatterns = [{patterns}]\nroute = \"skill\"\nside_effect = \"read\"\n\
         [args]\nthing = {{ kind = \"span\", optional = true }}\n[verify]\nkind = \"custom\"\n"
    )
}

#[test]
fn two_skills_reading_one_utterance_equally_is_a_miss() {
    let set = temp_set(
        "tie",
        &[
            (
                "t.one".into(),
                manifest(
                    "t.one",
                    'a',
                    "\"tea time\"",
                    "\"brew {thing}\", \"tea {thing}\"",
                ),
            ),
            (
                "t.two".into(),
                manifest("t.two", 'b', "\"tea time\"", "\"brew {thing}\""),
            ),
        ],
    );
    let tie = Rules::new(&set, lexicon().clone());
    for text in ["tea time", "brew green tea"] {
        let r = route(
            &transcript(text),
            &tie,
            &Aliases::empty(),
            &Context::default(),
        );
        assert_eq!(r, L0Result::Miss, "{text:?}");
    }
}

// ---- replies ---------------------------------------------------------------------------------

#[test]
fn the_reply_vocabulary_as_listed() {
    use Reply::*;
    let cases: &[(&str, Reply)] = &[
        ("send it", Send(None)),
        ("send", Send(None)),
        ("bhej do", Send(None)),
        ("bhejo", Send(None)),
        ("bejo", Send(None)),
        ("send 1", Send(Some(1))),
        ("send 9", Send(Some(9))),
        ("send two", Send(Some(2))),
        ("pehla bhejo", Send(Some(1))),
        ("doosra bhejo", Send(Some(2))),
        ("nauva bhejo", Send(Some(9))),
        ("yes", Yes(None)),
        ("yeah", Yes(None)),
        ("yep", Yes(None)),
        ("haan", Yes(None)),
        ("han", Yes(None)),
        ("ha", Yes(None)),
        ("ok", Yes(None)),
        ("okay", Yes(None)),
        ("do it", Yes(None)),
        ("karo", Yes(None)),
        ("kro", Yes(None)),
        ("yes 1", Yes(Some(1))),
        ("yes 9", Yes(Some(9))),
        ("delete it", Verb(CardVerb::Delete, None)),
        ("like it", Verb(CardVerb::Like, None)),
        ("post it", Verb(CardVerb::Post, None)),
        ("click it", Verb(CardVerb::Click, None)),
        ("make it public", Verb(CardVerb::Public, None)),
        ("delete karo", Verb(CardVerb::Delete, None)),
        ("hata do", Verb(CardVerb::Delete, None)),
        ("delete 2", Verb(CardVerb::Delete, Some(2))),
        ("no", No),
        ("nahi", No),
        ("nhi", No),
        ("nope", No),
        ("cancel", No),
        ("cancel it", No),
        ("ruko", No),
        ("stop", No),
        ("rehne do", No),
        ("cancel all", CancelAll),
        ("done", EndSession),
        ("bas", EndSession),
        ("that's all", EndSession),
    ];
    for (text, want) in cases {
        let forms = [
            text.to_string(),
            format!("{}!", text.to_uppercase()),
            format!("  {text}... "),
        ];
        for form in forms {
            assert_eq!(go(&form), L0Result::Reply(*want), "{form:?}");
        }
    }
}

#[test]
fn filler_phrases_are_not_replies() {
    for text in [
        "haan, aur Rahul ko bhi bhej",
        "haan bhej do",
        "yes please",
        "ok send it",
        "send it now please",
        "send it to Rahul",
        "no wait",
        "yes yes",
        "nahi yaar",
        "ok cool",
        "stop the music",
        "bas karo yaar",
        "send 10",
        "yes 0",
        "click it now",
        "option",
        "that's all folks",
    ] {
        let r = go(text);
        assert!(!is_answer(&r), "{text:?}: {r:?}");
    }
}

#[test]
fn every_vocabulary_entry_is_normalised_short_and_closed_under_the_lexicon() {
    for (key, meaning) in vocabulary() {
        let words = normalise(key, &Lexicon::default());
        assert_eq!(words.join(" "), *key, "{key:?} is not normalised");
        assert!(words.len() <= MAX_REPLY_WORDS, "{key:?}");
        // A spelling the lexicon maps elsewhere has its canonical form listed with the same meaning.
        let canonical = normalise(key, lexicon()).join(" ");
        assert_eq!(
            vocabulary().get(&canonical),
            Some(meaning),
            "{key:?} -> {canonical:?}"
        );
    }
}

#[test]
fn every_vocabulary_entry_routes_as_an_answer() {
    for key in vocabulary().keys() {
        assert!(is_answer(&go(key)), "{key:?}");
    }
}

// ---- the bridge ------------------------------------------------------------------------------

#[test]
fn a_site_skill_is_a_miss_without_the_bridge_and_a_plan_with_it() {
    for text in [
        // A pattern, a fixed phrase, and a composite with a step on a site.
        "whatsapp Mom, I am on my way",
        "like this video",
        "send Mom the latest reel from my dms",
    ] {
        let with = route_with(text, aliases(), BRIDGE);
        assert!(matches!(with, L0Result::Plan(_)), "{text:?}: {with:?}");
        let without = route_with(text, aliases(), Context::default());
        assert_eq!(without, L0Result::Miss, "{text:?}");
    }
}

#[test]
fn a_refused_site_skill_does_not_fall_through_to_a_weaker_pattern() {
    // Skipping the site pattern would let "{game} chalao" launch a game called "youtube pe lofi".
    let text = "youtube pe lofi chalao";
    let with = route_with(text, &Aliases::empty(), BRIDGE);
    assert!(matches!(&with, L0Result::Plan(p) if &*p.lines[0].skill.0 == "youtube.play"));
    assert_eq!(
        route_with(text, &Aliases::empty(), Context::default()),
        L0Result::Miss
    );
}

#[test]
fn a_local_skill_and_a_reply_need_no_bridge() {
    let local = route_with("wifi off", aliases(), Context::default());
    assert!(matches!(&local, L0Result::Plan(p) if &*p.lines[0].skill.0 == "net.wifi"));
    assert!(matches!(
        route_with("send it", aliases(), Context::default()),
        L0Result::Reply(_)
    ));
}

proptest! {
    /// Every example of every manifest: without the bridge no plan names a skill the grammar would
    /// leave out either.
    #[test]
    fn without_the_bridge_no_plan_needs_it(i in any::<proptest::sample::Index>()) {
        let all: Vec<&String> = skills().iter().flat_map(|m| &m.examples).collect();
        if let L0Result::Plan(p) = route_with(i.get(&all), aliases(), Context::default()) {
            let m = skills().get(&p.lines[0].skill.0).unwrap();
            prop_assert!(!crate::grammar::needs_bridge(m, skills()), "{}", m.id.0);
        }
    }
}

// ---- numbers ---------------------------------------------------------------------------------

const LIST: Context = Context {
    list_pending: true,
    badges_shown: false,
    bridge: false,
};
const BADGES: Context = Context {
    list_pending: false,
    badges_shown: true,
    bridge: false,
};
const BOTH: Context = Context {
    list_pending: true,
    badges_shown: true,
    bridge: false,
};

#[test]
fn a_bare_number_goes_to_the_pending_list_then_the_badges() {
    for text in ["7", "seven", "seventh", "saatva", "Seven."] {
        let at = |ctx| route_with(text, aliases(), ctx);
        assert_eq!(at(LIST), L0Result::ListPick(7), "{text:?}");
        assert_eq!(at(BOTH), L0Result::ListPick(7), "{text:?}");
        assert_eq!(at(BADGES), L0Result::Badge(7), "{text:?}");
        assert_eq!(
            at(Context::default()),
            L0Result::Reply(Reply::Number(7)),
            "{text:?}"
        );
    }
    assert_eq!(route_with("17", aliases(), BADGES), L0Result::Badge(17));
    assert_eq!(route_with("pehla", aliases(), LIST), L0Result::ListPick(1));
}

#[test]
fn click_and_badge_always_mean_the_badge_and_option_the_list() {
    for ctx in [Context::default(), LIST, BADGES, BOTH] {
        let at = |text| route_with(text, aliases(), ctx);
        assert_eq!(at("click 7"), L0Result::Badge(7));
        assert_eq!(at("badge seven"), L0Result::Badge(7));
        assert_eq!(at("click 42"), L0Result::Badge(42));
        assert_eq!(at("option 7"), L0Result::ListPick(7));
        assert_eq!(at("option three"), L0Result::ListPick(3));
    }
}

// ---- properties ------------------------------------------------------------------------------

/// Words that are in no vocabulary entry.
const FILLER: &[&str] = &["aur", "rahul", "please", "bhi", "now", "ko", "yaar", "the"];

fn vocabulary_keys() -> Vec<&'static str> {
    let mut keys: Vec<&str> = vocabulary().keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

fn manifest_words() -> Vec<String> {
    let mut w: Vec<String> = skills()
        .iter()
        .flat_map(|m| m.examples.iter().chain(&m.patterns).chain(&m.phrases))
        .flat_map(|s| s.split_whitespace())
        .map(str::to_string)
        .collect();
    w.sort_unstable();
    w.dedup();
    w
}

fn any_context() -> impl Strategy<Value = Context> {
    (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(
        |(list_pending, badges_shown, bridge)| Context {
            list_pending,
            badges_shown,
            bridge,
        },
    )
}

proptest! {
    #[test]
    fn a_reply_with_anything_added_is_never_an_answer(
        key in proptest::sample::select(vocabulary_keys()),
        before in proptest::collection::vec(proptest::sample::select(FILLER), 0..3),
        after in proptest::collection::vec(proptest::sample::select(FILLER), 0..3),
        ctx in any_context(),
    ) {
        prop_assume!(!before.is_empty() || !after.is_empty());
        let text = [before.join(" "), key.to_string(), after.join(" ")].join(" ");
        let r = route_with(&text, aliases(), ctx);
        prop_assert!(!is_answer(&r), "{:?}: {:?}", text, r);
    }

    #[test]
    fn an_answer_is_always_a_whole_vocabulary_entry(
        words in proptest::collection::vec(
            prop_oneof![
                proptest::sample::select(vocabulary_keys()).prop_map(str::to_string),
                proptest::sample::select(FILLER).prop_map(str::to_string),
                "\\PC{0,8}",
            ],
            0..6,
        ),
        ctx in any_context(),
    ) {
        let text = words.join(" ");
        let r = route_with(&text, aliases(), ctx);
        if is_answer(&r) {
            let norm = normalise(&text, lexicon()).join(" ");
            prop_assert!(vocabulary().contains_key(&norm), "{:?}: {:?}", text, r);
        }
    }

    #[test]
    fn never_panics_and_plans_point_inside_the_transcript(
        words in proptest::collection::vec(
            prop_oneof![
                proptest::sample::select(manifest_words()),
                "\\PC{0,12}",
                "[\\s\\p{P}]{0,4}",
            ],
            0..24,
        ),
        ctx in any_context(),
    ) {
        let t = Transcript {
            words: words.iter().map(|w| Word { w: w.clone(), t0: None, t1: None }).collect(),
            script_share: 1.0,
            utt_id: 1,
        };
        if let L0Result::Plan(p) = route(&t, rules(), aliases(), &ctx) {
            prop_assert_eq!(p.lines.len(), 1);
            prop_assert!(skills().get(&p.lines[0].skill.0).is_some());
            // No two arguments were heard in the same word.
            let mut spans: Vec<(u16, u16)> = p.lines[0].args.0.values().filter_map(|a| match a.prov() {
                ArgProvenance::Transcript(s) => Some((s.from(), s.to())),
                _ => None,
            }).collect();
            spans.sort_unstable();
            prop_assert!(spans.windows(2).all(|w| w[0].1 < w[1].0), "{:?}", spans);
            for arg in p.lines[0].args.0.values() {
                match (arg.value(), arg.prov()) {
                    (ArgValue::Alias(id, _), ArgProvenance::Alias(pid)) => prop_assert_eq!(id, pid),
                    (ArgValue::Alias(..), prov) => prop_assert!(false, "alias from {:?}", prov),
                    (_, ArgProvenance::Transcript(s)) => {
                        prop_assert!(s.from() >= 1 && usize::from(s.to()) <= t.words.len());
                    }
                    (v, prov) => prop_assert!(false, "{:?} from {:?}", v, prov),
                }
            }
        }
    }
}

// ---- cost ------------------------------------------------------------------------------------

/// The shipped skills plus synthetic ones up to 50, 500 aliases spread over the kinds (56 of each, as
/// long as a full name), every manifest example and a 200-word typed message. The 10 ms bar is for an
/// optimised build (`cargo test -p cay-core --release routing_stays`). A debug build, which CI runs, is
/// about 15 times slower (about 21 ms here) and is held to 100 ms: loose enough for a busy runner,
/// tight enough to catch routing that got several times slower.
#[test]
fn routing_stays_under_ten_milliseconds_at_fifty_skills_and_five_hundred_aliases() {
    let bar = Duration::from_millis(if cfg!(debug_assertions) { 100 } else { 10 });
    let mut files: Vec<(String, String)> = [skills_dir(), skills_dir().join("chains")]
        .iter()
        .flat_map(|d| std::fs::read_dir(d).unwrap())
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .map(|p| {
            let id = p.file_stem().unwrap().to_string_lossy().into_owned();
            (id, std::fs::read_to_string(&p).unwrap())
        })
        .collect();
    let used: Vec<char> = skills().iter().map(|m| m.short).collect();
    let mut free = ID_ALPHABET
        .iter()
        .map(|&b| char::from(b))
        .filter(|c| !used.contains(c));
    for n in 0.. {
        if files.len() >= 50 {
            break;
        }
        let id = format!("synthetic.s{n}");
        let pats = format!("\"synthetic {n} {{thing}}\", \"{{thing}} synthetic {n} karo\"");
        let text = manifest(&id, free.next().unwrap(), "", &pats);
        files.push((id, text));
    }
    let set = temp_set("cost", &files);
    assert!(set.len() >= 50);
    let kinds = cay_skill_api::manifest::ALIAS_KINDS;
    let rows = (0..500usize)
        .map(|i| {
            let spoken = format!("contact number {i} sharma");
            alias(1000 + i as i64, kinds[i % kinds.len()], &spoken)
        })
        .collect();
    let many = Aliases::new(rows, lexicon());
    let mut utterances: Vec<String> = skills().iter().flat_map(|m| m.examples.clone()).collect();
    utterances.push(format!(
        "whatsapp contact number 7 sharma {}",
        "we will see what happens ".repeat(40)
    ));
    utterances.push("haan, aur Rahul ko bhi bhej".into());
    let start = Instant::now();
    let rules = Rules::new(&set, lexicon().clone());
    let build = start.elapsed();
    let mut worst = Duration::ZERO;
    for u in &utterances {
        let t = transcript(u);
        let start = Instant::now();
        let _ = route(&t, &rules, &many, &Context::default());
        worst = worst.max(start.elapsed());
    }
    assert!(build < bar, "building the tables took {build:?}");
    assert!(worst < bar, "the slowest utterance took {worst:?}");
}
