//! Where everything on the island goes, in device-independent pixels, for any measure of text. The
//! look lives here, in `draw` and in `motion`; nothing here knows what a control does.

mod error;
mod ring;

use cay_platform::{
    CardView, Control, ControlId, Icon, Scene, StepState, StepView, TaskView, Trouble, View,
};

use super::companion::Mood;
use super::motion::{BOX, CARD, COLLAPSE, MORPH, Token, WAKE};
use super::waveform;

pub use self::ring::Seen;

/// The widest the island gets, while it listens.
pub const WIDTH_MAX: f32 = 380.0;
/// The height it grows to; past this the body scrolls.
pub const HEIGHT_MAX: f32 = 360.0;
/// The height of a one-line island, and of the top row of a taller one.
pub const ROW: f32 = 44.0;

const CARD_W: f32 = 360.0;
/// From the island's edge to text.
const PAD: f32 = 20.0;
/// From the last content to the bottom edge.
const BOTTOM: f32 = 12.0;
const CARD_TOP: f32 = 14.0;
const GAP: f32 = 10.0;
/// Where text starts beside a companion at the left, and what one at the right takes.
const AFTER_LEFT: f32 = 52.0;
const BESIDE_RIGHT: f32 = 54.0;
const INSET_RIGHT: f32 = 12.0;
const LINE: f32 = 20.0;
const TITLE_LINE: f32 = 22.0;
const BUTTON_H: f32 = 36.0;
const BUTTON_PAD: f32 = 16.0;
const BUTTON_GAP: f32 = 8.0;
const TILE: f32 = 20.0;
const GLYPH: f32 = 16.0;
const PANEL_PAD: (f32, f32) = (14.0, 12.0);
const OPTION_H: f32 = 36.0;
const KEY: f32 = 20.0;
const HINT_GAP: f32 = 12.0;
const SEND: f32 = 28.0;
/// The line that says what is off normal, and how far it reaches into the space under the rest.
pub const TROUBLE_H: f32 = 22.0;
const TROUBLE_UP: f32 = 4.0;
/// The least room for the words that say what it means.
const WHY_W: f32 = 280.0;
const WHY_LEFT: f32 = 16.0;
const WHY_PAD: f32 = 26.0;

const HEARD_LEFT: f32 = 76.0;
const HEARD_TOP: f32 = 22.0;
const HEARD_LABEL: f32 = 15.0;
const HEARD_LINE: f32 = 24.0;
const HEARD_LINES: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Body,
    /// What the top row says.
    Lead,
    Small,
    Title,
    /// What you are saying.
    Heard,
    /// The small capitals over it.
    Label,
    Button,
    /// The button that answers a card.
    Primary,
    /// The name of a page in an ordinary window.
    Heading,
    /// The small line over a group of its rows.
    Section,
}

/// What a colour is for; `draw` picks the colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ink {
    #[default]
    Text,
    Soft,
    Meta,
    Faint,
    Accent,
    Ask,
    Good,
    Bad,
}

/// Where the companion stands in the top row.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Side {
    #[default]
    Center,
    Left,
    Right {
        inset: f32,
    },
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
    pub fn holds(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// One thing to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub at: Rc,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Text {
        text: String,
        style: Style,
        ink: Ink,
        /// One line that ends in "…" where it runs out of room.
        one_line: bool,
    },
    Icon(Icon),
    /// The raised surface behind a card's text.
    Panel,
    /// The line between the top row and a card.
    Rule,
    Button {
        id: ControlId,
        label: String,
        primary: bool,
    },
    /// How Cay is doing: a dot and a few words.
    Status {
        id: ControlId,
        label: String,
        dot: Ink,
        /// How wide the dot and the words are. They stand in the middle of the first line, and what they
        /// mean may go under them.
        w: f32,
    },
    /// The round button with an arrow.
    Send(ControlId),
    /// The round button with a microphone.
    Mic(ControlId),
    /// A numbered option: a row that is itself a control.
    Option {
        id: ControlId,
        n: usize,
        label: String,
        /// The one in use, with a tick for its number.
        on: bool,
    },
    /// A card's number, in a circle.
    Number(u8),
    Tick,
    Spinner,
    Dot,
    Caret,
    /// A bar of the waveform, this many from the middle; `at` is its place at its tallest.
    Bar(usize),
}

