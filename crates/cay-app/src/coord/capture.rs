//! The microphone after a press: its own thread opens it, fills a buffer and notices when the speaker
//! has finished, so neither a slow device nor a long capture ever waits on the coordinator or holds it up.

use std::cmp::Ordering;
use std::sync::Arc;
use std::thread;

use cay_core::speech::SAMPLE_RATE;
use cay_platform::{AudioDevice, Meter, MicSource, MicStream, Platform};
use crossbeam_channel::{Receiver, Sender, bounded, select};

/// The most audio one press keeps. Past this the capture ends and what came is decoded.
pub const MAX_SAMPLES: usize = 30 * SAMPLE_RATE;

/// Loudness is judged over frames of this many samples: 20 ms.
const FRAME: usize = SAMPLE_RATE / 50;
/// The first frames, about 240 ms, say how loud the room is.
const NOISE_FRAMES: usize = 12;
/// Speech is this many times the room's noise...
const OVER_NOISE: f64 = 3.0;
/// ...and never under this, the level `is_silent` calls sound.
const MIN_SPEECH_RMS: f64 = 150.0;
/// This many loud frames in a row are speech, about 100 ms, so the click of the hotkey is not.
const SPEECH_FRAMES: usize = 5;
/// The microphone hears the Listen cue, which may start this long, 500 ms, after it opens (est.)...
const CUE_FRAMES: usize = 25;
/// ...so loud frames that begin by then are speech only once there are more of them than the cue and
/// its echo have: 200 ms (est.).
const PAST_CUE_FRAMES: usize = 10;
/// This long quiet after speech, 1 s, ends the capture.
const QUIET_FRAMES: usize = 50;
/// This long quiet after speech, 300 ms, is a pause worth starting work in. It may not be the end.
const PAUSE_FRAMES: usize = 15;
/// How often, in frames, the audio so far goes out while someone speaks: 500 ms.
const SO_FAR_FRAMES: usize = 25;
/// A frame this many times the room's noise may be a soft word, so it is no part of a pause: lower
/// than speech, as a missed word costs more than the time saved (est.).
const OVER_STILL: f64 = 2.0;
const MIN_STILL_RMS: f64 = 100.0;
/// This long with no speech, 6 s, ends it with nothing heard.
const NO_SPEECH_FRAMES: usize = 300;

/// What one press heard. Never in a log: it has no `Debug`. Only in memory, unless the user donates
/// their voice (`crate::donate`).
pub struct Captured {
    pub utt: u64,
    /// `None`: the microphone could not be opened. Empty: nobody spoke.
    pub audio: Option<Vec<i16>>,
    /// Nothing but quiet came after the last [`FromMic::Paused`], so that one had every word.
    pub as_paused: bool,
}

/// What a capture says. Only in memory, and never in a log: it has no `Debug`.
pub enum FromMic {
    /// The speaker goes on; everything heard so far.
    SoFar { utt: u64, samples: Vec<i16> },
    /// The speaker paused and may have finished: everything heard so far.
    Paused { utt: u64, samples: Vec<i16> },
    /// They had not finished.
    Resumed { utt: u64 },
    /// Comes once, last.
    Done(Captured),
}

/// A running capture. Tells its thread whether the audio is wanted; dropped, it counts as not.
pub struct Capture {
    stop: Sender<bool>,
}

impl Capture {
    /// The second press: what was heard arrives on the channel given to [`start`].
    pub fn finish(self) {
        self.finish_now();
    }

    /// The same, keeping it until what was heard arrives.
    pub fn finish_now(&self) {
        let _ = self.stop.try_send(true);
    }
}

