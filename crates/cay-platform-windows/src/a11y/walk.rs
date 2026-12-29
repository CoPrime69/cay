//! The bounded walk and the role names, free of OS calls.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use cay_platform::{ElemState, Element, Rect};

/// The most elements one read returns.
pub(super) const MAX_ELEMENTS: usize = 2000;
/// The most nodes one read looks at, shown or not.
pub(super) const MAX_NODES: usize = 6000;
/// The longest name or value kept. Read-back needs a whole message; the list cuts names far shorter.
pub(super) const MAX_TEXT_CHARS: usize = 8192;

/// One node of the tree, read through its app.
pub(super) trait Node: Sized {
    fn props(&self) -> Option<Props>;
    /// Its children, all in one call to the app. An error counts as none: it may just have gone.
    fn children(&self) -> Vec<Self>;
}

/// What a node reports, before the walk decides whether it is shown.
#[derive(Clone, Default)]
pub(super) struct Props {
    pub role: &'static str,
    pub name: String,
    pub rect: Rect,
    pub focused: bool,
    pub enabled: bool,
    pub password: bool,
    pub offscreen: bool,
    pub state: Option<ElemState>,
    /// See [`Element::same`].
    pub same: u64,
}

impl Props {
    /// As an element: a password field keeps no name, and every text is cut.
    pub fn element(self, key: u64, depth: u8) -> Element {
        Element {
            key,
            same: self.same,
            role: self.role.into(),
            name: if self.password {
                String::new()
            } else {
                cut_text(self.name)
            },
            rect: self.rect,
            depth,
            focused: self.focused,
            enabled: self.enabled,
            password: self.password,
            state: self.state,
            value: None,
        }
    }

    /// Plain containers with no name say nothing and cannot usefully be acted on. The document stays,
    /// since it marks where a browser's page starts.
    fn shown(&self) -> bool {
        !self.offscreen
            && (!self.name.is_empty() || !matches!(self.role, "group" | "pane" | "custom"))
    }

    /// What `refresh` reports as gone: an element a page has hidden keeps its name, and a chat that
    /// hid the old header and drew a new one must not read as unchanged.
    pub(super) fn gone(&self) -> bool {
        self.offscreen || self.rect.w <= 0 || self.rect.h <= 0
    }

    /// An offscreen node's children are offscreen too, unless it has no box of its own. What these
    /// roles hold is already in their name, and each call to the app costs a few milliseconds. A page's
    /// text is looked into: a heading and a label are text too, and hold links and boxes to use.
    fn descend(&self, in_page: bool) -> bool {
        let leaf = matches!(
            self.role,
            "image"
                | "button"
                | "link"
                | "checkbox"
                | "radio"
                | "separator"
                | "thumb"
                | "progressbar"
                | "scrollbar"
                | "titlebar"
        ) || (self.role == "text" && !in_page);
        !leaf && (!self.offscreen || self.rect.w <= 0 || self.rect.h <= 0)
    }
}

pub(super) fn cut_text(s: String) -> String {
    match s.char_indices().nth(MAX_TEXT_CHARS) {
        Some((end, _)) => s[..end].to_owned(),
        None => s,
    }
}

/// Breadth first from `root`, so a cut leaves the shallow elements, except that anything under a
/// document comes before anything outside it: a browser's page is what a read is for, and sits deeper
/// than its toolbars. One call per parent, and the clock is read between calls. A provider that hangs
/// inside a call is the caller's timeout's job. What it found comes back in the app's own order, each
/// element before what is in it, which is how a person reads it.
pub(super) fn walk<N: Node>(
    root: N,
    depth: u8,
    budget: Duration,
    now: &dyn Fn() -> Instant,
) -> Vec<(N, Props, u8)> {
    let end = now() + budget;
    // Each with its place under every one above it.
    let mut outside = VecDeque::from([(root, Vec::<u16>::new())]);
    let mut page = VecDeque::new();
    let mut looked = 0;
    let mut found = Vec::new();
    loop {
        let in_page = !page.is_empty();
        let Some((node, at)) = page.pop_front().or_else(|| outside.pop_front()) else {
            break;
        };
        if now() >= end || looked >= MAX_NODES || found.len() >= MAX_ELEMENTS {
            break;
        }
        looked += 1;
        let d = at.len() as u8;
        let Some(props) = node.props() else { continue };
        let kids = if d < depth && props.descend(in_page) {
            node.children()
        } else {
            Vec::new()
        };
        // BFS reads at most `MAX_NODES`, so no more than that need wait.
        let room = MAX_NODES.saturating_sub(page.len() + outside.len());
        let next = kids.into_iter().take(room).zip(0..).map(|(k, i)| {
            let mut place = at.clone();
            place.push(i);
            (k, place)
        });
        if in_page || props.role == "document" {
            page.extend(next);
        } else {
            outside.extend(next);
        }
        if props.shown() {
            found.push((at, node, props));
        }
    }
    found.sort_by(|(a, ..), (b, ..)| a.cmp(b));
    let depth = |at: &Vec<u16>| at.len() as u8;
    let found = found.into_iter();
    found.map(|(at, n, p)| (n, p, depth(&at))).collect()
}

