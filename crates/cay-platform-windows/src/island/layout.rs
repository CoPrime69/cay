//! Where everything on the island goes, in device-independent pixels, for any measure of text. The
//! look lives here and in `draw`; nothing here knows what a control does.

use cay_platform::{Control, ControlId, Icon, Scene, StepState, View};

/// The island's one width.
pub const WIDTH: f32 = 420.0;
/// The height it grows to; past this the body scrolls.
pub const HEIGHT_MAX: f32 = 360.0;
/// The height of a one-line island.
pub const HEIGHT_MIN: f32 = 72.0;

const PAD: f32 = 14.0;
const GAP: f32 = 8.0;
const INNER: f32 = WIDTH - 2.0 * PAD;
const BUTTON_H: f32 = 32.0;
const BUTTON_PAD: f32 = 14.0;
const TILE: f32 = 22.0;
const GLYPH: f32 = 16.0;
const CARD_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Body,
    Small,
    Title,
}

/// How long text is, by whatever draws it.
pub trait Measure {
    /// The height of `text` wrapped at `width`.
    fn height(&mut self, text: &str, style: Style, width: f32) -> f32;
    /// The width of `text` on one line.
    fn width(&mut self, text: &str, style: Style) -> f32;
    /// Where a caret at byte `at` of `text` goes: left, top and height.
    fn caret(&mut self, text: &str, at: usize, style: Style, width: f32) -> (f32, f32, f32);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rc {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rc {
    fn holds(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// One thing to draw.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Text {
        at: Rc,
        text: String,
        style: Style,
        dim: bool,
    },
    Icon {
        at: Rc,
        icon: Icon,
    },
    Button {
        at: Rc,
        id: ControlId,
        label: String,
        primary: bool,
    },
    /// A numbered option: a row that is itself a control.
    Option {
        at: Rc,
        id: ControlId,
        label: String,
    },
    Bars {
        at: Rc,
    },
    Tick {
        at: Rc,
    },
    Spinner {
        at: Rc,
    },
    Dot {
        at: Rc,
    },
    Caret {
        at: Rc,
    },
}

/// A laid-out frame. `header` and `footer` stay put; `body` scrolls inside its view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub height: f32,
    pub header: Vec<Item>,
    pub body: Vec<Item>,
    pub footer: Vec<Item>,
    pub body_top: f32,
    pub body_view: f32,
    pub body_content: f32,
    /// Keep the newest text in view: a live transcript and the text field.
    pub follow_end: bool,
}

impl Layout {
    /// The furthest the body can scroll.
    pub fn max_scroll(&self) -> f32 {
        (self.body_content - self.body_view).max(0.0)
    }

    /// Whether the whole body has been in view once it is scrolled to `scroll`.
    pub fn at_end(&self, scroll: f32) -> bool {
        scroll >= self.max_scroll() - 0.5
    }

    /// The control at a point, with the body scrolled to `scroll`.
    pub fn hit(&self, x: f32, y: f32, scroll: f32) -> Option<ControlId> {
        let fixed = self
            .header
            .iter()
            .chain(&self.footer)
            .find_map(|i| hit(i, x, y));
        if fixed.is_some() {
            return fixed;
        }
        if y < self.body_top || y >= self.body_top + self.body_view {
            return None;
        }
        let inside = y - self.body_top + scroll;
        self.body.iter().find_map(|i| hit(i, x, inside))
    }
}

fn hit(item: &Item, x: f32, y: f32) -> Option<ControlId> {
    match item {
        Item::Button { at, id, .. } | Item::Option { at, id, .. } if at.holds(x, y) => Some(*id),
        _ => None,
    }
}

/// Stacks items down a column; `y` is the next free line.
struct Column<'a> {
    m: &'a mut dyn Measure,
    items: Vec<Item>,
    y: f32,
}

