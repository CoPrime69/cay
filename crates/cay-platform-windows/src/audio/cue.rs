//! The five sound cues. No recording exists to embed, so each is synthesised once, on the first
//! cue played, from the notes below. `PlaySoundW` on the default device does not duck other audio.

use std::sync::OnceLock;

use cay_platform::{Cue, Result};
use windows_sys::Win32::Media::Audio::{
    PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT, SND_SYNC,
};

use crate::error::{INVALID, last_error};

const RATE: u32 = 16_000;
/// Soft: about 15% of full scale.
const AMPLITUDE: f32 = 5000.0;
/// A safety cue, slightly louder.
const STOP_AMPLITUDE: f32 = 8000.0;
/// Fade at each end of a note, so it does not click.
const FADE_SAMPLES: usize = 48;
const ALL: [Cue; 5] = [Cue::Listen, Cue::Heard, Cue::Done, Cue::NeedsYou, Cue::Stop];

/// Pitch in Hz (0 is a rest) and length in ms of each note of a cue.
fn notes(cue: Cue) -> &'static [(f32, u32)] {
    match cue {
        Cue::Listen => &[(660.0, 60), (880.0, 60)],
        Cue::Heard => &[(990.0, 60)],
        Cue::Done => &[(880.0, 75), (660.0, 75)],
        Cue::NeedsYou => &[(990.0, 60), (0.0, 60), (990.0, 60)],
        Cue::Stop => &[(330.0, 200)],
    }
}

/// A cue as a whole WAV file, 16 kHz mono i16.
fn wav(cue: Cue) -> Vec<u8> {
    let amplitude = if cue == Cue::Stop {
        STOP_AMPLITUDE
    } else {
        AMPLITUDE
    };
    let mut pcm = Vec::new();
    for &(hz, ms) in notes(cue) {
        let n = (RATE * ms / 1000) as usize;
        for i in 0..n {
            let edge = i.min(n - 1 - i).min(FADE_SAMPLES) as f32 / FADE_SAMPLES as f32;
            let phase = std::f32::consts::TAU * hz * i as f32 / RATE as f32;
            let s = (phase.sin() * amplitude * edge) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }
    }
    let mut w = Vec::with_capacity(44 + pcm.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&RATE.to_le_bytes());
    w.extend_from_slice(&(RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    w.extend_from_slice(&pcm);
    w
}

/// Plays a cue without waiting. A cue that cannot play is skipped: it is a courtesy, never the
/// only signal.
pub(super) fn play(cue: Cue) {
    // Static: asynchronous playback reads the memory after the call returns.
    static WAVS: OnceLock<[Vec<u8>; 5]> = OnceLock::new();
    let wavs = WAVS.get_or_init(|| ALL.map(wav));
    let i = ALL.iter().position(|&c| c == cue).unwrap_or(0);
    // SAFETY: with SND_MEMORY the pointer is a whole WAV image, which lives for the process.
    unsafe {
        PlaySoundW(
            wavs[i].as_ptr().cast(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        )
    };
}

/// Plays a WAV file to its end.
pub(super) fn play_wav(wav: &[u8]) -> Result<()> {
    // `PlaySoundW` takes no length and reads as far as the header says.
    let size = wav.get(4..8).and_then(|b| b.try_into().ok());
    let size = size.map_or(u64::MAX, |b| u64::from(u32::from_le_bytes(b)) + 8);
    if !wav.starts_with(b"RIFF") || size > wav.len() as u64 {
        return Err(INVALID);
    }
    // SAFETY: with SND_MEMORY the pointer is a WAV image, checked above to end inside `wav`, which
    // outlives this synchronous call.
    let played = unsafe {
        PlaySoundW(
            wav.as_ptr().cast(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        )
    };
    if played == 0 {
        return Err(last_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(w: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(w[i..i + 4].try_into().unwrap())
    }

    #[test]
    fn each_cue_is_a_wav_of_its_length_in_16khz_mono_16_bit() {
        for (cue, ms) in [
            (Cue::Listen, 120),
            (Cue::Heard, 60),
            (Cue::Done, 150),
            (Cue::NeedsYou, 180),
            (Cue::Stop, 200),
        ] {
            let w = wav(cue);
            assert_eq!(&w[..4], b"RIFF");
            assert_eq!(u32_at(&w, 4) as usize, w.len() - 8);
            assert_eq!(&w[8..16], b"WAVEfmt ");
            assert_eq!(&w[20..24], [1, 0, 1, 0], "PCM, mono");
            assert_eq!(u32_at(&w, 24), 16_000);
            assert_eq!(&w[36..40], b"data");
            assert_eq!(u32_at(&w, 40) as usize, w.len() - 44);
            assert_eq!(w.len() - 44, 32 * ms, "{cue:?}");
        }
    }

    #[test]
    fn a_file_that_claims_more_than_it_has_is_never_played() {
        let mut w = wav(Cue::Heard);
        w.pop();
        assert_eq!(play_wav(&w), Err(INVALID));
        assert_eq!(play_wav(b"RIFF"), Err(INVALID));
        assert_eq!(play_wav(b""), Err(INVALID));
    }

    /// Silence, so nobody hears it.
    #[test]
    #[ignore = "needs an output device"]
    fn a_file_plays_to_its_end() {
        let mut w = wav(Cue::Stop);
        w[44..].fill(0);
        let start = std::time::Instant::now();
        play_wav(&w).unwrap();
        assert!(start.elapsed().as_millis() >= 150, "{:?}", start.elapsed());
    }

    #[test]
    fn cues_differ_and_the_stop_cue_is_the_loudest() {
        let peak = |c| {
            wav(c)[44..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b).unsigned_abs())
                .max()
                .unwrap()
        };
        assert!(
            ALL.iter()
                .all(|&c| c == Cue::Stop || peak(c) < peak(Cue::Stop))
        );
        assert_ne!(wav(Cue::Listen), wav(Cue::Done));
    }
}