/// A laid-out view. `header` and `footer` stay put; `body` scrolls inside its view.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub width: f32,
    pub height: f32,
    pub header: Vec<Item>,
    pub body: Vec<Item>,
    pub footer: Vec<Item>,
    pub body_top: f32,
    pub body_view: f32,
    pub body_content: f32,
    /// Keep the newest text in view: a live transcript and the text field.
    pub follow_end: bool,
    pub mood: Mood,
    pub side: Side,
    /// The top of the companion's box, and its size about the middle of that box.
    pub companion_top: f32,
    pub scale: f32,
    /// How the island grows to this view; it always shrinks the same way.
    pub spring: Token,
    pub breathes: bool,
    /// The waveform follows the microphone.
    pub waves: bool,
    pub blinks: bool,
    pub shimmers: bool,
    pub spins: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            width: 0.0,
            height: 0.0,
            header: Vec::new(),
            body: Vec::new(),
            footer: Vec::new(),
            body_top: 0.0,
            body_view: 0.0,
            body_content: 0.0,
            follow_end: false,
            mood: Mood::Idle,
            side: Side::Center,
            companion_top: (ROW - BOX) / 2.0,
            scale: 1.0,
            spring: MORPH,
            breathes: false,
            waves: false,
            blinks: false,
            shimmers: false,
            spins: false,
        }
    }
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
    match item.kind {
        Kind::Button { id, .. }
        | Kind::Option { id, .. }
        | Kind::Send(id)
        | Kind::Mic(id)
        | Kind::Status { id, .. }
            if item.at.holds(x, y) =>
        {
            Some(id)
        }
        _ => None,
    }
}

fn text(at: Rc, text: &str, style: Style, ink: Ink, one_line: bool) -> Item {
    Item {
        at,
        kind: Kind::Text {
            text: text.to_string(),
            style,
            ink,
            one_line,
        },
    }
}

/// Stacks items down a card; `y` is the next free line.
struct Column<'a> {
    m: &'a mut dyn Measure,
    items: Vec<Item>,
    y: f32,
}

const INNER: f32 = CARD_W - 2.0 * PAD;

impl Column<'_> {
    fn push(&mut self, x: f32, w: f32, h: f32, kind: Kind) {
        let at = Rc { x, y: self.y, w, h };
        self.items.push(Item { at, kind });
    }

    /// Wrapped text, moving `y` past it without the gap.
    fn text_at(&mut self, x: f32, w: f32, s: &str, style: Style, ink: Ink) -> f32 {
        let h = self.m.height(s, style, w);
        self.items
            .push(text(Rc { x, y: self.y, w, h }, s, style, ink, false));
        self.y += h;
        h
    }

    fn text(&mut self, s: &str, style: Style, ink: Ink) {
        self.text_at(PAD, INNER, s, style, ink);
        self.y += GAP;
    }

    /// A row of buttons at the right edge; one that doesn't fit starts another row.
    fn buttons(&mut self, buttons: &[&Control]) {
        let mut right = CARD_W - PAD;
        for b in buttons.iter().rev() {
            let style = if b.primary {
                Style::Primary
            } else {
                Style::Button
            };
            let w = (self.m.width(&b.label, style) + 2.0 * BUTTON_PAD).min(INNER);
            if right - w < PAD && right < CARD_W - PAD {
                right = CARD_W - PAD;
                self.y += BUTTON_H + BUTTON_GAP;
            }
            right -= w;
            self.push(
                right,
                w,
                BUTTON_H,
                Kind::Button {
                    id: b.id,
                    label: b.label.clone(),
                    primary: b.primary,
                },
            );
            right -= BUTTON_GAP;
        }
        if !buttons.is_empty() {
            self.y += BUTTON_H + GAP;
        }
    }

    fn card_head(&mut self, card: &CardView) {
        let top = self.y;
        let mut x = PAD;
        if let Some(n) = card.number {
            self.push(x, TITLE_LINE, TITLE_LINE, Kind::Number(n));
            x += TITLE_LINE + BUTTON_GAP;
        }
        if !card.question && card.options.is_empty() {
            self.y = top + (TITLE_LINE - TILE) / 2.0;
            self.push(x, TILE, TILE, Kind::Icon(card.icon.clone()));
            x += TILE + BUTTON_GAP;
            self.y = top;
        }
        self.text_at(x, CARD_W - PAD - x, &card.title, Style::Title, Ink::Text);
        self.y = self.y.max(top + TITLE_LINE) + GAP;
    }

    /// The full text a card is about, on its own surface.
    fn panel(&mut self, s: &str) {
        let (side, top) = PANEL_PAD;
        let h = self.m.height(s, Style::Body, INNER - 2.0 * side);
        self.push(PAD, INNER, h + 2.0 * top, Kind::Panel);
        let at = Rc {
            x: PAD + side,
            y: self.y + top,
            w: INNER - 2.0 * side,
            h,
        };
        self.items.push(text(at, s, Style::Body, Ink::Soft, false));
        self.y += h + 2.0 * top + GAP;
    }

    fn options(&mut self, options: &[Control], on: Option<usize>) {
        for (i, o) in options.iter().enumerate() {
            let w = INNER - KEY - 3.0 * GAP;
            let h = (self.m.height(&o.label, Style::Body, w) + 16.0).max(OPTION_H);
            self.push(
                PAD,
                INNER,
                h,
                Kind::Option {
                    id: o.id,
                    n: i + 1,
                    label: o.label.clone(),
                    on: on == Some(i),
                },
            );
            self.y += h + 4.0;
        }
        if !options.is_empty() {
            self.y += GAP - 4.0;
        }
    }

    fn step(&mut self, s: &StepView) {
        let top = self.y;
        let (kind, ink) = match s.state {
            StepState::Done => (Kind::Tick, Ink::Text),
            StepState::Running => (Kind::Spinner, Ink::Text),
            StepState::Todo => (Kind::Dot, Ink::Meta),
        };
        self.y = top + (LINE - GLYPH) / 2.0;
        self.push(PAD, GLYPH, GLYPH, kind);
        self.y = top;
        let x = PAD + GLYPH + GAP;
        self.text_at(x, CARD_W - PAD - x, &s.line, Style::Body, ink);
        self.y = self.y.max(top + LINE) + 8.0;
    }

    /// Another task: what it is and where it stands, with its own button at the right.
    fn task(&mut self, t: &TaskView) {
        let (top, first) = (self.y, self.items.len());
        let button = self.m.width(&t.stop.label, Style::Button) + 2.0 * BUTTON_PAD;
        let w = INNER - button - GAP;
        self.text_at(PAD, w, &t.title, Style::Body, Ink::Text);
        if !t.note.is_empty() {
            self.text_at(PAD, w, &t.note, Style::Small, Ink::Meta);
        }
        // One line alone stands level with its button.
        let spare = top + BUTTON_H - self.y;
        if spare > 0.0 {
            for i in &mut self.items[first..] {
                i.at.y += spare / 2.0;
            }
        }
        let bottom = self.y.max(top + BUTTON_H);
        self.y = top;
        self.push(
            CARD_W - PAD - button,
            button,
            BUTTON_H,
            Kind::Button {
                id: t.stop.id,
                label: t.stop.label.clone(),
                primary: false,
            },
        );
        self.y = bottom + 8.0;
    }

    fn footer_lines(&mut self, note: &Option<String>, reply: &Option<String>) {
        if let Some(n) = note {
            self.text(n, Style::Small, Ink::Meta);
        }
        if let Some(r) = reply {
            self.text(r, Style::Body, Ink::Text);
        }
    }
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

