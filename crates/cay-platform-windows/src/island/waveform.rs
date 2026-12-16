//! The listening island's waveform: 12 bars, alike on both sides of the middle. The middle ones follow
//! the microphone and each further out follows the one before it, so a voice runs outwards. Pure and
//! clock-injected but for [`on_battery`], and it reads one number, never audio.

use std::time::{Duration, Instant};

use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use super::layout::{Item, Kind, Rc};
use super::motion::Next;

/// The bars on one side of the middle.
pub const SIDE: usize = 6;

/// The quietest sound that moves a bar and the one that fills it, in decibels under full scale: a
/// quiet room, and a voice close to the microphone (est.).
const QUIET: f32 = -50.0;
const LOUD: f32 = -16.0;
/// A bar goes up faster than it comes down, so each syllable shows and nothing flickers (est.).
const RISE: f32 = 0.03;
const FALL: f32 = 0.14;
/// How far each bar is behind the one nearer the middle (est.).
const LAG: f32 = 0.035;
/// How tall each may get, from the middle out.
const TALL: [f32; SIDE] = [1.0, 0.88, 0.74, 0.6, 0.46, 0.34];

/// The bars are stepped this often whatever the frame rate, so they move the same at any.
const STEP: f32 = 1.0 / 240.0;
/// A longer pause between frames counts as this much.
const LONGEST: f32 = 0.1;

/// 60 frames a second, on whatever refresh of the display comes next.
const MAINS: Duration = Duration::from_nanos(1_000_000_000 / 60);
/// About 30 and 15: two and four ticks of Windows' timer, which is all that runs between frames.
const BATTERY: Duration = Duration::from_millis(30);
const REDUCED: Duration = Duration::from_millis(62);

const WIDTH: f32 = 3.0;
const PITCH: f32 = 6.0;
/// The tallest bar beside a lone companion, and in the row over what is being said.
const BESIDE: f32 = 36.0;
const IN_ROW: f32 = 16.0;
/// From the middle of a listening companion to the first bar at its side.
const CLEAR: f32 = 34.0;
/// The width of all 12 in a row.
pub const ROW_W: f32 = (2 * SIDE - 1) as f32 * PITCH + WIDTH;

/// How often the bars are drawn again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Mains,
    Battery,
    Reduced,
}

/// Whether the PC runs on its battery; a PC that can't say is taken to be plugged in.
pub fn on_battery() -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    // SAFETY: `s` is valid for writing.
    (unsafe { GetSystemPowerStatus(&mut s) }) != 0 && s.ACLineStatus == 0
}

/// How loud an RMS is, 0 to 1, as ears judge it.
fn loudness(rms: u16) -> f32 {
    let db = 20.0 * (f32::from(rms.max(1)) / 32768.0).log10();
    ((db - QUIET) / (LOUD - QUIET)).clamp(0.0, 1.0)
}

pub struct Waveform {
    bars: [f32; SIDE],
    last: Instant,
    owed: f32,
    due: Instant,
}

impl Waveform {
    pub fn new(now: Instant) -> Waveform {
        Waveform {
            bars: [0.0; SIDE],
            last: now,
            owed: 0.0,
            due: now,
        }
    }

    /// Moves the bars on to `now` with the microphone this loud.
    pub fn step(&mut self, rms: u16, pace: Pace, now: Instant) {
        let passed = now.saturating_duration_since(self.last).as_secs_f32();
        self.last = now;
        self.owed += passed.min(LONGEST);
        let to = loudness(rms);
        while self.owed >= STEP {
            self.owed -= STEP;
            for i in (1..SIDE).rev() {
                self.bars[i] += (self.bars[i - 1] - self.bars[i]) * (STEP / LAG);
            }
            let over = if to > self.bars[0] { RISE } else { FALL };
            self.bars[0] += (to - self.bars[0]) * (STEP / over);
        }
        // From when it was due, not from now: a display whose rate is no multiple of 60 still shows
        // 60 a second. Frames drawn for something else in between change nothing.
        if pace == Pace::Mains && now >= self.due {
            self.due = (self.due + MAINS).max(now);
        }
    }

