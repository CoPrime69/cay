//! What a person does on any page, or in any app, by naming it: press a control, play or pause, search,
//! find, copy. Nothing here knows a site. What a press may do is the classifier's answer, as for every
//! generic click, through the same step ([`ScreenStep`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{ElemState, Element, Key, Mods};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::notes::Entry;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use super::act::{click, press, put_text, wait_for_text};
use super::quick::{finished, in_browser, input_in, manifest_of, ready, shown, word};
use super::step::ScreenStep;
use super::{Screens, Want, said, target_window};
use crate::classifier::classify;
use crate::perception::{ListElem, ScreenRead, name_rank, name_words, same_text, shown_name};

/// How many names a question lists.
const LISTED: usize = 4;
const POLL: Duration = Duration::from_millis(25);
/// How long a box has to take the cursor.
const CURSOR_WAIT: Duration = Duration::from_millis(600);
/// How long a pressed search button has to show its box (est.).
const OPENS_WITHIN: Duration = Duration::from_secs(2);

const CTRL: Mods = Mods {
    ctrl: true,
    alt: false,
    shift: false,
    win: false,
};

/// The step that clicks what the session has chosen.
fn click_args() -> Args {
    let act = Arg::new(ArgValue::Enum("click".into()), ArgProvenance::Manifest);
    let args: BTreeMap<_, _> = act.map(|a| ("act1".into(), a)).into_iter().collect();
    Args(args)
}

/// Chooses the control once, on the step's first look, then looks at it as any click does. A later look
/// must find the same one: choosing again could take another that has the same words by then.
fn aim(
    screens: &Screens,
    step: &ScreenStep,
    ctx: &Ctx,
    want: Want,
    pick: impl FnOnce(&ScreenRead) -> Result<ListElem, SkillError>,
) -> Result<Precheck, SkillError> {
    let chosen = screens.with(ctx.task, |s| {
        s.want.as_ref() == Some(&want) && s.chosen.is_some()
    });
    if !chosen {
        screens.with(ctx.task, |s| s.want = Some(want));
        let read = screens.read_uia(ctx, target_window(ctx)?)?;
        let found = pick(&read)?;
        screens.with(ctx.task, |s| {
            s.current = Some(read);
            s.fresh = true;
        });
        screens.choose(ctx.task, Some(found));
    }
    step.check(&click_args(), ctx)
}

/// On an error the task is over, so its reads go.
fn ending<T>(screens: &Screens, ctx: &Ctx, r: Result<T, SkillError>) -> Result<T, SkillError> {
    if r.is_err() {
        screens.end(ctx);
    }
    r
}

fn several(hits: &[&ListElem]) -> SkillError {
    let mut names: Vec<String> = Vec::new();
    for h in hits {
        let n = shown_name(h.name.as_str());
        if !names.contains(&n) {
            names.push(n);
        }
    }
    if names.len() < 2 {
        return said(
            "I can see more than one of those. Point at the one you mean and say \"click here\".",
        );
    }
    names.truncate(LISTED);
    said(&format!("Which one: {}?", names.join("; ")))
}

/// Where a link goes, without what a site adds to count the click.
fn goes_to(ctx: &Ctx, read: &ScreenRead, e: &ListElem) -> Option<String> {
    if e.role != "link" {
        return None;
    }
    let now = ctx.platform.a11y.refresh(read.raw_of(e)?).ok()?;
    let to = now.value.filter(|v| v.starts_with("http"))?;
    Some(to.split(['&', '#']).next().unwrap_or(&to).to_owned())
}

/// The one control that fits best. Several links to one place are one: a picture and its title.
fn only<'a>(
    ctx: &Ctx,
    read: &ScreenRead,
    hits: &[&'a ListElem],
) -> Result<&'a ListElem, SkillError> {
    match hits {
        [] => Err(said("I can't see that in this window.")),
        [one] => Ok(one),
        [first, rest @ ..] => {
            let to = goes_to(ctx, read, first);
            let same = to.is_some() && rest.iter().all(|e| goes_to(ctx, read, e) == to);
            if same { Ok(first) } else { Err(several(hits)) }
        }
    }
}

