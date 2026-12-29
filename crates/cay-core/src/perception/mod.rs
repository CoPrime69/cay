//! The one element list the model sees, built the same from the page's DOM and from the accessibility
//! tree, and the live reading of a chat (docs/architecture.md, "Screen path"). Pure: elements in, list
//! out. Everything read here is what the app wrote, so it stays data: names travel as [`PageText`].

#[cfg(test)]
mod tests;

use std::fmt;

use cay_platform::{ElemState, Element, Rect};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue};
use cay_skill_api::ids::{ElemId, ListVersion, ShortId, TabId, WindowId};
use cay_skill_api::skill::ElementList;

/// The ids' alphabet leaves room for this many.
pub const MAX_ELEMS: usize = 60;
pub const MAX_TOKENS: u32 = 250;
/// The list for a planner that can read a long one. Its ids are numbers, not symbols.
const WIDE_ELEMS: usize = 200;
const WIDE_TOKENS: u32 = 6500;
/// How long a name may be in it: a page's titles often differ only in their last words.
const WIDE_NAME_CHARS: usize = 90;
/// How long a name may be in the list.
pub const NAME_CHARS: usize = 40;
/// The longest name a card shows.
const SHOWN_NAME_CHARS: usize = 80;
/// A chat's header sits in a band this high at the top of the compose box's column, in pixels.
const HEADER_BAND: i32 = 64;
/// The tallest a window's own strip of buttons is, in pixels (est.): 32 at 100 %, twice that at 200 %.
const CAPTION_HEIGHT: i32 = 64;
/// A box whose name starts with one of these is a search box: Enter there is navigation.
const SEARCH_FIRST_WORDS: &[&str] = &["search", "find", "khoj", "khojo", "खोज", "खोजें"];
/// Hindi puts the verb last.
const SEARCH_LAST_WORDS: &[&str] = &["खोज", "खोजें"];
/// Whole names of search boxes that start with another word.
const SEARCH_NAMES: &[&[&str]] = &[
    &["quick", "search"],
    &["site", "search"],
    &["web", "search"],
];

/// Text an app or a page wrote. It can be shown, or become an argument labelled as page text, which
/// the executor never lets name a skill or a recipient. Its `Debug` hides it.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct PageText(String);

impl PageText {
    pub fn new(s: impl Into<String>) -> PageText {
        PageText(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn arg(&self) -> Option<Arg> {
        Arg::new(ArgValue::Text(self.0.clone()), ArgProvenance::Page)
    }
}

impl fmt::Debug for PageText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("..")
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ListSource {
    Dom(TabId),
    Uia(WindowId),
    /// Nothing could be read.
    Empty,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Hints {
    pub focused: bool,
    /// An editor where Enter may send: any text box that is not a search box.
    pub compose: bool,
    /// A search box, where Enter navigates.
    pub search: bool,
    pub password: bool,
}

/// One element of the list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ListElem {
    pub id: ElemId,
    pub role: String,
    pub name: PageText,
    pub state: Option<ElemState>,
    pub disabled: bool,
    pub hints: Hints,
    /// `None` from the DOM, whose list has no boxes.
    pub rect: Option<Rect>,
    /// Where it sits in [`ScreenRead::raw`], from the accessibility tree.
    pub raw: Option<usize>,
    /// See [`Element::same`].
    pub same: u64,
}

/// One read of the screen.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ScreenRead {
    pub version: ListVersion,
    pub source: ListSource,
    /// The window's title or the page's URL.
    pub title: PageText,
    pub list: Vec<ListElem>,
    /// Everything the accessibility tree gave, for what the list leaves out: headers and messages.
    pub raw: Vec<Element>,
}

impl ScreenRead {
    /// Nothing to read, with no version any list can have.
    pub fn empty(title: PageText) -> ScreenRead {
        ScreenRead {
            version: ListVersion(0),
            source: ListSource::Empty,
            title,
            list: Vec::new(),
            raw: Vec::new(),
        }
    }

    pub fn from_uia(window: WindowId, title: PageText, raw: Vec<Element>) -> ScreenRead {
        ScreenRead::from_uia_by(window, title, raw, |_| 0)
    }

