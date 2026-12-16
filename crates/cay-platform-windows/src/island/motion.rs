//! How the island moves: springs for its size and the companion, and short fades for what is in it.
//! Pure and clock-injected. The shape springs and text never scales; a new state retargets the
//! springs that are running and keeps their speed, so nothing jumps.

use std::time::{Duration, Instant};

use super::companion::Face;
use super::layout::{Layout, Side};
use super::waveform::{Pace, SIDE, Waveform};

/// The springs are stepped this often whatever the display's rate, so they feel the same on any.
const STEP: f32 = 1.0 / 240.0;
/// A longer pause between frames, such as an open tray menu, counts as this much.
const LONGEST: f32 = 0.05;
/// A spring this close to its target is there: less than anyone can see.
const NEAR: f32 = 0.1;
/// The companion's box.
pub const BOX: f32 = 30.0;
/// The size the island grows out of, and goes back into, at the screen's top edge.
const GONE: (f32, f32) = (96.0, 0.0);
const GONE_SCALE: f32 = 0.35;

const CONTENT_OUT: Duration = Duration::from_millis(90);
const CONTENT_DELAY: Duration = Duration::from_millis(60);
const CONTENT_IN: Duration = Duration::from_millis(180);
const CONTENT_RISE: f32 = 4.0;
const APPEAR: Duration = Duration::from_millis(120);
const VANISH_HOLD: Duration = Duration::from_millis(280);
const VANISH: Duration = Duration::from_millis(420);
const REDUCED: Duration = Duration::from_millis(120);
const FACE: Duration = Duration::from_millis(160);
const COLOR: Duration = Duration::from_millis(240);
/// Breathing and the shimmer need no more than this. Two ticks of Windows' timer.
const IDLE_FRAME: Duration = Duration::from_millis(30);
const BLINK: [u64; 3] = [70, 40, 110];
const SHIMMER: f32 = 1.2;

/// A spring by how long it seems to take, in seconds, and how far it overshoots; 0 is not at all.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Token(f32, f32);

pub const WAKE: Token = Token(0.35, 0.25);
pub const MORPH: Token = Token(0.5, 0.15);
pub const CARD: Token = Token(0.55, 0.12);
pub const COLLAPSE: Token = Token(0.45, 0.0);
const GO: Token = Token(0.75, 0.0);
const MOVE: Token = Token(0.4, 0.2);

#[derive(Clone, Copy, Debug)]
struct Spring {
    x: f32,
    v: f32,
    to: f32,
    token: Token,
}

impl Spring {
    fn at(x: f32) -> Spring {
        Spring {
            x,
            v: 0.0,
            to: x,
            token: MORPH,
        }
    }

    fn aim(&mut self, to: f32, token: Token) {
        self.to = to;
        self.token = token;
    }

    fn step(&mut self) {
        use std::f32::consts::PI;
        let Token(duration, bounce) = self.token;
        let stiffness = (2.0 * PI / duration).powi(2);
        let damping = 4.0 * PI * (1.0 - bounce) / duration;
        self.v += (-stiffness * (self.x - self.to) - damping * self.v) * STEP;
        self.x += self.v * STEP;
    }

    fn settled(&self) -> bool {
        (self.x - self.to).abs() < NEAR && self.v.abs() < 10.0 * NEAR
    }

    fn snap(&mut self) {
        self.x = self.to;
        self.v = 0.0;
    }
}

fn part(now: Instant, from: Instant, over: Duration) -> f32 {
    (now.saturating_duration_since(from).as_secs_f32() / over.as_secs_f32()).min(1.0)
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// One frame's numbers, in device-independent pixels from the island's own left top corner.
#[derive(Clone, Copy, Debug)]
pub struct Pose {
    pub width: f32,
    pub height: f32,
    /// The whole island's opacity.
    pub opacity: f32,
    /// The companion's box and its size about the middle of that box.
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub face: Face,
    /// What shows now, and how far below its place it still is.
    pub content: f32,
    pub rise: f32,
    /// What showed before, on its way out.
    pub old: f32,
    /// Where the light band of the Thinking island is, 0 to 1 across.
    pub shimmer: Option<f32>,
    /// How tall the waveform's bars are, 0 to 1, from the middle outwards.
    pub wave: [f32; SIDE],
    /// Seconds, for a spinner.
    pub clock: f32,
}

/// When the next frame is wanted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Next {
    /// With the display's next refresh.
    Now,
    /// With the display's first refresh from then on.
    From(Instant),
    At(Instant),
    Never,
}