    pub fn next(&self, pace: Pace, now: Instant) -> Next {
        match pace {
            Pace::Mains => Next::From(self.due),
            Pace::Battery => Next::At(now + BATTERY),
            Pace::Reduced => Next::At(now + REDUCED),
        }
    }

    /// How tall each bar is, 0 to 1, from the middle outwards.
    pub fn bars(&self) -> [f32; SIDE] {
        std::array::from_fn(|i| self.bars[i] * TALL[i])
    }
}

/// A bar within its place: in the middle of it, and at rest a dot.
pub fn bar(at: &Rc, tall: f32) -> Rc {
    let h = at.w + (at.h - at.w) * tall.clamp(0.0, 1.0);
    Rc {
        y: at.y + (at.h - h) / 2.0,
        h,
        ..*at
    }
}

fn item(x: f32, y: f32, h: f32, from_middle: usize) -> Item {
    Item {
        at: Rc {
            x: x - WIDTH / 2.0,
            y: y - h / 2.0,
            w: WIDTH,
            h,
        },
        kind: Kind::Bar(from_middle),
    }
}

/// Six bars at each side of a companion whose middle is at `x`, `y`.
pub fn around(x: f32, y: f32) -> Vec<Item> {
    (0..SIDE)
        .flat_map(|i| {
            let off = CLEAR + i as f32 * PITCH;
            [item(x - off, y, BESIDE, i), item(x + off, y, BESIDE, i)]
        })
        .collect()
}