/// The three parts of a card before they are put together.
#[derive(Default)]
struct Parts {
    header: (Vec<Item>, f32),
    body: (Vec<Item>, f32),
    footer: (Vec<Item>, f32),
}

/// `hover`: the pointer is on the island, which opens a running task into its steps.
/// `hover`: the pointer is over the island, and `hot` is the control under it.
pub fn layout(scene: &Scene, hover: bool, hot: Option<ControlId>, m: &mut dyn Measure) -> Layout {
    let mut l = view(scene, hover, m);
    if l.width == 0.0 {
        return l;
    }
    if let Some(tasks) = &scene.tasks {
        l = with_line(l, tasks, Ink::Accent, m);
    }
    if let Some(live) = &scene.live {
        l = with_line(l, live, Ink::Bad, m);
    }
    match &scene.trouble {
        Some(t) => {
            let on = |id: Option<ControlId>| id == Some(t.line.id);
            with_trouble(l, t, on(hot) || on(scene.focus), m)
        }
        _ => l,
    }
}

/// The same layout with a dot and a few words on a line of their own at the bottom. The body gives up the
/// room where there is none left to grow.
fn with_line(mut l: Layout, c: &Control, dot: Ink, m: &mut dyn Measure) -> Layout {
    // The dot and the room beside the words.
    let w = m.width(&c.label, Style::Small).ceil() + 32.0;
    l.width = l.width.max(w + 2.0 * INSET_RIGHT);
    let add = TROUBLE_H + TROUBLE_UP;
    let over = (l.height + add - HEIGHT_MAX).clamp(0.0, l.body_view);
    l.body_view -= over;
    for i in &mut l.footer {
        i.at.y -= over;
    }
    l.height += add - over;
    l.footer.push(Item {
        at: Rc {
            x: (l.width - w) / 2.0,
            y: l.height - TROUBLE_H - 2.0 * TROUBLE_UP,
            w,
            h: TROUBLE_H,
        },
        kind: Kind::Status {
            id: c.id,
            label: c.label.clone(),
            dot,
            w,
        },
    });
    l
}

