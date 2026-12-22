//! The PC's own voice (SAPI), which works offline and needs no download. One thread holds the voice while
//! there is something to say and for a while after; idle, there is neither.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use windows::Win32::Media::Speech::{
    ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SpVoice,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::{HSTRING, PCWSTR};

use super::Com;

/// How long the voice stays loaded with nothing to say (est.). Longer than any one line takes.
const REST: Duration = Duration::from_secs(60);
/// A little faster than the voice's own pace, on its scale of -10 to 10 (est.).
const RATE: i32 = 1;

/// Lines for the thread, in order; an empty one only stops what is being said.
#[derive(Default)]
pub(super) struct Voice(Mutex<Option<Sender<String>>>);

impl Voice {
    /// Says this now, in place of whatever is being said. Never waits for the voice.
    pub(super) fn say(&self, line: &str) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Err(line) = send(slot.as_ref(), line.to_owned()) else {
            return;
        };
        let (tx, rx) = channel();
        // A PC with no voice, or no thread for one, stays quiet: the island shows every line.
        let started = thread::Builder::new()
            .name("voice".into())
            .spawn(move || run(&rx));
        if started.is_ok() && tx.send(line).is_ok() {
            *slot = Some(tx);
        }
    }

    pub(super) fn hush(&self) {
        let slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = send(slot.as_ref(), String::new());
    }
}

/// `Err` with the line when no thread is there to take it.
fn send(to: Option<&Sender<String>>, line: String) -> Result<(), String> {
    match to {
        Some(tx) => tx.send(line).map_err(|e| e.0),
        None => Err(line),
    }
}

fn run(lines: &Receiver<String>) {
    // Declared first, so COM outlives the voice.
    let Ok(_com) = Com::init() else { return };
    // SAFETY: COM is initialised on this thread; the result is an owned interface.
    let voice: windows::core::Result<ISpVoice> =
        unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_ALL) };
    let Ok(voice) = voice else { return };
    // SAFETY: the voice is alive. One that keeps its own pace is still a voice.
    let _ = unsafe { voice.SetRate(RATE) };
    loop {
        let line = match lines.recv_timeout(REST) {
            Ok(line) => HSTRING::from(line),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return,
        };
        // What it says can hold a page's or a file's words, so never read as the voice's own markup.
        let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_NOT_XML.0) as u32;
        // SAFETY: SAPI copies the text of an asynchronous call before it returns.
        let _ = unsafe { voice.Speak(PCWSTR(line.as_ptr()), flags, None) };
    }
}
