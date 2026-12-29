//! Real input for a step: `input` only for the moment of each press, a held modifier waited out and
//! the target checked again, and text put in by typing or by paste.

use std::cell::Cell;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Button, ClipSnapshot, Element, Key, Mods, PlatformError, Point};
use cay_skill_api::notes::Entry;
use cay_skill_api::skill::{Ctx, InputTurns, SkillError};

use super::deny::denied;
use super::{said, same_name};
use crate::exec::step::LOOK_FRESH;
use crate::perception::same_text;

const POLL: Duration = Duration::from_millis(25);
/// How long a box has to take focus after a click.
const FOCUS_WAIT: Duration = Duration::from_millis(400);
/// How long something that moves has to come to rest (est.).
const REST_WAIT: Duration = Duration::from_millis(800);
/// How many points of an element are tried for one that a press reaches it at.
const HIT_TRIES: usize = 6;
/// How long an app has to take text in, which a paste does in its own time.
const TEXT_WAIT: Duration = Duration::from_millis(1000);
/// How long another app may hold the clipboard before the user is told it did not come back.
const PUT_BACK_TRIES: u32 = 8;
const PUT_BACK_WAIT: Duration = Duration::from_millis(100);
/// Text longer than this goes in by paste: typing it would take many batches.
const PASTE_OVER_CHARS: usize = 400;

/// Another window is in front of the one the step is for.
const COVERED: &str = "That window isn't in front, so I stopped.";

pub(super) type Check<'a> = &'a mut dyn FnMut() -> Result<(), SkillError>;

/// With no window named at the command, there is nothing to hold in front, so no real input goes out.
fn turns<'a>(ctx: &Ctx<'a>) -> Result<&'a dyn InputTurns, SkillError> {
    if ctx.target.is_none() {
        return Err(said("I can't tell which window you mean."));
    }
    ctx.turns
        .ok_or_else(|| said("I don't have the keyboard for this step."))
}

/// What a platform error from input means to the user. `Denied` from a turn means the window is no
/// longer in front; from the OS it means it refused the input, and either way nothing was pressed.
pub(super) fn input_error(e: PlatformError) -> SkillError {
    match e {
        PlatformError::Cancelled => SkillError::Cancelled,
        PlatformError::Denied => said(COVERED),
        other => SkillError::Platform(other),
    }
}

/// Waits until no modifier is down, holding nothing; the step's own time limit bounds it.
fn wait_out_modifiers(ctx: &Ctx) -> Result<(), SkillError> {
    while ctx.platform.input.modifier_held() {
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        if Instant::now() >= ctx.deadline {
            return Err(SkillError::Timeout);
        }
        sleep(POLL);
    }
    Ok(())
}

/// Comes back holding `input`, right after a look at the target that found it unchanged. The look holds
/// no `input`, since it can outlast a batch. Waiting for `input` can take as long as the user types, in
/// which time a chat can change, so a look that aged in that wait is done again. A window that something
/// came over is brought back once, and then looked at like any other.
fn fresh_turn(ctx: &Ctx, check: Check) -> Result<(), SkillError> {
    let turns = turns(ctx)?;
    let mut brought = false;
    loop {
        turns.give_back();
        let mut looked = Instant::now();
        let turn = check().and_then(|()| {
            looked = Instant::now();
            turns.ensure().map_err(input_error)
        });
        match turn {
            Ok(()) if looked.elapsed() <= LOOK_FRESH => return Ok(()),
            Ok(()) => {}
            Err(SkillError::Precondition(why))
                if why.0 == COVERED && !std::mem::replace(&mut brought, true) =>
            {
                turns.bring_back(ctx.locks).map_err(input_error)?;
                sleep(POLL);
            }
            Err(e) => return Err(e),
        }
    }
}

/// One press, straight after a fresh look. A `Busy` means nothing went out, so it is the one thing
/// that goes round again.
pub(super) fn press(
    ctx: &Ctx,
    send: &mut dyn FnMut() -> cay_platform::Result<()>,
    check: Check,
) -> Result<(), SkillError> {
    loop {
        fresh_turn(ctx, &mut *check)?;
        match send() {
            Err(PlatformError::Busy) => {
                turns(ctx)?.give_back();
                wait_out_modifiers(ctx)?;
            }
            other => return other.map_err(input_error),
        }
    }
}

/// Sends Cay's own pointer to the element where it is now, for the user to follow. The press doesn't wait
/// for it or depend on it.
pub(super) fn point_at(ctx: &Ctx, e: &Element) {
    let now = ctx.platform.a11y.refresh(e);
    let e = now.as_ref().unwrap_or(e);
    if e.rect.w > 0 && e.rect.h > 0 {
        let _ = ctx.platform.overlay.point(e.rect.centre());
    }
}

