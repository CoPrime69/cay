//! Cay's own voice: a line of text in, speech out, one sentence at a time so that the first is heard while
//! the next is made. The voices are the ones Kitten TTS 2 ships; how they speak is set here.

mod hindi;
mod model;
pub mod serve;
mod tone;
mod words;

use std::path::Path;

use thiserror::Error;

use self::model::{Delivery, FRAME, MAX_IDS, Model, STYLE, TIMBRE};
use self::words::{Language, Words};
use crate::proto::voice::RATE;

/// The files the voice needs.
pub use self::model::MODEL;
pub const ENGLISH_VOICES: &str = "voices_en.npz";
pub const HINDI_VOICES: &str = "voices_hi.npz";
pub const DICTIONARY: &str = "cmu_misaki_us.json";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VoiceError {
    #[error("a voice file could not be read")]
    Read,
    #[error("a voice file is not the one Cay knows")]
    Model,
    #[error("the voice model did not run")]
    Run,
}

/// What a line is about, which is how it is said.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Plain,
    /// Something is done.
    Happy,
    /// Something went wrong.
    Soft,
}

/// One way of speaking: whose habits are mixed in and how much, the middle pitch in Hz, how far the pitch
/// moves, how fast, how loud. Tuned by ear.
struct Manner {
    like: Speaker,
    share: f32,
    pitch: f32,
    range: f32,
    speed: f32,
    louder: f32,
}

const PLAIN: Manner = Manner {
    like: Speaker::Danny,
    share: 0.0,
    pitch: 195.0,
    range: 1.1,
    speed: 1.0,
    louder: 0.0,
};
const HAPPY: Manner = Manner {
    like: Speaker::Danny,
    share: 0.65,
    pitch: 222.0,
    range: 1.15,
    speed: 1.03,
    louder: 0.4,
};
const SOFT: Manner = Manner {
    like: Speaker::Grace,
    share: 0.6,
    pitch: 180.0,
    range: 0.95,
    speed: 0.93,
    louder: -0.4,
};
const ASKING: Manner = Manner {
    like: Speaker::Danny,
    share: 0.4,
    pitch: 208.0,
    range: 1.15,
    speed: 1.0,
    louder: 0.1,
};

/// How far a question's last word rises, in semitones, over this many pitches (12.5 ms each).
const RISE: f32 = 4.0;
const RISE_OVER: usize = 28;
/// The pitch below which there is no voice, and the highest the model was trained on, in Hz.
const VOICED: f32 = 50.0;
const HIGHEST: f32 = 430.0;
/// The silence after a sentence.
const PAUSE: usize = RATE as usize * 12 / 100;

#[derive(Clone, Copy)]
enum Speaker {
    /// Says English lines.
    Iris,
    /// Says Hindi and Hinglish lines.
    Ananya,
    /// Never heard: only their liveliness and their calm are mixed in.
    Danny,
    Grace,
}

/// One speaker's styles, by the length of what they say.
struct Styles(Vec<f32>);

impl Styles {
    /// Reads one array out of a numpy archive, which stores them whole. The file's hash was checked.
    fn read(archive: &[u8], name: &str) -> Result<Styles, VoiceError> {
        const START: &[u8] = b"\x93NUMPY\x01\x00";
        let find = |from: usize, what: &[u8]| {
            let rest = archive.get(from..)?;
            let at = rest.windows(what.len()).position(|w| w == what)?;
            Some(from + at + what.len())
        };
        let numbers = || {
            let entry = find(0, format!("{name}.npy").as_bytes())?;
            let header = find(entry, START)?;
            let long = u16::from_le_bytes(archive.get(header..header + 2)?.try_into().ok()?);
            let from = header + 2 + usize::from(long);
            archive.get(from..from + MAX_IDS * STYLE * 4)
        };
        let (numbers, _) = numbers().ok_or(VoiceError::Model)?.as_chunks::<4>();
        Ok(Styles(
            numbers.iter().map(|b| f32::from_le_bytes(*b)).collect(),
        ))
    }

    fn of(&self, ids: usize) -> &[f32] {
        let row = ids.clamp(1, MAX_IDS) - 1;
        &self.0[row * STYLE..(row + 1) * STYLE]
    }
}

pub struct Voice {
    model: Model,
    words: Words,
    iris: Styles,
    ananya: Styles,
    danny: Styles,
    grace: Styles,
}

fn read(dir: &Path, file: &str) -> Result<Vec<u8>, VoiceError> {
    std::fs::read(dir.join(file)).map_err(|_| VoiceError::Read)
}