    /// The same, with the elements `rank` puts lowest first, so they are in the list however long the
    /// page is.
    pub fn from_uia_by(
        window: WindowId,
        title: PageText,
        raw: Vec<Element>,
        rank: impl Fn(&ListElem) -> usize,
    ) -> ScreenRead {
        ScreenRead::listed(window, title, raw, rank, cut)
    }

    /// The same with a longer list, in the window's own order, for [`ScreenRead::render_wide`]. A thing
    /// with no name is left out, unless it is a box: a planner can't tell what it does, nor could a card.
    /// So are the window's own buttons, which no goal is about and Cay has commands for.
    pub fn from_uia_wide(window: WindowId, title: PageText, raw: Vec<Element>) -> ScreenRead {
        let caption = caption_buttons(&raw);
        let rank = |e: &ListElem| match e.raw {
            Some(i) if !caption.contains(&i) => i,
            _ => usize::MAX,
        };
        let mut read = ScreenRead::listed(window, title, raw, rank, |mut elems| {
            elems.retain(|e| e.hints.compose || e.hints.search || e.hints.password || named(e));
            cut_wide(elems)
        });
        // They came last, so nothing's number moves.
        read.list.retain(|e| rank(e) != usize::MAX);
        read
    }

    fn listed(
        window: WindowId,
        title: PageText,
        raw: Vec<Element>,
        rank: impl Fn(&ListElem) -> usize,
        cut: fn(Vec<ListElem>) -> Vec<ListElem>,
    ) -> ScreenRead {
        let area = content_rect(&raw);
        let mut kept: Vec<(usize, &Element)> = raw
            .iter()
            .enumerate()
            .filter(|(_, e)| interactive(&e.role) && within(area, e.rect) && has_box(e.rect))
            .collect();
        if let Some(focus) = kept.iter().find(|(_, e)| e.focused).map(|(_, e)| e.rect) {
            kept.sort_by_key(|(_, e)| distance(focus, e.rect));
        }
        let elems = kept.into_iter().map(|(i, e)| ListElem {
            id: ElemId(ShortId(0)),
            role: e.role.clone(),
            name: if e.password {
                PageText::default()
            } else {
                PageText::new(e.name.clone())
            },
            state: e.state,
            disabled: !e.enabled,
            hints: hints(&e.role, &e.name, e.focused, e.password),
            rect: Some(e.rect),
            raw: Some(i),
            same: e.same,
        });
        let mut elems: Vec<ListElem> = elems.collect();
        elems.sort_by_key(|e| rank(e));
        ScreenRead {
            version: version_of(&raw),
            source: ListSource::Uia(window),
            title,
            list: cut(elems),
            raw,
        }
    }

    /// The extension keeps its own ids and version, so an action can name them back.
    pub fn from_dom(tab: TabId, list: ElementList) -> ScreenRead {
        let title = PageText::new(list.url);
        let elems: Vec<ListElem> = list
            .elems
            .into_iter()
            .take(MAX_ELEMS)
            .map(|e| ListElem {
                id: e.id,
                hints: hints(
                    &e.role,
                    &e.name,
                    false,
                    e.name.is_empty() && e.role == "textbox",
                ),
                role: e.role,
                name: PageText::new(e.name),
                state: None,
                disabled: false,
                rect: None,
                raw: None,
                same: 0,
            })
            .collect();
        ScreenRead {
            version: list.version,
            source: ListSource::Dom(tab),
            title,
            list: elems,
            raw: Vec::new(),
        }
    }

    pub fn find(&self, id: ElemId) -> Option<&ListElem> {
        self.list.iter().find(|e| e.id == id)
    }

    /// The element the raw tree has for this one.
    pub fn raw_of(&self, e: &ListElem) -> Option<&Element> {
        self.raw.get(e.raw?)
    }

    /// The same thing in a newer read: same role and name, and the very element if its app tells them
    /// apart. An app may have drawn it anew, so else the one nearest the box it had; but of several alike,
    /// only one still in that box, since a row that came in above moves each into the place of another.
    pub fn same_as(&self, e: &ListElem) -> Option<&ListElem> {
        let alike = self.list.iter();
        let alike = alike.filter(|x| x.role == e.role && x.name == e.name);
        if e.same != 0
            && let Some(it) = alike.clone().find(|x| x.same == e.same)
        {
            return Some(it);
        }
        let near = alike.clone().min_by_key(|x| match (x.rect, e.rect) {
            (Some(a), Some(b)) => distance(a, b),
            _ => 0,
        });
        let unsure = e.same != 0 && alike.count() > 1;
        near.filter(|x| !unsure || x.rect == e.rect)
    }