/// A point of the element that a press would reach, its centre if that will do. Cay's own island sits at the
/// top of the screen, over the middle of many a site's search box, and a bar that stays put covers what
/// scrolls under it. `Denied` when another window is over all of it.
fn bare(ctx: &Ctx, e: &Element) -> Result<Point, SkillError> {
    let part = |from: i32, size: i32, eighths: i32| from + size * eighths / 8;
    let points = [4, 6, 2].into_iter().flat_map(|y| {
        [4, 1, 7, 2, 6].into_iter().map(move |x| Point {
            x: part(e.rect.x, e.rect.w, x),
            y: part(e.rect.y, e.rect.h, y),
        })
    });
    let mut free = points.filter(|p| ctx.platform.windows.window_at(*p) == ctx.target);
    let mut free = free.by_ref().peekable();
    if free.peek().is_none() {
        return Err(input_error(PlatformError::Denied));
    }
    // Each miss costs a few calls to the app.
    let mut free = free.take(HIT_TRIES);
    free.find(|p| !matches!(ctx.platform.a11y.reaches(e, *p), Ok(false)))
        .ok_or_else(|| {
            said("Something on the page covers that. Scroll it clear, or go another way.")
        })
}

/// The element as it is, once it holds still: a menu slides in and a page shifts as it loads. The classifier
/// saw this element and no other, so it is followed, never the place it had.
fn at_rest(ctx: &Ctx, e: &Element) -> Result<Element, SkillError> {
    let moved = || said("That moved, so I didn't click it.");
    let until = Instant::now() + REST_WAIT;
    let mut was = e.rect;
    loop {
        let now = ctx.platform.a11y.refresh(e).map_err(|_| moved())?;
        if !same_name(&now, e) || !now.enabled {
            return Err(moved());
        }
        if now.rect == was {
            return Ok(now);
        }
        if Instant::now() >= until {
            return Err(moved());
        }
        was = now.rect;
        sleep(POLL);
    }
}

/// A real click on the element, where it is now. A click goes to whatever is at the point, not to the window
/// in front, so the point has to be one where that is the element.
pub(super) fn click(ctx: &Ctx, e: &Element, check: Check) -> Result<(), SkillError> {
    let at = Cell::new(None);
    press(
        ctx,
        &mut || {
            let at: Point = at.get().ok_or(PlatformError::Denied)?;
            // Another window can have come over it since.
            if ctx.platform.windows.window_at(at) != ctx.target {
                return Err(PlatformError::Denied);
            }
            ctx.platform.input.click(ctx.locks, at, Button::Left)
        },
        &mut || {
            check()?;
            let point = bare(ctx, &at_rest(ctx, e)?)?;
            if at.replace(Some(point)) != Some(point) {
                let _ = ctx.platform.overlay.point(point);
            }
            Ok(())
        },
    )
}

/// How this text goes in: a control character can only be pasted, since typing refuses it.
pub(super) fn entry_for(text: &str, note: Option<Entry>) -> Entry {
    if text.chars().any(char::is_control) || text.chars().count() > PASTE_OVER_CHARS {
        return Entry::Paste;
    }
    note.unwrap_or(Entry::Type)
}

/// Selects what a search box holds, so the next words replace it.
pub(super) fn select_all(ctx: &Ctx, target: &Element, check: Check) -> Result<(), SkillError> {
    const CTRL: Mods = Mods {
        ctrl: true,
        alt: false,
        shift: false,
        win: false,
    };
    put_cursor(ctx, target, &mut *check)?;
    press(
        ctx,
        &mut || ctx.platform.input.key(ctx.locks, Key::Char('a'), CTRL),
        &mut || {
            check()?;
            if has_cursor(ctx, target) {
                Ok(())
            } else {
                Err(said("The cursor left the box, so I stopped."))
            }
        },
    )
}

fn has_cursor(ctx: &Ctx, target: &Element) -> bool {
    let now = ctx.platform.a11y.refresh(target);
    now.is_ok_and(|e| e.focused && !e.password)
}

fn put_cursor(ctx: &Ctx, target: &Element, check: Check) -> Result<(), SkillError> {
    if has_cursor(ctx, target) {
        return Ok(());
    }
    click(ctx, target, check)?;
    turns(ctx)?.give_back();
    let until = Instant::now() + FOCUS_WAIT;
    while !has_cursor(ctx, target) {
        if Instant::now() >= until {
            return Err(said(
                "I couldn't put the cursor in the box, so nothing was typed.",
            ));
        }
        sleep(POLL);
    }
    Ok(())
}

/// Puts the cursor in the box, if it isn't there, and the text in it, then holds nothing. `check` guards
/// each press and each batch, and so does the cursor still being in the box: a key with no box to go
/// to can be an app's shortcut. An error after typing began can leave part of the text in the box, and
/// never goes round again.
pub(super) fn put_text(
    ctx: &Ctx,
    target: &Element,
    text: &str,
    entry: Entry,
    check: Check,
) -> Result<(), SkillError> {
    let turns = turns(ctx)?;
    if denied(text) && may_be_terminal(ctx, target) {
        return Err(said(
            "That text could delete or change things in a terminal, so I won't type it there.",
        ));
    }
    put_cursor(ctx, target, &mut *check)?;
    let mut guarded = || {
        check()?;
        if has_cursor(ctx, target) {
            Ok(())
        } else {
            Err(said("The cursor left the box, so I stopped."))
        }
    };
    match entry {
        Entry::Type => type_in(ctx, text, &mut guarded)?,
        Entry::Paste => paste_in(ctx, target, text, &mut guarded)?,
    }
    turns.give_back();
    Ok(())
}