/// With what is off normal. `open`: what it means goes under it, where the island can grow for that:
/// nothing above it moves, or a button would slip under a pointer on its way to another.
fn with_trouble(l: Layout, t: &Trouble, open: bool, m: &mut dyn Measure) -> Layout {
    let mut l = with_line(l, &t.line, Ink::Ask, m);
    if !open {
        return l;
    }
    // A small pill gets wider for it; what stands in its middle stays there.
    let wide = l.width.max(WHY_W + 2.0 * WHY_PAD);
    let tall = m.height(&t.why, Style::Small, wide - 2.0 * WHY_PAD);
    // With room for the ring inside the island's round corners.
    let add = tall + 2.0 * TROUBLE_UP;
    if l.height + add > HEIGHT_MAX {
        return l;
    }
    let by = (wide - l.width) / 2.0;
    for i in l.header.iter_mut().chain(&mut l.body).chain(&mut l.footer) {
        i.at.x += by;
    }
    if let Some(line) = l.footer.last_mut() {
        line.at.x = WHY_LEFT;
        line.at.w = wide - 2.0 * WHY_LEFT;
        line.at.h += tall + TROUBLE_UP;
        let at = Rc {
            x: WHY_PAD,
            y: line.at.y + TROUBLE_H,
            w: wide - 2.0 * WHY_PAD,
            h: tall,
        };
        l.footer
            .push(text(at, &t.why, Style::Small, Ink::Meta, false));
    }
    l.width = wide;
    l.height += add;
    l
}

fn view(scene: &Scene, hover: bool, m: &mut dyn Measure) -> Layout {
    match &scene.view {
        View::Empty => Layout::default(),
        View::Listening {
            session,
            transcript,
        } => listening(scene, *session, transcript, m),
        View::Typing {
            text,
            caret,
            placeholder,
            send,
            mic,
        } => typing(text, *caret, placeholder, [mic.id, send.id], m),
        View::Mics { rows, on, .. } => {
            let p = Parts {
                body: column(m, |c| c.options(rows, Some(*on))),
                ..Parts::default()
            };
            card(&scene.status, Ink::Meta, Mood::Type, p)
        }
        View::Thinking { transcript } if transcript.is_empty() => Layout {
            width: 168.0,
            height: ROW,
            mood: Mood::Think,
            shimmers: true,
            ..Layout::default()
        },
        View::Thinking { transcript } => Layout {
            shimmers: true,
            ..pill(340.0, 340.0, transcript, &scene.hint, Mood::Think, m)
        },
        View::Cards {
            cards,
            note,
            reply_line,
            ..
        } => {
            let p = cards_parts(cards, note, reply_line, m);
            let l = card(&scene.status, Ink::Ask, Mood::Need, p);
            Layout { blinks: true, ..l }
        }
        View::Folded(open) => pill(220.0, CARD_W, &open.label, "", Mood::Need, m),
        View::Progress { steps, open, .. } if !hover && !open && !steps.is_empty() => {
            let now = steps
                .iter()
                .find(|s| s.state == StepState::Running)
                .or(steps.last());
            let line = now.map_or("", |s| &s.line);
            pill(300.0, CARD_W, line, &scene.hint, Mood::Work, m)
        }
        View::Progress {
            title,
            steps,
            others,
            stops,
            ..
        } => {
            let p = Parts {
                header: column(m, |c| c.text(title, Style::Title, Ink::Text)),
                body: column(m, |c| {
                    for s in steps {
                        c.step(s);
                    }
                    if !others.is_empty() {
                        c.y += GAP - 8.0;
                        c.push(PAD, INNER, 1.0, Kind::Rule);
                        c.y += GAP;
                    }
                    for t in others {
                        c.task(t);
                    }
                    c.y += GAP - 8.0;
                }),
                footer: column(m, |c| c.buttons(&stops.iter().collect::<Vec<_>>())),
            };
            Layout {
                spins: true,
                ..card(&scene.status, Ink::Meta, Mood::Work, p)
            }
        }
        View::Done {
            line,
            receipt: None,
            undo: None,
        } => said(line, Ink::Text, Mood::Done, m),
        View::Done {
            line,
            receipt,
            undo,
        } => {
            let p = Parts {
                header: column(m, |c| c.text(line, Style::Title, Ink::Text)),
                body: column(m, |c| {
                    if let Some(r) = receipt {
                        c.text(r, Style::Small, Ink::Meta);
                    }
                }),
                footer: column(m, |c| c.buttons(&undo.iter().collect::<Vec<_>>())),
            };
            card(&scene.status, Ink::Good, Mood::Done, p)
        }
        View::Error {
            line, toggle: None, ..
        } => said(line, Ink::Bad, Mood::Oops, m),
        View::Error {
            line,
            details,
            toggle: Some(toggle),
        } => error::layout(line, details, toggle, m),
    }
}