pub struct Stage {
    w: Spring,
    h: Spring,
    x: Spring,
    y: Spring,
    scale: Spring,
    shown: bool,
    /// When showing or hiding last began.
    turned: Instant,
    began: Instant,
    last: Instant,
    owed: f32,
    from: Face,
    to: Face,
    faced: Instant,
    content: Instant,
    breathes: bool,
    blinks: bool,
    shimmers: bool,
    spins: bool,
    blink: Instant,
    seed: u32,
    reduced: bool,
    on_battery: bool,
    /// How loud the microphone is.
    heard: u16,
    /// Only while the island listens.
    wave: Option<Waveform>,
}

impl Stage {
    pub fn new(now: Instant) -> Stage {
        let face = Face::default();
        Stage {
            w: Spring::at(GONE.0),
            h: Spring::at(GONE.1),
            x: Spring::at((GONE.0 - BOX) / 2.0),
            y: Spring::at(-BOX),
            scale: Spring::at(GONE_SCALE),
            shown: false,
            turned: now.checked_sub(VANISH_HOLD + VANISH).unwrap_or(now),
            began: now,
            last: now,
            owed: 0.0,
            from: face,
            to: face,
            faced: now,
            content: now,
            breathes: false,
            blinks: false,
            shimmers: false,
            spins: false,
            blink: now,
            seed: 0x9E37_79B9,
            reduced: false,
            on_battery: false,
            heard: 0,
            wave: None,
        }
    }

    /// Windows' "Animation effects" is off: every spring becomes a short fade.
    pub fn set_reduced(&mut self, on: bool) {
        self.reduced = on;
    }

    pub fn set_on_battery(&mut self, on: bool) {
        self.on_battery = on;
    }

    /// How loud the microphone is now, as an RMS.
    pub fn hear(&mut self, rms: u16) {
        self.heard = rms;
    }

    fn pace(&self) -> Pace {
        match (self.reduced, self.on_battery) {
            (true, _) => Pace::Reduced,
            (false, true) => Pace::Battery,
            (false, false) => Pace::Mains,
        }
    }

    /// Aims at a laid-out view. `fresh`: its content is another one, so the old fades out.
    pub fn aim(&mut self, l: &Layout, fresh: bool, now: Instant) {
        if !self.shown {
            self.shown = true;
            self.turned = now;
            self.last = now;
            self.content = now;
        } else if fresh {
            self.content = now;
        }
        // Only growth may overshoot.
        let pick = |from: f32, to: f32| if to < from { COLLAPSE } else { l.spring };
        self.w.aim(l.width, pick(self.w.x, l.width));
        self.h.aim(l.height, pick(self.h.x, l.height));
        self.x.aim(companion_x(l), MOVE);
        self.y.aim(l.companion_top, MOVE);
        self.scale.aim(l.scale, MOVE);
        let face = l.mood.face();
        if face != self.to {
            self.from = self.face(now);
            self.to = face;
            self.faced = now;
        }
        self.breathes = l.breathes;
        if !l.waves {
            self.wave = None;
        } else if self.wave.is_none() {
            self.wave = Some(Waveform::new(now));
        }
        self.shimmers = l.shimmers;
        self.spins = l.spins;
        if l.blinks && !self.blinks {
            self.blink = now + self.next_blink();
        }
        self.blinks = l.blinks;
        if self.reduced {
            self.snap();
        }
    }

    /// Goes back into the top edge.
    pub fn leave(&mut self, now: Instant) {
        if !self.shown {
            return;
        }
        self.shown = false;
        self.turned = now;
        self.content = now;
        self.w.aim(GONE.0, GO);
        self.h.aim(GONE.1, GO);
        self.x.aim((GONE.0 - BOX) / 2.0, GO);
        self.y.aim(-BOX, GO);
        self.scale.aim(GONE_SCALE, GO);
        (self.breathes, self.blinks, self.shimmers, self.spins) = (false, false, false, false);
        self.wave = None;
    }

    /// Gone at once, with nothing left to draw.
    pub fn vanish(&mut self, now: Instant) {
        self.leave(now);
        self.snap();
        self.turned = now.checked_sub(self.gone_after()).unwrap_or(now);
    }

