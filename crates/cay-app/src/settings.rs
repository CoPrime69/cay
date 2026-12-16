//! The Settings window: what each group shows and what a press in it asks the coordinator for. It runs
//! on the UI thread and only draws what the coordinator last said is true, so a switch moves when the
//! change has happened. It lists only what this version can do.

use cay_platform::{
    Block, Chord, Control, ControlId, Dot, End, Field, Key, Mods, Page, PageInput, Row,
};

use crate::args::{DEFAULT_HOTKEY, DEFAULT_STOP, chord, chord_text};
use crate::island::{Switches, UiCommand};
use crate::keys::Provider;
use crate::strings::{self as k, s};

mod setup;

pub use self::setup::{Download, Setup};

/// Inside the frame; with Windows' own title bar it is 600 high.
const SIZE: (u16, u16) = (880, 568);
pub const SOURCE: &str = "https://github.com/CoPrime69/cay";

/// What is true now, as the coordinator knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub switches: Switches,
    /// `None` when Windows won't say.
    pub autostart: Option<bool>,
    pub hotkey: Option<Chord>,
    pub stop: Option<Chord>,
    /// The microphone picked; `None` follows Windows.
    pub mic: Option<String>,
    pub mics: Vec<String>,
    /// Who plans, as the settings file says it; `None` is nobody.
    pub planner: Option<String>,
    /// Who has a key in Credential Manager.
    pub keys: Vec<Provider>,
    pub parts: Vec<Part>,
    pub download: Download,
    /// The first run isn't over.
    pub setup: Option<Setup>,
    /// Why the last change did not happen or was not kept.
    pub trouble: Option<String>,
}

/// One thing the model path needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The keys of its name and of what it is for.
    pub name: &'static str,
    pub does: &'static str,
    pub size: u64,
    pub here: bool,
}

/// Which hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Command,
    Stop,
}

/// What Settings can have opened for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Source,
    DataFolder,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Group {
    #[default]
    General,
    Hotkeys,
    Voice,
    Planner,
    Agents,
    Models,
    About,
}

const GROUPS: [(Group, &str); 7] = [
    (Group::General, k::SET_GENERAL),
    (Group::Hotkeys, k::SET_HOTKEYS),
    (Group::Voice, k::SET_VOICE),
    (Group::Planner, k::SET_PLANNER),
    (Group::Agents, k::SET_AGENTS),
    (Group::Models, k::SET_MODELS),
    (Group::About, k::SET_ABOUT),
];

/// A group's id is this plus its place.
const NAV: u32 = 1;
const AUTOSTART: ControlId = ControlId(20);
const PREVIEW: ControlId = ControlId(21);
const CHANGE_HOTKEY: ControlId = ControlId(22);
const CHANGE_STOP: ControlId = ControlId(23);
const DEFAULT_KEYS: ControlId = ControlId(24);
const ENGLISH: ControlId = ControlId(25);
const CLOUD: ControlId = ControlId(26);
const SAVE_KEY: ControlId = ControlId(27);
const REMOVE_KEY: ControlId = ControlId(28);
const AGENTS: ControlId = ControlId(29);
const OPEN_SOURCE: ControlId = ControlId(30);
const OPEN_DATA: ControlId = ControlId(31);
const FETCH: ControlId = ControlId(32);
const SAVE_PLANNER: ControlId = ControlId(33);
const REMOVE_PLANNER: ControlId = ControlId(34);
const PICK_PLANNER: ControlId = ControlId(35);
/// On the Planner page, each of these plus a company's place in `Provider::ALL`.
const KEY_ADD: u32 = 50;
const KEY_SAVE: u32 = 60;
const KEY_REMOVE: u32 = 70;
/// Windows' own microphone, and then each one by its place.
const MIC: u32 = 100;

/// What a press in the window leads to.
#[derive(Debug, PartialEq)]
pub enum Act {
    Nothing,
    /// The page changed by itself.
    Redraw,
    Send(UiCommand),
    Close,
    /// The first run is over.
    Finish(UiCommand),
}

