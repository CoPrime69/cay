//! Every manifest under `skills/` loads, the whole set validates, and the set holds what v1 needs.

use std::collections::BTreeSet;
use std::path::Path;

use cay_skill_api::manifest::{ManifestSet, SideEffect};

fn skills() -> ManifestSet {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    ManifestSet::load_dir(&dir).unwrap_or_else(|e| panic!("{e}"))
}

fn ids_where(
    set: &ManifestSet,
    f: impl Fn(&cay_skill_api::manifest::Manifest) -> bool,
) -> BTreeSet<String> {
    set.iter()
        .filter(|m| f(m))
        .map(|m| m.id.0.to_string())
        .collect()
}

#[test]
fn every_manifest_loads_and_the_set_validates() {
    assert!(!skills().is_empty());
}

/// Every skill a v1 task, chain, trigger or router example uses, so none is dropped by accident.
#[test]
fn every_v1_skill_exists() {
    let set = skills();
    let named = [
        "fs.mkdir",
        "shell.reveal",
        "fs.find_project",
        "py.find_venvs",
        "fs.recycle",
        "fs.zip",
        "project.clean_zip",
        "classroom.read",
        "claude_web.compose",
        "gcp.billing_report",
        "steam.find_game",
        "steam.accounts",
        "steam.switch_account",
        "steam.launch",
        "net.wifi",
        "net.bluetooth",
        "game.launch",
        "display.topology",
        "youtube.play",
        "youtube.like",
        "audio.output",
        "audio.volume",
        "whatsapp.send",
        "instagram.open_thread",
        "instagram.latest_shared",
        "reel_to_whatsapp",
        "instagram.send",
        "gmail.send",
        "github.create_repo",
        "git.status",
        "git.fetch",
        "git.switch",
        "git.ff_only",
        "git.stash",
        "vscode.open",
        "project.open_latest",
        "claude_code.open",
        "claude_code.prompt",
        "claude_code.start",
        "notion.search",
        "notion.open",
        "notion.click",
        "app.launch",
        "web.search",
        "click",
        "t16.step",
        "trigger.after",
        "trigger.at",
        "trigger.on_process_start",
        "trigger.on_process_exit",
    ];
    let missing: Vec<_> = named.iter().filter(|id| set.get(id).is_none()).collect();
    assert!(missing.is_empty(), "missing: {missing:?}");
}

/// Short ids the router's grammar examples use.
#[test]
fn the_example_short_ids_hold() {
    let set = skills();
    for (id, short) in [
        ("whatsapp.send", '7'),
        ("game.launch", 'g'),
        ("reel_to_whatsapp", 'R'),
        ("click", 'c'),
        ("t16.step", 'T'),
        ("project.clean_zip", 'Z'),
        ("gmail.send", 'm'),
    ] {
        assert_eq!(set.get(id).map(|m| m.short), Some(short), "{id}");
    }
}

#[test]
fn composites_take_their_highest_step_class() {
    let set = skills();
    for (id, class) in [
        ("project.clean_zip", SideEffect::Destructive),
        ("game.launch", SideEffect::LocalWrite),
        ("reel_to_whatsapp", SideEffect::ExternalSend),
        ("project.open_latest", SideEffect::LocalWrite),
        ("claude_code.start", SideEffect::ExternalSend),
    ] {
        let m = set.get(id).unwrap_or_else(|| panic!("{id} missing"));
        assert!(m.is_composite(), "{id}");
        assert_eq!(m.effective_side_effect(&set), class, "{id}");
    }
}

/// The skills whose text Cay may write. There is no `notion.append`: v1's Notion client is read-only.
#[test]
fn only_the_send_skills_draft() {
    let set = skills();
    let want: BTreeSet<String> = [
        "gmail.send",
        "whatsapp.send",
        "instagram.send",
        "claude_code.prompt",
    ]
    .map(String::from)
    .into();
    assert_eq!(ids_where(&set, |m| m.drafts), want);
}

/// A trigger may run only Wi-Fi, Bluetooth, display, audio, app launch and volume.
#[test]
fn only_the_trigger_skills_are_trigger_ok() {
    let set = skills();
    let want: BTreeSet<String> = [
        "net.wifi",
        "net.bluetooth",
        "display.topology",
        "audio.output",
        "app.launch",
        "audio.volume",
    ]
    .map(String::from)
    .into();
    assert_eq!(ids_where(&set, |m| m.trigger_ok), want);
}

/// The skills that type, click or bring a window forward, so none gains or loses the input lock by accident.
#[test]
fn only_the_foreground_skills_need_the_foreground() {
    let set = skills();
    let want: BTreeSet<String> = [
        "app.launch",
        "claude_code.open",
        "claude_web.compose",
        "click",
        "gmail.send",
        "instagram.send",
        "notion.open",
        "shell.reveal",
        "t16.step",
        "vscode.open",
        "whatsapp.send",
        "youtube.play",
    ]
    .map(String::from)
    .into();
    assert_eq!(ids_where(&set, |m| m.needs_foreground), want);
}

/// Generic clicks and keystrokes carry no manifest class; the classifier decides per action.
#[test]
fn only_generic_actions_are_runtime_classified() {
    let set = skills();
    let want: BTreeSet<String> = ["click", "notion.click", "t16.step"]
        .map(String::from)
        .into();
    assert_eq!(
        ids_where(&set, |m| m.side_effect == Some(SideEffect::Runtime)),
        want
    );
}