impl Column<'_> {
    fn text(&mut self, text: &str, style: Style, dim: bool) {
        self.text_at(PAD, INNER, text, style, dim);
        self.y += GAP;
    }

    /// Text in a part of the column, moving `y` past it without the gap.
    fn text_at(&mut self, x: f32, w: f32, text: &str, style: Style, dim: bool) {
        let h = self.m.height(text, style, w);
        self.items.push(Item::Text {
            at: Rc { x, y: self.y, w, h },
            text: text.to_string(),
            style,
            dim,
        });
        self.y += h;
    }

    /// A row of buttons at the right edge.
    fn buttons(&mut self, buttons: &[&Control]) {
        let mut right = WIDTH - PAD;
        for b in buttons.iter().rev() {
            let w = (self.m.width(&b.label, Style::Body) + 2.0 * BUTTON_PAD).min(INNER);
            right -= w;
            self.items.push(Item::Button {
                at: Rc {
                    x: right,
                    y: self.y,
                    w,
                    h: BUTTON_H,
                },
                id: b.id,
                label: b.label.clone(),
                primary: b.primary,
            });
            right -= GAP;
        }
        self.y += BUTTON_H + GAP;
    }

    /// A leading glyph or tile with text beside it, which may wrap.
    fn glyph_line(&mut self, glyph: Item, side: f32, text: &str, style: Style, dim: bool) {
        let top = self.y;
        self.items.push(glyph);
        self.text_at(PAD + side + GAP, INNER - side - GAP, text, style, dim);
        self.y = self.y.max(top + side) + GAP;
    }

    fn glyph_at(&self, side: f32) -> Rc {
        Rc {
            x: PAD,
            y: self.y,
            w: side,
            h: side,
        }
    }

    fn card_head(&mut self, number: Option<u8>, icon: &Icon, title: &str) {
        let at = self.glyph_at(TILE);
        let shown = match number {
            Some(n) => format!("{n}. {title}"),
            None => title.to_string(),
        };
        self.glyph_line(
            Item::Icon {
                at,
                icon: icon.clone(),
            },
            TILE,
            &shown,
            Style::Title,
            false,
        );
    }

    fn options(&mut self, options: &[Control]) {
        for (i, o) in options.iter().enumerate() {
            let label = format!("{}. {}", i + 1, o.label);
            let h = self.m.height(&label, Style::Body, INNER - 2.0 * GAP) + GAP;
            self.items.push(Item::Option {
                at: Rc {
                    x: PAD,
                    y: self.y,
                    w: INNER,
                    h,
                },
                id: o.id,
                label,
            });
            self.y += h + GAP / 2.0;
        }
    }
}

/// The three parts of a view before they are put together.
#[derive(Default)]
struct Parts {
    header: Vec<Item>,
    header_h: f32,
    body: Vec<Item>,
    body_h: f32,
    footer: Vec<Item>,
    footer_h: f32,
    follow_end: bool,
}

/// Runs `f` on an empty column and returns its items and height, without the trailing gap.
fn column(m: &mut dyn Measure, f: impl FnOnce(&mut Column)) -> (Vec<Item>, f32) {
    let mut c = Column {
        m,
        items: Vec::new(),
        y: 0.0,
    };
    f(&mut c);
    let h = if c.items.is_empty() {
        0.0
    } else {
        (c.y - GAP).max(0.0)
    };
    (c.items, h)
}

