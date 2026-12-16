//! The rules of synthetic input, free of OS calls: how text splits into batches, which presses
//! are still down after a refused send, and which input counts as the user's.

use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cay_platform::{Button, Chord, HeldLocks, Key, Lock, Mods, PlatformError, Point, Rect, Result};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RIGHT, VK_SHIFT, VK_UP,
};

use crate::error::{INVALID, from_win32};
use crate::hotkeys::keys::Keys;

/// The longest one batch of typing should take.
pub(super) const BATCH: Duration = Duration::from_millis(40);
/// Characters in the first batch of a text. At two events each it leaves 1.25 ms per event, far
/// more than a send takes unless another app's low-level hook slows it (est.).
pub(super) const FIRST_BATCH_CHARS: usize = 16;
/// Input this close to one of Cay's own sends, either side, counts as Cay's.
const OWN_MS: u32 = 50;

/// Something that can be down: a key, one UTF-16 unit of text, or a physical mouse button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    Key { vk: u16, extended: bool },
    Unit(u16),
    Button(Button),
}

impl fmt::Debug for Press {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key { vk, .. } => write!(f, "Key({vk})"),
            // A unit is what the user's text holds.
            Self::Unit(_) => f.write_str("Unit(..)"),
            Self::Button(b) => write!(f, "Button({b:?})"),
        }
    }
}

/// One entry of a send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    Down(Press),
    Up(Press),
    /// Moves the pointer to normalized virtual-desktop coordinates.
    MoveTo {
        x: i32,
        y: i32,
    },
    /// Turns the wheel this many notches, up if positive.
    Wheel(i32),
}

/// What a send did.
pub(super) struct Sent {
    /// Events the OS took, from the start of the slice.
    pub count: usize,
    /// The thread's Win32 error after the call, 0 for none.
    pub error: u32,
}

/// The OS calls the rules need.
pub(super) trait Os: Send + Sync {
    fn send(&self, events: &[Event]) -> Sent;
    /// The millisecond tick of the session's last input, on the clock of [`Os::tick`].
    fn last_input_tick(&self) -> u32;
    fn tick(&self) -> u32;
    fn instant(&self) -> Instant;
    /// The virtual desktop, in the pixels of a `Point`.
    fn desktop(&self) -> Rect;
    fn buttons_swapped(&self) -> bool;
    /// Whether Ctrl, Alt, Shift or a Windows key is down now, whoever pressed it.
    fn modifier_down(&self) -> bool;
}

/// Ticks for telling the user's input from Cay's.
struct Clock {
    /// The tick of Cay's latest send.
    own: Option<u32>,
    /// The tick of the user's latest input seen.
    user: u32,
}

pub(super) struct Engine<O> {
    os: O,
    /// Presses still down, oldest first. Empty unless a send was cut short, because every send
    /// is balanced. Held across a send, so a `release_all` waits for that send, at most a batch.
    held: Mutex<Vec<Press>>,
    /// Apart from `held` so `last_input_age` never waits for a send.
    clock: Mutex<Clock>,
}

impl<O> fmt::Debug for Engine<O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("held", &*lock(&self.held))
            .finish_non_exhaustive()
    }
}

/// A panic elsewhere must not stop a stop from releasing keys.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn need_input(locks: &HeldLocks) -> Result<()> {
    if locks.holds(&Lock::Input) {
        Ok(())
    } else {
        Err(PlatformError::NoLock)
    }
}

/// What a send the OS cut short returns. UIPI (an elevated foreground window) and the secure
/// desktop usually give `ERROR_ACCESS_DENIED`, but Windows documents no code for them, so no
/// code at all is also a refusal.
fn refused(error: u32) -> PlatformError {
    match error {
        0 => PlatformError::Denied,
        code => from_win32(code),
    }
}

/// `v` on an axis as `SendInput` wants it, or `None` off the axis. It aims at the middle of the
/// pixel, so the coordinate comes back as the same pixel when Windows scales it (exact up to
/// 32768 pixels across, a pixel off beyond that).
pub(super) fn normal(v: i32, origin: i32, size: i32) -> Option<i32> {
    let offset = i64::from(v) - i64::from(origin);
    let size = i64::from(size);
    (0..size)
        .contains(&offset)
        .then(|| ((2 * offset + 1) * 65536 / (2 * size)) as i32)
}

impl<O: Os> Engine<O> {
    pub fn new(os: O) -> Self {
        let user = os.last_input_tick();
        Self {
            os,
            held: Mutex::new(Vec::new()),
            clock: Mutex::new(Clock { own: None, user }),
        }
    }

    #[cfg(test)]
    pub fn os(&self) -> &O {
        &self.os
    }

    pub fn type_text(
        &self,
        locks: &HeldLocks,
        s: &str,
        between: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        need_input(locks)?;
        if s.chars().any(char::is_control) {
            return Err(INVALID);
        }
        let mut size = FIRST_BATCH_CHARS;
        let mut rest = s;
        let mut events = Vec::with_capacity(FIRST_BATCH_CHARS * 4);
        while !rest.is_empty() {
            // Cut on a char, so a surrogate pair is never split across a stop.
            let end = rest.char_indices().nth(size).map_or(rest.len(), |(i, _)| i);
            let (batch, after) = rest.split_at(end);
            events.clear();
            for unit in batch.encode_utf16() {
                events.push(Event::Down(Press::Unit(unit)));
                events.push(Event::Up(Press::Unit(unit)));
            }
            let start = self.os.instant();
            self.send(&events)?;
            let took = self.os.instant() - start;
            if took > BATCH {
                // One send cannot be interrupted, so only the next one can be made to fit.
                let fits = size as u128 * BATCH.as_micros() / took.as_micros();
                size = (fits as usize).max(1);
            }
            between()?;
            rest = after;
        }
        Ok(())
    }

