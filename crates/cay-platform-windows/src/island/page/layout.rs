//! Where everything on a page goes. Pure: text sizes come from [`Measure`], so it is tested without a
//! window. Positions are in 96ths of an inch; the body's are from its own top, before scrolling.

use cay_platform::{Block, Control, ControlId, Dot, End, Field, Page, Row};

use super::super::layout::{Measure, Rc, Style};
use super::super::uia::Role;

const NAV_W: f32 = 220.0;
const NAV_ROW: f32 = 34.0;
const ROW_LEAST: f32 = 48.0;
const PAD_ROW: (f32, f32) = (12.0, 8.0);
const GAP: f32 = 12.0;
const ROW_GAP: f32 = 4.0;
const BUTTON: f32 = 32.0;
const FOOT: f32 = 34.0;
const SWITCH: (f32, f32) = (40.0, 20.0);
const PICK: f32 = 20.0;
/// Between two buttons.
const BETWEEN: f32 = 8.0;
const DOT: f32 = 8.0;
const BAR: f32 = 4.0;

/// A colour by its job; `draw` picks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Text,
    Soft,
}

#[derive(Clone, PartialEq)]
pub enum What {
    Nav {
        id: ControlId,
        label: String,
        on: bool,
    },
    Text {
        text: String,
        style: Style,
        tone: Tone,
    },
    /// A row's card; `id` when all of it can be pressed.
    Card(Option<ControlId>),
    Dot(Dot),
    Bar(f32),
    Switch(bool),
    Pick(bool),
    Button(Control),
    FieldBox,
    Keycap(String),
}

#[derive(Clone, PartialEq)]
pub struct Part {
    pub at: Rc,
    pub what: What,
}

/// What a screen reader meets, and with an id what can be pressed, in reading order.
#[derive(Clone, Debug, PartialEq)]
pub struct Spoken {
    pub role: Role,
    pub name: String,
    pub id: Option<ControlId>,
    pub at: Rc,
    /// In the body, so it moves with the scroll.
    pub scrolls: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct Laid {
    /// The groups and the footer, which stay where they are.
    pub fixed: Vec<Part>,
    pub body: Vec<Part>,
    /// The part of the window the body shows in.
    pub view: Rc,
    pub body_height: f32,
    /// With groups, the body is a pane of its own colour from here to the window's corner.
    pub pane: Option<(f32, f32)>,
    /// The box to type in, in the body.
    pub field: Option<Rc>,
    pub spoken: Vec<Spoken>,
}

impl Laid {
    pub fn max_scroll(&self) -> f32 {
        (self.body_height - self.view.h).max(0.0)
    }

    /// A place in the window: the body's part of it after `scroll`.
    pub fn placed(&self, s: &Spoken, scroll: f32) -> Rc {
        if s.scrolls {
            self.shift(s.at, scroll)
        } else {
            s.at
        }
    }

    pub fn shift(&self, at: Rc, scroll: f32) -> Rc {
        Rc {
            x: at.x + self.view.x,
            y: at.y + self.view.y - scroll,
            ..at
        }
    }

    /// What a click at this point presses.
    pub fn hit(&self, x: f32, y: f32, scroll: f32) -> Option<ControlId> {
        let in_body = self.view.holds(x, y);
        self.spoken
            .iter()
            .filter(|s| s.id.is_some() && (in_body || !s.scrolls))
            .find(|s| self.placed(s, scroll).holds(x, y))
            .and_then(|s| s.id)
    }

    /// The next control after `from`, or the one before it, going round.
    pub fn next(&self, from: Option<ControlId>, back: bool) -> Option<ControlId> {
        let ids: Vec<ControlId> = self.spoken.iter().filter_map(|s| s.id).collect();
        let here = from.and_then(|f| ids.iter().position(|i| *i == f));
        let to = match (here, back) {
            (None, false) => 0,
            (None, true) => ids.len().checked_sub(1)?,
            (Some(h), false) => (h + 1) % ids.len(),
            (Some(h), true) => (h + ids.len() - 1) % ids.len(),
        };
        ids.get(to).copied()
    }

