//! The `cay.exe` side of speech: the pipe protocol it speaks with the `cay-stt` worker
//! (docs/protocol-stt.md).

pub mod names;
pub mod proto;

/// What the user speaks to Cay. There are only these two, since the rules and the router know no
/// other language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Spoken {
    #[default]
    HinglishAndEnglish,
    /// Fewer mistakes for someone who never mixes in Hindi (docs/benchmarks.md).
    English,
}

impl Spoken {
    /// The language Srota's reply opens with. It has no name for a mix of two.
    pub fn name(self) -> &'static str {
        match self {
            Spoken::HinglishAndEnglish => "None",
            Spoken::English => "English",
        }
    }
}

/// Samples per second in everything Cay captures.
pub const SAMPLE_RATE: usize = 16_000;

/// A 20 ms frame this loud (RMS) counts as sound: about -40 dBFS, over a quiet room's noise floor and
/// under quiet speech (est.; no VAD runs yet, so this is all that stands before Srota).
const SOUND_RMS: f64 = 150.0;

/// Kept before the first sound, 200 ms, and after the last, 300 ms: a soft first or last letter is under
/// [`SOUND_RMS`] (est.).
const KEEP_BEFORE: usize = SAMPLE_RATE / 5;
const KEEP_AFTER: usize = SAMPLE_RATE * 3 / 10;

/// Whether a capture holds nothing worth decoding: no frame in it rises over the noise floor.
pub fn is_silent(samples: &[i16]) -> bool {
    !samples.chunks(SOUND_FRAME).any(is_sound)
}

const SOUND_FRAME: usize = SAMPLE_RATE / 50;

fn is_sound(frame: &[i16]) -> bool {
    let sum: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum / frame.len() as f64).sqrt() >= SOUND_RMS
}

/// The capture without the quiet at either end, where Srota makes up words (docs/benchmarks.md). A
/// microphone that starts late sends half a second of it.
pub fn without_quiet(samples: &[i16]) -> &[i16] {
    let sound = |f: &[i16]| is_sound(f);
    let first = samples.chunks(SOUND_FRAME).position(sound);
    let last = samples.chunks(SOUND_FRAME).rposition(sound);
    let (Some(first), Some(last)) = (first, last) else {
        return samples;
    };
    let from = (first * SOUND_FRAME).saturating_sub(KEEP_BEFORE);
    let to = ((last + 1) * SOUND_FRAME + KEEP_AFTER).min(samples.len());
    &samples[from..to]
}

/// The same words this many times in a row are the model stuck, not a command (est.).
const STUCK: usize = 6;

/// Whether a transcript goes round and round: one to three words again and again.
pub fn is_stuck(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    (1..=3).any(|n| {
        words
            .windows(n * STUCK)
            .any(|w| w.iter().zip(&w[n..]).all(|(a, b)| a == b))
    })
}

/// Whether the text holds any Devanagari, which the speech worker writes in Latin letters.
pub fn has_devanagari(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\u{0900}'..='\u{097f}' | '\u{a8e0}'..='\u{a8ff}'))
}

/// A WAV file of 16 kHz mono 16-bit samples, which is what the `input_audio` part carries.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let rate = SAMPLE_RATE as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// The audio samples in one 10 ms mel frame of Srota's preprocessor.
const FRAME_SAMPLES: usize = 160;
/// Mel frames in one of its chunks.
const CHUNK_FRAMES: usize = 100;

/// Cuts a window whose extra mel frame would start a chunk of padding back to (100k - 1) x 160
/// samples, losing at most 319 samples. llama.cpp's preprocessor keeps n/160 + 1 mel frames and
/// zero-pads them to whole chunks of 100, so a window of whole seconds would otherwise gain a chunk
/// of nothing but padding, which changes some transcripts. Any other window is left alone: its last
/// chunk holds speech, and cutting back to that length would lose up to a second of what the user
/// said.
pub fn trim_window(samples: &[i16]) -> &[i16] {
    let frames = samples.len() / FRAME_SAMPLES;
    if frames > 0 && frames.is_multiple_of(CHUNK_FRAMES) {
        &samples[..(frames - 1) * FRAME_SAMPLES]
    } else {
        samples
    }
}

