//! Real input for a step: `input` only for the moment of each press, a held modifier waited out and
//! the target checked again, and text put in by typing or by paste.

use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Button, Element, Key, Mods, PlatformError, Point};
use cay_skill_api::notes::Entry;
use cay_skill_api::skill::{Ctx, InputTurns, SkillError};

use super::said;
use crate::perception::same_text;

const POLL: Duration = Duration::from_millis(25);
/// How long a box has to take focus after a click.
const FOCUS_WAIT: Duration = Duration::from_millis(400);
/// How long an app has to take text in, which a paste does in its own time.
const TEXT_WAIT: Duration = Duration::from_millis(1000);
/// Text longer than this goes in by paste: typing it would take many batches.
const PASTE_OVER_CHARS: usize = 400;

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
        PlatformError::Denied => said("That window isn't in front, so I stopped."),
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

/// One press. `check` looks at the target with `input` held and again after a held modifier let go;
/// `input` is then made sure of just before the press, since the look may have outlasted a batch. A
/// `Busy` means nothing went out, so it is the one thing that goes round again.
pub(super) fn press(
    ctx: &Ctx,
    send: &mut dyn FnMut() -> cay_platform::Result<()>,
    check: Check,
) -> Result<(), SkillError> {
    let turns = turns(ctx)?;
    loop {
        turns.ensure().map_err(input_error)?;
        check()?;
        turns.ensure().map_err(input_error)?;
        match send() {
            Err(PlatformError::Busy) => {
                turns.give_back();
                wait_out_modifiers(ctx)?;
            }
            other => return other.map_err(input_error),
        }
    }
}

pub(super) fn centre(e: &Element) -> Point {
    Point {
        x: e.rect.x + e.rect.w / 2,
        y: e.rect.y + e.rect.h / 2,
    }
}

/// A real click at the element's centre.
pub(super) fn click(ctx: &Ctx, e: &Element, check: Check) -> Result<(), SkillError> {
    let at = centre(e);
    press(
        ctx,
        &mut || ctx.platform.input.click(ctx.locks, at, Button::Left),
        check,
    )
}

/// How this text goes in: a control character can only be pasted, since typing refuses it.
pub(super) fn entry_for(text: &str, note: Option<Entry>) -> Entry {
    if text.chars().any(char::is_control) || text.chars().count() > PASTE_OVER_CHARS {
        return Entry::Paste;
    }
    note.unwrap_or(Entry::Type)
}

/// Puts the cursor in the box and the text in it, then holds nothing. `check` guards each press. An
/// error after typing began can leave part of the text in the box, and never goes round again.
pub(super) fn put_text(
    ctx: &Ctx,
    target: &Element,
    text: &str,
    entry: Entry,
    check: Check,
) -> Result<(), SkillError> {
    let turns = turns(ctx)?;
    let a11y = &ctx.platform.a11y;
    click(ctx, target, &mut *check)?;
    turns.give_back();
    let until = Instant::now() + FOCUS_WAIT;
    while !a11y.refresh(target).is_ok_and(|e| e.focused) {
        if Instant::now() >= until {
            return Err(said(
                "I couldn't put the cursor in the box, so nothing was typed.",
            ));
        }
        sleep(POLL);
    }
    match entry {
        Entry::Type => type_in(ctx, text, check)?,
        Entry::Paste => paste_in(ctx, target, text, check)?,
    }
    turns.give_back();
    Ok(())
}

fn type_in(ctx: &Ctx, text: &str, check: Check) -> Result<(), SkillError> {
    let turns = turns(ctx)?;
    loop {
        turns.ensure().map_err(input_error)?;
        check()?;
        turns.ensure().map_err(input_error)?;
        let mut went_out = false;
        let typed = ctx.platform.input.type_text(ctx.locks, text, &mut || {
            went_out = true;
            turns.give_back();
            turns.ensure()
        });
        match typed {
            Err(PlatformError::Busy) if !went_out => {
                turns.give_back();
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
        wait_for_text(ctx, target, text);
        Ok(())
    })();
    let restored = p.clipboard.restore(saved).map_err(SkillError::Platform);
    pasted.and(restored)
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
