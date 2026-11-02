//! One message in whatever chat is on screen. The recipient is read live, must be the one the user
//! named, and is what the card shows. Nothing is typed before "send it"; afterwards the chat is read
//! back. Never retried, like every send.

use std::sync::{Arc, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Key, Mods, PlatformError};
use cay_skill_api::args::Args;
use cay_skill_api::card::Fingerprint;
use cay_skill_api::class::ActionClass;
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::notes::SendKey;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, Skill, SkillError, TargetDesc, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use super::act::{entry_for, input_error, press, put_text, wait_for_text};
use super::{Screens, said, target_window};
use crate::perception::{ChatRead, read_chat, same_text, shown_count, shown_name, text_in};

/// How long a read-back keeps looking, inside the executor's limit on `verify`.
const READ_BACK: Duration = Duration::from_millis(1800);
const READ_BACK_POLL: Duration = Duration::from_millis(100);

/// Its manifest is kept here, out of `skills/`, until the router path lands: everything in `skills/` is
/// routed, and so needs training templates and a new data lock. A coordinator adds it with
/// [`ManifestSet::with`](cay_skill_api::manifest::ManifestSet::with).
pub fn send_manifest() -> Manifest {
    Manifest::from_toml(include_str!("screen.send.toml")).expect("a built-in manifest parses")
}

pub struct ScreenSend {
    screens: Arc<Screens>,
}

impl ScreenSend {
    pub fn new(screens: Arc<Screens>) -> ScreenSend {
        ScreenSend { screens }
    }
}

fn refuse(why: String) -> Precheck {
    Precheck {
        ok: false,
        warnings: vec![UserText(why)],
        locks: Vec::new(),
        sizes: None,
        needs_foreground: true,
        target: None,
        looked_at: None,
    }
}

/// The chat is still the one on the card, and the box has the cursor, so Enter lands there, and holds
/// `expect`: one quick call each, so it can run right before a press. An editor that reports no value
/// is checked by the full read before it; one that stopped reporting its value has changed.
fn still_same(ctx: &Ctx, chat: &ChatRead, expect: &str) -> Result<(), SkillError> {
    let changed = || said("The chat changed, so I didn't send.");
    let a11y = &ctx.platform.a11y;
    let header = a11y.refresh(&chat.header).map_err(|_| changed())?;
    let compose = a11y.refresh(&chat.compose).map_err(|_| changed())?;
    let holds = match &compose.value {
        Some(v) => same_text(v, expect),
        None => chat.compose.value.is_none(),
    };
    if header.name != chat.header.name || compose.password || !holds {
        return Err(changed());
    }
    if !compose.focused {
        return Err(said("The cursor left the box, so I didn't send."));
    }
    Ok(())
}