/// A UIA control type id as a role: the ARIA spelling where one exists, so the classifier and the
/// extension's lists read the same words.
pub(super) fn role_name(control_type: i32) -> &'static str {
    match control_type {
        50000 => "button",
        50001 => "calendar",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "textbox",
        50005 => "link",
        50006 => "image",
        50007 => "listitem",
        50008 => "list",
        50009 => "menu",
        50010 => "menubar",
        50011 => "menuitem",
        50012 => "progressbar",
        50013 => "radio",
        50014 => "scrollbar",
        50015 => "slider",
        50016 => "spinbutton",
        50017 => "statusbar",
        50018 => "tablist",
        50019 => "tab",
        50020 => "text",
        50021 => "toolbar",
        50022 => "tooltip",
        50023 => "tree",
        50024 => "treeitem",
        50025 => "custom",
        50026 => "group",
        50027 => "thumb",
        50028 => "grid",
        50029 => "griditem",
        50030 => "document",
        50031 => "splitbutton",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "headeritem",
        50036 => "table",
        50037 => "titlebar",
        50038 => "separator",
        50039 => "semanticzoom",
        50040 => "appbar",
        _ => "custom",
    }
}

/// Whether a press inside something of this type is that thing's own, and not what it lies in.
pub(super) fn takes_a_press(control_type: i32) -> bool {
    matches!(
        role_name(control_type),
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[derive(Clone)]
    struct Fake {
        props: Props,
        kids: Vec<Fake>,
        visits: Rc<Cell<u32>>,
    }

    impl Node for Fake {
        fn props(&self) -> Option<Props> {
            Some(self.props.clone())
        }
        fn children(&self) -> Vec<Self> {
            self.visits.set(self.visits.get() + 1);
            self.kids.clone()
        }
    }

    fn node(role: &'static str, name: &str, kids: Vec<Fake>, visits: &Rc<Cell<u32>>) -> Fake {
        Fake {
            props: Props {
                role,
                name: name.into(),
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 10,
                    h: 10,
                },
                enabled: true,
                ..Props::default()
            },
            kids,
            visits: visits.clone(),
        }
    }

    fn names(root: Fake, depth: u8) -> Vec<(String, u8)> {
        let limit = Duration::from_secs(60);
        let found = walk(root, depth, limit, &Instant::now).into_iter();
        found.map(|(_, p, d)| (p.name, d)).collect()
    }

    #[test]
    fn it_reads_in_the_apps_order_and_stops_at_the_depth() {
        let v = Rc::new(Cell::new(0));
        let deep = node("button", "deep", vec![], &v);
        let b = node("list", "b", vec![deep], &v);
        let a = node("button", "a", vec![], &v);
        let root = node("window", "w", vec![b, a], &v);
        let all: Vec<_> = names(root.clone(), 9).into_iter().map(|x| x.0).collect();
        assert_eq!(all, ["w", "b", "deep", "a"]);
        let cut = names(root, 1);
        assert_eq!(cut.len(), 3, "the level at the depth is read, not below it");
        assert!(cut.iter().all(|x| x.1 <= 1));
    }

    #[test]
    fn a_page_is_read_before_the_browser_around_it_when_there_is_no_time_for_both() {
        let v = Rc::new(Cell::new(0));
        let deep = node("button", "in the page", vec![], &v);
        let doc = node("document", "page", vec![deep], &v);
        let holder = node("pane", "holder", vec![doc], &v);
        let bar = node(
            "toolbar",
            "bar",
            vec![node("button", "Back", vec![], &v)],
            &v,
        );
        let root = node("window", "w", vec![holder, bar], &v);
        let got: Vec<_> = names(root.clone(), 9).into_iter().map(|x| x.0).collect();
        assert_eq!(got, ["w", "holder", "page", "in the page", "bar", "Back"]);
        let start = Instant::now();
        let looks = Cell::new(0u32);
        let clock = || {
            looks.set(looks.get() + 1);
            start + Duration::from_millis(100) * looks.get()
        };
        let found = walk(root, 9, Duration::from_millis(550), &clock);
        let got: Vec<_> = found.into_iter().map(|(_, p, _)| p.name).collect();
        assert_eq!(got, ["w", "holder", "page", "in the page", "bar"]);
    }

    #[test]
    fn what_a_name_already_holds_costs_no_call() {
        let v = Rc::new(Cell::new(0));
        let inner = node("text", "inside", vec![], &v);
        let button = node("button", "Send", vec![inner], &v);
        let got: Vec<_> = names(button, 9).into_iter().map(|x| x.0).collect();
        assert_eq!(got, ["Send"]);
        assert_eq!(v.get(), 0);
    }

    #[test]
    fn a_link_in_a_pages_heading_is_found() {
        let v = Rc::new(Cell::new(0));
        let title = node("link", "The third episode", vec![], &v);
        let heading = node("text", "The third episode", vec![title], &v);
        let app = names(node("window", "w", vec![heading.clone()], &v), 9);
        assert_eq!(app.len(), 2, "an app's text holds nothing");
        let page = names(node("document", "page", vec![heading], &v), 9);
        assert_eq!(page.last().unwrap(), &("The third episode".into(), 2));
        assert_eq!(page.len(), 3);
    }

    #[test]
    fn nameless_containers_are_walked_but_not_shown() {
        let v = Rc::new(Cell::new(0));
        let inner = node("button", "ok", vec![], &v);
        let group = node("group", "", vec![inner], &v);
        let doc = node("document", "", vec![group], &v);
        let got: Vec<_> = names(doc, 9).into_iter().map(|x| x.0).collect();
        assert_eq!(got, ["", "ok"], "the document stays, the group does not");
    }

    #[test]
    fn an_offscreen_node_hides_its_children_unless_it_has_no_box() {
        let v = Rc::new(Cell::new(0));
        let kid = node("button", "kid", vec![], &v);
        let mut off = node("group", "off", vec![kid], &v);
        off.props.offscreen = true;
        assert!(names(off.clone(), 9).is_empty());
        off.props.rect = Rect::default();
        let got: Vec<_> = names(off, 9).into_iter().map(|x| x.0).collect();
        assert_eq!(got, ["kid"]);
    }

    #[test]
    fn the_budget_stops_the_walk_between_calls_and_keeps_what_it_has() {
        let v = Rc::new(Cell::new(0));
        let c = node("button", "c", vec![], &v);
        let b = node("list", "b", vec![c], &v);
        let a = node("list", "a", vec![b], &v);
        let start = Instant::now();
        let ticks = Cell::new(0u32);
        // Each look at the clock is 100 ms later: the end is at 350 ms, so a look at 300 ms is the last.
        let clock = || {
            ticks.set(ticks.get() + 1);
            start + Duration::from_millis(100) * ticks.get()
        };
        let found = walk(a, 9, Duration::from_millis(250), &clock);
        let out: Vec<_> = found.into_iter().map(|(_, p, _)| p.name).collect();
        assert_eq!(out, ["a", "b"]);
        assert_eq!(v.get(), 2, "no call after the budget ran out");
    }

    #[test]
    fn the_cap_ends_a_huge_page() {
        let v = Rc::new(Cell::new(0));
        let kids = vec![node("button", "x", vec![], &v); MAX_ELEMENTS + 50];
        let root = node("window", "w", kids, &v);
        assert_eq!(names(root, 9).len(), MAX_ELEMENTS);
    }

    #[test]
    fn an_element_a_page_hid_or_shrank_to_nothing_counts_as_gone() {
        let shown = Props {
            rect: Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 10,
            },
            ..Props::default()
        };
        assert!(!shown.gone());
        let hidden = Props {
            offscreen: true,
            ..shown.clone()
        };
        assert!(hidden.gone());
        assert!(Props::default().gone(), "no box");
    }

    #[test]
    fn a_password_field_keeps_no_name_and_long_text_is_cut() {
        let p = Props {
            role: "textbox",
            name: "secret hint".into(),
            password: true,
            ..Props::default()
        };
        let e = p.element(1, 0);
        assert!(e.name.is_empty() && e.password && e.value.is_none());
        let p = Props {
            name: "é".repeat(MAX_TEXT_CHARS + 9),
            ..Props::default()
        };
        assert_eq!(p.element(1, 0).name.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn roles_use_the_words_the_classifier_reads() {
        assert_eq!(role_name(50005), "link");
        assert_eq!(role_name(50019), "tab");
        assert_eq!(role_name(50011), "menuitem");
        assert_eq!(role_name(50024), "treeitem");
        assert_eq!(role_name(50014), "scrollbar");
        assert_eq!(role_name(50004), "textbox");
        assert_eq!(role_name(1), "custom");
    }
}