pub fn layout(scene: &Scene, m: &mut dyn Measure) -> Layout {
    let mut p = Parts::default();
    match &scene.view {
        View::Empty => {}
        View::Listening {
            session,
            transcript,
        } => {
            (p.header, p.header_h) = column(m, |c| {
                let at = c.glyph_at(GLYPH);
                let label = if *session { "session" } else { "" };
                c.glyph_line(Item::Bars { at }, GLYPH, label, Style::Small, true);
            });
            (p.body, p.body_h) = column(m, |c| {
                if !transcript.is_empty() {
                    c.text(transcript, Style::Body, false);
                }
            });
            p.follow_end = true;
        }
        View::Typing {
            text,
            caret,
            placeholder,
            send,
        } => {
            (p.body, p.body_h) = column(m, |c| {
                let shown = if text.is_empty() { placeholder } else { text };
                let (x, y, h) = c.m.caret(text, *caret, Style::Body, INNER);
                c.items.push(Item::Caret {
                    at: Rc {
                        x: PAD + x,
                        y,
                        w: 1.0,
                        h,
                    },
                });
                c.text(shown, Style::Body, text.is_empty());
            });
            (p.footer, p.footer_h) = column(m, |c| c.buttons(&[send]));
            p.follow_end = true;
        }
        View::Thinking { transcript } => {
            (p.body, p.body_h) = column(m, |c| c.text(transcript, Style::Body, true));
        }
        View::Cards {
            header,
            cards,
            note,
            reply_line,
        } => {
            if let [only] = cards.as_slice() {
                (p.header, p.header_h) = column(m, |c| {
                    c.card_head(only.number, &only.icon, &only.title);
                });
                (p.body, p.body_h) = column(m, |c| {
                    if !only.body.is_empty() {
                        c.text(&only.body, Style::Body, false);
                    }
                    c.options(&only.options);
                    c.y += GAP / 2.0;
                });
                (p.footer, p.footer_h) = column(m, |c| {
                    footer_lines(c, note, reply_line);
                    c.buttons(&only.buttons.iter().collect::<Vec<_>>());
                });
            } else {
                (p.header, p.header_h) = column(m, |c| {
                    if let Some(h) = header {
                        c.text(h, Style::Small, true);
                    }
                });
                (p.body, p.body_h) = column(m, |c| {
                    for card in cards {
                        c.card_head(card.number, &card.icon, &card.title);
                        if !card.body.is_empty() {
                            c.text(&card.body, Style::Body, false);
                        }
                        c.options(&card.options);
                        c.buttons(&card.buttons.iter().collect::<Vec<_>>());
                        c.y += CARD_GAP;
                    }
                });
                (p.footer, p.footer_h) = column(m, |c| footer_lines(c, note, reply_line));
            }
        }
        View::Progress { title, steps, stop } => {
            (p.header, p.header_h) = column(m, |c| c.text(title, Style::Title, false));
            (p.body, p.body_h) = column(m, |c| {
                for s in steps {
                    let at = c.glyph_at(GLYPH);
                    let (glyph, dim) = match s.state {
                        StepState::Done => (Item::Tick { at }, false),
                        StepState::Running => (Item::Spinner { at }, false),
                        StepState::Todo => (Item::Dot { at }, true),
                    };
                    c.glyph_line(glyph, GLYPH, &s.line, Style::Body, dim);
                }
            });
            (p.footer, p.footer_h) = column(m, |c| c.buttons(&[stop]));
        }
        View::Done {
            line,
            receipt,
            undo,
        } => {
            (p.body, p.body_h) = column(m, |c| {
                let at = c.glyph_at(GLYPH);
                c.glyph_line(Item::Tick { at }, GLYPH, line, Style::Body, false);
                if let Some(r) = receipt {
                    c.text(r, Style::Small, true);
                }
            });
            (p.footer, p.footer_h) = column(m, |c| {
                if let Some(u) = undo {
                    c.buttons(&[u]);
                }
            });
        }
        View::Error { line } => {
            (p.body, p.body_h) = column(m, |c| {
                let at = c.glyph_at(GLYPH);
                c.glyph_line(Item::Dot { at }, GLYPH, line, Style::Body, false);
            });
        }
    }
    assemble(p)
}

fn footer_lines(c: &mut Column, note: &Option<String>, reply_line: &Option<String>) {
    if let Some(n) = note {
        c.text(n, Style::Small, true);
    }
    if let Some(r) = reply_line {
        c.text(r, Style::Body, false);
    }
}

