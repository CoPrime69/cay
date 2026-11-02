//! The microphone while the hotkey is held: its own thread opens it and fills a buffer, so neither a
//! slow device nor a long hold ever waits on the coordinator or holds it up.

use std::sync::Arc;
use std::thread;

use cay_core::speech::SAMPLE_RATE;
use cay_platform::{MicSource, MicStream, Platform};
use crossbeam_channel::{Receiver, Sender, bounded, select};

/// The most audio one press keeps. Past this the microphone closes and the release decodes what came.
pub const MAX_SAMPLES: usize = 30 * SAMPLE_RATE;

/// What one press heard. Only in memory, and never in a log: it has no `Debug`.
pub struct Captured {
    pub utt: u64,
    /// `None`: the microphone could not be opened.
    pub audio: Option<Vec<i16>>,
}

/// A running capture. Tells its thread whether the audio is wanted; dropped, it counts as not.
pub struct Capture {
    stop: Sender<bool>,
}

impl Capture {
    /// The release: what was heard arrives on the channel given to [`start`].
    pub fn finish(self) {
        let _ = self.stop.send(true);
    }
}

/// `None` only if the OS refuses a thread: the release then says the microphone is out of reach.
pub fn start(platform: Arc<Platform>, utt: u64, done: Sender<Captured>) -> Option<Capture> {
    let (stop, stopped) = bounded(1);
    thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            // Echo cancellation stays off: on Windows it can turn other apps' sound down.
            let mic = platform.audio.open_mic(false, MicSource::Default).ok();
            let opened = mic.is_some();
            let mut samples = Vec::new();
            let wanted = match mic {
                Some((mic, _)) => gather(mic, &stopped, &mut samples),
                None => stopped.recv().unwrap_or(false),
            };
            if wanted {
                let _ = done.send(Captured {
                    utt,
                    audio: opened.then_some(samples),
                });
            }
        })
        .ok()?;
    Some(Capture { stop })
}

/// Until the stop: returns whether the audio is wanted. A lost microphone or a full buffer ends the
/// listening, not the press.
fn gather(mic: MicStream, stop: &Receiver<bool>, samples: &mut Vec<i16>) -> bool {
    loop {
        select! {
            recv(stop) -> wanted => {
                for frame in mic.frames.try_iter() {
                    push(samples, &frame);
                }
                return wanted.unwrap_or(false);
            }
            recv(mic.frames) -> frame => {
                let room = frame.is_ok_and(|f| push(samples, &f));
                if !room {
                    drop(mic);
                    return stop.recv().unwrap_or(false);
                }
            }
        }
    }
}

/// Keeps what fits; returns whether there is room for more.
fn push(samples: &mut Vec<i16>, frame: &[i16]) -> bool {
    let room = MAX_SAMPLES.saturating_sub(samples.len());
    samples.extend_from_slice(&frame[..frame.len().min(room)]);
    samples.len() < MAX_SAMPLES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffer_stops_at_the_cap() {
        let mut samples = vec![0; MAX_SAMPLES - 10];
        assert!(!push(&mut samples, &[1; 320]));
        assert_eq!(samples.len(), MAX_SAMPLES);
        assert!(!push(&mut samples, &[1; 320]));
        assert_eq!(samples.len(), MAX_SAMPLES);
    }
}