/// A window that is not on the list, or a list that can't be read, may be a terminal. An editor's own
/// terminal is a box inside another app's window, which its name gives away.
fn may_be_terminal(ctx: &Ctx, target: &Element) -> bool {
    let listed = ctx.platform.windows.list().ok().and_then(|all| {
        all.into_iter()
            .find(|w| Some(w.window) == ctx.target)
            .map(|w| w.terminal)
    });
    listed.unwrap_or(true) || target.name.to_lowercase().contains("terminal")
}

fn type_in(ctx: &Ctx, text: &str, check: Check) -> Result<(), SkillError> {
    loop {
        fresh_turn(ctx, &mut *check)?;
        let mut went_out = false;
        let mut stopped = None;
        let typed = ctx.platform.input.type_text(ctx.locks, text, &mut || {
            went_out = true;
            fresh_turn(ctx, &mut *check).map_err(|e| {
                stopped = Some(e);
                PlatformError::Cancelled
            })
        });
        if let Some(e) = stopped {
            return Err(e);
        }
        match typed {
            Err(PlatformError::Busy) if !went_out => {
                turns(ctx)?.give_back();
                wait_out_modifiers(ctx)?;
            }
            Err(PlatformError::Busy) => {
                return Err(said(
                    "A key was held down partway, so some of the text went in and nothing was sent.",
                ));
            }
            other => return other.map_err(input_error),
        }
    }
}

/// The user's clipboard is saved first and put back whatever happens.
fn paste_in(ctx: &Ctx, target: &Element, text: &str, check: Check) -> Result<(), SkillError> {
    let p = ctx.platform;
    let saved = p.clipboard.save().map_err(SkillError::Platform)?;
    let before = times_in_box(ctx, target, text);
    let pasted = (|| {
        p.clipboard
            .set_text(text, true)
            .map_err(SkillError::Platform)?;
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        press(
            ctx,
            &mut || p.input.key(ctx.locks, Key::Char('v'), ctrl),
            check,
        )?;
        turns(ctx)?.give_back();
        // The app reads the clipboard in its own time: it must not be put back before that.
        wait_for_one_more(ctx, target, text, before);
        Ok(())
    })();
    put_back(ctx, saved, text).and(pasted)
}

/// Puts the user's clipboard back within the plan's two seconds, or says so: what the card showed must
/// not stay there unknown to them. Anything but Cay's text on it by now is the user's newer copy.
fn put_back(ctx: &Ctx, saved: ClipSnapshot, text: &str) -> Result<(), SkillError> {
    let clipboard = &ctx.platform.clipboard;
    for _ in 0..PUT_BACK_TRIES {
        match clipboard.save() {
            Ok(now) if now.text.as_deref() != Some(text) => return Ok(()),
            Ok(_) if clipboard.restore(saved.clone()).is_ok() => return Ok(()),
            _ => sleep(PUT_BACK_WAIT),
        }
    }
    Err(said(
        "Your clipboard still holds this message: I couldn't put back what was there.",
    ))
}

/// How often the box shows `text`, whitespace aside. `None` if it reports no value.
pub(super) fn times_in_box(ctx: &Ctx, target: &Element, text: &str) -> Option<usize> {
    let squeezed = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let value = ctx.platform.a11y.refresh(target).ok()?.value?;
    Some(squeezed(&value).matches(&squeezed(text)).count())
}

/// Waits for the box to show `text` once more than `before`, and says whether it does. The box may
/// hold other text, and this one already.
pub(super) fn wait_for_one_more(
    ctx: &Ctx,
    target: &Element,
    text: &str,
    before: Option<usize>,
) -> bool {
    let until = Instant::now() + TEXT_WAIT;
    loop {
        let now = times_in_box(ctx, target, text);
        let more = before.is_some() && now > before;
        if more || Instant::now() >= until {
            return more;
        }
        sleep(POLL);
    }
}

/// Waits for the box to hold `text`, and says whether it does. A box that reports no value says no.
pub(super) fn wait_for_text(ctx: &Ctx, target: &Element, text: &str) -> bool {
    let until = Instant::now() + TEXT_WAIT;
    loop {
        let holds = ctx
            .platform
            .a11y
            .refresh(target)
            .ok()
            .and_then(|e| e.value)
            .is_some_and(|v| same_text(&v, text));
        if holds || Instant::now() >= until {
            return holds;
        }
        sleep(POLL);
    }
}
