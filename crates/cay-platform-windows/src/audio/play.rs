//! Sound handed over piece by piece, played without a gap on the default output (`waveOut`). One thread
//! holds the output while there is something to play and for a while after; idle, there is neither.

use std::collections::VecDeque;
use std::ptr;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Media::Audio::{
    CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE,
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
    waveOutWrite,
};

/// How long the output stays open with nothing to play (est.). Longer than a pause between pieces.
const REST: Duration = Duration::from_secs(30);

enum Ask {
    Play(Vec<i16>, u32),
    Stop,
}

#[derive(Default)]
pub(super) struct Player(Mutex<Option<Sender<Ask>>>);

impl Player {
    /// Plays this after what was given before. Never waits for the output.
    pub(super) fn play(&self, sound: Vec<i16>, rate: u32) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ask = Ask::Play(sound, rate);
        if let Some(tx) = slot.as_ref() {
            match tx.send(ask) {
                Ok(()) => return,
                Err(e) => ask = e.0,
            }
        }
        let (tx, asks) = channel();
        let started = thread::Builder::new()
            .name("player".into())
            .spawn(move || run(&asks));
        if started.is_ok() && tx.send(ask).is_ok() {
            *slot = Some(tx);
        }
    }

    pub(super) fn stop(&self) {
        let slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = slot.as_ref() {
            let _ = tx.send(Ask::Stop);
        }
    }
}

fn run(asks: &Receiver<Ask>) {
    let mut output: Option<Output> = None;
    loop {
        match asks.recv_timeout(REST) {
            Ok(Ask::Play(sound, rate)) => {
                if output.as_ref().is_none_or(|o| o.rate != rate) {
                    output = Output::open(rate);
                }
                // A PC with no output plays nothing: the island shows every line.
                if output.as_mut().is_some_and(|o| !o.add(sound)) {
                    // The output went away; the next piece looks for another.
                    output = None;
                }
            }
            Ok(Ask::Stop) => {
                if let Some(o) = &mut output {
                    o.stop();
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if output.as_mut().is_none_or(Output::is_done) {
                    return;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

const HEADER: u32 = size_of::<WAVEHDR>() as u32;

struct Output {
    handle: HWAVEOUT,
    rate: u32,
    /// What Windows may still be reading, the oldest first. Boxed, since it keeps the headers' addresses.
    pieces: VecDeque<Box<(WAVEHDR, Vec<i16>)>>,
}

impl Output {
    fn open(rate: u32) -> Option<Output> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle: HWAVEOUT = ptr::null_mut();
        // SAFETY: both pointers are to locals that outlive the call, and no callback is asked for.
        let failed = unsafe { waveOutOpen(&mut handle, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) };
        (failed == 0).then_some(Output {
            handle,
            rate,
            pieces: VecDeque::new(),
        })
    }

    /// Whether Windows took it.
    fn add(&mut self, sound: Vec<i16>) -> bool {
        self.drop_played();
        let header = WAVEHDR {
            lpData: sound.as_ptr().cast_mut().cast(),
            dwBufferLength: (sound.len() * 2) as u32,
            dwBytesRecorded: 0,
            dwUser: 0,
            dwFlags: 0,
            dwLoops: 0,
            lpNext: ptr::null_mut(),
            reserved: 0,
        };
        self.pieces.push_back(Box::new((header, sound)));
        let Some(piece) = self.pieces.back_mut() else {
            return false;
        };
        // SAFETY: the header and its samples stay where they are in `pieces` until `release` has
        // unprepared them.
        unsafe {
            waveOutPrepareHeader(self.handle, &mut piece.0, HEADER) == 0
                && waveOutWrite(self.handle, &mut piece.0, HEADER) == 0
        }
    }

    fn drop_played(&mut self) {
        while let Some(piece) = self.pieces.front() {
            // SAFETY: a plain read of a live field, which Windows' own thread sets when it is done.
            let flags = unsafe { ptr::read_volatile(&raw const piece.0.dwFlags) };
            if flags & WHDR_DONE == 0 {
                break;
            }
            self.release();
        }
    }

    fn is_done(&mut self) -> bool {
        self.drop_played();
        self.pieces.is_empty()
    }

    /// Takes the oldest piece back from Windows, which must be done with it.
    fn release(&mut self) {
        if let Some(mut piece) = self.pieces.pop_front() {
            // SAFETY: Windows has marked it done, or was reset, so it no longer reads it.
            unsafe { waveOutUnprepareHeader(self.handle, &mut piece.0, HEADER) };
        }
    }

    fn stop(&mut self) {
        // SAFETY: the handle is open. It marks every piece done before it returns.
        unsafe { waveOutReset(self.handle) };
        while !self.pieces.is_empty() {
            self.release();
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: the handle is open and nothing is left on it.
        unsafe { waveOutClose(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Silence, so nobody hears it.
    #[test]
    #[ignore = "needs an output device"]
    fn pieces_play_one_after_another_and_stop_at_once() {
        let mut o = Output::open(24_000).expect("an output");
        let start = Instant::now();
        assert!(o.add(vec![0; 4800]) && o.add(vec![0; 4800]));
        assert!(!o.is_done());
        while !o.is_done() {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            start.elapsed() >= Duration::from_millis(350),
            "{:?}",
            start.elapsed()
        );
        let start = Instant::now();
        assert!(o.add(vec![0; 48_000]));
        o.stop();
        assert!(o.is_done());
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