/// The controls whose names fit `phrases` best.
fn closest<'a>(read: &'a ScreenRead, phrases: &[String]) -> Vec<&'a ListElem> {
    let ranked: Vec<(usize, &ListElem)> = read
        .list
        .iter()
        .filter(|e| !e.disabled && !e.hints.password)
        .filter_map(|e| Some((name_rank(e.name.as_str(), phrases)?, e)))
        .collect();
    let best = ranked.iter().map(|(r, _)| *r).min();
    let hits = ranked
        .into_iter()
        .filter(|(r, _)| Some(*r) == best)
        .map(|(_, e)| e);
    without_wrappers(hits.collect())
}

/// A list's row often carries the name of the one link in it, so a row whose box holds another hit is
/// the same thing said twice.
fn without_wrappers(hits: Vec<&ListElem>) -> Vec<&ListElem> {
    let around = |outer: &ListElem, inner: &ListElem| {
        let (Some(o), Some(i)) = (outer.rect, inner.rect) else {
            return false;
        };
        outer.id != inner.id
            && matches!(outer.role.as_str(), "listitem" | "treeitem" | "row")
            && !matches!(inner.role.as_str(), "listitem" | "treeitem" | "row")
            && o.x <= i.x
            && o.y <= i.y
            && o.x + o.w >= i.x + i.w
            && o.y + o.h >= i.y + i.h
    };
    let wraps = |e: &ListElem| hits.iter().any(|i| around(e, i));
    hits.iter().copied().filter(|e| !wraps(e)).collect()
}

fn is_on(ctx: &Ctx, read: &ScreenRead, e: &ListElem) -> bool {
    let now = read.raw_of(e);
    let now = now.and_then(|raw| ctx.platform.a11y.refresh(raw).ok());
    now.and_then(|e| e.state) == Some(ElemState::On)
}

/// Presses a control the user named.
pub(super) struct PressNamed {
    screens: Arc<Screens>,
    step: ScreenStep,
}

impl PressNamed {
    pub fn new(screens: &Arc<Screens>) -> PressNamed {
        PressNamed {
            screens: screens.clone(),
            step: ScreenStep::new(screens.clone()),
        }
    }

    /// The button that does `action`: its name starts with the word, or it is not that button. "Like this
    /// comment" is not the video's, so one that names what the user named wins, and one that names
    /// something else is left out.
    fn pick_action(
        ctx: &Ctx,
        read: &ScreenRead,
        action: &str,
        what: &str,
        others: &[String],
    ) -> Result<ListElem, SkillError> {
        let does: Vec<(&ListElem, Vec<String>)> = read
            .list
            .iter()
            .filter(|e| matches!(e.role.as_str(), "button" | "checkbox" | "radio" | "link"))
            .map(|e| (e, name_words(e.name.as_str())))
            .filter(|(e, w)| !e.disabled && w.first().is_some_and(|f| f == action))
            .collect();
        let named = |w: &[String], x: &str| w.iter().any(|y| y == x);
        let mut hits: Vec<&ListElem> = does
            .iter()
            .filter(|(_, w)| named(w, what))
            .map(|(e, _)| *e)
            .collect();
        if hits.is_empty() {
            hits = does
                .iter()
                .filter(|(_, w)| !others.iter().any(|o| named(w, o)))
                .map(|(e, _)| *e)
                .collect();
        }
        let one = only(ctx, read, &hits)?;
        if is_on(ctx, read, one) {
            return Err(said(
                "That's already done, and pressing it again would undo it.",
            ));
        }
        Ok(one.clone())
    }