fn listening(scene: &Scene, session: bool, transcript: &str, m: &mut dyn Measure) -> Layout {
    let base = Layout {
        mood: Mood::Listen,
        // A session can last long, so only a voice moves it.
        breathes: !session,
        waves: true,
        ..Layout::default()
    };
    // Just the companion, looking up, with half of the waveform at each side. A session says so, since it goes on listening.
    if transcript.is_empty() && !session {
        return Layout {
            width: 200.0,
            height: 76.0,
            footer: waveform::around(100.0, 38.0),
            companion_top: (76.0 - BOX) / 2.0,
            scale: 1.7,
            spring: WAKE,
            ..base
        };
    }
    let w = WIDTH_MAX - HEARD_LEFT - PAD;
    let label = Rc {
        x: HEARD_LEFT,
        y: HEARD_TOP,
        w: w - waveform::ROW_W - GAP,
        h: HEARD_LABEL,
    };
    let mut header = vec![text(label, &scene.status, Style::Label, Ink::Accent, true)];
    header.extend(waveform::in_row(
        WIDTH_MAX - PAD,
        HEARD_TOP + HEARD_LABEL / 2.0,
    ));
    let (shown, ink) = if transcript.is_empty() {
        (scene.hint.as_str(), Ink::Faint)
    } else {
        (transcript, Ink::Text)
    };
    let content = m.height(shown, Style::Heard, w).max(HEARD_LINE);
    let view = content.min(HEARD_LINES * HEARD_LINE);
    let top = HEARD_TOP + HEARD_LABEL + 4.0;
    let at = Rc {
        x: HEARD_LEFT,
        y: 0.0,
        w,
        h: content,
    };
    Layout {
        width: WIDTH_MAX,
        height: top + view + BOTTOM,
        header,
        body: vec![text(at, shown, Style::Heard, ink, false)],
        body_top: top,
        body_view: view,
        body_content: content,
        follow_end: true,
        side: Side::Left,
        companion_top: 26.0,
        scale: 1.5,
        ..base
    }
}

/// The text field: one row that grows a line at a time.
fn typing(
    typed: &str,
    caret: usize,
    placeholder: &str,
    [mic, send]: [ControlId; 2],
    m: &mut dyn Measure,
) -> Layout {
    let width = 372.0;
    let inset = INSET_RIGHT + 2.0 * SEND + BUTTON_GAP + 6.0;
    let round = |from_right: f32, kind| Item {
        at: Rc {
            x: width - INSET_RIGHT - SEND - from_right,
            y: (ROW - SEND) / 2.0,
            w: SEND,
            h: SEND,
        },
        kind,
    };
    let w = width - PAD - inset - BOX - BUTTON_GAP;
    let (x, y, h) = m.caret(typed, caret, Style::Body, w);
    let content = m.height(typed, Style::Body, w).max(LINE);
    let margin = (ROW - LINE) / 2.0;
    let view = content.min(HEIGHT_MAX - 2.0 * margin);
    let (shown, ink, one_line) = if typed.is_empty() {
        (placeholder, Ink::Faint, true)
    } else {
        (typed, Ink::Text, false)
    };
    let field = Rc {
        x: PAD,
        y: 0.0,
        w,
        h: content,
    };
    Layout {
        width,
        height: view + 2.0 * margin,
        body: vec![
            text(field, shown, Style::Body, ink, one_line),
            Item {
                at: Rc {
                    x: PAD + x,
                    y: y + (LINE - h) / 2.0,
                    w: 1.5,
                    h,
                },
                kind: Kind::Caret,
            },
        ],
        footer: vec![
            round(SEND + BUTTON_GAP, Kind::Mic(mic)),
            round(0.0, Kind::Send(send)),
        ],
        body_top: margin,
        body_view: view,
        body_content: content,
        follow_end: true,
        mood: Mood::Type,
        side: Side::Right { inset },
        blinks: true,
        ..Layout::default()
    }
}

/// One row with the companion at its left: what Cay is doing, and a quiet note at the right.
fn pill(min: f32, max: f32, line: &str, hint: &str, mood: Mood, m: &mut dyn Measure) -> Layout {
    let hint_w = if hint.is_empty() {
        0.0
    } else {
        m.width(hint, Style::Small) + HINT_GAP
    };
    let wanted = AFTER_LEFT + m.width(line, Style::Lead) + hint_w + 18.0;
    let width = wanted.clamp(min, max);
    let room = width - AFTER_LEFT - hint_w - 18.0;
    let at = Rc {
        x: AFTER_LEFT,
        y: (ROW - LINE) / 2.0,
        w: room,
        h: LINE,
    };
    let mut header = vec![text(at, line, Style::Lead, Ink::Text, true)];
    if !hint.is_empty() {
        let at = Rc {
            x: width - 18.0 - hint_w + HINT_GAP,
            y: (ROW - GLYPH) / 2.0,
            w: hint_w - HINT_GAP,
            h: GLYPH,
        };
        header.push(text(at, hint, Style::Small, Ink::Faint, true));
    }
    Layout {
        width,
        height: ROW,
        header,
        mood,
        side: Side::Left,
        ..Layout::default()
    }
}