impl Skill for ScreenSend {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        M.get_or_init(send_manifest)
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let wanted = args
            .text("chat")
            .ok_or_else(|| said("Who is this message for?"))?;
        let window = target_window(ctx)?;
        let read = self.screens.read_uia(ctx, window)?;
        let Some(chat) = read_chat(&read.raw, Some(wanted)) else {
            return Ok(refuse(format!(
                "I can't see a chat with {wanted} on this screen."
            )));
        };
        if !chat.matched {
            return Ok(refuse(format!(
                "The chat on screen is {}, not {wanted}, so I didn't send.",
                shown_recipient(&chat)
            )));
        }
        let hash = |s: &str| ctx.platform.crypto.sha256(&mut s.as_bytes()).ok();
        let target = match (hash(&shown_recipient(&chat)), hash("")) {
            (Some(recipient_hash), Some(account_hash)) => Some(Fingerprint::Chat {
                channel: self.screens.channel(read.title.as_str()),
                recipient_hash,
                account_hash,
                compose_empty: chat.compose_text.trim().is_empty(),
            }),
            _ => None,
        };
        self.screens.with(ctx.task, |s| {
            s.current = Some(read);
            s.fresh = false;
            s.chat = Some(chat);
        });
        Ok(Precheck {
            ok: true,
            warnings: Vec::new(),
            locks: vec![Lock::Window { hwnd: window }, Lock::Input],
            sizes: None,
            needs_foreground: true,
            target,
            looked_at: None,
        })
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let text = args.text("text").unwrap_or_default();
        let (title, chat) = self.screens.with(ctx.task, |s| {
            let title = s.current.as_ref().map(|r| r.title.clone());
            (title, s.chat.clone())
        });
        let chat = chat.ok_or_else(|| said("I lost sight of the chat."))?;
        let channel = self
            .screens
            .channel(title.as_ref().map_or("", |t| t.as_str()));
        Ok(Preview {
            title: UserText(format!("{channel} → {}", shown_recipient(&chat))),
            lines: Vec::new(),
            full_text: Some(UserText(text.to_owned())),
            target: Some(TargetDesc {
                channel,
                recipient: shown_recipient(&chat),
                account: String::new(),
            }),
            class: ActionClass::ExternalSend,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let text = args
            .text("text")
            .ok_or_else(|| said("What should it say?"))?;
        if text.trim().is_empty() {
            return Err(said("There's nothing to send."));
        }
        let (title, chat, raw) = self.screens.with(ctx.task, |s| {
            let read = s.current.as_ref();
            (
                read.map(|r| r.title.clone()),
                s.chat.clone(),
                read.map(|r| r.raw.clone()).unwrap_or_default(),
            )
        });
        let mut chat = chat.ok_or_else(|| said("I lost sight of the chat."))?;
        let note = self.screens.note(title.as_ref().map_or("", |t| t.as_str()));
        let entry = entry_for(text, note.and_then(|n| n.entry));
        let before = shown_count(&raw, text, &chat.compose);
        self.screens.with(ctx.task, |s| s.shown_before = before);

        put_text(ctx, &chat.compose, text, entry, &mut || {
            // While the text goes in the box holds a part of it, so only the header can be compared.
            let header = ctx.platform.a11y.refresh(&chat.header);
            match header {
                Ok(h) if h.name == chat.header.name => Ok(()),
                _ => Err(said("The chat changed, so I didn't send.")),
            }
        })?;
        // Only what the card showed may go: anything else in the box stays there, unsent.
        let holds = if chat.compose.value.is_some() {
            wait_for_text(ctx, &chat.compose, text)
        } else {
            // An editor that reports no value: only a full read shows the text inside it. A read
            // replaces the reader's keys, so the press after it looks at the chat this read found.
            let wanted = args.text("chat").unwrap_or_default();
            let read = self.screens.read_uia(ctx, target_window(ctx)?)?;
            match read_chat(&read.raw, Some(wanted)) {
                Some(now)
                    if now.matched
                        && now.header.name == chat.header.name
                        && same_text(&now.compose_text, text) =>
                {
                    chat = now;
                    true
                }
                _ => false,
            }
        };
        if !holds {
            return Err(said(
                "The box doesn't hold what you confirmed, so I didn't send. Check it.",
            ));
        }
        let mods = match note.and_then(|n| n.send_key) {
            Some(SendKey::CtrlEnter) => Mods {
                ctrl: true,
                ..Mods::default()
            },
            Some(SendKey::Enter) | None => Mods::default(),
        };
        press(
            ctx,
            &mut || ctx.platform.input.key(ctx.locks, Key::Enter, mods),
            &mut || still_same(ctx, &chat, text),
        )?;
        if let Some(t) = ctx.turns {
            t.give_back();
        }
        Ok(Outcome {
            summary: UserText("Sent.".into()),
            output: None,
            undo: None,
            verify_hint: Some(text.to_owned()),
        })
    }

    /// The send counts when the box is empty and the text shows once more than before, in the same
    /// chat. Enter has gone by now, so a read that fails says to check, never that it failed.
    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let text = out.verify_hint.as_deref().unwrap_or_default();
        let window = target_window(ctx)?;
        let (chat, before) = self
            .screens
            .with(ctx.task, |s| (s.chat.clone(), s.shown_before));
        let chat = chat.ok_or_else(|| said("I lost sight of the chat."))?;
        let until = Instant::now() + READ_BACK;
        loop {
            let Ok(read) = self.screens.read_uia(ctx, window) else {
                return Ok(Verified::Unknown(UserText(
                    "I pressed send but can't read the chat back, so check it.".into(),
                )));
            };
            let now = read_chat(&read.raw, Some(&chat.header.name)).filter(|c| c.matched);
            let in_box = now
                .as_ref()
                .is_some_and(|c| same_text(&text_in(&read.raw, &c.compose), text));
            let empty = now
                .as_ref()
                .is_some_and(|c| text_in(&read.raw, &c.compose).trim().is_empty());
            if empty && shown_count(&read.raw, text, &chat.compose) > before {
                return Ok(Verified::Yes);
            }
            if Instant::now() >= until {
                return Ok(if in_box {
                    Verified::No(UserText(
                        "That wasn't sent: the text is still in the box.".into(),
                    ))
                } else {
                    Verified::Unknown(UserText(
                        "I can't see the message in the chat, so check it.".into(),
                    ))
                });
            }
            if ctx.cancel.is_cancelled() {
                return Err(input_error(PlatformError::Cancelled));
            }
            sleep(READ_BACK_POLL);
        }
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

fn shown_recipient(chat: &ChatRead) -> String {
    shown_name(&chat.header.name)
}