/// The open window.
#[derive(Default)]
pub struct Window {
    state: State,
    group: Group,
    /// The next key pressed is this one's new shortcut.
    asking: Option<Which>,
    /// Why the last key pressed can't be one.
    refused: Option<&'static str>,
    /// Whose key the Planner page's box takes. A page has one box, which otherwise takes who plans.
    adding: Option<Provider>,
    /// The first run, until it is over.
    flow: Option<setup::Flow>,
}

impl Window {
    pub fn set(&mut self, state: State) {
        self.flow = match (&state.setup, self.flow.take()) {
            (None, _) => None,
            (Some(_), Some(flow)) => Some(flow),
            (Some(setup), None) => Some(setup::Flow::new(setup, &state.download)),
        };
        self.state = state;
    }

    pub fn set_download(&mut self, d: Download) {
        self.state.download = d;
    }

    pub fn on_input(&mut self, input: PageInput) -> Act {
        match input {
            PageInput::Closed => Act::Close,
            PageInput::Key { key, mods } => self.on_key(key, mods),
            PageInput::Submit { id: SAVE_KEY, text } => {
                Act::Send(UiCommand::SaveKey(Provider::OpenAi, text))
            }
            PageInput::Submit {
                id: SAVE_PLANNER,
                text,
            } => {
                let text = String::from_utf8_lossy(&text.0).into_owned();
                Act::Send(UiCommand::SetPlanner(Some(text)))
            }
            PageInput::Submit { id, text } => match company(id, KEY_SAVE) {
                Some(provider) => {
                    self.adding = None;
                    Act::Send(UiCommand::SaveKey(provider, text))
                }
                None => Act::Nothing,
            },
            PageInput::Press(id) => self.on_press(id),
        }
    }

    fn on_press(&mut self, id: ControlId) -> Act {
        let was_asking = self.asking.take();
        self.refused = None;
        if let Some(flow) = &mut self.flow {
            if let Some(act) = flow.on_press(id) {
                self.state.trouble = None;
                return act;
            }
        } else if let Some((group, _)) = id.0.checked_sub(NAV).and_then(|i| GROUPS.get(i as usize))
        {
            self.group = *group;
            self.adding = None;
            self.state.trouble = None;
            return Act::Redraw;
        }
        let add = company(id, KEY_ADD);
        if add.is_some() || id == PICK_PLANNER {
            self.adding = add;
            return Act::Redraw;
        }
        if let Some(provider) = company(id, KEY_REMOVE) {
            return Act::Send(UiCommand::ForgetKey(provider));
        }
        let ask = |w| (was_asking != Some(w)).then_some(w);
        Act::Send(match id {
            AUTOSTART => UiCommand::ToggleAutostart,
            PREVIEW => UiCommand::TogglePreview,
            ENGLISH => UiCommand::ToggleEnglish,
            CLOUD => UiCommand::ToggleCloud,
            AGENTS => UiCommand::ToggleAgents,
            REMOVE_KEY => UiCommand::ForgetKey(Provider::OpenAi),
            REMOVE_PLANNER => UiCommand::SetPlanner(None),
            OPEN_SOURCE => UiCommand::Open(Link::Source),
            OPEN_DATA => UiCommand::Open(Link::DataFolder),
            DEFAULT_KEYS => UiCommand::DefaultHotkeys,
            FETCH => UiCommand::Download(None),
            CHANGE_HOTKEY | CHANGE_STOP => {
                self.asking = ask(if id == CHANGE_HOTKEY {
                    Which::Command
                } else {
                    Which::Stop
                });
                return Act::Redraw;
            }
            ControlId(MIC) => UiCommand::SetMic(None),
            ControlId(n) => {
                let picked = n.checked_sub(MIC + 1);
                match picked.and_then(|i| self.state.mics.get(i as usize)) {
                    Some(name) => UiCommand::SetMic(Some(name.clone())),
                    None => return Act::Nothing,
                }
            }
        })
    }