/// The microphone to open: one whose name holds `wanted` if any does; otherwise the default, unless
/// the default records what the PC plays (such as Stereo Mix), which would never hear the user.
pub fn pick_mic(devices: &[AudioDevice], wanted: Option<&str>) -> MicSource {
    let mut mics = devices.iter().filter(|d| !d.output && !d.loopback);
    if let Some(wanted) = wanted.map(str::to_lowercase)
        && let Some(d) = mics
            .clone()
            .find(|d| d.name.to_lowercase().contains(&wanted))
    {
        return MicSource::Device(d.id.clone());
    }
    let default_is_loopback = devices
        .iter()
        .any(|d| !d.output && d.loopback && (d.default_for.console || d.default_for.multimedia));
    match mics.next() {
        Some(d) if default_is_loopback => MicSource::Device(d.id.clone()),
        _ => MicSource::Default,
    }
}

/// `None` only if the OS refuses a thread. What was heard arrives on `out`, once, when the capture
/// ends by itself or by [`Capture::finish`]; a capture dropped first sends no [`FromMic::Done`].
pub fn start(
    platform: Arc<Platform>,
    mic: Option<String>,
    utt: u64,
    out: Sender<FromMic>,
) -> Option<Capture> {
    let (stop, stopped) = bounded(1);
    thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            // Echo cancellation stays off: on Windows it can turn other apps' sound down.
            let devices = platform.audio.devices().unwrap_or_default();
            let source = pick_mic(&devices, mic.as_deref());
            let mic = platform.audio.open_mic(false, source).ok();
            let opened = mic.is_some();
            let mut samples = Vec::new();
            let meter = platform.overlay.meter();
            let ended = match mic {
                Some((mic, _)) => gather(mic, &stopped, &mut samples, utt, &out, &meter),
                None => Some(false),
            };
            meter.set(0);
            if let Some(as_paused) = ended {
                let _ = out.send(FromMic::Done(Captured {
                    utt,
                    audio: opened.then_some(samples),
                    as_paused,
                }));
            }
        })
        .ok()?;
    Some(Capture { stop })
}