    /// Whether a password field is on screen, which UIA gives as the nearest thing to "in this form".
    pub fn secret_on_screen(&self) -> bool {
        self.raw.iter().any(|e| e.password) || self.list.iter().any(|e| e.hints.password)
    }

    /// The list the model reads: `<id> <role> "<name>" [<state>] [@<hint>]`, one element a line.
    pub fn render(&self) -> String {
        self.list.iter().map(line_of).collect::<Vec<_>>().join("\n")
    }

    /// The same for a planner: `<number> <role> "<name>" = "<what a box holds>" [<state>] [@<hint>]`.
    pub fn render_wide(&self) -> String {
        let line = |e: &ListElem| {
            let held = self.raw_of(e).filter(|r| !r.password);
            let held = held.and_then(|r| r.value.as_deref()).map(clean);
            match held.filter(|v| !v.is_empty() && e.role != "link") {
                Some(v) => format!("{} = \"{v}\"", wide_line_of(e)),
                None => wide_line_of(e),
            }
        };
        self.list.iter().map(line).collect::<Vec<_>>().join("\n")
    }
}

/// A name as a card shows it and a re-check compares it: spaces collapsed, cut to length, and without
/// the invisible characters that would make it read as something else.
pub fn shown_name(s: &str) -> String {
    let invisible = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}' | '\u{061c}' | '\u{feff}')
    };
    let visible: String = s
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !invisible(*c))
        .collect();
    let words: Vec<&str> = visible.split_whitespace().collect();
    words.join(" ").chars().take(SHOWN_NAME_CHARS).collect()
}

/// What every filled box on screen holds, top to bottom: the tree has no forms, so this is everything a
/// send from this screen could carry. A search box and a password field are not part of it.
pub fn filled_boxes(raw: &[Element]) -> String {
    let area = content_rect(raw);
    let mut boxes: Vec<&Element> = raw.iter().filter(|e| writable_box(e, area)).collect();
    boxes.sort_by_key(|e| e.rect.y);
    let filled: Vec<String> = boxes
        .into_iter()
        .map(|e| text_in(raw, e))
        .filter(|t| !t.trim().is_empty())
        .collect();
    filled.join("\n")
}

/// How many tokens a text is, from its bytes. Errs high: a list that fits this fits the model.
pub fn estimate_tokens(s: &str) -> u32 {
    s.len().div_ceil(3) as u32 + 1
}

fn line_of(e: &ListElem) -> String {
    format!("{} {}", e.id.0.symbol(), described(e, NAME_CHARS))
}

/// The same with the id as a number, since a long list has more than there are symbols.
fn wide_line_of(e: &ListElem) -> String {
    format!("{} {}", e.id.0.0, described(e, WIDE_NAME_CHARS))
}

fn described(e: &ListElem, chars: usize) -> String {
    let mut line = format!(
        "{} \"{}\"",
        clean(&e.role),
        // A password's hint forces its name out here too, whatever built the element.
        if e.hints.password {
            "<redacted>".to_string()
        } else {
            clean_to(e.name.as_str(), chars)
        }
    );
    let state = match e.state {
        _ if e.disabled => Some("disabled"),
        Some(ElemState::On) => Some("on"),
        Some(ElemState::Off) => Some("off"),
        Some(ElemState::Expanded) => Some("expanded"),
        Some(ElemState::Selected) => Some("selected"),
        None => None,
    };
    if let Some(s) = state {
        line.push_str(&format!(" [{s}]"));
    }
    let h = e.hints;
    for (on, hint) in [
        (h.focused, "@focused"),
        (h.compose, "@compose"),
        (h.search, "@search"),
        (h.password, "@password"),
    ] {
        if on {
            line.push(' ');
            line.push_str(hint);
        }
    }
    line
}

/// Page text reaches the model only as a name: no line breaks, no quotes to end it and none of the
/// grammar's own symbols, cut to the list's length.
pub fn clean(s: &str) -> String {
    clean_to(s, NAME_CHARS)
}