    fn on_key(&mut self, key: Key, mods: Mods) -> Act {
        let Some(which) = self.asking else {
            return Act::Nothing;
        };
        if key == Key::Escape && mods == Mods::default() {
            self.asking = None;
            self.refused = None;
            return Act::Redraw;
        }
        let pressed = Chord { key, mods };
        let other = match which {
            Which::Command => self.state.stop,
            Which::Stop => self.state.hotkey,
        };
        self.refused = if !usable(pressed) {
            Some(k::SET_KEY_PLAIN)
        } else if other == Some(pressed) {
            Some(k::SET_KEY_TAKEN)
        } else {
            self.asking = None;
            return Act::Send(UiCommand::SetHotkey(which, pressed));
        };
        Act::Redraw
    }

    pub fn page(&self) -> Page {
        if let (Some(flow), Some(setup)) = (&self.flow, &self.state.setup) {
            return self.setup_page(flow, setup);
        }
        let mut page = Page {
            title: s(k::SET_TITLE, &[]),
            size: SIZE,
            nav: GROUPS
                .iter()
                .zip(NAV..)
                .map(|((g, name), id)| control(ControlId(id), name, *g == self.group))
                .collect(),
            capture: self.asking.is_some(),
            ..Page::default()
        };
        let name = GROUPS.iter().find(|(g, _)| *g == self.group);
        page.blocks
            .push(Block::Heading(s(name.map_or("", |(_, n)| n), &[])));
        self.say_trouble(&mut page);
        match self.group {
            Group::General => self.general(&mut page),
            Group::Hotkeys => self.hotkeys(&mut page),
            Group::Voice => self.voice(&mut page),
            Group::Planner => self.planner(&mut page),
            Group::Agents => page.blocks.push(switch(
                AGENTS,
                k::SET_AGENTS_ON,
                k::SET_AGENTS_DETAIL,
                self.state.switches.agents,
            )),
            Group::Models => self.models(&mut page),
            Group::About => about(&mut page),
        }
        page
    }

    fn say_trouble(&self, page: &mut Page) {
        if let Some(t) = &self.state.trouble {
            page.blocks.push(Block::Row(Row {
                title: t.clone(),
                dot: Some(Dot::Attention),
                ..Row::default()
            }));
        }
    }

    fn general(&self, page: &mut Page) {
        if let Some(on) = self.state.autostart {
            page.blocks.push(switch(
                AUTOSTART,
                k::SET_AUTOSTART,
                k::SET_AUTOSTART_DETAIL,
                on,
            ));
        }
        page.blocks.push(switch(
            PREVIEW,
            k::SET_PREVIEW,
            k::SET_PREVIEW_DETAIL,
            self.state.switches.preview,
        ));
    }

    fn hotkeys(&self, page: &mut Page) {
        for (which, id, name, what, now) in [
            (
                Which::Command,
                CHANGE_HOTKEY,
                k::SET_HOTKEY,
                k::SET_HOTKEY_DETAIL,
                self.state.hotkey,
            ),
            (
                Which::Stop,
                CHANGE_STOP,
                k::SET_STOP,
                k::SET_STOP_DETAIL,
                self.state.stop,
            ),
        ] {
            let asking = self.asking == Some(which);
            let keys = now.map_or_else(|| s(k::SET_KEY_NONE, &[]), chord_name);
            page.blocks.push(Block::Row(Row {
                title: s(name, &[("keys", &keys)]),
                detail: if asking {
                    s(self.refused.unwrap_or(k::SET_KEY_PRESS), &[])
                } else if now.is_none() {
                    s(k::SET_KEY_HELD, &[])
                } else {
                    s(what, &[])
                },
                dot: (asking || now.is_none()).then_some(Dot::Attention),
                end: End::Button(control(
                    id,
                    if asking {
                        k::CARD_CANCEL
                    } else {
                        k::SET_CHANGE
                    },
                    false,
                )),
                ..Row::default()
            }));
        }
        let shipped = (Some(DEFAULT_HOTKEY), Some(DEFAULT_STOP));
        if (self.state.hotkey, self.state.stop) != shipped {
            page.footer
                .push(control(DEFAULT_KEYS, k::SET_DEFAULTS, false));
        }
    }

