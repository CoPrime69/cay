//! The `cay.exe` side of speech: the pipe protocol it speaks with the `cay-stt` worker
//! (docs/protocol-stt.md).

pub mod proto;

/// The audio samples in one 10 ms mel frame of Srota's preprocessor.
const FRAME_SAMPLES: usize = 160;
/// Mel frames in one of its chunks.
const CHUNK_FRAMES: usize = 100;

/// Cuts a window that overruns a whole number of chunks by at most one mel frame back to
/// (100k - 1) x 160 samples. llama.cpp's preprocessor keeps n/160 + 1 mel frames and zero-pads them
/// to whole chunks of 100, so a window of whole seconds would otherwise gain a chunk of padding,
/// which changes some transcripts. Any other window is left alone: cutting it to that length
/// would lose up to a second of what the user said.
pub fn trim_window(samples: &[i16]) -> &[i16] {
    let chunk = CHUNK_FRAMES * FRAME_SAMPLES;
    let k = (samples.len() + FRAME_SAMPLES) / chunk;
    let target = (k * chunk).saturating_sub(FRAME_SAMPLES);
    if k > 0 && samples.len() - target <= FRAME_SAMPLES {
        &samples[..target]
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
            (15_900, 15_840),
            (16_001, 16_001),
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

    #[test]
    fn the_cut_comes_off_the_end() {
        let window: Vec<i16> = (0..16_000u16).map(|i| i as i16).collect();
        assert_eq!(trim_window(&window), &window[..15_840]);
    }
}
