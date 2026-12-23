//! The two ends of the model that are plain arithmetic: the hum a pitch makes, as a spectrum the model
//! shapes into a voice, and the spectrum it gives back, as a waveform.

use std::cell::Cell;
use std::f32::consts::TAU;

use super::VoiceError;
use super::model::Weights;

/// A spectrum's rows: 11 of one kind, then 11 of another (sizes and angles, or both parts of a number).
pub const ROWS: usize = 22;
const BANDS: usize = ROWS / 2;
/// A spectrum's window and the step between two, in samples.
const WINDOW: usize = 20;
const HOP: usize = 5;
/// Samples for one pitch.
const PER_PITCH: usize = 300;
const RATE: f32 = 24_000.0;
/// Below this many Hz there is no voice, only breath.
const VOICED: f32 = 10.0;

pub struct Tone {
    /// How much of each multiple of the pitch is in the hum.
    harmonics: Vec<f32>,
    bias: f32,
    /// `ROWS` windows each, to a spectrum and back.
    forward: Vec<f32>,
    inverse: Vec<f32>,
    envelope: Vec<f32>,
    seed: Cell<u64>,
}

impl Tone {
    pub fn read(all: &Weights) -> Result<Tone, VoiceError> {
        let tone = Tone {
            harmonics: all.floats("onnx::MatMul_6109")?,
            bias: *all
                .floats("m.decoder.generator.m_source.l_linear.bias")?
                .first()
                .ok_or(VoiceError::Model)?,
            forward: all.floats("stft.w_fwd")?,
            inverse: all.floats("stft.w_inv")?,
            envelope: all.floats("stft.w_env")?,
            seed: Cell::new(0x9e37_79b9_7f4a_7c15),
        };
        let whole = tone.forward.len() == ROWS * WINDOW
            && tone.inverse.len() == ROWS * WINDOW
            && tone.envelope.len() == WINDOW;
        whole.then_some(tone).ok_or(VoiceError::Model)
    }

    /// A number from the bell curve.
    fn noise(&self) -> f32 {
        let next = || {
            let mut x = self.seed.get();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.seed.set(x);
            (x >> 40) as f32 / (1u64 << 24) as f32
        };
        let (a, b) = (next().max(1e-7), next());
        (-2.0 * a.ln()).sqrt() * (TAU * b).cos()
    }

    /// The spectrum of the hum of these pitches: sizes, then angles.
    pub fn of(&self, pitch: &[f32]) -> Vec<f32> {
        let long = pitch.len() * PER_PITCH;
        let mut hum = vec![0.0f32; long];
        for (k, weight) in self.harmonics.iter().enumerate() {
            let mut turns = 0.0f64;
            // How far round each pitch is at its middle, kept small so that it stays exact.
            let angles: Vec<f32> = pitch
                .iter()
                .map(|hz| {
                    turns += f64::from(hz * (k + 1) as f32 / RATE).fract();
                    turns as f32 * TAU * PER_PITCH as f32
                })
                .collect();
            for (i, out) in hum.iter_mut().enumerate() {
                let at = ((i as f32 + 0.5) / PER_PITCH as f32 - 0.5).max(0.0);
                let (lo, part) = (at as usize, at.fract());
                let hi = (lo + 1).min(angles.len() - 1);
                let angle = angles[lo] * (1.0 - part) + angles[hi] * part;
                if pitch[i / PER_PITCH] > VOICED {
                    *out += weight * 0.1 * angle.sin();
                }
            }
        }
        // Each harmonic has noise of its own; together they are one noise this much larger.
        let spread = self.harmonics.iter().map(|w| w * w).sum::<f32>().sqrt();
        for (i, out) in hum.iter_mut().enumerate() {
            let voiced = pitch[i / PER_PITCH] > VOICED;
            let amount = if voiced { 0.003 } else { 0.1 / 3.0 };
            *out = (*out + spread * amount * self.noise() + self.bias).tanh();
        }
        let half = WINDOW / 2;
        let at = |i: usize| match i.checked_sub(half) {
            None => hum[half - i],
            Some(i) if i < long => hum[i],
            Some(i) => hum[2 * (long - 1) - i],
        };
        let columns = long / HOP + 1;
        let mut out = vec![0.0; ROWS * columns];
        for c in 0..columns {
            for b in 0..BANDS {
                let part = |r: usize| -> f32 {
                    let window = &self.forward[r * WINDOW..(r + 1) * WINDOW];
                    let pairs = window.iter().enumerate();
                    pairs.map(|(i, w)| w * at(c * HOP + i)).sum()
                };
                let (re, im) = (part(b), part(BANDS + b));
                out[b * columns + c] = re.hypot(im);
                out[(BANDS + b) * columns + c] = im.atan2(re);
            }
        }
        out
    }

    /// The waveform of the model's spectrum.
    pub fn wave(&self, spectrum: &[f32]) -> Vec<f32> {
        let columns = spectrum.len() / ROWS;
        let long = (columns - 1) * HOP + WINDOW;
        let (mut out, mut sum) = (vec![0.0f32; long], vec![0.0f32; long]);
        for c in 0..columns {
            for b in 0..BANDS {
                let x = spectrum[b * columns + c];
                let size = x.max(0.0) + (-x.abs()).exp().ln_1p();
                let angle = spectrum[(BANDS + b) * columns + c].sin();
                let (re, im) = (size * angle.cos(), size * angle.sin());
                for i in 0..WINDOW {
                    out[c * HOP + i] += re * self.inverse[b * WINDOW + i]
                        + im * self.inverse[(BANDS + b) * WINDOW + i];
                }
            }
            for (i, e) in self.envelope.iter().enumerate() {
                sum[c * HOP + i] += e;
            }
        }
        let inside = WINDOW / 2..long - WINDOW / 2;
        let pairs = out[inside.clone()].iter().zip(&sum[inside]);
        pairs.map(|(x, e)| x / e).collect()
    }
}

/// Fades both ends over 5 ms, so that a piece begins and ends without a click.
pub fn fade(wave: &mut [f32]) {
    let n = 120.min(wave.len() / 8);
    let long = wave.len();
    for i in 0..n {
        let level = i as f32 / n as f32;
        wave[i] *= level;
        wave[long - 1 - i] *= level;
    }
}