    fn voice(&self, page: &mut Page) {
        let state = &self.state;
        page.blocks.push(Block::Section(s(k::SET_CLOUD, &[])));
        page.blocks.push(Block::Text(s(k::SET_CLOUD_ABOUT, &[])));
        if state.keys.contains(&Provider::OpenAi) {
            page.blocks.push(switch(
                CLOUD,
                k::SET_CLOUD_ON,
                k::SET_CLOUD_DETAIL,
                state.switches.cloud,
            ));
            page.blocks.push(Block::Row(Row {
                title: s(k::SET_KEY, &[]),
                detail: s(k::SET_KEY_DETAIL, &[]),
                end: End::Button(control(REMOVE_KEY, k::SET_REMOVE, false)),
                ..Row::default()
            }));
        } else {
            page.blocks.push(Block::Field(Field {
                label: s(k::SET_KEY_PASTE, &[]),
                secret: true,
                button: control(SAVE_KEY, k::SET_SAVE, true),
            }));
        }
        page.blocks.push(Block::Section(s(k::SET_LANGUAGE, &[])));
        page.blocks.push(switch(
            ENGLISH,
            k::SET_ENGLISH,
            k::SET_ENGLISH_DETAIL,
            state.switches.english,
        ));
        page.blocks.push(Block::Section(s(k::SET_MIC, &[])));
        let pick = |id, title, on| {
            Block::Row(Row {
                title,
                end: End::Pick {
                    id: ControlId(id),
                    on,
                },
                ..Row::default()
            })
        };
        let default = s(k::SET_MIC_DEFAULT, &[]);
        page.blocks.push(pick(MIC, default, state.mic.is_none()));
        for (name, id) in state.mics.iter().zip(MIC + 1..) {
            let on = state.mic.as_ref() == Some(name);
            page.blocks.push(pick(id, name.clone(), on));
        }
        // Unplugged, or named by hand in the file: say so, since Cay can't hear through it.
        if let Some(gone) = state.mic.as_ref().filter(|m| !state.mics.contains(m)) {
            page.blocks.push(Block::Row(Row {
                title: gone.clone(),
                detail: s(k::SET_MIC_GONE, &[]),
                dot: Some(Dot::Attention),
                ..Row::default()
            }));
        }
    }

    fn planner(&self, page: &mut Page) {
        let state = &self.state;
        let row = |title, detail, id, label| {
            Block::Row(Row {
                title,
                detail,
                end: End::Button(control(id, label, false)),
                ..Row::default()
            })
        };
        let field = |label, secret, id| {
            Block::Field(Field {
                label,
                secret,
                button: control(id, k::SET_SAVE, true),
            })
        };
        page.blocks.push(Block::Text(s(k::SET_PLANNER_ABOUT, &[])));
        let now = s(k::SET_PLANNER_NOW, &[]);
        page.blocks.push(match &state.planner {
            Some(who) => row(now, who.clone(), REMOVE_PLANNER, k::SET_REMOVE),
            None => Block::Row(Row {
                title: now,
                detail: s(k::SET_PLANNER_NONE, &[]),
                ..Row::default()
            }),
        });
        page.blocks.push(if self.adding.is_none() {
            field(s(k::SET_PLANNER_PASTE, &[]), false, SAVE_PLANNER)
        } else {
            let title = s(k::SET_PLANNER_PICK, &[]);
            row(title, String::new(), PICK_PLANNER, k::SET_CHANGE)
        });
        page.blocks
            .push(Block::Section(s(k::SET_PLANNER_KEYS, &[])));
        for (provider, i) in Provider::ALL.into_iter().zip(0..) {
            let say = |key| s(key, &[("company", provider.name())]);
            let title = say(k::SET_PLANNER_KEY);
            page.blocks.push(if state.keys.contains(&provider) {
                let detail = match provider {
                    Provider::OpenAi => k::SET_KEY_DETAIL,
                    _ => k::SET_PLANNER_KEY_SAVED,
                };
                row(title, say(detail), ControlId(KEY_REMOVE + i), k::SET_REMOVE)
            } else if self.adding == Some(provider) {
                let label = say(k::SET_PLANNER_KEY_PASTE);
                field(label, true, ControlId(KEY_SAVE + i))
            } else {
                let detail = say(k::SET_PLANNER_KEY_NONE);
                row(title, detail, ControlId(KEY_ADD + i), k::SET_ADD)
            });
        }
    }