    fn look(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        if let Some(action) = word(args, "action") {
            let what = word(args, "what").unwrap_or_default();
            let others: Vec<String> = self
                .manifest()
                .arg("what")
                .and_then(|a| a.values.clone())
                .unwrap_or_default();
            let want = Want::named([format!("{action} this {what}"), action.to_owned()]);
            return aim(&self.screens, &self.step, ctx, want, |read| {
                PressNamed::pick_action(ctx, read, action, what, &others)
            });
        }
        let thing = args.text("thing").unwrap_or_default().trim();
        if thing.is_empty() {
            return Err(said("What should I press?"));
        }
        let want = Want::named([thing.to_owned()]);
        let phrases = want.phrases.clone();
        aim(&self.screens, &self.step, ctx, want, |read| {
            only(ctx, read, &closest(read, &phrases)).cloned()
        })
    }
}

impl Skill for PressNamed {
    fn manifest(&self) -> &Manifest {
        manifest_of("page.press")
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        ending(&self.screens, ctx, self.look(args, ctx))
    }

    fn preview(&self, _: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        self.step.preview(&click_args(), ctx)
    }

    fn run(&self, _: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        self.step.run(&click_args(), ctx)
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let v = self.step.verify(out, ctx);
        self.screens.end(ctx);
        v
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }

    fn place(&self, args: &Args, ctx: &Ctx) -> Option<cay_platform::Rect> {
        self.step.place(args, ctx)
    }
}

/// The whole names players give a control, once the shortcut they add is off: "Play (k)", "Pause
/// keyboard shortcut k". A name with more in it ("Play all", "Play next") is another control.
const PLAY: &[&str] = &["play", "play video", "resume", "resume video"];
const PAUSE: &[&str] = &["pause", "pause video"];
const FULL: &[&str] = &[
    "full screen",
    "fullscreen",
    "enter full screen",
    "enter fullscreen",
    "go full screen",
    "view full screen",
    "full screen mode",
];
const EXIT_FULL: &[&str] = &[
    "exit full screen",
    "exit fullscreen",
    "exit full screen mode",
    "leave full screen",
];

fn plain_control(name: &str) -> String {
    let lower = name.to_lowercase();
    let cut = ["(", "keyboard shortcut", "\""]
        .iter()
        .filter_map(|m| lower.find(m))
        .min()
        .unwrap_or(lower.len());
    name_words(&lower[..cut]).join(" ")
}

/// Plays, pauses, or fills the screen, with the player's own button.
pub(super) struct Media {
    screens: Arc<Screens>,
    step: ScreenStep,
}

impl Media {
    pub fn new(screens: &Arc<Screens>) -> Media {
        Media {
            screens: screens.clone(),
            step: ScreenStep::new(screens.clone()),
        }
    }

    fn look(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let (is, opposite, already) = match word(args, "action") {
            Some("play") => (PLAY, PAUSE, "It's already playing."),
            Some("pause") => (PAUSE, PLAY, "It's already paused."),
            Some("full screen") => (FULL, EXIT_FULL, "It's already full screen."),
            Some("exit full screen") => (EXIT_FULL, FULL, "It isn't full screen."),
            _ => return Err(said("Play, pause or full screen?")),
        };
        let want = Want::named(is.iter().chain(opposite).map(|s| (*s).to_owned()));
        let mut pre = aim(&self.screens, &self.step, ctx, want, |read| {
            let those = |table: &[&str]| -> Vec<&ListElem> {
                read.list
                    .iter()
                    .filter(|e| matches!(e.role.as_str(), "button" | "checkbox"))
                    .filter(|e| !e.disabled)
                    .filter(|e| table.contains(&plain_control(e.name.as_str()).as_str()))
                    .collect()
            };
            match those(is)[..] {
                // A player that keeps the button's name says it is on instead, and a press would undo it.
                [one] if is == FULL && is_on(ctx, read, one) => Err(said(already)),
                [one] => Ok(one.clone()),
                [] if !those(opposite).is_empty() => Err(said(already)),
                [] => Err(said(
                    "I can't see a player's button for that in this window.",
                )),
                ref many => Err(several(many)),
            }
        })?;
        // The table says what the button is, so a "yes" to play a video would only be in the way, and a
        // text box beside the player makes it no send. A password on the screen still stops it.
        let plain = pre.looked_at.take().is_some_and(|l| {
            !l.form.is_some_and(|f| f.secret_field)
                && matches!(
                    classify(&l.element, None),
                    ActionClass::Unknown | ActionClass::Navigate
                )
        });
        if !plain {
            return Err(said(
                "I can't tell what that button would do here, so press it yourself.",
            ));
        }
        // The step's own look took the box beside the player for a draft about to go.
        self.screens.with(ctx.task, |s| {
            if let Some(t) = &mut s.target {
                t.class = ActionClass::LocalUndoable;
            }
        });
        Ok(pre)
    }
}