/// How an outcome reads: one row when it fits, and wrapped when it doesn't, since it is never cut.
fn said(line: &str, ink: Ink, mood: Mood, m: &mut dyn Measure) -> Layout {
    let done = mood == Mood::Done;
    let (min, left, right) = if done {
        (220.0, AFTER_LEFT, PAD)
    } else {
        (320.0, PAD, BESIDE_RIGHT)
    };
    let width = (left + m.width(line, Style::Lead) + right + 1.0).clamp(min, CARD_W);
    let w = width - left - right;
    let content = m.height(line, Style::Lead, w).max(LINE);
    let margin = (ROW - LINE) / 2.0;
    let view = content.min(HEIGHT_MAX - 2.0 * margin);
    let at = Rc {
        x: left,
        y: 0.0,
        w,
        h: content,
    };
    Layout {
        width,
        height: view + 2.0 * margin,
        body: vec![text(at, line, Style::Lead, ink, false)],
        body_top: margin,
        body_view: view,
        body_content: content,
        mood,
        side: if done {
            Side::Left
        } else {
            Side::Right { inset: INSET_RIGHT }
        },
        spring: if done { COLLAPSE } else { MORPH },
        ..Layout::default()
    }
}

fn cards_parts(
    cards: &[CardView],
    note: &Option<String>,
    reply: &Option<String>,
    m: &mut dyn Measure,
) -> Parts {
    if let [only] = cards {
        return Parts {
            header: column(m, |c| c.card_head(only)),
            body: column(m, |c| {
                if !only.body.is_empty() {
                    c.panel(&only.body);
                }
                c.options(&only.options, None);
            }),
            footer: column(m, |c| {
                c.footer_lines(note, reply);
                c.buttons(&only.buttons.iter().collect::<Vec<_>>());
            }),
        };
    }
    Parts {
        header: (Vec::new(), 0.0),
        body: column(m, |c| {
            for (i, card) in cards.iter().enumerate() {
                if i > 0 {
                    c.y += 4.0;
                    c.push(0.0, CARD_W, 1.0, Kind::Rule);
                    c.y += CARD_TOP;
                }
                c.card_head(card);
                if !card.body.is_empty() {
                    c.panel(&card.body);
                }
                c.options(&card.options, None);
                c.buttons(&card.buttons.iter().collect::<Vec<_>>());
            }
        }),
        footer: column(m, |c| c.footer_lines(note, reply)),
    }
}

/// A card under a row that says what it is, with the companion at that row's right. The body gets what
/// the header and footer leave, up to the maximum.
fn card(status: &str, ink: Ink, mood: Mood, p: Parts) -> Layout {
    let ((header, header_h), (body, body_h), (footer, footer_h)) = (p.header, p.body, p.footer);
    let after = |h: f32| if h > 0.0 { GAP } else { 0.0 };
    let top = ROW + CARD_TOP;
    let header_gap = if body_h + footer_h > 0.0 {
        after(header_h)
    } else {
        0.0
    };
    let body_gap = if body_h > 0.0 { after(footer_h) } else { 0.0 };
    let fixed = top + header_h + header_gap + body_gap + footer_h + BOTTOM;
    let body_view = body_h.min(HEIGHT_MAX - fixed).max(0.0);
    let height = (fixed + body_view).min(HEIGHT_MAX);
    let row = Rc {
        x: PAD,
        y: (ROW - LINE) / 2.0,
        w: CARD_W - PAD - BESIDE_RIGHT,
        h: LINE,
    };
    let rule = Rc {
        x: 0.0,
        y: ROW,
        w: CARD_W,
        h: 1.0,
    };
    let mut all = vec![
        text(row, status, Style::Lead, ink, true),
        Item {
            at: rule,
            kind: Kind::Rule,
        },
    ];
    let down = |items: Vec<Item>, by: f32| {
        items.into_iter().map(move |mut i| {
            i.at.y += by;
            i
        })
    };
    all.extend(down(header, top));
    Layout {
        width: CARD_W,
        height,
        header: all,
        body,
        footer: down(footer, height - BOTTOM - footer_h).collect(),
        body_top: top + header_h + header_gap,
        body_view,
        body_content: body_h,
        mood,
        side: Side::Right { inset: INSET_RIGHT },
        spring: CARD,
        ..Layout::default()
    }
}