    fn models(&self, page: &mut Page) {
        page.blocks.push(Block::Text(s(k::SET_MODELS_ABOUT, &[])));
        for p in &self.state.parts {
            let here = if p.here {
                k::SET_INSTALLED
            } else {
                k::SET_MISSING
            };
            page.blocks.push(Block::Row(Row {
                title: s(p.name, &[]),
                detail: s(p.does, &[("size", &size(p.size))]),
                dot: Some(if p.here { Dot::Good } else { Dot::Attention }),
                end: End::Text(s(here, &[])),
                ..Row::default()
            }));
        }
        let running = matches!(self.state.download, Download::Running { .. });
        if running || matches!(self.state.download, Download::Failed(_)) {
            let row = setup::progress(&self.state.download);
            page.blocks.push(Block::Row(row));
        }
        if !running && self.state.parts.iter().any(|p| !p.here) {
            page.footer
                .push(control(FETCH, k::SET_DOWNLOAD_BUTTON, true));
        }
    }
}

/// The company whose button this is, among those that start at `first`.
fn company(id: ControlId, first: u32) -> Option<Provider> {
    let i = id.0.checked_sub(first)?;
    Provider::ALL.get(i as usize).copied()
}

fn about(page: &mut Page) {
    let version = env!("CARGO_PKG_VERSION");
    page.blocks.push(Block::Row(Row {
        title: s(k::SET_VERSION, &[("version", version)]),
        detail: s(k::SET_LICENCE, &[]),
        ..Row::default()
    }));
    for (id, title, detail) in [
        (OPEN_SOURCE, k::SET_SOURCE, k::SET_SOURCE_DETAIL),
        (OPEN_DATA, k::SET_DATA, k::SET_DATA_DETAIL),
    ] {
        page.blocks.push(Block::Row(Row {
            title: s(title, &[]),
            detail: s(detail, &[]),
            end: End::Button(control(id, k::SET_OPEN, false)),
            ..Row::default()
        }));
    }
}

fn control(id: ControlId, key: &str, primary: bool) -> Control {
    Control {
        id,
        label: s(key, &[]),
        primary,
    }
}

fn switch(id: ControlId, title: &str, detail: &str, on: bool) -> Block {
    Block::Row(Row {
        title: s(title, &[]),
        detail: s(detail, &[]),
        end: End::Switch { id, on },
        ..Row::default()
    })
}

/// A shortcut the file can hold and that takes no ordinary typing away from every app: Shift with a
/// letter is how a capital is typed.
fn usable(c: Chord) -> bool {
    let strong = c.mods.ctrl || c.mods.alt || c.mods.win || matches!(c.key, Key::F(_));
    strong && chord(&chord_text(c)) == Some(c)
}

/// A chord as a person reads it: "Ctrl+Alt+Space".
pub fn chord_name(c: Chord) -> String {
    let capital = |part: &str| {
        let mut letters = part.chars();
        letters
            .next()
            .map(|f| f.to_uppercase().chain(letters).collect::<String>())
            .unwrap_or_default()
    };
    let parts: Vec<String> = chord_text(c).split('+').map(capital).collect();
    parts.join("+")
}