/// Puts the parts together: the body gets what the header and footer leave, up to the maximum.
fn assemble(p: Parts) -> Layout {
    let gaps =
        f32::from(u8::from(p.header_h > 0.0)) * GAP + f32::from(u8::from(p.footer_h > 0.0)) * GAP;
    let fixed = 2.0 * PAD + p.header_h + p.footer_h + gaps;
    let body_view = p.body_h.min(HEIGHT_MAX - fixed).max(0.0);
    let height = (fixed + body_view).clamp(HEIGHT_MIN, HEIGHT_MAX);
    let body_top = PAD + p.header_h + if p.header_h > 0.0 { GAP } else { 0.0 };
    let footer_top = height - PAD - p.footer_h;
    let shift = |items: Vec<Item>, by: f32| -> Vec<Item> {
        items
            .into_iter()
            .map(|mut i| {
                let (Item::Text { at, .. }
                | Item::Icon { at, .. }
                | Item::Button { at, .. }
                | Item::Option { at, .. }
                | Item::Bars { at }
                | Item::Tick { at }
                | Item::Spinner { at }
                | Item::Dot { at }
                | Item::Caret { at }) = &mut i;
                at.y += by;
                i
            })
            .collect()
    };
    Layout {
        height,
        header: shift(p.header, PAD),
        body: p.body,
        footer: shift(p.footer, footer_top),
        body_top,
        body_view,
        body_content: p.body_h,
        follow_end: p.follow_end,
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::{CardView, StepView};

    use super::*;

    /// 8 px a character, 20 px a line, wrapping at the width.
    struct Fixed;

    impl Measure for Fixed {
        fn height(&mut self, text: &str, _: Style, width: f32) -> f32 {
            let per_line = (width / 8.0).floor().max(1.0) as usize;
            20.0 * text.chars().count().div_ceil(per_line).max(1) as f32
        }
        fn width(&mut self, text: &str, _: Style) -> f32 {
            8.0 * text.chars().count() as f32
        }
        fn caret(&mut self, text: &str, at: usize, _: Style, width: f32) -> (f32, f32, f32) {
            let per_line = (width / 8.0).floor().max(1.0) as usize;
            let n = text[..at].chars().count();
            (
                8.0 * (n % per_line) as f32,
                20.0 * (n / per_line) as f32,
                20.0,
            )
        }
    }

    fn of(view: View) -> Layout {
        layout(&Scene { version: 1, view }, &mut Fixed)
    }

    fn button(id: u32, label: &str, primary: bool) -> Control {
        Control {
            id: ControlId(id),
            label: label.into(),
            primary,
        }
    }

    fn send_card(body: &str) -> CardView {
        CardView {
            title: "WhatsApp → Mom".into(),
            body: body.into(),
            buttons: vec![button(17, "Cancel", false), button(16, "Send it", true)],
            ..CardView::default()
        }
    }

    fn cards(cards: Vec<CardView>) -> View {
        View::Cards {
            header: None,
            cards,
            note: None,
            reply_line: None,
        }
    }

    fn typing(text: &str) -> View {
        View::Typing {
            text: text.into(),
            caret: text.len(),
            placeholder: "Type".into(),
            send: button(1, "Send", true),
        }
    }

    #[test]
    fn a_short_island_is_the_minimum_height() {
        assert_eq!(of(View::Error { line: "x".into() }).height, HEIGHT_MIN);
    }

    #[test]
    fn the_height_grows_with_the_text() {
        let short = of(typing(&"a".repeat(10))).height;
        let long = of(typing(&"a".repeat(400))).height;
        assert!(long > short, "{long} {short}");
        assert!(long < HEIGHT_MAX);
    }

    #[test]
    fn past_the_maximum_the_height_stops_and_the_body_scrolls() {
        let l = of(cards(vec![send_card(&"a".repeat(20_000))]));
        assert_eq!(l.height, HEIGHT_MAX);
        assert!(l.body_content > l.body_view);
        assert!(l.body_view > 0.0);
        assert!(!l.at_end(0.0));
        assert!(l.at_end(l.max_scroll()));
    }

    #[test]
    fn a_body_that_fits_is_at_its_end_at_once() {
        let l = of(cards(vec![send_card("on my way")]));
        assert!(l.at_end(0.0));
    }

    #[test]
    fn buttons_stay_put_while_the_body_scrolls() {
        let l = of(cards(vec![send_card(&"a".repeat(20_000))]));
        let Some(Item::Button { at, id, .. }) = l
            .footer
            .iter()
            .find(|i| matches!(i, Item::Button { primary: true, .. }))
        else {
            panic!("the primary button is in the footer");
        };
        assert_eq!(*id, ControlId(16));
        for scroll in [0.0, l.max_scroll()] {
            assert_eq!(l.hit(at.x + 1.0, at.y + 1.0, scroll), Some(ControlId(16)));
        }
    }

    #[test]
    fn a_click_outside_any_control_hits_nothing() {
        let l = of(cards(vec![send_card("on my way")]));
        assert_eq!(l.hit(1.0, 1.0, 0.0), None);
    }

    #[test]
    fn several_cards_scroll_together_with_their_own_buttons() {
        let mut second = send_card(&"b".repeat(3000));
        second.number = Some(2);
        second.buttons = vec![button(33, "Cancel", false), button(32, "Send it", true)];
        let mut first = send_card(&"a".repeat(3000));
        first.number = Some(1);
        let l = of(View::Cards {
            header: Some("2 waiting".into()),
            cards: vec![first, second],
            note: None,
            reply_line: None,
        });
        assert_eq!(l.height, HEIGHT_MAX);
        let Some(Item::Button { at, .. }) = l.body.iter().find(|i| {
            matches!(
                i,
                Item::Button {
                    id: ControlId(32),
                    ..
                }
            )
        }) else {
            panic!("the second card's button is in the body");
        };
        let y = at.y + 1.0 - l.max_scroll() + l.body_top;
        assert_eq!(l.hit(at.x + 1.0, y, l.max_scroll()), Some(ControlId(32)));
        // Scrolled away, it cannot be pressed through what shows in its place.
        assert_eq!(l.hit(at.x + 1.0, at.y + 1.0 + l.body_top, 0.0), None);
    }

    #[test]
    fn the_text_field_and_a_live_transcript_follow_the_end() {
        assert!(of(typing("x")).follow_end);
        assert!(
            of(View::Listening {
                session: false,
                transcript: "x".into()
            })
            .follow_end
        );
        assert!(!of(cards(vec![send_card("x")])).follow_end);
    }

    #[test]
    fn the_text_field_has_a_caret_and_a_send_control() {
        let l = of(typing("abc"));
        assert!(l.body.iter().any(|i| matches!(i, Item::Caret { .. })));
        assert!(l.footer.iter().any(|i| matches!(
            i,
            Item::Button {
                id: ControlId(1),
                ..
            }
        )));
    }

    #[test]
    fn every_view_fits_the_width_and_the_height_limits() {
        let views = vec![
            View::Listening {
                session: true,
                transcript: "a ".repeat(500),
            },
            typing(&"a".repeat(500)),
            View::Thinking {
                transcript: "a".repeat(500),
            },
            cards(vec![send_card(&"a".repeat(500))]),
            View::Progress {
                title: "t".into(),
                steps: vec![StepView {
                    line: "a".repeat(500),
                    state: StepState::Running,
                }],
                stop: button(2, "Stop", false),
            },
            View::Done {
                line: "a".repeat(500),
                receipt: Some("r".into()),
                undo: Some(button(3, "Undo", true)),
            },
            View::Error {
                line: "a".repeat(500),
            },
        ];
        for v in views {
            let name = format!("{v:?}");
            let l = of(v);
            assert!(
                (HEIGHT_MIN..=HEIGHT_MAX).contains(&l.height),
                "{name} {}",
                l.height
            );
            assert!(!(l.header.is_empty() && l.body.is_empty()), "{name}");
            for i in l.header.iter().chain(&l.body).chain(&l.footer) {
                let (Item::Text { at, .. }
                | Item::Icon { at, .. }
                | Item::Button { at, .. }
                | Item::Option { at, .. }
                | Item::Bars { at }
                | Item::Tick { at }
                | Item::Spinner { at }
                | Item::Dot { at }
                | Item::Caret { at }) = i;
                assert!(at.x >= 0.0 && at.x + at.w <= WIDTH + 0.01, "{name} {at:?}");
            }
        }
    }
}