#[cfg(test)]
mod tests {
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

    pub(super) fn of(view: View) -> Layout {
        laid(view, false)
    }

    fn laid(view: View, hover: bool) -> Layout {
        let scene = Scene {
            version: 1,
            status: "Check this first".into(),
            hint: "step 1 of 2".into(),
            focus: None,
            tasks: None,
            live: None,
            trouble: None,
            view,
        };
        layout(&scene, hover, None, &mut Fixed)
    }

    #[test]
    fn running_tasks_have_a_line_above_what_is_off_normal() {
        let long = cards(vec![send_card(&"word ".repeat(400))]);
        for view in [cards(vec![send_card("hi")]), long] {
            let scene = Scene {
                tasks: Some(button(0x2_0001, "2 tasks running", false)),
                trouble: Some(Box::new(Trouble {
                    line: button(0x2_0000, "no mic", false),
                    why: String::new(),
                })),
                view,
                ..Scene::default()
            };
            let l = layout(&scene, false, None, &mut Fixed);
            let [.., tasks, trouble] = &l.footer[..] else {
                panic!("{:?}", l.footer);
            };
            assert!(tasks.at.y + tasks.at.h <= trouble.at.y);
            assert!(l.body_top + l.body_view <= tasks.at.y);
            assert!(l.height <= HEIGHT_MAX);
            let (x, y) = (tasks.at.x + 1.0, tasks.at.y + 1.0);
            assert_eq!(l.hit(x, y, 0.0), Some(ControlId(0x2_0001)));
        }
    }

    #[test]
    fn a_session_says_the_microphone_is_on_under_whatever_shows() {
        let listening = View::Listening {
            session: true,
            transcript: String::new(),
        };
        let think = View::Thinking {
            transcript: "open notepad".into(),
        };
        for view in [listening, think, cards(vec![send_card("hi")])] {
            let scene = Scene {
                live: Some(button(0x2_0002, "Mic on", false)),
                view,
                ..Scene::default()
            };
            let l = layout(&scene, false, None, &mut Fixed);
            let line = l.footer.last().unwrap();
            assert!(line.at.y + line.at.h <= l.height && l.height <= HEIGHT_MAX);
            let (x, y) = (line.at.x + 1.0, line.at.y + 1.0);
            assert_eq!(l.hit(x, y, 0.0), Some(ControlId(0x2_0002)));
        }
    }

    #[test]
    fn what_is_off_normal_has_its_own_line_under_whatever_shows() {
        let open = |view: View, hot| {
            let scene = Scene {
                trouble: Some(Box::new(Trouble {
                    line: button(0x2_0000, "memory limit: slower mode", false),
                    why: "I use smaller models for now, so I am slower than usual.".into(),
                })),
                view,
                ..Scene::default()
            };
            layout(&scene, true, hot, &mut Fixed)
        };
        let with = |view: View| open(view, None);
        let think = View::Thinking {
            transcript: String::new(),
        };
        let long = cards(vec![send_card(&"word ".repeat(400))]);
        for view in [think, cards(vec![send_card("hi")]), long] {
            let (plain, l) = (of(view.clone()), with(view.clone()));
            assert!(l.height <= HEIGHT_MAX);
            let line = l.footer.last().unwrap().at;
            assert!(line.x >= 0.0 && line.x + line.w <= l.width);
            assert!(line.y + line.h <= l.height);
            assert!(l.body_top + l.body_view <= line.y);
            let others = &l.footer[..l.footer.len() - 1];
            assert!(others.iter().all(|i| i.at.y + i.at.h <= line.y));
            // Nothing of the text is lost: it scrolls.
            assert_eq!(l.body_content, plain.body_content);
            let id = Some(ControlId(0x2_0000));
            assert_eq!(l.hit(line.x + 1.0, line.y + 1.0, 0.0), id);
            // What it means goes under it, or nowhere: no button moves up or down, and the pointer
            // stays on the line.
            let o = open(view, id);
            assert!(o.height <= HEIGHT_MAX);
            assert_eq!(o.height > l.height, l.height < 300.0);
            let down = |l: &Layout| l.footer.iter().map(|i| i.at.y).collect::<Vec<_>>();
            assert!(down(&o).starts_with(&down(&l)));
            let by = (o.width - l.width) / 2.0;
            assert_eq!(o.hit(line.x + by + 1.0, line.y + 1.0, 0.0), id);
        }
        assert_eq!(with(View::Empty), Layout::default());
    }