    /// The scroll nearest to `scroll` that shows this control whole.
    pub fn reveal(&self, id: ControlId, scroll: f32) -> f32 {
        let found = self.spoken.iter().find(|s| s.id == Some(id) && s.scrolls);
        let to = found.map_or(scroll, |s| {
            let lowest = s.at.y + s.at.h + GAP - self.view.h;
            scroll.max(lowest).min((s.at.y - GAP).max(0.0))
        });
        to.clamp(0.0, self.max_scroll())
    }
}

struct Builder<'a> {
    m: &'a mut dyn Measure,
    out: Laid,
    /// The body's width and how far down it is filled.
    w: f32,
    y: f32,
}

/// Lays a page out in a window of this size.
pub fn lay_out(page: &Page, (w, h): (f32, f32), m: &mut dyn Measure) -> Laid {
    let mut out = Laid::default();
    let nav = !page.nav.is_empty();
    for (i, n) in page.nav.iter().enumerate() {
        let at = Rc {
            x: 8.0,
            y: 8.0 + i as f32 * (NAV_ROW + 2.0),
            w: NAV_W - 16.0,
            h: NAV_ROW,
        };
        out.fixed.push(Part {
            at,
            what: What::Nav {
                id: n.id,
                label: n.label.clone(),
                on: n.primary,
            },
        });
        out.spoken.push(Spoken {
            role: Role::ListItem,
            name: n.label.clone(),
            id: Some(n.id),
            at,
            scrolls: false,
        });
    }
    let (left, pad) = if nav {
        out.pane = Some((NAV_W, 0.0));
        (NAV_W, (20.0, 16.0))
    } else {
        (0.0, (40.0, 24.0))
    };
    let foot = if page.footer.is_empty() {
        0.0
    } else {
        FOOT + 2.0 * pad.1
    };
    out.view = Rc {
        x: left + pad.0,
        y: 0.0,
        w: w - left - 2.0 * pad.0,
        h: h - foot,
    };
    let mut b = Builder {
        m,
        w: out.view.w,
        y: pad.1,
        out,
    };
    let mut last_row = false;
    for (i, block) in page.blocks.iter().enumerate() {
        let row = matches!(block, Block::Row(_));
        if i > 0 {
            b.y += if row && last_row { ROW_GAP } else { GAP };
        }
        last_row = row;
        b.block(block);
    }
    let mut out = b.out;
    out.body_height = b.y + pad.1;
    // The last button is at the right edge; the others go to its left.
    let mut x = w - pad.0;
    let mut spoken = Vec::new();
    for c in page.footer.iter().rev() {
        let bw = m.width(&c.label, style_of(c)) + 34.0;
        x -= bw;
        let at = Rc {
            x,
            y: h - pad.1 - FOOT,
            w: bw,
            h: FOOT,
        };
        out.fixed.push(Part {
            at,
            what: What::Button(c.clone()),
        });
        spoken.push(press(c, at, false));
        x -= 8.0;
    }
    out.spoken.extend(spoken.into_iter().rev());
    out
}

pub fn style_of(c: &Control) -> Style {
    if c.primary {
        Style::Primary
    } else {
        Style::Button
    }
}

fn press(c: &Control, at: Rc, scrolls: bool) -> Spoken {
    Spoken {
        role: Role::Button,
        name: c.label.clone(),
        id: Some(c.id),
        at,
        scrolls,
    }
}