/// The same, cut to `chars`.
pub fn clean_to(s: &str, chars: usize) -> String {
    let mapped: String = s
        .chars()
        .map(|c| {
            if c.is_control() || "|>$\"".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let words: Vec<&str> = mapped.split_whitespace().collect();
    words.join(" ").chars().take(chars).collect()
}

/// Nearest the focus first, as many as fit, numbered in that order.
fn cut(elems: Vec<ListElem>) -> Vec<ListElem> {
    cut_to(elems, MAX_ELEMS, MAX_TOKENS, line_of)
}

fn cut_wide(elems: Vec<ListElem>) -> Vec<ListElem> {
    cut_to(elems, WIDE_ELEMS, WIDE_TOKENS, wide_line_of)
}

fn cut_to(
    elems: Vec<ListElem>,
    max: usize,
    max_tokens: u32,
    line_of: fn(&ListElem) -> String,
) -> Vec<ListElem> {
    let mut out = Vec::new();
    let mut tokens = 0;
    for (i, mut e) in elems.into_iter().take(max).enumerate() {
        e.id = ElemId(ShortId(i as u8));
        tokens += estimate_tokens(&line_of(&e));
        if tokens > max_tokens {
            break;
        }
        out.push(e);
    }
    out
}

fn interactive(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "checkbox"
            | "combobox"
            | "link"
            | "listitem"
            | "menuitem"
            | "radio"
            | "slider"
            | "spinbutton"
            | "splitbutton"
            | "tab"
            | "textbox"
            | "treeitem"
    )
}

fn named(e: &ListElem) -> bool {
    !clean(e.name.as_str()).trim().is_empty()
}

fn hints(role: &str, name: &str, focused: bool, password: bool) -> Hints {
    let boxy = matches!(role, "textbox" | "combobox" | "searchbox");
    let search = role == "searchbox" || (boxy && names_search(name));
    Hints {
        focused,
        compose: boxy && !search && !password,
        search,
        password,
    }
}

/// Enter in a search box runs with no card, so "Message #research-team" must not read as one: only the
/// word at the start of the name counts, and a chat app has no reason to start its message box with it.
/// A box that lies this way is the same limit as a page that draws a false header.
fn names_search(name: &str) -> bool {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words
        .first()
        .is_some_and(|w| SEARCH_FIRST_WORDS.contains(w))
        || words.last().is_some_and(|w| SEARCH_LAST_WORDS.contains(w))
        || SEARCH_NAMES.contains(&words.as_slice())
}

/// The page's box in a browser, whose own tabs and toolbars are not the app being worked: the largest
/// document. `None` means the whole window is the app.
pub(crate) fn content_rect(raw: &[Element]) -> Option<Rect> {
    raw.iter()
        .filter(|e| e.role == "document" && has_box(e.rect))
        .max_by_key(|e| i64::from(e.rect.w) * i64::from(e.rect.h))
        .map(|e| e.rect)
}

fn has_box(r: Rect) -> bool {
    r.w > 0 && r.h > 0
}

fn within(area: Option<Rect>, r: Rect) -> bool {
    area.is_none_or(|a| {
        r.x >= a.x && r.y >= a.y && r.x + r.w <= a.x + a.w && r.y + r.h <= a.y + a.h
    })
}

fn distance(a: Rect, b: Rect) -> i64 {
    let centre = |r: Rect| {
        (
            i64::from(r.x) + i64::from(r.w) / 2,
            i64::from(r.y) + i64::from(r.h) / 2,
        )
    };
    let ((ax, ay), (bx, by)) = (centre(a), centre(b));
    (ax - bx).pow(2) + (ay - by).pow(2)
}

/// Moves on any change anywhere in the tree. Only a hash of it is kept outside this read.
fn version_of(raw: &[Element]) -> ListVersion {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut add = |bytes: &[u8]| {
        for b in bytes {
            h = (h ^ u64::from(*b)).wrapping_mul(PRIME);
        }
        h = (h ^ 0xff).wrapping_mul(PRIME);
    };
    for e in raw {
        add(e.role.as_bytes());
        add(e.name.as_bytes());
        add(e.value.as_deref().unwrap_or("").as_bytes());
        add(&[
            u8::from(e.enabled),
            u8::from(e.focused),
            state_byte(e.state),
        ]);
        for n in [e.rect.x, e.rect.y, e.rect.w, e.rect.h] {
            add(&n.to_le_bytes());
        }
    }
    ListVersion(h | 1)
}

fn state_byte(s: Option<ElemState>) -> u8 {
    match s {
        None => 0,
        Some(ElemState::On) => 1,
        Some(ElemState::Off) => 2,
        Some(ElemState::Expanded) => 3,
        Some(ElemState::Selected) => 4,
    }
}

/// A chat as the screen shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatRead {
    pub compose: Element,
    pub header: Element,
    /// The header is the one the user named.
    pub matched: bool,
    /// The box's own name ends with the header's, as "Type a message to Asha" does: a send from it
    /// carries what it holds and nothing else.
    pub box_says_who: bool,
    pub compose_text: String,
}