    pub(super) fn button(id: u32, label: &str, primary: bool) -> Control {
        Control {
            id: ControlId(id),
            label: label.into(),
            primary,
        }
    }

    pub(super) fn send_card(body: &str) -> CardView {
        CardView {
            title: "WhatsApp → Mom".into(),
            body: body.into(),
            buttons: vec![button(17, "Cancel", false), button(16, "Send it", true)],
            ..CardView::default()
        }
    }

    pub(super) fn cards(cards: Vec<CardView>) -> View {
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
            mic: button(6, "Mic", false),
        }
    }

    pub(super) fn error(line: &str, details: &[&str], toggle: bool) -> View {
        View::Error {
            line: line.into(),
            details: details.iter().map(|d| d.to_string()).collect(),
            toggle: toggle.then(|| button(4, "Show details", false)),
        }
    }

    #[test]
    fn a_short_island_is_the_minimum_height() {
        assert_eq!(of(error("x", &[], false)).height, ROW);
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
        let at = l
            .footer
            .iter()
            .find(|i| matches!(i.kind, Kind::Button { primary: true, .. }))
            .expect("the primary button is in the footer")
            .at;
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
        let at = l
            .body
            .iter()
            .find(|i| matches!(i.kind, Kind::Button { id, .. } if id == ControlId(32)))
            .expect("the second card's button is in the body")
            .at;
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
        assert!(l.body.iter().any(|i| i.kind == Kind::Caret));
        assert!(l.footer.iter().any(|i| i.kind == Kind::Send(ControlId(1))));
    }

    fn progress() -> View {
        let step = |line: &str, state| StepView {
            line: line.into(),
            state,
        };
        View::Progress {
            open: false,
            title: "Zip the project".into(),
            steps: vec![
                step("Find it", StepState::Done),
                step("Zip it", StepState::Running),
            ],
            others: vec![TaskView {
                title: "Copy the photos".into(),
                note: "step 1 of 2".into(),
                stop: button(7, "Stop", false),
            }],
            stops: vec![button(6, "Stop this", false), button(2, "Stop all", false)],
        }
    }

    #[test]
    fn a_running_task_is_one_row_until_the_pointer_opens_it() {
        let closed = laid(progress(), false);
        assert_eq!(closed.height, ROW);
        assert!(
            closed
                .header
                .iter()
                .any(|i| matches!(&i.kind, Kind::Text { text, .. } if text == "Zip it"),)
        );
        let open = laid(progress(), true);
        assert!(open.height > ROW);
        assert!(
            open.footer
                .iter()
                .any(|i| matches!(i.kind, Kind::Button { id, .. } if id == ControlId(2)),)
        );
        let stop = open
            .body
            .iter()
            .find(|i| matches!(i.kind, Kind::Button { .. }))
            .unwrap()
            .at;
        let at = open.hit(stop.x + 1.0, open.body_top + stop.y + 1.0, 0.0);
        assert_eq!(at, Some(ControlId(7)));
    }

    #[test]
    fn an_outcome_too_long_for_one_row_wraps_and_is_never_cut() {
        let l = of(error(&"a".repeat(200), &[], false));
        assert!(l.height > ROW);
        assert!(l.at_end(0.0));
        assert!(matches!(
            l.body[0].kind,
            Kind::Text {
                one_line: false,
                ..
            }
        ));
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
            View::Folded(button(8, &"a".repeat(500), false)),
            View::Mics {
                title: "t".into(),
                rows: vec![button(7, &"a".repeat(100), false); 9],
                on: 0,
            },
            View::Progress {
                open: false,
                title: "t".into(),
                steps: vec![StepView {
                    line: "a".repeat(500),
                    state: StepState::Running,
                }],
                others: vec![TaskView {
                    title: "a".repeat(500),
                    note: "a".repeat(500),
                    stop: button(7, "Stop", false),
                }],
                stops: vec![button(2, "Stop", false)],
            },
            View::Done {
                line: "a".repeat(500),
                receipt: Some("r".into()),
                undo: Some(button(3, "Undo", true)),
            },
            error(&"a".repeat(500), &[], false),
            error(&"a".repeat(500), &["Code: timed out"], true),
        ];
        for v in views {
            let name = format!("{v:?}");
            let l = of(v);
            assert!(
                (ROW..=HEIGHT_MAX).contains(&l.height),
                "{name} {}",
                l.height
            );
            assert!(!(l.header.is_empty() && l.body.is_empty()), "{name}");
            for i in l.header.iter().chain(&l.body).chain(&l.footer) {
                let at = i.at;
                assert!(
                    at.x >= 0.0 && at.x + at.w <= l.width + 0.01,
                    "{name} {at:?}"
                );
            }
        }
    }
}