    fn snap(&mut self) {
        for s in self.springs() {
            s.snap();
        }
    }

    fn springs(&mut self) -> [&mut Spring; 5] {
        [
            &mut self.w,
            &mut self.h,
            &mut self.x,
            &mut self.y,
            &mut self.scale,
        ]
    }

    /// Moves everything on to `now`.
    pub fn step(&mut self, now: Instant) {
        let passed = now.saturating_duration_since(self.last).as_secs_f32();
        self.last = now;
        self.owed += passed.min(LONGEST);
        while self.owed >= STEP {
            self.owed -= STEP;
            for s in self.springs() {
                s.step();
            }
        }
        if self.springs().iter().all(|s| s.settled()) {
            self.snap();
        }
        let pace = self.pace();
        if let Some(w) = &mut self.wave {
            w.step(self.heard, pace, now);
        }
        if self.blinks && now >= self.blink + blink_length() {
            self.blink = now + self.next_blink();
        }
    }

    fn moving(&self) -> bool {
        [&self.w, &self.h, &self.x, &self.y, &self.scale]
            .iter()
            .any(|s| !s.settled())
    }

    /// Whether the island has gone and its window can too.
    pub fn gone(&self, now: Instant) -> bool {
        !self.shown && now >= self.turned + self.gone_after()
    }

    fn gone_after(&self) -> Duration {
        if self.reduced {
            REDUCED
        } else {
            VANISH_HOLD + VANISH
        }
    }

    /// Whether what shows can be read in full: it has faded in and the shape has room for it. A card
    /// counts as seen only from here.
    pub fn readable(&self, now: Instant) -> bool {
        self.shown
            && self.content_in(now) >= 1.0
            && self.w.x >= self.w.to - 1.0
            && self.h.x >= self.h.to - 1.0
    }

    /// Whether what showed before has faded out.
    pub fn old_gone(&self, now: Instant) -> bool {
        now >= self.content + CONTENT_OUT
    }

    pub fn next(&self, now: Instant) -> Next {
        if !self.shown {
            return if self.gone(now) {
                Next::Never
            } else {
                Next::Now
            };
        }
        let settling = (!self.reduced && self.moving())
            || self.content_in(now) < 1.0
            || now < self.faced + COLOR
            || now < self.turned + APPEAR
            || !self.old_gone(now);
        if settling {
            return Next::Now;
        }
        if let Some(w) = &self.wave {
            return w.next(self.pace(), now);
        }
        if self.reduced {
            return Next::Never;
        }
        if self.blinks {
            return if now >= self.blink {
                Next::Now
            } else {
                Next::At(self.blink)
            };
        }
        if self.breathes || self.shimmers || self.spins {
            return Next::At(now + IDLE_FRAME);
        }
        Next::Never
    }

    fn content_in(&self, now: Instant) -> f32 {
        if self.reduced {
            return part(now, self.content, REDUCED);
        }
        part(now, self.content + CONTENT_DELAY, CONTENT_IN)
    }

    fn face(&self, now: Instant) -> Face {
        self.from.mix(
            &self.to,
            ease_out(part(now, self.faced, FACE)),
            ease_out(part(now, self.faced, COLOR)),
        )
    }

    pub fn pose(&self, now: Instant) -> Pose {
        let opacity = if self.shown {
            part(now, self.turned, APPEAR)
        } else if self.reduced {
            1.0 - part(now, self.turned, REDUCED)
        } else {
            let t = part(now, self.turned + VANISH_HOLD, VANISH);
            1.0 - t * t
        };
        let old = 1.0 - ease_out(part(now, self.content, CONTENT_OUT));
        let content = if self.shown {
            ease_out(self.content_in(now))
        } else {
            0.0
        };
        let clock = now.saturating_duration_since(self.began).as_secs_f32();
        let mut scale = self.scale.x;
        if self.breathes && !self.reduced {
            let ms = clock * 1000.0;
            scale *= 1.0 + 0.05 * (ms / 180.0).sin() * (0.6 + 0.4 * (ms / 530.0).sin());
        }
        let mut face = self.face(now);
        if self.blinks && !self.reduced {
            face.open = lid(now.saturating_duration_since(self.blink));
        }
        Pose {
            width: self.w.x.max(0.0),
            height: self.h.x.max(0.0),
            opacity,
            x: self.x.x,
            y: self.y.x,
            scale,
            face,
            content,
            rise: if self.reduced {
                0.0
            } else {
                CONTENT_RISE * (1.0 - content)
            },
            old,
            shimmer: (self.shimmers && !self.reduced).then(|| (clock / SHIMMER).fract()),
            wave: self.wave.as_ref().map_or([0.0; SIDE], Waveform::bars),
            clock,
        }
    }