impl Voice {
    /// Loads the voice from the folder that holds its files.
    pub fn load(dir: &Path, threads: usize) -> Result<Voice, VoiceError> {
        let english = read(dir, ENGLISH_VOICES)?;
        let hindi = read(dir, HINDI_VOICES)?;
        Ok(Voice {
            words: Words::new(&read(dir, DICTIONARY)?)?,
            iris: Styles::read(&english, "iris")?,
            danny: Styles::read(&english, "danny")?,
            grace: Styles::read(&english, "grace")?,
            ananya: Styles::read(&hindi, "ananya")?,
            model: Model::load(dir, threads)?,
        })
    }

    /// Says `text`, a sentence at a time; `heard` gets each one and says whether to go on. While one is
    /// made it is asked again now and then, with no sound.
    pub fn say(
        &mut self,
        text: &str,
        mood: Mood,
        heard: &mut dyn FnMut(&[i16]) -> bool,
    ) -> Result<(), VoiceError> {
        let (language, sentences) = self.words.sounds(text);
        let who = match language {
            Language::English => Speaker::Iris,
            Language::Hindi => Speaker::Ananya,
        };
        for sounds in sentences {
            let Some(mut wave) = self.sentence(&sounds, who, mood, &mut || heard(&[]))? else {
                break;
            };
            if !sounds.ends_with(',') {
                wave.resize(wave.len() + PAUSE, 0);
            }
            if !heard(&wave) {
                break;
            }
        }
        Ok(())
    }

    fn styles(&self, who: Speaker) -> &Styles {
        match who {
            Speaker::Iris => &self.iris,
            Speaker::Ananya => &self.ananya,
            Speaker::Danny => &self.danny,
            Speaker::Grace => &self.grace,
        }
    }

    fn sentence(
        &mut self,
        sounds: &str,
        who: Speaker,
        mood: Mood,
        wanted: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<i16>>, VoiceError> {
        let asks = sounds.ends_with('?');
        let manner = match mood {
            Mood::Soft => SOFT,
            _ if asks => ASKING,
            Mood::Plain => PLAIN,
            Mood::Happy => HAPPY,
        };
        let ids = words::ids(sounds);
        let mut style = self.styles(who).of(ids.len()).to_vec();
        let like = self.styles(manner.like).of(ids.len());
        for (own, other) in style.iter_mut().zip(like).skip(TIMBRE) {
            *own += manner.share * (other - *own);
        }
        let mut d = self.model.deliver(&ids, &style, manner.speed)?;
        set_pitch(&mut d.pitch, &manner, asks);
        d.loudness.iter_mut().for_each(|l| *l += manner.louder);
        let Some(mut wave) = self.model.sound(&d, &style, wanted)? else {
            return Ok(None);
        };
        wave.truncate(spoken(&d));
        tone::fade(&mut wave);
        // Ananya's recordings are about twice as loud as Iris's.
        let gain = match who {
            Speaker::Ananya => 0.9,
            _ => 1.7,
        };
        let level = |x: f32| (x * gain).clamp(-0.98, 0.98) * f32::from(i16::MAX);
        Ok(Some(wave.into_iter().map(|x| level(x) as i16).collect()))
    }
}

/// Samples up to the silence of the end mark.
fn spoken(d: &Delivery) -> usize {
    let all: usize = d.frames.iter().sum();
    let end = d.frames.last().map_or(0, |n| n.saturating_sub(1));
    (all - end) * FRAME
}

/// Moves the pitch to the manner's own middle and range, and lifts the end of a question.
fn set_pitch(pitch: &mut [f32], manner: &Manner, asks: bool) {
    let mut voiced: Vec<f32> = pitch.iter().copied().filter(|f| *f > VOICED).collect();
    if voiced.is_empty() {
        return;
    }
    voiced.sort_by(f32::total_cmp);
    let middle = voiced[voiced.len() / 2];
    let last = pitch.iter().rposition(|f| *f > VOICED).unwrap_or(0);
    for (i, f) in pitch.iter_mut().enumerate() {
        if *f > VOICED {
            let mut semitones = (12.0 * (*f / middle).log2() * manner.range).clamp(-9.0, 10.0);
            if asks {
                let risen = (i + RISE_OVER).saturating_sub(last) as f32 / RISE_OVER as f32;
                semitones += RISE * risen.min(1.0).powf(1.5);
            }
            *f = manner.pitch * (semitones / 12.0).exp2();
        }
        *f = f.clamp(0.0, HIGHEST);
    }
}