impl Builder<'_> {
    fn part(&mut self, at: Rc, what: What) {
        self.out.body.push(Part { at, what });
    }

    /// Text over the body's whole width, which a screen reader reads by itself.
    fn text(&mut self, text: &str, style: Style, tone: Tone) {
        let at = Rc {
            x: 0.0,
            y: self.y,
            w: self.w,
            h: self.m.height(text, style, self.w),
        };
        self.part(
            at,
            What::Text {
                text: text.into(),
                style,
                tone,
            },
        );
        self.say(Role::Text, text, None, at);
        self.y += at.h;
    }

    fn say(&mut self, role: Role, name: &str, id: Option<ControlId>, at: Rc) {
        self.out.spoken.push(Spoken {
            role,
            name: name.into(),
            id,
            at,
            scrolls: true,
        });
    }

    fn block(&mut self, block: &Block) {
        match block {
            Block::Heading(t) => self.text(t, Style::Heading, Tone::Text),
            Block::Text(t) => self.text(t, Style::Body, Tone::Soft),
            Block::Section(t) => {
                self.y += 4.0;
                self.text(t, Style::Section, Tone::Soft);
            }
            Block::Row(r) => self.row(r),
            Block::Field(f) => self.field(f),
            Block::Keys(keys) => self.keys(keys),
        }
    }

    fn button_width(&mut self, c: &Control) -> f32 {
        self.m.width(&c.label, style_of(c)) + 26.0
    }

    fn row(&mut self, r: &Row) {
        let end = match &r.end {
            End::Nothing => 0.0,
            End::Text(t) => self.m.width(t, Style::Small).min(self.w * 0.4),
            End::Button(c) => self.button_width(c),
            End::Buttons(all) => {
                let widths = all.iter().map(|c| self.button_width(c) + BETWEEN);
                (widths.sum::<f32>() - BETWEEN).max(0.0)
            }
            End::Switch { .. } => SWITCH.0,
            End::Pick { .. } => PICK,
        };
        let lead = if r.dot.is_some() { DOT + GAP } else { 0.0 };
        let beside = if end > 0.0 { end + GAP } else { 0.0 };
        let tw = self.w - 2.0 * PAD_ROW.0 - lead - beside;
        let title = self.m.height(&r.title, Style::Body, tw);
        let detail = if r.detail.is_empty() {
            0.0
        } else {
            2.0 + self.m.height(&r.detail, Style::Small, tw)
        };
        let bar = if r.progress.is_some() { 6.0 + BAR } else { 0.0 };
        let inner = title + detail + bar;
        let h = (inner + 2.0 * PAD_ROW.1).max(ROW_LEAST);
        let card = Rc {
            x: 0.0,
            y: self.y,
            w: self.w,
            h,
        };
        let whole = match r.end {
            End::Switch { id, .. } | End::Pick { id, .. } => Some(id),
            _ => None,
        };
        self.part(card, What::Card(whole));
        let mid = |size: f32| card.y + (h - size) / 2.0;
        if let Some(d) = r.dot {
            let at = Rc {
                x: PAD_ROW.0,
                y: mid(DOT),
                w: DOT,
                h: DOT,
            };
            self.part(at, What::Dot(d));
        }
        let x = PAD_ROW.0 + lead;
        let mut y = mid(inner);
        for (text, style, tone, high) in [
            (&r.title, Style::Body, Tone::Text, title),
            (&r.detail, Style::Small, Tone::Soft, detail - 2.0),
        ] {
            if !text.is_empty() {
                let at = Rc {
                    x,
                    y,
                    w: tw,
                    h: high,
                };
                self.part(
                    at,
                    What::Text {
                        text: text.clone(),
                        style,
                        tone,
                    },
                );
                y += high + 2.0;
            }
        }
        if let Some(p) = r.progress {
            let at = Rc {
                x,
                y: y + 4.0,
                w: tw,
                h: BAR,
            };
            self.part(at, What::Bar(p.clamp(0.0, 1.0)));
        }
        let right = |size: (f32, f32)| Rc {
            x: card.w - PAD_ROW.0 - size.0,
            y: mid(size.1),
            w: size.0,
            h: size.1,
        };
        let mut name = r.title.clone();
        if let Some(p) = r.progress {
            name += &format!(", {:.0}%", p.clamp(0.0, 1.0) * 100.0);
        }
        match &r.end {
            End::Nothing => self.say(Role::Text, &name, None, card),
            End::Text(t) => {
                let at = right((end, 16.0));
                self.part(
                    at,
                    What::Text {
                        text: t.clone(),
                        style: Style::Small,
                        tone: Tone::Soft,
                    },
                );
                self.say(Role::Text, &format!("{name}, {t}"), None, card);
            }
            End::Button(c) => {
                let at = right((end, BUTTON));
                self.part(at, What::Button(c.clone()));
                self.say(Role::Text, &name, None, card);
                self.out.spoken.push(press(c, at, true));
            }
            End::Buttons(all) => {
                self.say(Role::Text, &name, None, card);
                let mut at = right((end, BUTTON));
                for c in all {
                    at.w = self.button_width(c);
                    self.part(at, What::Button(c.clone()));
                    self.out.spoken.push(press(c, at, true));
                    at.x += at.w + BETWEEN;
                }
            }
            End::Switch { id, on } => {
                self.part(right(SWITCH), What::Switch(*on));
                let state = if *on { "on" } else { "off" };
                self.say(Role::Button, &format!("{name}, {state}"), Some(*id), card);
            }
            End::Pick { id, on } => {
                self.part(right((PICK, PICK)), What::Pick(*on));
                let state = if *on { ", picked" } else { "" };
                self.say(Role::ListItem, &format!("{name}{state}"), Some(*id), card);
            }
        }
        if !r.detail.is_empty() {
            self.say(Role::Text, &r.detail, None, card);
        }
        self.y += h;
    }

    fn field(&mut self, f: &Field) {
        self.text(&f.label, Style::Small, Tone::Soft);
        self.y += 4.0;
        let bw = self.button_width(&f.button);
        let at = Rc {
            x: 0.0,
            y: self.y,
            w: self.w - bw - BETWEEN,
            h: BUTTON,
        };
        self.part(at, What::FieldBox);
        self.out.field = Some(at);
        let button = Rc {
            x: self.w - bw,
            w: bw,
            ..at
        };
        self.part(button, What::Button(f.button.clone()));
        self.out.spoken.push(press(&f.button, button, true));
        self.y += BUTTON;
    }

    fn keys(&mut self, keys: &[String]) {
        let widths: Vec<f32> = keys
            .iter()
            .map(|k| self.m.width(k, Style::Title) + 32.0)
            .collect();
        let all = widths.iter().sum::<f32>() + 8.0 * keys.len().saturating_sub(1) as f32;
        let mut x = ((self.w - all) / 2.0).max(0.0);
        self.y += 10.0;
        let row = Rc {
            x,
            y: self.y,
            w: all,
            h: 44.0,
        };
        for (k, w) in keys.iter().zip(widths) {
            self.part(Rc { x, w, ..row }, What::Keycap(k.clone()));
            x += w + 8.0;
        }
        self.say(Role::Text, &keys.join(" + "), None, row);
        self.y += row.h + 10.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every letter is 7 wide and every line 20 high.
    struct Plain;

    impl Measure for Plain {
        fn height(&mut self, text: &str, _: Style, width: f32) -> f32 {
            (self.width(text, Style::Body) / width.max(7.0))
                .ceil()
                .max(1.0)
                * 20.0
        }
        fn width(&mut self, text: &str, _: Style) -> f32 {
            text.chars().count() as f32 * 7.0
        }
        fn caret(&mut self, _: &str, _: usize, _: Style, _: f32) -> (f32, f32, f32) {
            (0.0, 0.0, 0.0)
        }
    }

    fn control(id: u32, label: &str) -> Control {
        Control {
            id: ControlId(id),
            label: label.into(),
            primary: false,
        }
    }

    fn page(rows: u32) -> Page {
        let mut blocks = vec![Block::Heading("Voice".into())];
        blocks.extend((0..rows).map(|i| {
            Block::Row(Row {
                title: format!("Row {i}"),
                detail: "What it does".into(),
                end: End::Switch {
                    id: ControlId(100 + i),
                    on: i == 0,
                },
                ..Row::default()
            })
        }));
        Page {
            nav: vec![control(1, "General"), control(2, "Voice")],
            blocks,
            footer: vec![control(8, "Back"), control(9, "Next")],
            ..Page::default()
        }
    }

    const SIZE: (f32, f32) = (880.0, 568.0);

    #[test]
    fn nothing_overlaps_and_everything_is_inside() {
        let l = lay_out(&page(5), SIZE, &mut Plain);
        let cards: Vec<Rc> = l
            .body
            .iter()
            .filter(|p| matches!(p.what, What::Card(_)))
            .map(|p| p.at)
            .collect();
        assert_eq!(cards.len(), 5);
        for two in cards.windows(2) {
            assert_eq!(two[0].y + two[0].h + ROW_GAP, two[1].y);
        }
        for p in &l.body {
            assert!(p.at.x >= 0.0 && p.at.x + p.at.w <= l.view.w + 0.01);
            assert!(p.at.y + p.at.h <= l.body_height);
        }
        for p in &l.fixed {
            assert!(p.at.x + p.at.w <= SIZE.0 && p.at.y + p.at.h <= SIZE.1);
        }
        assert_eq!(l.max_scroll(), 0.0);
    }

    #[test]
    fn a_click_anywhere_on_a_row_presses_its_switch() {
        let l = lay_out(&page(2), SIZE, &mut Plain);
        let row = l.spoken.iter().find(|s| s.id == Some(ControlId(101)));
        let at = l.placed(row.unwrap(), 0.0);
        assert_eq!(l.hit(at.x + 2.0, at.y + 2.0, 0.0), Some(ControlId(101)));
        assert_eq!(
            l.hit(at.x + at.w - 2.0, at.y + at.h - 2.0, 0.0),
            Some(ControlId(101))
        );
        assert_eq!(l.hit(at.x - 4.0, at.y + 2.0, 0.0), None);
    }

    #[test]
    fn a_row_can_have_two_buttons_beside_its_text() {
        let row = Row {
            title: "word ".repeat(60),
            end: End::Buttons(vec![control(5, "Edit"), control(6, "Delete")]),
            ..Row::default()
        };
        let page = Page {
            blocks: vec![Block::Row(row)],
            ..Page::default()
        };
        let l = lay_out(&page, SIZE, &mut Plain);
        let of = |id| {
            let s = l.spoken.iter().find(|s| s.id == Some(ControlId(id)));
            l.placed(s.unwrap(), 0.0)
        };
        let (edit, delete) = (of(5), of(6));
        assert!(edit.x + edit.w < delete.x);
        assert!(delete.x + delete.w < l.view.x + l.view.w);
        for (id, at) in [(5, edit), (6, delete)] {
            assert_eq!(l.hit(at.x + 1.0, at.y + 1.0, 0.0), Some(ControlId(id)));
        }
        let title = l.body.iter().find(|p| matches!(p.what, What::Text { .. }));
        let title = title.unwrap().at;
        assert!(l.view.x + title.x + title.w < edit.x);
        assert_eq!(l.next(Some(ControlId(5)), false), Some(ControlId(6)));
    }

    #[test]
    fn a_row_scrolled_under_the_footer_cannot_be_pressed() {
        let l = lay_out(&page(20), SIZE, &mut Plain);
        assert!(l.max_scroll() > 0.0);
        let next = l
            .spoken
            .iter()
            .find(|s| s.id == Some(ControlId(9)))
            .unwrap();
        let (x, y) = (next.at.x + 2.0, next.at.y + 2.0);
        for scroll in [0.0, 50.0, l.max_scroll()] {
            assert_eq!(l.hit(x, y, scroll), Some(ControlId(9)));
        }
        // Beside the buttons there is only a row, scrolled out of its view.
        assert_eq!(l.hit(300.0, y, 0.0), None);
    }

    #[test]
    fn tab_goes_round_and_brings_what_it_reaches_into_view() {
        let l = lay_out(&page(20), SIZE, &mut Plain);
        assert_eq!(l.next(None, false), Some(ControlId(1)));
        assert_eq!(l.next(None, true), Some(ControlId(9)));
        assert_eq!(l.next(Some(ControlId(9)), false), Some(ControlId(1)));
        assert_eq!(l.next(Some(ControlId(8)), true), Some(ControlId(119)));
        let last = ControlId(119);
        let scroll = l.reveal(last, 0.0);
        let s = l.spoken.iter().find(|s| s.id == Some(last)).unwrap();
        let at = l.placed(s, scroll);
        assert!(at.y >= l.view.y && at.y + at.h <= l.view.y + l.view.h);
        // And back up to the first; what is in view already moves nothing.
        let first = l.reveal(ControlId(100), scroll);
        assert!(first < scroll);
        assert_eq!(l.reveal(ControlId(101), first), first);
        assert_eq!(
            lay_out(&Page::default(), SIZE, &mut Plain).next(None, true),
            None
        );
    }

    #[test]
    fn a_screen_reader_hears_the_state() {
        let l = lay_out(&page(2), SIZE, &mut Plain);
        let names: Vec<&str> = l.spoken.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Row 0, on") && names.contains(&"Row 1, off"));
    }
}