    /// 4 to 7 seconds, never the same beat.
    fn next_blink(&mut self) -> Duration {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        Duration::from_millis(4000 + u64::from(self.seed >> 16) % 3000)
    }
}

fn blink_length() -> Duration {
    Duration::from_millis(BLINK.iter().sum())
}

/// How open the eyes are this long into a blink.
fn lid(into: Duration) -> f32 {
    let [close, hold, open] = BLINK.map(|ms| ms as f32);
    let ms = into.as_secs_f32() * 1000.0;
    let shut = if ms < close {
        ms / close
    } else if ms < close + hold {
        1.0
    } else {
        (1.0 - (ms - close - hold) / open).max(0.0)
    };
    1.0 - 0.9 * shut
}

/// Centred when alone, at the left while it does what you asked, at the right when it talks to you.
fn companion_x(l: &Layout) -> f32 {
    match l.side {
        Side::Center => (l.width - BOX) / 2.0,
        Side::Left => 12.0 + BOX * (l.scale - 1.0) / 2.0,
        Side::Right { inset } => l.width - BOX - inset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(16);

    fn size(width: f32, height: f32) -> Layout {
        Layout {
            width,
            height,
            ..Layout::default()
        }
    }

    /// Runs `ms` of frames and returns the tallest the island was.
    fn run(s: &mut Stage, now: &mut Instant, ms: u64) -> f32 {
        let end = *now + Duration::from_millis(ms);
        let mut top: f32 = 0.0;
        while *now < end {
            *now += FRAME;
            s.step(*now);
            top = top.max(s.pose(*now).height);
        }
        top
    }

    #[test]
    fn it_grows_out_of_the_edge_settles_on_its_size_and_then_asks_for_no_frames() {
        let mut now = Instant::now();
        let mut s = Stage::new(now);
        assert!(s.gone(now));
        s.aim(&size(360.0, 196.0), true, now);
        assert!(s.pose(now).height < 1.0);
        assert!(!s.readable(now));
        let top = run(&mut s, &mut now, 1500);
        assert_eq!(
            (s.pose(now).width, s.pose(now).height),
            (360.0, 196.0),
            "exactly on the target"
        );
        assert!(top <= 196.0 * 1.02, "overshoot {top}");
        assert!(s.readable(now));
        assert_eq!(s.next(now), Next::Never);
    }

    #[test]
    fn a_shrink_never_goes_past_its_target() {
        let mut now = Instant::now();
        let mut s = Stage::new(now);
        s.aim(&size(360.0, 300.0), true, now);
        run(&mut s, &mut now, 1500);
        s.aim(&size(220.0, 44.0), true, now);
        for _ in 0..120 {
            now += FRAME;
            s.step(now);
            assert!(s.pose(now).height >= 43.9, "{}", s.pose(now).height);
        }
    }

    #[test]
    fn a_new_state_mid_move_keeps_the_speed() {
        let mut now = Instant::now();
        let mut s = Stage::new(now);
        s.aim(&size(360.0, 300.0), true, now);
        run(&mut s, &mut now, 120);
        let (before, speed) = (s.h.x, s.h.v);
        assert!(speed > 0.0);
        s.aim(&size(360.0, 200.0), true, now);
        assert_eq!((s.h.x, s.h.v), (before, speed));
    }

    #[test]
    fn a_card_counts_as_read_only_once_it_has_faded_in_at_full_size() {
        let mut now = Instant::now();
        let mut s = Stage::new(now);
        s.aim(&size(360.0, 196.0), true, now);
        for _ in 0..100 {
            now += FRAME;
            s.step(now);
            if s.readable(now) {
                let p = s.pose(now);
                assert!(p.content >= 1.0 && p.height >= 195.0 && p.width >= 359.0);
                return;
            }
        }
        panic!("never readable");
    }

    #[test]
    fn leaving_fades_shrinks_and_ends() {
        let mut now = Instant::now();
        let mut s = Stage::new(now);
        s.aim(&size(360.0, 196.0), true, now);
        run(&mut s, &mut now, 1500);
        s.leave(now);
        assert_eq!(s.next(now), Next::Now);
        assert!(!s.readable(now));
        run(&mut s, &mut now, 900);
        assert!(s.gone(now));
        assert!(s.pose(now).opacity <= 0.0);
        assert_eq!(s.next(now), Next::Never);
        // And it comes back.
        s.aim(&size(200.0, 76.0), true, now);
        assert!(!s.gone(now));
    }

    #[test]
    fn with_reduced_motion_the_size_is_there_at_once_and_nothing_loops() {
        let mut now = Instant::now();
        let mut s = Stage::new(now);
        s.set_reduced(true);
        let mut l = size(380.0, 88.0);
        l.breathes = true;
        l.shimmers = true;
        s.aim(&l, true, now);
        assert_eq!(s.pose(now).height, 88.0);
        now += Duration::from_millis(300);
        s.step(now);
        assert!(s.readable(now));
        assert_eq!(s.pose(now).scale, l.scale);
        assert_eq!(s.pose(now).shimmer, None);
        assert_eq!(s.next(now), Next::Never);
    }

    /// An island that has listened to a voice for a second and a half.
    fn listening(now: &mut Instant) -> (Stage, Layout) {
        let mut s = Stage::new(*now);
        let l = Layout {
            breathes: true,
            waves: true,
            ..size(200.0, 76.0)
        };
        s.aim(&l, true, *now);
        s.hear(3000);
        run(&mut s, now, 1500);
        (s, l)
    }

    #[test]
    fn while_it_listens_the_bars_move_and_each_power_source_has_its_rate() {
        let mut now = Instant::now();
        let (mut s, l) = listening(&mut now);
        assert!(s.pose(now).wave[0] > 0.5, "{:?}", s.pose(now).wave);
        assert!(matches!(s.next(now), Next::From(at) if at <= now + FRAME * 2));
        s.set_on_battery(true);
        assert!(matches!(s.next(now), Next::At(at) if at >= now + FRAME));
        let Next::At(battery) = s.next(now) else {
            panic!();
        };
        s.set_reduced(true);
        s.aim(&l, false, now);
        assert!(matches!(s.next(now), Next::At(at) if at >= now + (battery - now) * 2));
        s.set_on_battery(false);
        assert!(matches!(s.next(now), Next::At(at) if at >= now + (battery - now) * 2));
        assert!(s.pose(now).wave[0] > 0.5, "reduced, it still follows");
    }

    #[test]
    fn once_listening_ends_the_waveform_asks_for_nothing() {
        for reduced in [false, true] {
            let mut now = Instant::now();
            let (mut s, _) = listening(&mut now);
            s.set_reduced(reduced);
            s.aim(&size(340.0, 44.0), true, now);
            assert_eq!(s.pose(now).wave, [0.0; SIDE]);
            run(&mut s, &mut now, 1500);
            assert_eq!(s.next(now), Next::Never);

            let (mut s, _) = listening(&mut now);
            s.set_reduced(reduced);
            s.leave(now);
            run(&mut s, &mut now, 1500);
            assert_eq!(s.next(now), Next::Never);
        }
    }

    #[test]
    fn listening_again_starts_from_bars_at_rest() {
        let mut now = Instant::now();
        let (mut s, l) = listening(&mut now);
        s.leave(now);
        run(&mut s, &mut now, 1500);
        s.aim(&l, true, now);
        assert_eq!(s.pose(now).wave, [0.0; SIDE]);
    }

    #[test]
    fn a_resting_companion_blinks_now_and_then_and_sleeps_between() {
        let mut now = Instant::now();
        let mut s = Stage::new(now);
        let mut l = size(340.0, 44.0);
        l.blinks = true;
        s.aim(&l, true, now);
        run(&mut s, &mut now, 1500);
        let Next::At(when) = s.next(now) else {
            panic!("{:?}", s.next(now));
        };
        assert!(when > now + Duration::from_secs(2));
        now = when + Duration::from_millis(80);
        s.step(now);
        assert!(s.pose(now).face.open < 0.2, "shut");
        now = when + blink_length() + FRAME;
        s.step(now);
        assert!(matches!(s.next(now), Next::At(_)));
        assert_eq!(s.pose(now).face.open, 1.0);
    }
}