/// Until the stop or the end of the speech. `None`: the audio isn't wanted; otherwise whether the last
/// pause told on `out` had every word. A lost microphone or a full buffer sends what came; if nobody
/// spoke, `samples` ends empty. `meter` gets how loud each 20 ms is.
fn gather(
    mic: MicStream,
    stop: &Receiver<bool>,
    samples: &mut Vec<i16>,
    utt: u64,
    out: &Sender<FromMic>,
    meter: &Meter,
) -> Option<bool> {
    let mut ear = Endpoint::default();
    let mut told = 0;
    loop {
        select! {
            recv(stop) -> wanted => {
                // A pause that starts in what is left was never told.
                let mut as_paused = ear.paused;
                for frame in mic.frames.try_iter() {
                    push(samples, &frame);
                    ear.hear(&frame);
                    as_paused &= ear.paused;
                }
                return wanted.unwrap_or(false).then_some(as_paused);
            }
            recv(mic.frames) -> frame => {
                let Ok(frame) = frame else {
                    return Some(ear.paused);
                };
                let room = push(samples, &frame);
                let was = ear.paused;
                let heard = ear.hear(&frame);
                meter.set(ear.levels.last().map_or(0, |rms| *rms as u16));
                if ear.paused != was {
                    let _ = out.send(if was {
                        FromMic::Resumed { utt }
                    } else {
                        FromMic::Paused { utt, samples: samples.clone() }
                    });
                }
                if ear.heard && !ear.paused && ear.levels.len() >= told + SO_FAR_FRAMES {
                    told = ear.levels.len();
                    let _ = out.send(FromMic::SoFar { utt, samples: samples.clone() });
                }
                match heard {
                    Some(Heard::Finished) => return Some(ear.paused),
                    Some(Heard::Nothing) => {
                        samples.clear();
                        return Some(false);
                    }
                    None if !room => return Some(ear.paused),
                    None => {}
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

/// How a capture ended by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heard {
    Finished,
    Nothing,
}

/// Notices the end of speech from the loudness of each frame. It counts samples, not the clock, and
/// keeps no audio.
#[derive(Default)]
struct Endpoint {
    /// Sum of squares and count of the frame being filled.
    sum: f64,
    count: usize,
    /// Every whole frame's RMS.
    levels: Vec<f64>,
    /// The quietest the room has been: the median of the noise frames, then lower if it gets lower.
    /// Someone already speaking at the press raises it until their first pause, which is why `heard`
    /// looks back over every level.
    floor: f64,
    heard: bool,
    /// In a pause after speech, with nothing since it began that could be a word.
    paused: bool,
}

impl Endpoint {
    fn hear(&mut self, samples: &[i16]) -> Option<Heard> {
        let mut ended = None;
        for &s in samples {
            self.sum += f64::from(s) * f64::from(s);
            self.count += 1;
            if self.count == FRAME {
                let rms = (self.sum / FRAME as f64).sqrt();
                (self.sum, self.count) = (0.0, 0);
                ended = ended.or(self.frame(rms));
            }
        }
        ended
    }

    fn frame(&mut self, rms: f64) -> Option<Heard> {
        self.levels.push(rms);
        let n = self.levels.len();
        match n.cmp(&NOISE_FRAMES) {
            Ordering::Less => return None,
            Ordering::Equal => {
                let mut first = self.levels.clone();
                first.sort_by(f64::total_cmp);
                self.floor = first[NOISE_FRAMES / 2];
            }
            Ordering::Greater => self.floor = self.floor.min(rms),
        }
        let speech = (self.floor * OVER_NOISE).max(MIN_SPEECH_RMS);
        let loud = |level: &f64| *level >= speech;
        self.heard = self.heard || spoke(&self.levels, loud);
        let quiet = self.levels.iter().rev().take_while(|l| !loud(l)).count();
        let still = (self.floor * OVER_STILL).max(MIN_STILL_RMS);
        self.paused = if self.paused {
            rms < still
        } else {
            let run = self.levels.iter().rev().take_while(|l| **l < still);
            self.heard && run.count() >= PAUSE_FRAMES
        };
        if self.heard && quiet >= QUIET_FRAMES {
            Some(Heard::Finished)
        } else if !self.heard && n >= NO_SPEECH_FRAMES {
            Some(Heard::Nothing)
        } else {
            None
        }
    }
}

/// Whether enough frames in a row are loud to be a word, and not the hotkey's click or Cay's own cue.
fn spoke(levels: &[f64], loud: impl Fn(&f64) -> bool) -> bool {
    let mut run = 0;
    levels.iter().enumerate().any(|(i, level)| {
        run = if loud(level) { run + 1 } else { 0 };
        let began = i + 1 - run;
        run >= if began < CUE_FRAMES {
            PAST_CUE_FRAMES
        } else {
            SPEECH_FRAMES
        }
    })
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

    /// Noise with this RMS, near enough.
    fn noise(rng: &mut u32, rms: f64, secs: f64) -> Vec<i16> {
        let n = (secs * SAMPLE_RATE as f64) as usize;
        (0..n)
            .map(|_| {
                *rng ^= *rng << 13;
                *rng ^= *rng >> 17;
                *rng ^= *rng << 5;
                // Uniform on [-1, 1] has an RMS of 1 / sqrt(3).
                let unit = f64::from(*rng) / f64::from(u32::MAX) * 2.0 - 1.0;
                (unit * rms * 3f64.sqrt()) as i16
            })
            .collect()
    }

    /// Feeds (RMS, seconds) parts in turn, as 10 ms mic frames; returns how it ended and after how much
    /// audio.
    fn listen(parts: &[(f64, f64)]) -> Option<(Heard, f64)> {
        let mut rng = 0x9e37_79b9;
        let mut ear = Endpoint::default();
        let mut fed = 0;
        for &(rms, secs) in parts {
            for frame in noise(&mut rng, rms, secs).chunks(160) {
                fed += frame.len();
                if let Some(h) = ear.hear(frame) {
                    return Some((h, fed as f64 / SAMPLE_RATE as f64));
                }
            }
        }
        None
    }

    fn near(got: f64, want: f64) {
        assert!((got - want).abs() < 0.1, "{got} s, not {want} s");
    }

    /// Every change of `paused` over these parts, with the time in seconds it came at.
    fn pauses(parts: &[(f64, f64)]) -> Vec<(bool, f64)> {
        let mut rng = 0x9e37_79b9;
        let mut ear = Endpoint::default();
        let (mut fed, mut out) = (0, Vec::new());
        for &(rms, secs) in parts {
            for frame in noise(&mut rng, rms, secs).chunks(160) {
                let was = ear.paused;
                fed += frame.len();
                ear.hear(frame);
                if ear.paused != was {
                    out.push((ear.paused, fed as f64 / SAMPLE_RATE as f64));
                }
            }
        }
        out
    }

    #[test]
    fn a_pause_shows_early_and_ends_when_they_go_on() {
        let p = pauses(&[
            (40.0, 0.5),
            (2500.0, 1.0),
            (40.0, 0.6),
            (2500.0, 1.0),
            (40.0, 0.9),
        ]);
        let [(true, a), (false, b), (true, c)] = p[..] else {
            panic!("{p:?}");
        };
        near(a, 1.8);
        near(b, 2.1);
        near(c, 3.4);
    }

    #[test]
    fn a_soft_word_after_a_pause_ends_it_though_it_is_too_quiet_to_be_speech() {
        let p = pauses(&[
            (40.0, 0.5),
            (2500.0, 1.0),
            (40.0, 0.4),
            (130.0, 0.2),
            (40.0, 0.2),
        ]);
        let [(true, a), (false, b)] = p[..] else {
            panic!("{p:?}");
        };
        near(a, 1.8);
        near(b, 1.9);
    }

    #[test]
    fn a_gap_between_words_and_silence_before_any_are_no_pause() {
        let gaps = pauses(&[(40.0, 3.0), (2500.0, 0.5), (40.0, 0.2), (2500.0, 0.5)]);
        assert!(gaps.is_empty(), "{gaps:?}");
    }

    #[test]
    fn quiet_after_speech_stops_about_a_second_later() {
        let (how, at) = listen(&[(40.0, 0.5), (2500.0, 2.0), (40.0, 3.0)]).unwrap();
        assert_eq!(how, Heard::Finished);
        near(at, 3.5);
    }

    #[test]
    fn a_pause_shorter_than_a_second_does_not_stop() {
        let parts = [
            (40.0, 0.5),
            (2500.0, 1.0),
            (40.0, 0.7),
            (2500.0, 1.0),
            (40.0, 3.0),
        ];
        let (how, at) = listen(&parts).unwrap();
        assert_eq!(how, Heard::Finished);
        near(at, 4.2);
    }

    #[test]
    fn no_speech_stops_at_six_seconds_with_nothing_heard() {
        let (how, at) = listen(&[(40.0, 10.0)]).unwrap();
        assert_eq!(how, Heard::Nothing);
        near(at, 6.0);
    }

    #[test]
    fn the_threshold_adapts_to_a_noisy_room() {
        // Over the gate all along: a fan is not speech, and counts as quiet once speech has ended.
        let (how, _) = listen(&[(900.0, 10.0)]).unwrap();
        assert_eq!(how, Heard::Nothing);
        let (how, at) = listen(&[(900.0, 0.5), (6000.0, 2.0), (900.0, 3.0)]).unwrap();
        assert_eq!(how, Heard::Finished);
        near(at, 3.5);
    }

    #[test]
    fn the_gate_is_the_least_speech_can_be() {
        let (how, _) = listen(&[(5.0, 0.5), (100.0, 2.0), (5.0, 6.0)]).unwrap();
        assert_eq!(how, Heard::Nothing);
    }

    #[test]
    fn the_click_of_the_hotkey_is_not_speech() {
        let (how, at) = listen(&[(40.0, 0.1), (5000.0, 0.04), (40.0, 8.0)]).unwrap();
        assert_eq!(how, Heard::Nothing);
        near(at, 6.0);
    }

    #[test]
    fn cays_own_cue_is_not_speech_and_a_word_just_after_it_is() {
        // 120 ms of cue and its echo, however late it is heard.
        for late in [0.0, 0.1, 0.3] {
            let parts = [(40.0, late), (4000.0, 0.16), (40.0, 8.0)];
            let (how, at) = listen(&parts).unwrap();
            assert_eq!(how, Heard::Nothing, "{late}");
            near(at, 6.0);
        }
        let parts = [
            (40.0, 0.06),
            (4000.0, 0.14),
            (40.0, 0.1),
            (2500.0, 0.3),
            (40.0, 3.0),
        ];
        let (how, at) = listen(&parts).unwrap();
        assert_eq!(how, Heard::Finished);
        near(at, 1.6);
    }

    #[test]
    fn the_meter_follows_the_microphone_and_rests_when_it_closes() {
        let (platform, f) = cay_platform::fakes::platform();
        let meter = platform.overlay.meter();
        let (tx, rx) = crossbeam_channel::unbounded();
        let capture = start(Arc::new(platform), None, 1, tx).unwrap();
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let until = |what: &str, done: &dyn Fn() -> bool| {
            while !done() {
                assert!(std::time::Instant::now() < limit, "{what}");
                thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        until("the microphone", &|| f.audio.open_mics() == 1);
        f.audio.state().mic.send([3000; FRAME]);
        until("a voice", &|| meter.get() == 3000);
        f.audio.state().mic.send([0; FRAME]);
        until("quiet", &|| meter.get() == 0);
        f.audio.state().mic.send([3000; FRAME]);
        until("a voice", &|| meter.get() == 3000);
        capture.finish();
        assert!(matches!(rx.recv().unwrap(), FromMic::Done(_)));
        assert_eq!(meter.get(), 0);
        assert_eq!(f.audio.open_mics(), 0);
    }

    #[test]
    fn speech_already_under_way_at_the_press_counts_once_it_pauses() {
        let (how, at) = listen(&[(2500.0, 2.0), (40.0, 3.0)]).unwrap();
        assert_eq!(how, Heard::Finished);
        near(at, 3.0);
    }

    /// `CAY_VOICE_CLIP`: a 16 kHz mono 16-bit WAV with a 44-byte header.
    #[test]
    #[ignore = "needs a real clip"]
    fn a_real_clip_stops_after_it_ends() {
        let bytes = std::fs::read(std::env::var_os("CAY_VOICE_CLIP").unwrap()).unwrap();
        let clip: Vec<i16> = bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        let mut ear = Endpoint::default();
        let silent = vec![0; 2 * SAMPLE_RATE];
        let ended = clip
            .chunks(160)
            .chain(silent.chunks(160))
            .find_map(|f| ear.hear(f));
        assert_eq!(ended, Some(Heard::Finished));
    }

    fn device(name: &str, loopback: bool, default: bool) -> cay_platform::AudioDevice {
        cay_platform::AudioDevice {
            id: cay_platform::DeviceId(name.into()),
            name: name.into(),
            output: false,
            default_for: cay_platform::Roles {
                console: default,
                multimedia: default,
                communications: false,
            },
            loopback,
        }
    }

    #[test]
    fn a_default_that_records_the_pc_is_passed_over_for_a_real_microphone() {
        let d = [
            device("Microphone", false, false),
            device("Stereo Mix", true, true),
        ];
        assert_eq!(
            pick_mic(&d, None),
            MicSource::Device(cay_platform::DeviceId("Microphone".into()))
        );
    }

    #[test]
    fn a_named_microphone_wins_and_an_ordinary_default_stays_the_default() {
        let d = [
            device("Mic A", false, true),
            device("USB Mic B", false, false),
        ];
        assert_eq!(pick_mic(&d, None), MicSource::Default);
        assert_eq!(
            pick_mic(&d, Some("usb")),
            MicSource::Device(cay_platform::DeviceId("USB Mic B".into()))
        );
        assert_eq!(pick_mic(&d, Some("nothing")), MicSource::Default);
    }
}
