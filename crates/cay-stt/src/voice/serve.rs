//! The voice as a process of its own: lines come in on one pipe, and the sound goes out on another. Ending
//! it gives all of its memory back.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use thiserror::Error;

use super::{Mood, Voice, VoiceError};
use crate::proto::voice::{HAPPY, READY, SAID, SAY, SOFT, SOUND};
use crate::proto::{MAX_JSON_PAYLOAD, ProtoError, read_raw, write_raw};

#[derive(Debug, Error)]
pub enum ServeError {
    #[error(transparent)]
    Voice(#[from] VoiceError),
    #[error(transparent)]
    Pipe(#[from] ProtoError),
}

/// Half the logical processors, which is about one thread for each real one, and at most 8 (est.).
pub fn threads() -> usize {
    thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 8))
}

type Line = (Mood, String);

/// Says each line that comes in, until `input` ends.
pub fn serve(
    folder: &Path,
    threads: usize,
    mut input: impl Read + Send + 'static,
    out: &mut impl Write,
) -> Result<(), ServeError> {
    let (tx, lines) = channel();
    // Lines are read while the voice loads and speaks, so that a new one can end the one before.
    let reader = thread::Builder::new().name("voice-reader".into());
    let reads = move || {
        while let Ok(Some(raw)) = read_raw(&mut input) {
            let Some((mood, text)) = raw.payload.split_first().filter(|_| raw.ty == SAY) else {
                continue;
            };
            let mood = match *mood {
                HAPPY => Mood::Happy,
                SOFT => Mood::Soft,
                _ => Mood::Plain,
            };
            let text = String::from_utf8_lossy(text).into_owned();
            if tx.send((mood, text)).is_err() {
                break;
            }
        }
    };
    reader.spawn(reads).map_err(ProtoError::Io)?;
    let mut voice = Voice::load(folder, threads)?;
    write_raw(out, READY, &[])?;
    let say = |(mood, text): &Line, heard: &mut dyn FnMut(&[i16]) -> bool| {
        // A line that can't be said is no reason to lose the next one.
        let _ = voice.say(text, *mood, heard);
    };
    Ok(speak(&lines, out, say)?)
}

/// Hands each line to `say` and writes what it makes, and gives a line up once another has come.
fn speak(
    lines: &Receiver<Line>,
    out: &mut impl Write,
    mut say: impl FnMut(&Line, &mut dyn FnMut(&[i16]) -> bool),
) -> Result<(), ProtoError> {
    let mut next = None;
    while let Some(line) = next.take().or_else(|| lines.recv().ok()) {
        let mut newer = || match lines.try_recv() {
            Ok(line) => {
                next = Some(line);
                true
            }
            Err(TryRecvError::Disconnected) => true,
            Err(TryRecvError::Empty) => false,
        };
        let mut failed = None;
        if !newer() {
            say(&line, &mut |sound| {
                let bytes: Vec<u8> = sound.iter().flat_map(|s| s.to_le_bytes()).collect();
                if newer() {
                    return false;
                }
                let mut pieces = bytes.chunks(MAX_JSON_PAYLOAD);
                failed = pieces.find_map(|p| write_raw(out, SOUND, p).err());
                failed.is_none()
            });
        }
        if let Some(e) = failed {
            return Err(e);
        }
        write_raw(out, SAID, &[])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The types and lengths of what was written.
    fn frames(mut out: &[u8]) -> Vec<(u8, usize)> {
        std::iter::from_fn(|| read_raw(&mut out).unwrap().map(|f| (f.ty, f.payload.len())))
            .collect()
    }

    #[test]
    fn each_line_ends_once_and_a_newer_one_ends_the_one_before() {
        let (tx, lines) = channel();
        let line = |text: &str| (Mood::Plain, text.to_owned());
        tx.send(line("skipped")).unwrap();
        tx.send(line("cut")).unwrap();
        let mut tx = Some(tx);
        let (mut out, mut said) = (Vec::new(), Vec::new());
        speak(&lines, &mut out, |(_, text), heard| {
            said.push(text.clone());
            assert!(heard(&[0; 10]) || text == "last");
            if let Some(tx) = tx.take_if(|_| text == "cut") {
                tx.send(line("last")).unwrap();
                assert!(!heard(&[0; 10]), "a newer line is here");
            }
        })
        .unwrap();
        // Nobody is left to hear the last one: its line was the end of the pipe too.
        assert_eq!(said, ["cut"]);
        assert_eq!(frames(&out), [(SAID, 0), (SOUND, 20), (SAID, 0), (SAID, 0)]);
    }

    #[test]
    fn a_long_piece_goes_out_in_frames_of_the_size_that_fits() {
        let (tx, lines) = channel();
        tx.send((Mood::Plain, "long".to_owned())).unwrap();
        let mut out = Vec::new();
        let mut tx = Some(tx);
        speak(&lines, &mut out, |_, heard| {
            assert!(heard(&[1; 40_000]));
            tx = None;
        })
        .unwrap();
        let sound = MAX_JSON_PAYLOAD;
        assert_eq!(
            frames(&out),
            [(SOUND, sound), (SOUND, 80_000 - sound), (SAID, 0)]
        );
    }

    #[test]
    fn a_folder_without_the_files_is_an_error() {
        let mut out = Vec::new();
        let ended = serve(Path::new("no such folder"), 1, std::io::empty(), &mut out);
        assert!(matches!(ended, Err(ServeError::Voice(VoiceError::Read))));
        assert!(out.is_empty());
    }
}