impl Skill for Media {
    fn manifest(&self) -> &Manifest {
        manifest_of("page.media")
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        ending(&self.screens, ctx, self.look(args, ctx))
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let title = match word(args, "action") {
            Some("play") => "Play",
            Some("pause") => "Pause",
            Some("exit full screen") => "Leave full screen",
            _ => "Full screen",
        };
        Ok(shown(title.into(), ActionClass::LocalUndoable))
    }

    fn run(&self, _: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        self.step.run(&click_args(), ctx)
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let v = self.step.verify(out, ctx);
        self.screens.end(ctx);
        v
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }

    fn place(&self, args: &Args, ctx: &Ctx) -> Option<cay_platform::Rect> {
        self.step.place(args, ctx)
    }
}

/// Finds words on the page, searches with the site's own box, or copies the page's text.
pub(super) struct PageWords {
    screens: Arc<Screens>,
}

enum Job<'a> {
    Find(&'a str),
    Search(&'a str),
    Copy,
}

fn job(args: &Args) -> Result<Job<'_>, SkillError> {
    match (args.text("find"), args.text("query"), word(args, "copy")) {
        (Some(t), ..) if !t.trim().is_empty() => Ok(Job::Find(t)),
        (_, Some(t), _) if !t.trim().is_empty() => Ok(Job::Search(t)),
        (.., Some(_)) => Ok(Job::Copy),
        _ => Err(said("What should I look for?")),
    }
}

/// Puts `input` down for a read or a wait.
fn give_back(ctx: &Ctx) {
    if let Some(t) = ctx.turns {
        t.give_back();
    }
}

fn ok_or(holds: bool, why: &str) -> Result<(), SkillError> {
    if holds { Ok(()) } else { Err(said(why)) }
}

impl PageWords {
    pub fn new(screens: &Arc<Screens>) -> PageWords {
        PageWords {
            screens: screens.clone(),
        }
    }

    fn searching(&self, ctx: &Ctx) -> Result<ScreenRead, SkillError> {
        self.screens
            .with(ctx.task, |s| s.want = Some(Want::search()));
        self.screens.read_uia(ctx, target_window(ctx)?)
    }

    /// The button or link a site shows in place of its search box until it is pressed: its whole name
    /// is the word.
    fn opener(read: &ScreenRead) -> Option<&ListElem> {
        let mut named = read.list.iter().filter(|e| {
            matches!(e.role.as_str(), "button" | "link")
                && !e.disabled
                && name_words(e.name.as_str()) == ["search"]
        });
        named.next().filter(|_| named.next().is_none())
    }

    /// The search box, opened first where the site keeps it behind a button.
    fn opened_box(&self, ctx: &Ctx) -> Result<Element, SkillError> {
        let read = self.searching(ctx)?;
        let hidden = !read.list.iter().any(|e| e.hints.search);
        let Some(opener) = PageWords::opener(&read).filter(|_| hidden) else {
            return PageWords::search_box(&read);
        };
        let raw = read
            .raw_of(opener)
            .ok_or_else(|| said("I can't see a search box in this window."))?;
        click(ctx, raw, &mut || Ok(()))?;
        give_back(ctx);
        let until = Instant::now() + OPENS_WITHIN;
        loop {
            sleep(POLL);
            let found = PageWords::search_box(&self.searching(ctx)?);
            if found.is_ok() || Instant::now() >= until || ctx.cancel.is_cancelled() {
                return found;
            }
        }
    }