pub fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b => format!("{} MB", b.div_ceil(1_000_000)),
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::Secret;

    use super::*;

    const CTRL: Mods = Mods {
        ctrl: true,
        alt: false,
        shift: false,
        win: false,
    };

    fn window() -> Window {
        Window {
            state: State {
                hotkey: Some(DEFAULT_HOTKEY),
                stop: Some(DEFAULT_STOP),
                autostart: Some(false),
                mics: vec!["Headset".into(), "Webcam".into()],
                ..State::default()
            },
            ..Window::default()
        }
    }

    fn press(w: &mut Window, id: ControlId) -> Act {
        w.on_input(PageInput::Press(id))
    }

    fn go(w: &mut Window, group: Group) {
        let i = GROUPS.iter().position(|(g, _)| *g == group).unwrap();
        assert_eq!(press(w, ControlId(NAV + i as u32)), Act::Redraw);
    }

    fn rows(p: &Page) -> Vec<&Row> {
        let mut out = Vec::new();
        for b in &p.blocks {
            if let Block::Row(r) = b {
                out.push(r);
            }
        }
        out
    }

    #[test]
    fn a_switch_waits_for_the_coordinator_before_it_moves() {
        let mut w = window();
        let on = |w: &Window| {
            let want = End::Switch {
                id: PREVIEW,
                on: true,
            };
            rows(&w.page()).iter().any(|r| r.end == want)
        };
        assert_eq!(press(&mut w, PREVIEW), Act::Send(UiCommand::TogglePreview));
        assert!(!on(&w));
        let mut state = w.state.clone();
        state.switches.preview = true;
        w.set(state);
        assert!(on(&w));
    }

    #[test]
    fn a_new_shortcut_needs_a_modifier_and_must_be_free() {
        let mut w = window();
        go(&mut w, Group::Hotkeys);
        let key = |w: &mut Window, key, mods| w.on_input(PageInput::Key { key, mods });
        assert_eq!(key(&mut w, Key::Char('k'), CTRL), Act::Nothing);
        press(&mut w, CHANGE_HOTKEY);
        assert!(w.page().capture);
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        for (k, m) in [
            (Key::Char('k'), Mods::default()),
            (Key::Char('k'), shift),
            (Key::Enter, CTRL),
            (DEFAULT_STOP.key, DEFAULT_STOP.mods),
        ] {
            assert_eq!(key(&mut w, k, m), Act::Redraw);
            assert!(w.page().capture, "still asking");
        }
        let chord = Chord {
            key: Key::Char('k'),
            mods: CTRL,
        };
        assert_eq!(
            key(&mut w, chord.key, chord.mods),
            Act::Send(UiCommand::SetHotkey(Which::Command, chord))
        );
        assert!(!w.page().capture);
    }

    #[test]
    fn escape_and_the_same_button_keep_the_old_shortcut() {
        let mut w = window();
        go(&mut w, Group::Hotkeys);
        press(&mut w, CHANGE_STOP);
        let esc = PageInput::Key {
            key: Key::Escape,
            mods: Mods::default(),
        };
        assert_eq!(w.on_input(esc), Act::Redraw);
        assert!(!w.page().capture);
        press(&mut w, CHANGE_STOP);
        press(&mut w, CHANGE_STOP);
        assert!(!w.page().capture);
        // Moving to another group ends it too.
        press(&mut w, CHANGE_STOP);
        go(&mut w, Group::Voice);
        assert!(!w.page().capture);
    }

    #[test]
    fn cloud_speech_has_no_switch_until_a_key_is_saved() {
        let mut w = window();
        go(&mut w, Group::Voice);
        let switch = |w: &Window| {
            let page = w.page();
            let there = rows(&page)
                .iter()
                .any(|r| matches!(r.end, End::Switch { id: CLOUD, .. }));
            let field = page.blocks.iter().any(|b| matches!(b, Block::Field(_)));
            (there, field)
        };
        assert_eq!(switch(&w), (false, true));
        let text = Secret(b"sk-x".to_vec());
        let sent = w.on_input(PageInput::Submit {
            id: SAVE_KEY,
            text: text.clone(),
        });
        assert_eq!(sent, Act::Send(UiCommand::SaveKey(Provider::OpenAi, text)));
        w.state.keys = vec![Provider::OpenAi];
        assert_eq!(switch(&w), (true, false));
    }

    #[test]
    fn the_planner_page_has_one_box_at_a_time() {
        let mut w = window();
        go(&mut w, Group::Planner);
        let boxes = |w: &Window| -> Vec<(u32, bool)> {
            let blocks = w.page().blocks;
            let fields = blocks.iter().filter_map(|b| match b {
                Block::Field(f) => Some((f.button.id.0, f.secret)),
                _ => None,
            });
            fields.collect()
        };
        let submit = |w: &mut Window, id, text: &str| {
            let text = Secret(text.into());
            w.on_input(PageInput::Submit { id, text })
        };
        assert_eq!(boxes(&w), [(SAVE_PLANNER.0, false)]);
        assert_eq!(
            submit(&mut w, SAVE_PLANNER, "cli:sonnet"),
            Act::Send(UiCommand::SetPlanner(Some("cli:sonnet".into())))
        );
        for (p, i) in Provider::ALL.into_iter().zip(0..) {
            let save = ControlId(KEY_SAVE + i);
            assert_eq!(press(&mut w, ControlId(KEY_ADD + i)), Act::Redraw);
            assert_eq!(boxes(&w), [(save.0, true)]);
            assert_eq!(
                submit(&mut w, save, "k"),
                Act::Send(UiCommand::SaveKey(p, Secret(b"k".to_vec())))
            );
            assert_eq!(boxes(&w), [(SAVE_PLANNER.0, false)]);
            assert_eq!(
                press(&mut w, ControlId(KEY_REMOVE + i)),
                Act::Send(UiCommand::ForgetKey(p))
            );
        }
        press(&mut w, ControlId(KEY_ADD));
        press(&mut w, PICK_PLANNER);
        assert_eq!(boxes(&w), [(SAVE_PLANNER.0, false)]);
        w.state.planner = Some("cli:sonnet".into());
        w.state.keys = Provider::ALL.to_vec();
        let page = w.page();
        assert!(rows(&page).iter().any(|r| r.detail == "cli:sonnet"));
        let removes = rows(&page)
            .iter()
            .filter(|r| matches!(&r.end, End::Button(c) if c.label == "Remove"))
            .count();
        assert_eq!(removes, 1 + Provider::ALL.len());
        assert_eq!(
            press(&mut w, REMOVE_PLANNER),
            Act::Send(UiCommand::SetPlanner(None))
        );
    }

    #[test]
    fn a_microphone_is_picked_by_its_row_and_a_lost_one_is_said() {
        let mut w = window();
        go(&mut w, Group::Voice);
        assert_eq!(
            press(&mut w, ControlId(MIC + 2)),
            Act::Send(UiCommand::SetMic(Some("Webcam".into())))
        );
        assert_eq!(
            press(&mut w, ControlId(MIC)),
            Act::Send(UiCommand::SetMic(None))
        );
        assert_eq!(press(&mut w, ControlId(MIC + 3)), Act::Nothing);
        w.state.mic = Some("Old one".into());
        assert!(rows(&w.page()).iter().any(|r| r.title == "Old one"));
    }

    #[test]
    fn every_id_on_a_page_is_there_once() {
        let mut w = window();
        w.state.parts = vec![Part {
            name: k::PART_SPEECH,
            does: k::PART_SPEECH_DOES,
            size: 1,
            here: false,
        }];
        for saved in [false, true] {
            w.state.keys = if saved {
                Provider::ALL.to_vec()
            } else {
                Vec::new()
            };
            w.state.planner = saved.then(|| "cli:sonnet".into());
            w.state.hotkey = None;
            for (g, _) in GROUPS {
                go(&mut w, g);
                let p = w.page();
                let mut ids: Vec<u32> = p.nav.iter().chain(&p.footer).map(|c| c.id.0).collect();
                ids.extend(p.blocks.iter().filter_map(|b| match b {
                    Block::Row(Row {
                        end: End::Button(c),
                        ..
                    }) => Some(c.id.0),
                    Block::Row(Row {
                        end: End::Switch { id, .. } | End::Pick { id, .. },
                        ..
                    }) => Some(id.0),
                    Block::Field(f) => Some(f.button.id.0),
                    _ => None,
                }));
                let count = ids.len();
                ids.sort_unstable();
                ids.dedup();
                assert_eq!(ids.len(), count, "{g:?}");
            }
        }
    }

    #[test]
    fn a_chord_and_a_size_read_well() {
        assert_eq!(chord_name(DEFAULT_HOTKEY), "Ctrl+Space");
        assert_eq!(chord_name(DEFAULT_STOP), "Ctrl+Alt+Shift+Backspace");
        assert_eq!(size(1_107_408_704), "1.1 GB");
        assert_eq!(size(19_662_606), "20 MB");
    }
}
