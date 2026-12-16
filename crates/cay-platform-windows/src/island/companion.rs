//! The companion: the small face that is always in the island. A mood is a body outline, a pair of eyes
//! and a colour, all as numbers with the same shape, so one mood turns into another by mixing them.

/// Points of a body's outline in a 48 by 40 box: the start, then three for each of six curves. A
/// straight side is a curve too, so every body has the same points and one can turn into another.
const POINTS: usize = 19;
type Body = [(f32, f32); POINTS];

const REST: Body = [
    (10.0, 36.0),
    (6.5, 36.0),
    (5.0, 33.5),
    (5.0, 30.0),
    (5.0, 26.667),
    (5.0, 23.333),
    (5.0, 20.0),
    (5.0, 11.0),
    (12.5, 5.0),
    (24.0, 5.0),
    (35.5, 5.0),
    (43.0, 11.0),
    (43.0, 20.0),
    (43.0, 23.333),
    (43.0, 26.667),
    (43.0, 30.0),
    (43.0, 33.5),
    (41.5, 36.0),
    (38.0, 36.0),
];
const TALL: Body = [
    (11.0, 36.0),
    (7.5, 36.0),
    (6.0, 33.5),
    (6.0, 30.0),
    (6.0, 26.0),
    (6.0, 22.0),
    (6.0, 18.0),
    (6.0, 9.0),
    (13.5, 2.0),
    (24.0, 2.0),
    (34.5, 2.0),
    (42.0, 9.0),
    (42.0, 18.0),
    (42.0, 22.0),
    (42.0, 26.0),
    (42.0, 30.0),
    (42.0, 33.5),
    (40.5, 36.0),
    (37.0, 36.0),
];
const SQUAT: Body = [
    (9.0, 36.0),
    (6.0, 36.0),
    (4.0, 34.0),
    (4.0, 31.0),
    (4.0, 28.0),
    (4.0, 25.0),
    (4.0, 22.0),
    (4.0, 13.0),
    (12.0, 8.0),
    (24.0, 8.0),
    (36.0, 8.0),
    (44.0, 13.0),
    (44.0, 22.0),
    (44.0, 25.0),
    (44.0, 28.0),
    (44.0, 31.0),
    (44.0, 34.0),
    (42.0, 36.0),
    (39.0, 36.0),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Idle,
    Listen,
    Think,
    Work,
    Need,
    Done,
    Type,
    Oops,
}

/// What is drawn of the companion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub body: Body,
    /// The eyes' middle, off their resting place, and their size.
    pub look: (f32, f32),
    pub eye: (f32, f32),
    /// 1 turns the eyes into two happy arcs.
    pub happy: f32,
    /// 1 shows a flat mouth.
    pub mouth: f32,
    /// How open the eyes are; a blink lowers it.
    pub open: f32,
    pub color: [f32; 3],
    /// The glow's opacity behind it.
    pub glow: f32,
}

impl Default for Face {
    fn default() -> Self {
        Mood::Idle.face()
    }
}

const LAGOON: u32 = 0x00DACE;
const AMBER: u32 = 0xE6C14A;
const GREEN: u32 = 0x5BD68A;
const CORAL: u32 = 0xF07A6E;

impl Mood {
    pub fn face(self) -> Face {
        let of = |body, look, eye, color: u32, glow| Face {
            body,
            look,
            eye,
            happy: 0.0,
            mouth: 0.0,
            open: 1.0,
            color: [16, 8, 0].map(|s| ((color >> s) & 0xff) as f32 / 255.0),
            glow,
        };
        match self {
            Mood::Idle => of(REST, (0.0, 0.0), (6.0, 10.0), LAGOON, 0.14),
            Mood::Listen => of(TALL, (1.0, -3.0), (7.0, 12.0), LAGOON, 0.42),
            Mood::Think => of(REST, (-2.5, -1.0), (6.0, 10.0), LAGOON, 0.22),
            Mood::Work => of(SQUAT, (0.0, 0.0), (7.0, 4.0), LAGOON, 0.22),
            Mood::Need => of(TALL, (0.0, -2.0), (7.0, 12.0), AMBER, 0.36),
            Mood::Done => Face {
                happy: 1.0,
                ..of(SQUAT, (0.0, 0.0), (6.0, 6.0), GREEN, 0.32)
            },
            Mood::Type => of(REST, (-3.0, 1.0), (6.0, 10.0), LAGOON, 0.14),
            Mood::Oops => Face {
                mouth: 1.0,
                ..of(REST, (0.0, 0.0), (4.0, 6.0), CORAL, 0.30)
            },
        }
    }
}

impl Face {
    /// Between this face and `to`: the shape at `t` and the colour at `c`, each 0 to 1.
    pub fn mix(&self, to: &Face, t: f32, c: f32) -> Face {
        let at = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let two = |a: (f32, f32), b: (f32, f32)| (at(a.0, b.0, t), at(a.1, b.1, t));
        let mut body = self.body;
        for (p, q) in body.iter_mut().zip(&to.body) {
            *p = two(*p, *q);
        }
        let mut color = self.color;
        for (p, q) in color.iter_mut().zip(&to.color) {
            *p = at(*p, *q, c);
        }
        Face {
            body,
            look: two(self.look, to.look),
            eye: two(self.eye, to.eye),
            happy: at(self.happy, to.happy, t),
            mouth: at(self.mouth, to.mouth, t),
            open: at(self.open, to.open, t),
            color,
            glow: at(self.glow, to.glow, c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixing_starts_at_one_mood_and_ends_at_the_other() {
        let (a, b) = (Mood::Listen.face(), Mood::Done.face());
        assert_eq!(a.mix(&b, 0.0, 0.0), a);
        let end = a.mix(&b, 1.0, 1.0);
        assert!((end.eye.0 - b.eye.0).abs() < 1e-4);
        assert!((end.body[6].0 - b.body[6].0).abs() < 1e-4);
        assert!((end.color[1] - b.color[1]).abs() < 1e-4);
    }

    #[test]
    fn every_body_stays_in_its_box() {
        for body in [REST, TALL, SQUAT] {
            for (x, y) in body {
                assert!((0.0..=48.0).contains(&x) && (0.0..=40.0).contains(&y));
            }
        }
    }
}