    fn search_box(read: &ScreenRead) -> Result<Element, SkillError> {
        let boxes: Vec<&ListElem> = read
            .list
            .iter()
            .filter(|e| e.hints.search && !e.disabled)
            .collect();
        let one = match boxes[..] {
            [] => return Err(said("I can't see a search box in this window.")),
            [one] => Some(one),
            ref many => many.iter().find(|e| e.hints.focused).copied(),
        };
        one.and_then(|e| read.raw_of(e)).cloned().ok_or_else(|| {
            said("There's more than one search box here. Click in the one you mean, then say it again.")
        })
    }

    /// The page: the largest document in the window.
    fn page(&self, ctx: &Ctx) -> Result<Element, SkillError> {
        let read = self.screens.read_uia(ctx, target_window(ctx)?)?;
        read.raw
            .into_iter()
            .filter(|e| e.role == "document")
            .max_by_key(|e| i64::from(e.rect.w) * i64::from(e.rect.h))
            .ok_or_else(|| said("I can't see a page in this window."))
    }

    fn find(&self, ctx: &Ctx, text: &str) -> Result<bool, SkillError> {
        let a11y = &ctx.platform.a11y;
        let before = a11y.focused().ok().map(|e| e.rect);
        press(
            ctx,
            &mut || ctx.platform.input.key(ctx.locks, Key::Char('f'), CTRL),
            &mut || Ok(()),
        )?;
        give_back(ctx);
        let until = Instant::now() + CURSOR_WAIT;
        let bar = loop {
            let on = a11y.focused().ok().filter(|e| {
                let boxy = matches!(e.role.as_str(), "textbox" | "combobox" | "searchbox");
                let find = e.name.to_lowercase().contains("find");
                boxy && !e.password && (find || Some(e.rect) != before)
            });
            if let Some(e) = on {
                break e;
            }
            if Instant::now() >= until {
                return Err(said("The find bar didn't open."));
            }
            sleep(POLL);
        };
        put_text(ctx, &bar, text, Entry::Paste, &mut || Ok(()))?;
        Ok(wait_for_text(ctx, &bar, text))
    }

    /// Empties the box, puts the words in and presses Enter, which only a search box gets from Cay, and
    /// only while it holds exactly these words.
    fn search(&self, ctx: &Ctx, text: &str) -> Result<bool, SkillError> {
        let on = self.opened_box(ctx)?;
        let p = ctx.platform;
        let cursor = || p.a11y.refresh(&on).is_ok_and(|e| e.focused && !e.password);
        if !cursor() {
            click(ctx, &on, &mut || Ok(()))?;
            give_back(ctx);
            let until = Instant::now() + CURSOR_WAIT;
            while !cursor() {
                if Instant::now() >= until {
                    return Err(said("I couldn't put the cursor in the search box."));
                }
                sleep(POLL);
            }
        }
        let mut still = || ok_or(cursor(), "The cursor left the search box, so I stopped.");
        let full = p.a11y.refresh(&on).ok().and_then(|e| e.value);
        if full.is_some_and(|v| !v.is_empty()) {
            press(
                ctx,
                &mut || p.input.key(ctx.locks, Key::Char('a'), CTRL),
                &mut still,
            )?;
        }
        put_text(ctx, &on, text, Entry::Paste, &mut still)?;
        ok_or(
            wait_for_text(ctx, &on, text),
            "The search box doesn't hold your words, so I didn't search.",
        )?;
        press(
            ctx,
            &mut || p.input.key(ctx.locks, Key::Enter, Mods::default()),
            &mut || {
                let now = p.a11y.refresh(&on).ok();
                let holds = now.is_some_and(|e| {
                    e.focused && !e.password && e.value.is_some_and(|v| same_text(&v, text))
                });
                ok_or(holds, "The search box changed, so I didn't search.")
            },
        )?;
        Ok(true)
    }