/// All 12 side by side, up to `right`, with their middle at `y`.
pub fn in_row(right: f32, y: f32) -> Vec<Item> {
    let middle = right - ROW_W / 2.0;
    (0..SIDE)
        .flat_map(|i| {
            let off = (i as f32 + 0.5) * PITCH;
            [
                item(middle - off, y, IN_ROW, i),
                item(middle + off, y, IN_ROW, i),
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: u16 = 40;
    const VOICE: u16 = 3000;

    /// `ms` of sound this loud, drawn every `frame`.
    fn run(w: &mut Waveform, now: &mut Instant, rms: u16, ms: u64, frame: Duration) {
        let end = *now + Duration::from_millis(ms);
        while *now < end {
            *now += frame;
            w.step(rms, Pace::Mains, *now);
        }
    }

    #[test]
    fn a_quiet_room_leaves_the_bars_at_rest_and_a_voice_lifts_them() {
        assert_eq!((loudness(0), loudness(ROOM)), (0.0, 0.0));
        assert_eq!(loudness(u16::MAX), 1.0);
        assert!(loudness(300) > 0.1 && loudness(300) < loudness(1000));
        assert!((0.6..1.0).contains(&loudness(VOICE)), "{}", loudness(VOICE));
    }

    #[test]
    fn a_bar_rises_fast_falls_slower_and_never_passes_the_level() {
        let mut now = Instant::now();
        let mut w = Waveform::new(now);
        let ms = Duration::from_millis(1);
        run(&mut w, &mut now, VOICE, 60, ms);
        let up = w.bars()[0] / loudness(VOICE);
        assert!((0.8..1.0).contains(&up), "{up}");
        run(&mut w, &mut now, VOICE, 1000, ms);
        assert!((w.bars()[0] - loudness(VOICE)).abs() < 0.01);
        run(&mut w, &mut now, 0, 60, ms);
        let down = w.bars()[0] / loudness(VOICE);
        assert!((0.5..0.8).contains(&down), "{down}");
        run(&mut w, &mut now, 0, 2000, ms);
        assert!(w.bars().iter().all(|b| *b < 0.01), "{:?}", w.bars());
    }

    #[test]
    fn a_voice_runs_from_the_middle_outwards() {
        let mut now = Instant::now();
        let mut w = Waveform::new(now);
        run(&mut w, &mut now, VOICE, 50, Duration::from_millis(5));
        let b = w.bars();
        assert!(b.windows(2).all(|p| p[0] > p[1]), "{b:?}");
        assert!(b[5] < b[0] / 10.0, "not there yet: {b:?}");
        // Gone again, the sound is still on its way out.
        run(&mut w, &mut now, VOICE, 500, Duration::from_millis(5));
        run(&mut w, &mut now, 0, 120, Duration::from_millis(5));
        let b: Vec<f32> = w.bars().iter().zip(TALL).map(|(b, t)| b / t).collect();
        assert!(b[5] > b[0], "{b:?}");
    }

    #[test]
    fn the_bars_move_the_same_at_every_frame_rate() {
        let at = |frame: u64| {
            let mut now = Instant::now();
            let mut w = Waveform::new(now);
            run(&mut w, &mut now, VOICE, 100, Duration::from_millis(frame));
            run(&mut w, &mut now, 0, 100, Duration::from_millis(frame));
            w.bars()
        };
        for (a, b) in at(5).into_iter().zip(at(50)) {
            assert!((a - b).abs() < 0.03, "{a} {b}");
        }
    }

    #[test]
    fn a_bar_is_a_dot_at_rest_fills_its_place_at_most_and_stays_in_the_middle_of_it() {
        let at = Rc {
            x: 10.0,
            y: 20.0,
            w: 3.0,
            h: 36.0,
        };
        assert_eq!(
            bar(&at, 0.0),
            Rc {
                y: 36.5,
                h: 3.0,
                ..at
            }
        );
        assert_eq!(bar(&at, 1.0), at);
        assert_eq!(bar(&at, 7.0), at);
        assert_eq!(bar(&at, 0.5).h, 19.5);
    }

    #[test]
    fn there_are_twelve_bars_clear_of_the_companion_and_inside_the_island() {
        let beside = around(100.0, 38.0);
        assert_eq!(beside.len(), 12);
        for i in &beside {
            assert!(i.at.x >= 12.0 && i.at.x + i.at.w <= 188.0, "{:?}", i.at);
            assert!(i.at.y >= 12.0 && i.at.y + i.at.h <= 64.0, "{:?}", i.at);
            // The companion is 51 wide while it listens, and breathes 5% more.
            let off = (i.at.x + i.at.w / 2.0 - 100.0).abs();
            assert!(off - i.at.w / 2.0 > 51.0 * 1.05 / 2.0, "{:?}", i.at);
        }
        let mut row = in_row(360.0, 30.0);
        assert_eq!(row.len(), 12);
        row.sort_by(|a, b| a.at.x.total_cmp(&b.at.x));
        assert_eq!(row[0].at.x, 360.0 - ROW_W);
        assert_eq!(row[11].at.x + WIDTH, 360.0);
        assert!(row.windows(2).all(|p| p[1].at.x - p[0].at.x == PITCH));
    }

    /// Frames drawn in 10 s on a display with this rate.
    fn drawn(hertz: u32) -> u32 {
        let start = Instant::now();
        let mut w = Waveform::new(start);
        let (mut due, mut frames) = (start, 0);
        for i in 0..10 * hertz {
            let now = start + Duration::from_secs(1) * i / hertz;
            if now >= due {
                frames += 1;
                w.step(0, Pace::Mains, now);
                let Next::From(at) = w.next(Pace::Mains, now) else {
                    panic!();
                };
                due = at;
            }
        }
        frames
    }

    #[test]
    fn plugged_in_it_draws_60_a_second_on_any_display() {
        for hertz in [60, 75, 120, 144, 165, 240] {
            assert!(
                (595..=601).contains(&drawn(hertz)),
                "{hertz}: {}",
                drawn(hertz)
            );
        }
        // And no more than there are refreshes.
        assert_eq!(drawn(50), 500);
    }

    #[test]
    fn on_battery_and_with_reduced_motion_it_sleeps_between_frames() {
        let now = Instant::now();
        let w = Waveform::new(now);
        // Windows' timer fires with its next tick, 15.6 ms apart.
        let rate = |pace| {
            let Next::At(at) = w.next(pace, now) else {
                panic!();
            };
            let tick = 1.0 / 64.0;
            1.0 / (((at - now).as_secs_f64() / tick).ceil() * tick)
        };
        assert_eq!(rate(Pace::Battery), 32.0);
        assert_eq!(rate(Pace::Reduced), 16.0);
    }
}
