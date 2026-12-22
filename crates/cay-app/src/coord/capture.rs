//! The microphone after a press: its own thread opens it, fills a buffer and notices when the speaker
//! has finished, so neither a slow device nor a long capture ever waits on the coordinator or holds it up.

use std::collections::VecDeque;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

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

/// A session judges the room by its last 4 s (est.): people pause that often, and a fan that has come
/// on does not.
const ROOM_FRAMES: usize = 200;
/// What a session keeps from before the first loud frame, 500 ms: a word can start softly.
const LEAD_FRAMES: usize = 25;
/// A session whose microphone goes away opens one again, unless it had worked for less than this.
const WORTH_REOPENING: Duration = Duration::from_secs(2);
/// The PC plays something when its output's peak is over this.
const AUDIBLE: f32 = 0.01;
/// What it plays is over in the room this long after, 300 ms (est.).
const TAIL_FRAMES: usize = 15;
/// How loud it comes back is judged over this many frames, 5 s, and from this many on.
const ECHO_FRAMES: usize = 250;
const ECHO_KNOWN: usize = 15;
/// A voice over it is this many times louder than it usually comes back (est.).
const OVER_ECHO: f64 = 1.5;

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
    /// In a session: someone began to speak, at this time. A press's own time says that otherwise.
    Started { utt: u64, at: Instant },
    /// An utterance is over. Comes last, except in a session.
    Done(Captured),
    /// A session has no microphone any more, or never had one. Comes last, with the utterance it would
    /// have heard next.
    Lost { utt: u64 },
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
/// A `session` goes on after each utterance, whose numbers count up from `utt`, until it is stopped.
pub fn start(
    platform: Arc<Platform>,
    mic: Option<String>,
    utt: u64,
    session: bool,
    out: Sender<FromMic>,
) -> Option<Capture> {
    let (stop, stopped) = bounded(1);
    thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            if session {
                return converse(&platform, mic.as_deref(), utt, &stopped, &out);
            }
            // Echo cancellation stays off: on Windows it can turn other apps' sound down.
            let devices = platform.audio.devices().unwrap_or_default();
            let source = pick_mic(&devices, mic.as_deref());
            let mic = platform.audio.open_mic(false, source).ok();
            let opened = mic.is_some();
            let mut samples = Vec::new();
            let meter = platform.overlay.meter();
            let ended = match mic {
                Some((mic, _)) => gather(&mic, &stopped, &mut samples, utt, &out, &meter),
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

/// A session: one utterance after another, over a microphone that stays open. Silence is never told.
fn converse(
    platform: &Platform,
    wanted: Option<&str>,
    mut utt: u64,
    stop: &Receiver<bool>,
    out: &Sender<FromMic>,
) {
    let meter = platform.overlay.meter();
    let mut ear = Endpoint {
        session: true,
        ..Endpoint::press()
    };
    loop {
        let devices = platform.audio.devices().unwrap_or_default();
        let mic = pick_mic(&devices, wanted);
        let mic = platform.audio.open_mic(false, mic);
        let Ok((mic, _)) = mic else { break };
        let opened = Instant::now();
        // Asked for anew with the microphone: a headset that came or went changes both.
        let playing = platform.audio.output_level();
        let playing = || playing.as_ref().map_or(0.0, |p| p());
        let gone = listen(&mic, &mut ear, &mut utt, stop, out, &meter, &playing);
        meter.set(0);
        if !gone {
            return;
        }
        if opened.elapsed() < WORTH_REOPENING {
            break;
        }
    }
    let _ = out.send(FromMic::Lost { utt });
}

/// Returns whether the microphone went away, and not the user.
fn listen(
    mic: &MicStream,
    ear: &mut Endpoint,
    utt: &mut u64,
    stop: &Receiver<bool>,
    out: &Sender<FromMic>,
    meter: &Meter,
    playing: &dyn Fn() -> f32,
) -> bool {
    let mut samples = Vec::new();
    let mut told = 0;
    // What an utterance had, and whether its last pause had all of it.
    let done = |utt, samples, as_paused| {
        let _ = out.send(FromMic::Done(Captured {
            utt,
            audio: Some(samples),
            as_paused,
        }));
    };
    loop {
        select! {
            recv(stop) -> wanted => {
                if wanted.unwrap_or(false) {
                    let mut as_paused = ear.paused;
                    for frame in mic.frames.try_iter() {
                        push(&mut samples, &frame);
                        ear.hear(&frame);
                        as_paused &= ear.paused;
                    }
                    if !ear.heard {
                        samples.clear();
                    }
                    done(*utt, samples, as_paused);
                }
                return false;
            }
            recv(mic.frames) -> frame => {
                let Ok(frame) = frame else {
                    if ear.heard {
                        done(*utt, samples, ear.paused);
                        *utt += 1;
                    }
                    ear.next();
                    return true;
                };
                ear.playing = playing();
                let room = push(&mut samples, &frame);
                let (spoke, was) = (ear.heard, ear.paused);
                let heard = ear.hear(&frame);
                meter.set(ear.levels.last().map_or(0, |rms| *rms as u16));
                if !ear.heard {
                    let old = ear.levels.len().saturating_sub(ROOM_FRAMES);
                    ear.forget(old);
                    samples.drain(..old * FRAME);
                    continue;
                }
                if !spoke {
                    let lead = ear.began.saturating_sub(LEAD_FRAMES);
                    ear.forget(lead);
                    samples.drain(..lead * FRAME);
                    told = 0;
                    let ago = Duration::from_millis(20) * (ear.levels.len() - ear.began) as u32;
                    let at = Instant::now().checked_sub(ago).unwrap_or_else(Instant::now);
                    let _ = out.send(FromMic::Started { utt: *utt, at });
                }
                if ear.paused != was {
                    let _ = out.send(if was {
                        FromMic::Resumed { utt: *utt }
                    } else {
                        FromMic::Paused { utt: *utt, samples: samples.clone() }
                    });
                }
                if !ear.paused && ear.levels.len() >= told + SO_FAR_FRAMES {
                    told = ear.levels.len();
                    let _ = out.send(FromMic::SoFar { utt: *utt, samples: samples.clone() });
                }
                if heard.is_some() || !room {
                    done(*utt, std::mem::take(&mut samples), ear.paused);
                    *utt += 1;
                    ear.next();
                }
            }
        }
    }
}

/// Until the stop or the end of the speech. `None`: the audio isn't wanted; otherwise whether the last
/// pause told on `out` had every word. A lost microphone or a full buffer sends what came; if nobody
/// spoke, `samples` ends empty. `meter` gets how loud each 20 ms is.
fn gather(
    mic: &MicStream,
    stop: &Receiver<bool>,
    samples: &mut Vec<i16>,
    utt: u64,
    out: &Sender<FromMic>,
    meter: &Meter,
) -> Option<bool> {
    let mut ear = Endpoint::press();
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

/// Notices the end of speech, and in a session its start, from the loudness of each frame. It counts
/// samples, not the clock, and keeps no audio.
#[derive(Default)]
struct Endpoint {
    session: bool,
    /// How many of the first frames may hold Cay's own cue.
    cue: usize,
    /// The peak of what the PC plays now, for a session.
    playing: f32,
    echo: Echo,
    /// Sum of squares and count of the frame being filled.
    sum: f64,
    count: usize,
    /// Every whole frame's RMS.
    levels: Vec<f64>,
    /// The quietest the room has been: the median of the noise frames, then lower if it gets lower.
    /// Someone already speaking at the press raises it until their first pause, which is why `heard`
    /// looks back over every level.
    floor: f64,
    /// `floor` says something about the room.
    settled: bool,
    heard: bool,
    /// The frame the speech began with.
    began: usize,
    /// In a pause after speech, with nothing since it began that could be a word.
    paused: bool,
}

impl Endpoint {
    fn press() -> Endpoint {
        Endpoint {
            cue: CUE_FRAMES,
            ..Endpoint::default()
        }
    }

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

    /// The next utterance of a session, in the room as the last one left it.
    fn next(&mut self) {
        let last = self.levels.len().saturating_sub(ROOM_FRAMES);
        self.floor = quietest(&self.levels[last..]).unwrap_or(self.floor);
        self.levels.clear();
        (self.heard, self.paused, self.cue) = (false, false, 0);
    }

    /// Drops the first `n` frames.
    fn forget(&mut self, n: usize) {
        self.levels.drain(..n);
        self.cue = self.cue.saturating_sub(n);
        self.began = self.began.saturating_sub(n);
    }

    fn frame(&mut self, rms: f64) -> Option<Heard> {
        // What the PC itself plays counts as quiet.
        let covered = self.session && self.echo.covers(rms, self.playing, self.heard);
        let rms = if covered && self.settled {
            rms.min(self.floor)
        } else {
            rms
        };
        self.levels.push(rms);
        let n = self.levels.len();
        if self.settled {
            self.floor = self.floor.min(rms);
            if self.session && n >= ROOM_FRAMES {
                let room = &self.levels[n - ROOM_FRAMES..];
                self.floor = quietest(room).unwrap_or(self.floor);
            }
        } else if n < NOISE_FRAMES {
            return None;
        } else {
            let mut first = self.levels.clone();
            first.sort_by(f64::total_cmp);
            self.floor = first[NOISE_FRAMES / 2];
            self.settled = true;
        }
        let speech = (self.floor * OVER_NOISE).max(MIN_SPEECH_RMS);
        let loud = |level: &f64| *level >= speech;
        if !self.heard
            && let Some(began) = spoke(&self.levels, self.cue, loud)
        {
            (self.heard, self.began) = (true, began);
        }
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
        } else if !self.heard && !self.session && n >= NO_SPEECH_FRAMES {
            Some(Heard::Nothing)
        } else {
            None
        }
    }
}

fn quietest(levels: &[f64]) -> Option<f64> {
    levels.iter().copied().min_by(f64::total_cmp)
}

/// The frame where enough of them in a row are loud to be a word, and not the hotkey's click or Cay's own
/// cue, which may be in the first `cue`.
fn spoke(levels: &[f64], cue: usize, loud: impl Fn(&f64) -> bool) -> Option<usize> {
    let mut run = 0;
    levels.iter().enumerate().find_map(|(i, level)| {
        run = if loud(level) { run + 1 } else { 0 };
        let began = i + 1 - run;
        let enough = if began < cue {
            PAST_CUE_FRAMES
        } else {
            SPEECH_FRAMES
        };
        (run >= enough).then_some(began)
    })
}

/// How loud what the PC plays comes back to the microphone: hardly at all with headphones. It is judged
/// from the frames where nobody was speaking.
#[derive(Default)]
struct Echo {
    /// The output's last peaks: the sound takes a moment to get here and to fade.
    peaks: VecDeque<f32>,
    /// The microphone's level over the peak, the newest last.
    ratios: VecDeque<f64>,
}

impl Echo {
    /// Whether a frame this loud may be only what the PC plays. `heard`: someone is speaking already.
    fn covers(&mut self, rms: f64, peak: f32, heard: bool) -> bool {
        self.peaks.push_back(peak);
        if self.peaks.len() > TAIL_FRAMES {
            self.peaks.pop_front();
        }
        let peak = self.peaks.iter().copied().fold(0.0, f32::max);
        if peak < AUDIBLE {
            return false;
        }
        let peak = f64::from(peak);
        if !heard {
            self.ratios.push_back(rms / peak);
            if self.ratios.len() > ECHO_FRAMES {
                self.ratios.pop_front();
            }
        }
        if self.ratios.len() < ECHO_KNOWN {
            return !heard;
        }
        let mut usual: Vec<f64> = self.ratios.iter().copied().collect();
        usual.sort_by(f64::total_cmp);
        rms <= usual[usual.len() * 17 / 20] * peak * OVER_ECHO
    }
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
        let mut ear = Endpoint::press();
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
        let mut ear = Endpoint::press();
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
        let capture = start(Arc::new(platform), None, 1, false, tx).unwrap();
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

    /// Every utterance a session hears in these parts, each (RMS, how loud the PC plays, seconds): when
    /// its first loud frame came and when it ended.
    fn session(parts: &[(f64, f32, f64)]) -> Vec<(f64, f64)> {
        let mut rng = 0x9e37_79b9;
        let mut ear = Endpoint {
            session: true,
            ..Endpoint::press()
        };
        let secs = |samples: usize| samples as f64 / SAMPLE_RATE as f64;
        let (mut fed, mut began, mut out) = (0, None, Vec::new());
        for &(rms, playing, long) in parts {
            ear.playing = playing;
            for frame in noise(&mut rng, rms, long).chunks(FRAME) {
                fed += frame.len();
                let ended = ear.hear(frame);
                if ear.heard && began.is_none() {
                    let since = ear.levels.len() - ear.began;
                    began = Some(secs(fed) - secs(since * FRAME));
                }
                if !ear.heard {
                    let old = ear.levels.len().saturating_sub(ROOM_FRAMES);
                    ear.forget(old);
                }
                assert_ne!(ended, Some(Heard::Nothing));
                if ended.is_some() {
                    out.push((began.take().unwrap(), secs(fed)));
                    ear.next();
                }
            }
        }
        out
    }

    #[test]
    fn a_session_hears_each_command_and_never_ends_for_silence() {
        let heard = session(&[
            (40.0, 0.0, 9.0),
            (2500.0, 0.0, 1.0),
            (40.0, 0.0, 30.0),
            (2500.0, 0.0, 2.0),
            (40.0, 0.0, 2.0),
        ]);
        let [(a, b), (c, d)] = heard[..] else {
            panic!("{heard:?}");
        };
        near(a, 9.0);
        near(b, 11.0);
        near(c, 40.0);
        near(d, 43.0);
    }

    #[test]
    fn a_fan_that_comes_on_in_a_session_is_one_noise_at_most() {
        let heard = session(&[
            (40.0, 0.0, 3.0),
            (600.0, 0.0, 60.0),
            (6000.0, 0.0, 1.0),
            (600.0, 0.0, 3.0),
        ]);
        assert!(heard.len() <= 2, "{heard:?}");
        let (began, ended) = *heard.last().unwrap();
        near(began, 63.0);
        near(ended, 65.0);
    }

    #[test]
    fn what_the_pc_plays_is_not_speech_and_a_voice_over_it_is() {
        // It comes back at 6000 times its peak, now louder and now softer.
        let mut video = vec![(40.0, 0.0, 1.0)];
        for i in 0..40 {
            let peak = [0.1, 0.3, 0.2, 0.05][i % 4];
            video.push((6000.0 * f64::from(peak), peak, 0.25));
        }
        assert_eq!(session(&video), []);
        video.push((6000.0, 0.2, 1.0));
        video.push((1200.0, 0.2, 2.0));
        let heard = session(&video);
        let [(began, ended)] = heard[..] else {
            panic!("{heard:?}");
        };
        near(began, 11.0);
        near(ended, 13.0);
    }

    #[test]
    fn headphones_leave_the_microphone_to_the_voice() {
        let heard = session(&[(40.0, 0.4, 3.0), (1500.0, 0.4, 1.0), (40.0, 0.4, 2.0)]);
        assert_eq!(heard.len(), 1, "{heard:?}");
    }

    #[test]
    fn a_session_numbers_what_it_hears_and_leaves_the_silence_out() {
        let (platform, f) = cay_platform::fakes::platform();
        let (tx, rx) = crossbeam_channel::unbounded();
        let capture = start(Arc::new(platform), None, 7, true, tx).unwrap();
        let wait = Duration::from_secs(10);
        let limit = Instant::now() + wait;
        while f.audio.open_mics() != 1 {
            assert!(Instant::now() < limit, "the microphone");
            thread::sleep(Duration::from_millis(2));
        }
        let feed = |level: i16, frames: usize| {
            for _ in 0..frames {
                f.audio.state().mic.send([level; FRAME]);
            }
        };
        for utt in [7, 8] {
            feed(10, 300);
            feed(3000, 40);
            feed(10, QUIET_FRAMES);
            let began = rx.recv_timeout(wait).unwrap();
            assert!(matches!(began, FromMic::Started { utt: u, .. } if u == utt));
            let done = loop {
                if let FromMic::Done(c) = rx.recv_timeout(wait).unwrap() {
                    break c;
                }
            };
            assert_eq!((done.utt, done.as_paused), (utt, true));
            let frames = done.audio.unwrap().len() / FRAME;
            assert_eq!(frames, LEAD_FRAMES + 40 + QUIET_FRAMES);
        }
        assert_eq!(f.audio.open_mics(), 1, "one microphone all along");
        drop(capture);
        assert!(rx.recv_timeout(wait).is_err());
        assert_eq!(f.audio.open_mics(), 0);
    }

    /// Cay talks for some 15 s through the real speakers with nobody else speaking. Only levels are kept.
    #[cfg(windows)]
    #[test]
    #[ignore = "talks aloud and opens the real microphone"]
    fn a_real_session_leaves_cays_own_voice_out() {
        let audio = cay_platform_windows::audio::WinAudio::default();
        let audio: &dyn cay_platform::Audio = &audio;
        let devices = audio.devices().unwrap();
        let (mic, _) = audio.open_mic(false, pick_mic(&devices, None)).unwrap();
        let level = audio.output_level().unwrap();
        for _ in 0..50 {
            thread::sleep(Duration::from_millis(20));
            assert!(level() < AUDIBLE, "something is playing");
        }
        let mut ear = Endpoint {
            session: true,
            ..Endpoint::press()
        };
        let lines = [
            "I opened YouTube and found the latest episode.",
            "Which Rahul do you want?",
            "The bill for the last three days is four hundred and twelve rupees.",
        ];
        let (mut began, mut loud, mut played) = (0, Vec::new(), Vec::new());
        let start = Instant::now();
        let mut said = 0;
        while start.elapsed() < Duration::from_secs(17) {
            if said < lines.len() && start.elapsed() > Duration::from_secs(2 + 5 * said as u64) {
                audio.speak(lines[said]);
                said += 1;
            }
            let Ok(frame) = mic.frames.recv_timeout(Duration::from_secs(2)) else {
                panic!("no microphone");
            };
            ear.playing = level();
            let was = ear.heard;
            let rms = {
                let sum: f64 = frame.iter().map(|s| f64::from(*s).powi(2)).sum();
                (sum / frame.len() as f64).sqrt()
            };
            if ear.playing > AUDIBLE {
                loud.push(rms);
                played.push(ear.playing);
            }
            if ear.hear(&frame).is_some() {
                ear.next();
            }
            if ear.heard && !was {
                began += 1;
                println!("taken for speech at {:?}, RMS {rms:.0}", start.elapsed());
            }
        }
        loud.sort_by(f64::total_cmp);
        let at = |p: usize| loud.get(loud.len() * p / 100).copied().unwrap_or(0.0);
        println!(
            "{} frames with sound, microphone RMS median {:.0}, 90th {:.0}, most {:.0}, room {:.0}, peak {:.2}",
            loud.len(),
            at(50),
            at(90),
            loud.last().copied().unwrap_or(0.0),
            ear.floor,
            played.iter().copied().fold(0.0, f32::max),
        );
        assert!(!loud.is_empty(), "nothing played");
        assert_eq!(began, 0);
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
        let mut ear = Endpoint::press();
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