    fn copy(&self, ctx: &Ctx) -> Result<(String, bool), SkillError> {
        let p = ctx.platform;
        let text = tidy(&p.a11y.document_text(&self.page(ctx)?)?);
        if text.is_empty() {
            return Err(said("I can't read any text on this page."));
        }
        // Kept out of the clipboard's history, which Windows can sync to other PCs.
        p.clipboard.set_text(&text, true)?;
        let now = p.clipboard.save()?.text;
        let n = text.split_whitespace().count();
        Ok((
            format!("Copied the page, {n} words"),
            now.is_some_and(|t| same_text(&t, &text)),
        ))
    }
}

/// A document's text without the marks that stand for its pictures and buttons, and with no more than
/// one empty line between paragraphs.
fn tidy(text: &str) -> String {
    let plain: String = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !matches!(c, '\u{fffc}' | '\u{200b}' | '\u{feff}'))
        .collect();
    let mut out: Vec<&str> = Vec::new();
    for line in plain.lines().map(str::trim) {
        if !line.is_empty() || out.last().is_some_and(|l| !l.is_empty()) {
            out.push(line);
        }
    }
    out.join("\n").trim().to_owned()
}

impl Skill for PageWords {
    fn manifest(&self) -> &Manifest {
        manifest_of("page.text")
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let window = target_window(ctx)?;
        let looked = match job(args)? {
            Job::Find(_) if !in_browser(ctx, window) => {
                Err(said("That works in a browser window. Click on one first."))
            }
            Job::Find(_) => Ok(ready(input_in(window))),
            Job::Search(_) => self.searching(ctx).and_then(|read| {
                let found = PageWords::search_box(&read);
                if found.is_ok() || PageWords::opener(&read).is_some() {
                    Ok(ready(input_in(window)))
                } else {
                    found.map(|_| ready(Vec::new()))
                }
            }),
            Job::Copy => self.page(ctx).map(|_| ready(Vec::new())),
        };
        ending(&self.screens, ctx, looked)
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let (title, text) = match job(args)? {
            Job::Find(t) => ("Find on this page", t),
            Job::Search(t) => ("Search here", t),
            Job::Copy => ("Copy this page's text", ""),
        };
        let mut p = shown(title.into(), ActionClass::LocalUndoable);
        if !text.is_empty() {
            p.lines = vec![PreviewLine::Kv("Words".into(), text.into())];
        }
        Ok(p)
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let done = match job(args)? {
            Job::Find(t) => self
                .find(ctx, t)
                .map(|sure| (format!("Looked for {t} on the page"), sure)),
            Job::Search(t) => self
                .search(ctx, t)
                .map(|sure| (format!("Searched for {t}"), sure)),
            Job::Copy => self.copy(ctx),
        };
        self.screens.end(ctx);
        let (summary, sure) = done?;
        Ok(finished(ctx, summary, sure.then(|| "seen".to_owned())))
    }

    fn verify(&self, out: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(if out.verify_hint.is_some() {
            Verified::Yes
        } else {
            Verified::Unknown(UserText("I can't see that it worked, so check it.".into()))
        })
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_players_button_is_known_with_its_shortcut_and_nothing_else() {
        for (name, want) in [
            ("Play (k)", "play"),
            ("Pause keyboard shortcut k", "pause"),
            ("Full screen (f)", "full screen"),
            ("Exit full screen", "exit full screen"),
            ("Play all", "play all"),
        ] {
            assert_eq!(plain_control(name), want);
        }
        assert!(!PLAY.contains(&plain_control("Play next").as_str()));
    }

    #[test]
    fn a_copied_page_keeps_its_paragraphs() {
        assert_eq!(
            tidy("\u{fffc}Title\r\n\r\n\r\n  First line \n\u{fffc}\nSecond\n\n"),
            "Title\n\nFirst line\n\nSecond"
        );
        assert_eq!(tidy("\u{fffc}\n \n"), "");
    }
}