// The box's text is what the user or a page wrote.
impl fmt::Debug for ChatRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatRead")
            .field("compose", &self.compose)
            .field("header", &self.header)
            .field("matched", &self.matched)
            .finish_non_exhaustive()
    }
}

/// A box a message could be written in.
fn writable_box(e: &Element, area: Option<Rect>) -> bool {
    e.role == "textbox"
        && e.enabled
        && !e.password
        && within(area, e.rect)
        && has_box(e.rect)
        && hints(&e.role, &e.name, false, false).compose
}

/// Finds the box to write in and who the chat is with, from the screen alone. The box is the lowest in
/// the focused text box's column, so a rename field with the cursor in it is not where a message goes,
/// else the lowest one. The header is the top band of named text above it, in its column, so a list of
/// other chats beside it and the messages below the band do not count. With `wanted`, the element in
/// that band that names them is taken if nothing named sits over it, so a button beside the name does
/// not hide it and a status line under someone else's name does not pass for it; nothing below the band
/// can be picked, whatever it says. The window's own buttons are not in it, though a page may reach under
/// them, and a short name on a wide header button is, though the box starts further right.
pub fn read_chat(raw: &[Element], wanted: Option<&str>) -> Option<ChatRead> {
    let area = content_rect(raw);
    let boxes = raw.iter().filter(|e| writable_box(e, area));
    let compose = match boxes.clone().find(|e| e.focused) {
        Some(f) => boxes
            .filter(|e| in_column(e.rect, f.rect))
            .max_by_key(|e| e.rect.y)
            .unwrap_or(f),
        None => boxes.max_by_key(|e| e.rect.y)?,
    };
    let caption = caption_strips(raw);
    let above: Vec<&Element> = raw
        .iter()
        .filter(|e| {
            matches!(e.role.as_str(), "text" | "button" | "link" | "image")
                && !e.name.trim().is_empty()
                && within(area, e.rect)
                && has_box(e.rect)
                && e.rect.y + e.rect.h <= compose.rect.y
                && !caption.iter().any(|c| within(Some(*c), e.rect))
        })
        .collect();
    let over_box = |e: &Element| in_column(e.rect, compose.rect);
    let top = above.iter().filter(|e| over_box(e)).map(|e| e.rect.y);
    let top = top.min()?;
    let in_band = |e: &Element| e.rect.y < top + HEADER_BAND;
    let on_header = |e: &Element| {
        above.iter().any(|b| {
            matches!(b.role.as_str(), "button" | "link")
                && over_box(b)
                && in_band(b)
                && within(Some(b.rect), e.rect)
        })
    };
    let band: Vec<&&Element> = above
        .iter()
        .filter(|e| in_band(e) && (over_box(e) || on_header(e)))
        .collect();
    let named = wanted.and_then(|w| {
        band.iter()
            .find(|e| names(&e.name, w) && !band.iter().any(|o| sits_over(o, e)))
    });
    let box_words = name_words(&compose.name);
    let said_by_box = band
        .iter()
        .filter(|e| e.role != "image")
        .map(|e| (name_words(&e.name), e))
        .filter(|(w, _)| !w.is_empty() && w.len() < box_words.len() && box_words.ends_with(w))
        .max_by_key(|(w, _)| w.len())
        .map(|(_, e)| e);
    let header = named
        .or(said_by_box)
        .or_else(|| band.iter().find(|e| e.role == "text"))
        .or_else(|| band.first())?;
    Some(ChatRead {
        compose: compose.clone(),
        header: (**header).clone(),
        matched: named.is_some(),
        box_says_who: said_by_box.is_some_and(|e| e.name == header.name),
        compose_text: text_in(raw, compose),
    })
}

