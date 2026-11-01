//! The `cay.exe` side of speech: the pipe protocol it speaks with the `cay-stt` worker
//! (docs/protocol-stt.md).

pub mod proto;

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
    use super::trim_window;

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
}