    pub fn key(&self, locks: &HeldLocks, k: Key, mods: Mods) -> Result<()> {
        need_input(locks)?;
        let vk = Keys::of(Chord { mods, key: k }).ok_or(INVALID)?.vk;
        let mut presses: Vec<Press> = [
            (mods.ctrl, VK_CONTROL),
            (mods.alt, VK_MENU),
            (mods.shift, VK_SHIFT),
            (mods.win, VK_LWIN),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, vk)| key_press(vk))
        .collect();
        presses.push(key_press(vk));
        let mut events: Vec<Event> = presses.iter().map(|p| Event::Down(*p)).collect();
        events.extend(presses.iter().rev().map(|p| Event::Up(*p)));
        self.send(&events)
    }

    pub fn click(&self, locks: &HeldLocks, p: Point, b: Button) -> Result<()> {
        need_input(locks)?;
        let move_there = self.move_to(p)?;
        // `SendInput` names physical buttons, and a left-handed setup swaps them.
        let b = match (b, self.os.buttons_swapped()) {
            (Button::Left, true) => Button::Right,
            (Button::Right, true) => Button::Left,
            (b, _) => b,
        };
        let press = Press::Button(b);
        self.send(&[move_there, Event::Down(press), Event::Up(press)])
    }

    pub fn scroll(&self, locks: &HeldLocks, p: Point, notches: i32) -> Result<()> {
        need_input(locks)?;
        self.send(&[self.move_to(p)?, Event::Wheel(notches)])
    }

    /// Clamping would land a stale point on whatever sits at the edge, so one outside is refused.
    fn move_to(&self, p: Point) -> Result<Event> {
        let d = self.os.desktop();
        Ok(Event::MoveTo {
            x: normal(p.x, d.x, d.w).ok_or(INVALID)?,
            y: normal(p.y, d.y, d.h).ok_or(INVALID)?,
        })
    }

    pub fn release_all(&self) {
        self.release(&mut lock(&self.held));
    }

    pub fn last_input_age(&self) -> Duration {
        let mut clock = lock(&self.clock);
        self.see_user_input(&mut clock);
        let age = self.os.tick().wrapping_sub(clock.user);
        // A tick read just behind the input tick is no age, not 49 days.
        let age = if age > u32::MAX - OWN_MS { 0 } else { age };
        Duration::from_millis(age.into())
    }

    /// One `SendInput`. Its events go in unbroken, and a press left down by a cut is released at
    /// once, since a stuck Ctrl would change every key the user presses next. Nothing is sent over
    /// a press still stuck from an earlier cut (`Denied`) or a modifier that is down (`Busy`),
    /// because it would turn Enter into Ctrl+Enter.
    fn send(&self, events: &[Event]) -> Result<()> {
        let mut held = lock(&self.held);
        self.release(&mut held);
        if !held.is_empty() {
            return Err(PlatformError::Denied);
        }
        if self.os.modifier_down() {
            return Err(PlatformError::Busy);
        }
        let sent = self.send_marked(events);
        if sent.count >= events.len() {
            return Ok(());
        }
        for event in &events[..sent.count] {
            match event {
                Event::Down(p) => held.push(*p),
                Event::Up(p) => held.retain(|h| h != p),
                Event::MoveTo { .. } | Event::Wheel(_) => {}
            }
        }
        self.release(&mut held);
        Err(refused(sent.error))
    }

    /// Key-ups for everything held, newest first; what the OS refuses stays held for the next
    /// call. One attempt: this crate never retries.
    fn release(&self, held: &mut Vec<Press>) {
        if held.is_empty() {
            return;
        }
        let ups: Vec<Event> = held.iter().rev().map(|p| Event::Up(*p)).collect();
        let sent = self.send_marked(&ups);
        held.truncate(held.len() - sent.count.min(ups.len()));
    }

    /// Sends, marking the time as Cay's on both sides: before, so a read during the send does
    /// not take the send for the user, after, because a send can outlast the tolerance. The
    /// user's input is read first, because the send overwrites the OS's last-input tick.
    fn send_marked(&self, events: &[Event]) -> Sent {
        {
            let mut clock = lock(&self.clock);
            self.see_user_input(&mut clock);
            clock.own = Some(self.os.tick());
        }
        let sent = self.os.send(events);
        lock(&self.clock).own = Some(self.os.tick());
        sent
    }

    /// Takes the OS's last-input tick as the user's unless it is close to one of Cay's sends.
    fn see_user_input(&self, clock: &mut Clock) {
        let last = self.os.last_input_tick();
        let ours = clock
            .own
            .is_some_and(|own| own.wrapping_sub(last).min(last.wrapping_sub(own)) <= OWN_MS);
        if !ours && last.wrapping_sub(clock.user).cast_signed() > 0 {
            clock.user = last;
        }
    }
}

fn key_press(vk: u16) -> Press {
    // Without the flag Windows reports these as their numpad twins, and Shift+arrow stops selecting.
    let extended = [
        VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_HOME, VK_END, VK_PRIOR, VK_NEXT, VK_DELETE, VK_LWIN,
    ]
    .contains(&vk);
    Press::Key { vk, extended }
}