/// Where the window's own buttons are: what is as low as a title bar and starts in it or right under it.
fn caption_strips(raw: &[Element]) -> Vec<Rect> {
    let Some(bar) = raw.iter().find(|e| e.role == "titlebar") else {
        return Vec::new();
    };
    let bar = bar.rect;
    raw.iter()
        .filter(|e| e.role == "pane" && has_box(e.rect) && e.rect.h <= CAPTION_HEIGHT)
        .map(|e| e.rect)
        .filter(|r| r.y >= bar.y && r.y <= bar.y + bar.h)
        .chain([bar])
        .collect()
}

/// Minimise, maximise and close, as places in `raw`: up to three buttons at the right end of a strip.
fn caption_buttons(raw: &[Element]) -> Vec<usize> {
    let strips = caption_strips(raw);
    let own = |e: &Element| {
        strips.iter().any(|s| {
            e.role == "button"
                && within(Some(*s), e.rect)
                && e.rect.x + e.rect.w / 2 > s.x + s.w - 3 * e.rect.w
        })
    };
    (0..raw.len()).filter(|i| own(&raw[*i])).collect()
}

/// Named text directly above `e`: a line of its own, not a button beside it or an avatar.
fn sits_over(o: &Element, e: &Element) -> bool {
    let overlap = (o.rect.x + o.rect.w).min(e.rect.x + e.rect.w) - o.rect.x.max(e.rect.x);
    o.role != "image" && overlap > 0 && o.rect.y + o.rect.h / 2 <= e.rect.y
}

/// At least half of `r` lies over `column`'s width.
fn in_column(r: Rect, column: Rect) -> bool {
    let overlap = (r.x + r.w).min(column.x + column.w) - r.x.max(column.x);
    overlap * 2 >= r.w
}

/// What a box holds: its value, or the text inside it for an editor that reports none.
pub fn text_in(raw: &[Element], compose: &Element) -> String {
    if let Some(v) = &compose.value {
        return v.clone();
    }
    let parts: Vec<&str> = raw
        .iter()
        .filter(|e| e.key != compose.key && e.role == "text" && within(Some(compose.rect), e.rect))
        .map(|e| e.name.as_str())
        .collect();
    parts.join(" ")
}

/// Whether `shown` names `wanted`: their words in order, ignoring case and anything not a letter or a
/// digit, so "Mom" names "Mom ❤" and "Asha" does not name "Ashanti". An apostrophe stays inside its
/// word: "Mom's Boss" is someone else.
pub fn names(shown: &str, wanted: &str) -> bool {
    let apostrophe = |c: char| matches!(c, '\'' | '’');
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric() && !apostrophe(c))
            .map(|w| w.trim_matches(apostrophe))
            .filter(|w| !w.is_empty())
            .map(String::from)
            .collect()
    };
    let (shown, wanted) = (words(shown), words(wanted));
    !wanted.is_empty() && shown.windows(wanted.len()).any(|w| w == wanted.as_slice())
}

/// A name's words, lowercase, with nothing between them.
pub fn name_words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// How well a control's name fits the nearest of `phrases`, lowest best: the same, the phrase in it as
/// said, or all its words in any order. `None` if none of them.
pub fn name_rank(name: &str, phrases: &[String]) -> Option<usize> {
    let has = name_words(name);
    let fits = |p: &String| {
        let want = name_words(p);
        if want.is_empty() {
            None
        } else if has == want {
            Some(0)
        } else if has.windows(want.len()).any(|w| w == want.as_slice()) {
            Some(1)
        } else {
            want.iter().all(|w| has.contains(w)).then_some(2)
        }
    };
    phrases.iter().filter_map(fits).min()
}

/// Whitespace aside, so a read-back of an editor's text compares equal.
pub fn same_text(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// How many elements other than the box show this text.
pub fn shown_count(raw: &[Element], text: &str, compose: &Element) -> usize {
    let wanted: Vec<&str> = text.split_whitespace().collect();
    raw.iter()
        .filter(|e| {
            !wanted.is_empty() && e.role != "textbox" && !within(Some(compose.rect), e.rect)
        })
        .filter(|e| {
            let words: Vec<&str> = e.name.split_whitespace().collect();
            words.windows(wanted.len()).any(|w| w == wanted.as_slice())
        })
        .count()
}