#[cfg(test)]
mod tests {
    use super::{
        KEEP_AFTER, KEEP_BEFORE, has_devanagari, is_silent, is_stuck, trim_window, wav,
        without_quiet,
    };

    #[test]
    fn whole_seconds_lose_one_mel_frame_and_other_lengths_nothing() {
        for (len, want) in [
            (16_000, 15_840),
            (160_000, 159_840),
            (15_840, 15_840),
            (15_999, 15_999),
            (16_159, 15_840),
            (16_160, 16_160),
            (15_839, 15_839),
            (24_000, 24_000),
            (0, 0),
            (160, 160),
        ] {
            assert_eq!(trim_window(&vec![0; len]).len(), want, "{len}");
        }
    }

    #[test]
    fn a_trimmed_window_fills_whole_chunks_with_no_padding() {
        for k in 1..30 {
            let n = trim_window(&vec![0; k * 16_000]).len();
            assert_eq!(n / 160 + 1, k * 100);
        }
    }

    /// n/160 + 1 mel frames: no result starts a chunk with its last frame, and a cut is small.
    #[test]
    fn no_length_keeps_a_chunk_of_only_padding_or_loses_two_mel_frames() {
        let window = vec![0; 80_000];
        for n in 160..window.len() {
            let got = trim_window(&window[..n]).len();
            assert_ne!((got / 160 + 1) % 100, 1, "{n}");
            assert!(n - got < 320, "{n}");
        }
    }

    #[test]
    fn the_cut_comes_off_the_end() {
        let window: Vec<i16> = (0..16_000u16).map(|i| i as i16).collect();
        assert_eq!(trim_window(&window), &window[..15_840]);
    }

    #[test]
    fn a_capture_is_silent_until_one_frame_rises_over_the_floor() {
        assert!(is_silent(&[]));
        assert!(is_silent(&[100; 16_000]));
        let mut samples = vec![100; 16_000];
        samples[8_000..8_320].fill(2_000);
        assert!(!is_silent(&samples));
    }

    #[test]
    fn the_quiet_at_either_end_goes_and_the_quiet_between_words_stays() {
        let mut samples = vec![0; 48_000];
        samples[16_000..16_320].fill(2_000);
        samples[24_000..24_320].fill(2_000);
        let cut = without_quiet(&samples);
        assert_eq!(cut, &samples[16_000 - KEEP_BEFORE..24_320 + KEEP_AFTER]);
        // Nothing to cut from a clip that is all speech, and no speech to find in one that has none.
        assert_eq!(without_quiet(&samples[16_000..24_320]).len(), 8_320);
        assert_eq!(without_quiet(&[0; 900]).len(), 900);
        assert!(without_quiet(&[]).is_empty());
    }

    #[test]
    fn a_transcript_that_goes_round_is_stuck_and_a_repeated_word_is_not() {
        assert!(is_stuck(&"phir ".repeat(60)));
        assert!(is_stuck(&format!("mail {}", "ek baar phir ".repeat(8))));
        assert!(!is_stuck("no no no, open notepad"));
        assert!(!is_stuck("hello hello hello"));
        assert!(!is_stuck(""));
    }

    #[test]
    fn a_wav_holds_its_samples_after_a_44_byte_header() {
        let w = wav(&[1, -1]);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes([w[24], w[25], w[26], w[27]]), 16_000);
        assert_eq!(u32::from_le_bytes([w[40], w[41], w[42], w[43]]), 4);
        assert_eq!(&w[44..], [1, 0, 255, 255]);
    }

    #[test]
    fn devanagari_is_found_and_latin_is_not() {
        assert!(has_devanagari("Chrome \u{0916}\u{094b}\u{0932}\u{094b}"));
        assert!(!has_devanagari("open notepad 5."));
    }
}
