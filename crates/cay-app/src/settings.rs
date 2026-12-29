//! The Settings window: what each group shows and what a press in it asks the coordinator for. It runs
//! on the UI thread and only draws what the coordinator last said is true, so a switch moves when the
//! change has happened. It lists only what this version can do.

use std::time::{Duration, SystemTime};

use cay_platform::{
    Block, Chord, Control, ControlId, Dot, End, Field, Key, Mods, Page, PageInput, Row,
};

use cay_skill_api::memory::{Learn, MemoryId, MemoryRow};

use crate::args::{DEFAULT_HOTKEY, DEFAULT_STOP, chord, chord_text};
use crate::donate::{self, Clip, ClipId, Ticked, Wish};
use crate::island::{Switches, UiCommand};
use crate::keys::Provider;
use crate::planner::Choice;
use crate::prefs::Sounds;
use crate::strings::{self as k, s};

mod setup;

pub use self::setup::{Download, Setup};

/// Inside the frame; with Windows' own title bar it is 600 high.
const SIZE: (u16, u16) = (880, 568);
pub const SOURCE: &str = "https://github.com/CoPrime69/cay";

/// What is true now, as the coordinator knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The status to mend, by its string: the window goes to its page.
    pub mend: Option<&'static str>,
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
    pub donation: Donation,
    /// Programs that are never taken for a game, by file name.
    pub not_games: Vec<String>,
    /// What Cay remembers: names, then notes.
    pub memories: Vec<MemoryRow>,
    /// Why the last change did not happen or was not kept.
    pub trouble: Option<String>,
}

/// What the voice donation page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Donation {
    /// The sentence to read next; `None` until the user agrees.
    pub sentence: Option<&'static str>,
    /// It is being recorded.
    pub reading: bool,
    /// The newest first.
    pub clips: Vec<Clip>,
    /// Recordings go to Cay's maintainer.
    pub sends: bool,
    /// They agreed to an earlier text, and may want what was recorded then deleted.
    pub agreed_before: bool,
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
    Memory,
    Donation,
    Agents,
    Models,
    About,
}

const GROUPS: [(Group, &str); 9] = [
    (Group::General, k::SET_GENERAL),
    (Group::Hotkeys, k::SET_HOTKEYS),
    (Group::Voice, k::SET_VOICE),
    (Group::Planner, k::SET_PLANNER),
    (Group::Memory, k::SET_MEMORY),
    (Group::Donation, k::SET_DONATION),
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
const SESSIONS: ControlId = ControlId(36);
const ALOUD: ControlId = ControlId(37);
/// On the Planner page, each of these plus a company's place in `Provider::ALL`.
const KEY_ADD: u32 = 70;
const KEY_SAVE: u32 = 80;
const KEY_REMOVE: u32 = 90;
const KEY_USE: u32 = 40;
const ADULT: ControlId = ControlId(50);
const IN_INDIA: ControlId = ControlId(51);
const AGREE: ControlId = ControlId(52);
const READ: ControlId = ControlId(53);
const SKIP: ControlId = ControlId(54);
const WITHDRAW: ControlId = ControlId(55);
const WITHDRAW_SURE: ControlId = ControlId(56);
const PLAY: ControlId = ControlId(57);
const DELETE: ControlId = ControlId(58);
const MORE: ControlId = ControlId(59);
const ADD_MEMORY: ControlId = ControlId(63);
/// Deletes the one that was asked about.
const DELETE_MEMORY: ControlId = ControlId(64);
/// Each memory by its place, past any number of recordings.
const MEMORY: u32 = 1_000_000;
/// Saves each one's new text. The box is cleared when its button changes, so no two share one.
const CHANGE_MEMORY: u32 = 2_000_000;
/// The button on each one's row that asks before it deletes.
const DROP_MEMORY: u32 = 3_000_000;
/// This plus a choice's place in `Sounds::EVERY`.
const SOUNDS: u32 = 60;
/// Each recording by its place, far past any number of microphones.
const CLIP: u32 = 10_000;
/// How many recordings show before "Show more".
const SHOWN: usize = 20;
/// Windows' own microphone, and then each one by its place.
const MIC: u32 = 100;

/// Each program that isn't a game, by its place.
const NOT_GAME: u32 = 5_000;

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
    ticked: Ticked,
    /// Turning donation off was pressed once, and deletes everything when pressed again.
    sure: bool,
    /// The recording whose buttons show.
    clip: Option<ClipId>,
    /// The memory being changed, whose box shows.
    memory: Option<MemoryId>,
    /// The one to delete if the user says so once more. Nothing brings it back.
    dropping: Option<MemoryId>,
    /// How many more than [`SHOWN`] show.
    more: usize,
}

impl Window {
    pub fn set(&mut self, state: State) {
        self.flow = match (&state.setup, self.flow.take()) {
            (None, _) => None,
            (Some(_), Some(flow)) => Some(flow),
            (Some(setup), None) => Some(setup::Flow::new(setup, &state.download)),
        };
        if let Some(status) = state.mend {
            self.go_to(match status {
                k::STATUS_NO_MIC => Group::Voice,
                k::STATUS_GPU_TIER2
                | k::STATUS_GPU_BUSY
                | k::STATUS_CARD_FAILED
                | k::STATUS_MEMORY_LIMIT => Group::Models,
                _ => Group::Planner,
            });
        }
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
            PageInput::Submit { id, text } if id == ADD_MEMORY || id.0 >= CHANGE_MEMORY => {
                let text = String::from_utf8_lossy(&text.0).trim().to_owned();
                let instead = self.memory.take().filter(|_| id != ADD_MEMORY);
                if text.is_empty() {
                    return Act::Redraw;
                }
                Act::Send(UiCommand::Remember(text, instead))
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

    /// Nothing half done on the page before comes along.
    fn go_to(&mut self, group: Group) {
        self.group = group;
        self.asking = None;
        self.refused = None;
        self.sure = false;
        self.adding = None;
        self.ticked = Ticked::default();
        self.more = 0;
        self.memory = None;
        self.dropping = None;
    }

    fn on_press(&mut self, id: ControlId) -> Act {
        let was_asking = self.asking.take();
        self.refused = None;
        let was_sure = std::mem::take(&mut self.sure);
        if let Some(flow) = &mut self.flow {
            if let Some(act) = flow.on_press(id) {
                self.state.trouble = None;
                return act;
            }
        } else if let Some((group, _)) = id.0.checked_sub(NAV).and_then(|i| GROUPS.get(i as usize))
        {
            self.go_to(*group);
            self.state.trouble = None;
            return Act::Redraw;
        }
        let add = company(id, KEY_ADD);
        if add.is_some() || id == PICK_PLANNER {
            self.adding = add;
            return Act::Redraw;
        }
        if let Some(provider) = company(id, KEY_USE) {
            let usual = Choice::usual(provider).to_string();
            return Act::Send(UiCommand::SetPlanner(Some(usual)));
        }
        if let Some(provider) = company(id, KEY_REMOVE) {
            return Act::Send(UiCommand::ForgetKey(provider));
        }
        let ask = |w| (was_asking != Some(w)).then_some(w);
        Act::Send(match id {
            AUTOSTART => UiCommand::ToggleAutostart,
            PREVIEW => UiCommand::TogglePreview,
            ENGLISH => UiCommand::ToggleEnglish,
            SESSIONS => UiCommand::ToggleSessions,
            ALOUD => UiCommand::ToggleAloud,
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
            ADULT | IN_INDIA => {
                let tick = if id == ADULT {
                    &mut self.ticked.adult
                } else {
                    &mut self.ticked.in_india
                };
                *tick = !*tick;
                return Act::Redraw;
            }
            AGREE => UiCommand::Donate(Wish::Agree(std::mem::take(&mut self.ticked))),
            READ if self.state.donation.reading => UiCommand::Donate(Wish::Finish),
            READ => UiCommand::Donate(Wish::Read),
            SKIP => UiCommand::Donate(Wish::Skip),
            WITHDRAW => {
                self.sure = !was_sure;
                return Act::Redraw;
            }
            WITHDRAW_SURE => UiCommand::Donate(Wish::Withdraw),
            PLAY | DELETE => match self.clip.clone() {
                Some(clip) if id == PLAY => UiCommand::Donate(Wish::Play(clip)),
                Some(clip) => UiCommand::Donate(Wish::Delete(clip)),
                None => return Act::Nothing,
            },
            DELETE_MEMORY => match self.dropping.take() {
                Some(id) => UiCommand::Forget(id),
                None => return Act::Nothing,
            },
            ControlId(n) if n >= DROP_MEMORY => {
                let picked = self.state.memories.get((n - DROP_MEMORY) as usize);
                self.dropping = picked.map(|m| m.id.clone());
                self.memory = None;
                return Act::Redraw;
            }
            // Edit, and Cancel for both.
            ControlId(n) if n >= MEMORY => {
                let picked = self.state.memories.get((n - MEMORY) as usize);
                let picked = picked.map(|m| m.id.clone());
                let open = [self.memory.take(), self.dropping.take()];
                self.memory = picked.filter(|p| !open.iter().flatten().any(|o| o == p));
                return Act::Redraw;
            }
            MORE => {
                self.more += SHOWN;
                return Act::Redraw;
            }
            ControlId(n) if n >= CLIP => {
                let picked = self.state.donation.clips.get((n - CLIP) as usize);
                let picked = picked.map(|c| c.id.clone());
                self.clip = picked.filter(|p| self.clip.as_ref() != Some(p));
                return Act::Redraw;
            }
            ControlId(n @ SOUNDS..=62) => {
                UiCommand::SetSounds(Sounds::EVERY[(n - SOUNDS) as usize])
            }
            ControlId(n) if n >= NOT_GAME => {
                match self.state.not_games.get((n - NOT_GAME) as usize) {
                    Some(name) => UiCommand::MayBeAGame(name.clone()),
                    None => return Act::Nothing,
                }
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
            Group::Memory => self.memory(&mut page),
            Group::Donation => self.donation(&mut page),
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
        page.blocks.push(Block::Section(s(k::SET_SOUNDS, &[])));
        for (sounds, id) in Sounds::EVERY.into_iter().zip(SOUNDS..) {
            let (title, detail) = match sounds {
                Sounds::All => (k::SET_SOUNDS_ALL, k::SET_SOUNDS_ALL_DETAIL),
                Sounds::Safety => (k::SET_SOUNDS_SAFETY, k::SET_SOUNDS_SAFETY_DETAIL),
                Sounds::None => (k::SET_SOUNDS_NONE, k::SET_SOUNDS_NONE_DETAIL),
            };
            page.blocks.push(Block::Row(Row {
                title: s(title, &[]),
                detail: s(detail, &[]),
                end: End::Pick {
                    id: ControlId(id),
                    on: self.state.switches.sounds == sounds,
                },
                ..Row::default()
            }));
        }
        if !self.state.not_games.is_empty() {
            page.blocks.push(Block::Section(s(k::SET_NOT_GAMES, &[])));
        }
        for (name, id) in self.state.not_games.iter().zip(NOT_GAME..) {
            page.blocks.push(Block::Row(Row {
                title: name.clone(),
                detail: s(k::SET_NOT_GAMES_DETAIL, &[]),
                end: End::Button(control(ControlId(id), k::SET_REMOVE, false)),
                ..Row::default()
            }));
        }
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
        page.blocks.push(Block::Section(s(k::SET_TALK, &[])));
        page.blocks.push(switch(
            SESSIONS,
            k::SET_SESSIONS,
            k::SET_SESSIONS_DETAIL,
            !state.switches.one_command,
        ));
        page.blocks.push(switch(
            ALOUD,
            k::SET_ALOUD,
            k::SET_ALOUD_DETAIL,
            !state.switches.silent,
        ));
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
                ..Field::default()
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

    fn donation(&self, page: &mut Page) {
        let d = &self.state.donation;
        let Some(sentence) = d.sentence else {
            return self.consent(page);
        };
        let row = |title, detail: String, id, label| {
            Block::Row(Row {
                title,
                detail,
                end: End::Button(control(id, label, false)),
                ..Row::default()
            })
        };
        let n = d.clips.len().to_string();
        let blocks = &mut page.blocks;
        blocks.push(Block::Row(if self.sure {
            Row {
                title: s(k::DONATE_SURE, &[("n", &n)]),
                detail: s(
                    if d.sends {
                        k::DONATE_SURE_SENT
                    } else {
                        k::DONATE_SURE_DETAIL
                    },
                    &[],
                ),
                dot: Some(Dot::Attention),
                end: End::Button(control(WITHDRAW_SURE, k::DONATE_DELETE_ALL, false)),
                ..Row::default()
            }
        } else {
            Row {
                title: s(k::DONATE_ON, &[]),
                detail: s(
                    if d.sends {
                        k::DONATE_ON_SENDS
                    } else {
                        k::DONATE_ON_DETAIL
                    },
                    &[],
                ),
                dot: Some(Dot::Good),
                end: End::Button(control(WITHDRAW, k::DONATE_OFF, false)),
                ..Row::default()
            }
        }));
        blocks.push(Block::Section(s(k::DONATE_READ, &[])));
        blocks.push(Block::Text(s(k::DONATE_READ_ABOUT, &[])));
        let (detail, label) = if d.reading {
            (k::DONATE_LISTENING, k::DONATE_DONE)
        } else {
            (k::DONATE_READY, k::DONATE_RECORD)
        };
        blocks.push(row(sentence.into(), s(detail, &[]), READ, label));
        if !d.reading {
            let title = s(k::DONATE_ANOTHER, &[]);
            blocks.push(row(title, String::new(), SKIP, k::DONATE_SKIP));
        }
        blocks.push(Block::Section(s(k::DONATE_CLIPS, &[("n", &n)])));
        if d.clips.is_empty() {
            blocks.push(Block::Text(s(k::DONATE_NONE, &[])));
        }
        let now = SystemTime::now();
        let shown = SHOWN + self.more;
        for (c, id) in d.clips.iter().zip(CLIP..).take(shown) {
            let open = self.clip.as_ref() == Some(&c.id);
            let title = c
                .read
                .map_or_else(|| s(k::DONATE_COMMAND, &[]), str::to_owned);
            let seconds = c.length.as_secs().max(1).to_string();
            let age = age(now.duration_since(c.at).unwrap_or_default());
            let detail = s(k::DONATE_CLIP, &[("age", &age), ("seconds", &seconds)]);
            let label = if open { k::DONATE_HIDE } else { k::DONATE_SHOW };
            blocks.push(row(title, detail, ControlId(id), label));
            if open {
                let title = s(k::DONATE_PLAY_IT, &[]);
                blocks.push(row(title, String::new(), PLAY, k::DONATE_PLAY));
                let title = s(k::DONATE_DELETE_IT, &[]);
                blocks.push(row(title, String::new(), DELETE, k::DONATE_DELETE));
            }
        }
        if d.clips.len() > shown {
            page.footer.push(control(MORE, k::DONATE_MORE, false));
        }
    }

    fn consent(&self, page: &mut Page) {
        let d = &self.state.donation;
        let text = donate::consent(d.sends);
        page.blocks
            .extend(text.trim().split("\n\n").map(|p| Block::Text(p.into())));
        for (id, title, on) in [
            (ADULT, k::DONATE_ADULT, self.ticked.adult),
            (IN_INDIA, k::DONATE_IN_INDIA, self.ticked.in_india),
        ] {
            page.blocks.push(Block::Row(Row {
                title: s(title, &[]),
                end: End::Switch { id, on },
                ..Row::default()
            }));
        }
        if self.ticked.adult && self.ticked.in_india {
            page.blocks.push(Block::Row(Row {
                title: s(k::DONATE_KEEP, &[]),
                end: End::Button(control(AGREE, k::DONATE_AGREE, true)),
                ..Row::default()
            }));
        } else {
            page.blocks.push(Block::Text(s(k::DONATE_TICK_BOTH, &[])));
        }
        if d.agreed_before {
            let (id, label) = if self.sure {
                (WITHDRAW_SURE, k::DONATE_DELETE_ALL)
            } else {
                (WITHDRAW, k::DONATE_DELETE)
            };
            page.blocks.push(Block::Row(Row {
                title: s(k::DONATE_EARLIER, &[]),
                detail: s(k::DONATE_EARLIER_DETAIL, &[]),
                end: End::Button(control(id, label, false)),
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
                ..Field::default()
            })
        };
        page.blocks.push(Block::Text(s(k::SET_PLANNER_ABOUT, &[])));
        let now = s(k::SET_PLANNER_NOW, &[]);
        let plans = state.planner.as_deref().and_then(Choice::read);
        page.blocks.push(match &state.planner {
            Some(who) => {
                let who = match &plans {
                    Some(Choice::Company(p, model)) => {
                        let who = [("company", p.name()), ("model", model)];
                        s(k::SET_PLANNER_WITH, &who)
                    }
                    _ => who.clone(),
                };
                row(now, who, REMOVE_PLANNER, k::SET_PLANNER_TURN_OFF)
            }
            None => Block::Row(Row {
                title: now,
                detail: s(k::SET_PLANNER_NONE, &[]),
                ..Row::default()
            }),
        });
        page.blocks
            .push(Block::Section(s(k::SET_PLANNER_KEYS, &[])));
        for (provider, i) in Provider::ALL.into_iter().zip(0..) {
            let say = |key| s(key, &[("company", provider.name())]);
            let title = say(k::SET_PLANNER_KEY);
            page.blocks.push(if state.keys.contains(&provider) {
                let on = matches!(&plans, Some(Choice::Company(p, _)) if *p == provider);
                let detail = match provider {
                    _ if on => k::SET_PLANNER_KEY_ON,
                    Provider::OpenAi => k::SET_PLANNER_KEY_BOTH,
                    _ => k::SET_PLANNER_KEY_SAVED,
                };
                let r#use =
                    (!on).then(|| control(ControlId(KEY_USE + i), k::SET_PLANNER_USE, true));
                let remove = control(ControlId(KEY_REMOVE + i), k::SET_REMOVE, false);
                Block::Row(Row {
                    title,
                    detail: say(detail),
                    end: End::Buttons(r#use.into_iter().chain([remove]).collect()),
                    ..Row::default()
                })
            } else if self.adding == Some(provider) {
                let label = say(k::SET_PLANNER_KEY_PASTE);
                field(label, true, ControlId(KEY_SAVE + i))
            } else {
                let detail = say(k::SET_PLANNER_KEY_NONE);
                row(title, detail, ControlId(KEY_ADD + i), k::SET_ADD)
            });
        }
        page.blocks
            .push(Block::Section(s(k::SET_PLANNER_OTHER, &[])));
        page.blocks.push(if self.adding.is_none() {
            field(s(k::SET_PLANNER_PASTE, &[]), false, SAVE_PLANNER)
        } else {
            let title = s(k::SET_PLANNER_PICK, &[]);
            row(title, String::new(), PICK_PLANNER, k::SET_CHANGE)
        });
    }

    fn memory(&self, page: &mut Page) {
        let blocks = &mut page.blocks;
        blocks.push(Block::Text(s(k::SET_MEMORY_ABOUT, &[])));
        let field = |label, text, id| {
            Block::Field(Field {
                label: s(label, &[]),
                secret: false,
                text,
                button: control(id, k::SET_SAVE, true),
            })
        };
        // A page has one box, which is for the memory being changed while there is one.
        if self.memory.is_none() {
            blocks.push(field(k::SET_MEMORY_ADD, String::new(), ADD_MEMORY));
        }
        let all = &self.state.memories;
        let n = all.len().to_string();
        blocks.push(Block::Section(s(k::SET_MEMORY_ALL, &[("n", &n)])));
        if all.is_empty() {
            blocks.push(Block::Text(s(k::SET_MEMORY_NONE, &[])));
        }
        let shown = SHOWN + self.more;
        for (m, id) in all.iter().zip(MEMORY..).take(shown) {
            let at = id - MEMORY;
            let open = self.memory.as_ref() == Some(&m.id);
            let button = |id, label| control(ControlId(id), label, false);
            let buttons = if open {
                vec![button(id, k::CARD_CANCEL)]
            } else if self.dropping.as_ref() == Some(&m.id) {
                // Cancel is where Delete was, so a double click deletes nothing.
                vec![
                    control(DELETE_MEMORY, k::SET_MEMORY_DELETE, false),
                    button(id, k::CARD_CANCEL),
                ]
            } else {
                vec![
                    button(id, k::SET_EDIT),
                    button(DROP_MEMORY + at, k::DONATE_DELETE),
                ]
            };
            blocks.push(Block::Row(Row {
                title: m.what.shown(),
                end: End::Buttons(buttons),
                ..Row::default()
            }));
            if open {
                let save = ControlId(CHANGE_MEMORY + at);
                let text = m.what.said().unwrap_or_default();
                let label = match m.what {
                    Learn::Way(_) => k::SET_MEMORY_WAY,
                    _ => k::SET_MEMORY_INSTEAD,
                };
                blocks.push(field(label, text, save));
            }
        }
        if all.len() > shown {
            page.footer.push(control(MORE, k::DONATE_MORE, false));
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

/// How long ago, in its largest unit.
fn age(d: Duration) -> String {
    let minutes = d.as_secs() / 60;
    let (n, one, many) = match minutes {
        0 => return s(k::AGE_NOW, &[]),
        m if m < 60 => (m, k::AGE_MINUTE, k::AGE_MINUTES),
        m if m < 24 * 60 => (m / 60, k::AGE_HOUR, k::AGE_HOURS),
        m => (m / (24 * 60), k::AGE_DAY, k::AGE_DAYS),
    };
    s(if n == 1 { one } else { many }, &[("n", &n.to_string())])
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

    #[test]
    fn it_opens_on_the_page_that_mends_what_is_wrong_and_stays_where_the_user_goes() {
        let mut w = window();
        for (status, group) in [
            (k::STATUS_NO_MIC, Group::Voice),
            (k::STATUS_PLANNER_SIGNED_OUT, Group::Planner),
            (k::STATUS_GPU_BUSY, Group::Models),
            (k::STATUS_CARD_FAILED, Group::Models),
        ] {
            let mend = Some(status);
            w.set(State {
                mend,
                ..State::default()
            });
            assert_eq!(w.group, group);
        }
        go(&mut w, Group::About);
        w.set(State::default());
        assert_eq!(w.group, Group::About);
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
    fn a_memory_is_added_changed_and_deleted_by_hand() {
        let mut w = window();
        go(&mut w, Group::Memory);
        let fields = |w: &Window| -> Vec<ControlId> {
            let all = w.page().blocks.into_iter();
            all.filter_map(|b| match b {
                Block::Field(f) => Some(f.button.id),
                _ => None,
            })
            .collect()
        };
        let write = |w: &mut Window, id, text: &str| {
            w.on_input(PageInput::Submit {
                id,
                text: Secret(text.as_bytes().to_vec()),
            })
        };
        assert_eq!(fields(&w), [ADD_MEMORY]);
        assert_eq!(write(&mut w, ADD_MEMORY, "  "), Act::Redraw);
        assert_eq!(
            write(&mut w, ADD_MEMORY, "I like tea"),
            Act::Send(UiCommand::Remember("I like tea".into(), None))
        );
        let note = |i, text: &str| MemoryRow {
            id: MemoryId::Name(i),
            what: cay_skill_api::memory::Learn::Note(text.into()),
        };
        let mut state = w.state.clone();
        state.memories = vec![note(7, "I like tea"), note(8, "I like jazz")];
        w.set(state);
        assert!(rows(&w.page()).iter().any(|r| r.title == "I like jazz"));
        press(&mut w, ControlId(MEMORY + 1));
        assert_eq!(fields(&w), [ControlId(CHANGE_MEMORY + 1)]);
        let text = |b: &Block| matches!(b, Block::Field(f) if f.text == "I like jazz");
        assert!(w.page().blocks.iter().any(text));
        assert_eq!(
            write(&mut w, ControlId(CHANGE_MEMORY + 1), "I like rock"),
            Act::Send(UiCommand::Remember(
                "I like rock".into(),
                Some(MemoryId::Name(8))
            ))
        );
        // Delete asks first, and what is under the pointer then is Cancel.
        press(&mut w, ControlId(DROP_MEMORY));
        let last = |w: &Window| match &rows(&w.page())[0].end {
            End::Buttons(all) => all.last().unwrap().id,
            _ => panic!("buttons"),
        };
        assert_eq!(last(&w), ControlId(MEMORY));
        press(&mut w, ControlId(MEMORY));
        assert_eq!(last(&w), ControlId(DROP_MEMORY));
        assert_eq!(press(&mut w, DELETE_MEMORY), Act::Nothing);
        press(&mut w, ControlId(DROP_MEMORY));
        assert_eq!(
            press(&mut w, DELETE_MEMORY),
            Act::Send(UiCommand::Forget(MemoryId::Name(7)))
        );
        assert_eq!(press(&mut w, DELETE_MEMORY), Act::Nothing);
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
            submit(&mut w, SAVE_PLANNER, "openai:m"),
            Act::Send(UiCommand::SetPlanner(Some("openai:m".into())))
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
            let usual = Some(Choice::usual(p).to_string());
            assert_eq!(
                press(&mut w, ControlId(KEY_USE + i)),
                Act::Send(UiCommand::SetPlanner(usual))
            );
        }
        press(&mut w, ControlId(KEY_ADD));
        press(&mut w, PICK_PLANNER);
        assert_eq!(boxes(&w), [(SAVE_PLANNER.0, false)]);
        w.state.planner = Some("anthropic:m-1".into());
        w.state.keys = Provider::ALL.to_vec();
        let page = w.page();
        assert!(
            rows(&page)
                .iter()
                .any(|r| r.detail == "Anthropic, with m-1")
        );
        let labels = |r: &&Row| match &r.end {
            End::Buttons(all) => all.iter().map(|c| c.label.clone()).collect(),
            _ => Vec::new(),
        };
        let all: Vec<Vec<String>> = rows(&page).iter().map(labels).collect();
        let with = |want: &[&str]| all.iter().filter(|b| *b == want).count();
        // Whoever plans already can't be picked again.
        assert_eq!(with(&["Use", "Remove"]), Provider::ALL.len() - 1);
        assert_eq!(with(&["Remove"]), 1);
        assert_eq!(
            press(&mut w, REMOVE_PLANNER),
            Act::Send(UiCommand::SetPlanner(None))
        );
    }

    #[test]
    fn the_sounds_are_picked_by_their_row_and_the_one_in_use_is_marked() {
        let mut w = window();
        w.state.switches.sounds = Sounds::Safety;
        go(&mut w, Group::General);
        let page = w.page();
        let on: Vec<_> = rows(&page)
            .into_iter()
            .filter(|r| matches!(r.end, End::Pick { on: true, .. }))
            .map(|r| r.title.as_str())
            .collect();
        assert_eq!(on, ["Only when Cay needs you or stops"]);
        for (sounds, id) in Sounds::EVERY.into_iter().zip(SOUNDS..) {
            assert_eq!(
                press(&mut w, ControlId(id)),
                Act::Send(UiCommand::SetSounds(sounds))
            );
        }
    }

    #[test]
    fn listening_on_and_speaking_are_on_until_turned_off() {
        let mut w = window();
        go(&mut w, Group::Voice);
        let on = |w: &Window, id| {
            let page = w.page();
            let all = rows(&page).into_iter();
            all.filter_map(|r| match r.end {
                End::Switch { id: i, on } if i == id => Some(on),
                _ => None,
            })
            .next()
        };
        assert_eq!((on(&w, SESSIONS), on(&w, ALOUD)), (Some(true), Some(true)));
        w.state.switches.one_command = true;
        w.state.switches.silent = true;
        assert_eq!(
            (on(&w, SESSIONS), on(&w, ALOUD)),
            (Some(false), Some(false))
        );
        assert_eq!(
            press(&mut w, SESSIONS),
            Act::Send(UiCommand::ToggleSessions)
        );
        assert_eq!(press(&mut w, ALOUD), Act::Send(UiCommand::ToggleAloud));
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

    fn donating() -> Donation {
        let data = std::env::temp_dir().join(format!(
            "cay-window-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let platform = std::sync::Arc::new(cay_platform::fakes::platform().0);
        let d = crate::donate::Donations::new(&data, platform);
        let now = SystemTime::now();
        let ticked = Ticked {
            adult: true,
            in_india: true,
        };
        d.agree(ticked, now).unwrap();
        for _ in 0..SHOWN + 5 {
            d.keep(&[1; 320], now).unwrap();
        }
        let clips = d.clips().unwrap();
        std::fs::remove_dir_all(&data).unwrap();
        Donation {
            sentence: Some("open notepad"),
            clips,
            ..Donation::default()
        }
    }

    #[test]
    fn someone_who_agreed_to_other_words_can_still_delete_everything() {
        let mut w = window();
        go(&mut w, Group::Donation);
        let offered = |w: &Window| {
            let page = w.page();
            rows(&page)
                .iter()
                .any(|r| matches!(&r.end, End::Button(c) if c.id == WITHDRAW))
        };
        assert!(!offered(&w));
        w.state.donation.agreed_before = true;
        assert!(offered(&w));
        assert_eq!(press(&mut w, WITHDRAW), Act::Redraw);
        assert_eq!(
            press(&mut w, WITHDRAW_SURE),
            Act::Send(UiCommand::Donate(Wish::Withdraw))
        );
    }

    #[test]
    fn agreeing_takes_both_ticks_and_neither_is_made_for_the_user() {
        let mut w = window();
        go(&mut w, Group::Donation);
        let agree = |w: &Window| {
            let page = w.page();
            rows(&page)
                .iter()
                .any(|r| matches!(&r.end, End::Button(c) if c.id == AGREE))
        };
        let ticked = |w: &Window| {
            let page = w.page();
            let on = |r: &&&Row| matches!(r.end, End::Switch { on: true, .. });
            rows(&page).iter().filter(on).count()
        };
        assert_eq!((agree(&w), ticked(&w)), (false, 0));
        press(&mut w, ADULT);
        assert_eq!((agree(&w), ticked(&w)), (false, 1));
        press(&mut w, IN_INDIA);
        assert_eq!((agree(&w), ticked(&w)), (true, 2));
        let both = Ticked {
            adult: true,
            in_india: true,
        };
        assert_eq!(
            press(&mut w, AGREE),
            Act::Send(UiCommand::Donate(Wish::Agree(both)))
        );
        // Coming back later starts with nothing ticked.
        press(&mut w, ADULT);
        go(&mut w, Group::Voice);
        go(&mut w, Group::Donation);
        assert_eq!(ticked(&w), 0);
    }

    #[test]
    fn deleting_everything_takes_two_presses_in_a_row() {
        let mut w = window();
        w.state.donation = donating();
        go(&mut w, Group::Donation);
        let sure = |w: &Window| {
            let page = w.page();
            rows(&page)
                .iter()
                .any(|r| matches!(&r.end, End::Button(c) if c.id == WITHDRAW_SURE))
        };
        assert_eq!(press(&mut w, WITHDRAW), Act::Redraw);
        assert!(sure(&w));
        press(&mut w, ControlId(CLIP));
        assert!(!sure(&w), "anything else keeps them");
        press(&mut w, WITHDRAW);
        assert_eq!(
            press(&mut w, WITHDRAW_SURE),
            Act::Send(UiCommand::Donate(Wish::Withdraw))
        );
    }

    #[test]
    fn a_chosen_recording_stays_the_chosen_one_when_a_new_one_comes() {
        let mut w = window();
        let all = donating();
        w.state.donation = Donation {
            clips: all.clips[1..].to_vec(),
            ..all.clone()
        };
        go(&mut w, Group::Donation);
        assert_eq!(press(&mut w, DELETE), Act::Nothing);
        press(&mut w, ControlId(CLIP + 2));
        let chosen = all.clips[3].id.clone();
        w.state.donation = all;
        assert_eq!(
            press(&mut w, DELETE),
            Act::Send(UiCommand::Donate(Wish::Delete(chosen)))
        );
        let shown = |w: &Window| {
            let page = w.page();
            let clip = |r: &&&Row| matches!(&r.end, End::Button(c) if c.id.0 >= CLIP);
            rows(&page).iter().filter(clip).count()
        };
        assert_eq!(shown(&w), SHOWN);
        press(&mut w, MORE);
        assert_eq!(shown(&w), SHOWN + 5);
    }

    #[test]
    fn an_age_reads_well() {
        for (seconds, want) in [
            (59, "just now"),
            (60, "a minute ago"),
            (7199, "an hour ago"),
            (3 * 86_400, "3 days ago"),
        ] {
            assert_eq!(age(Duration::from_secs(seconds)), want);
        }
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
            w.state.planner = saved.then(|| "http://127.0.0.1:1/v1#m".into());
            w.state.hotkey = None;
            if saved {
                w.state.donation = donating();
                w.state.memories = (0..3)
                    .map(|i| MemoryRow {
                        id: MemoryId::Name(i),
                        what: cay_skill_api::memory::Learn::Note("tea".into()),
                    })
                    .collect();
                w.clip = Some(w.state.donation.clips[0].id.clone());
            }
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
                ids.extend(p.blocks.iter().flat_map(|b| match b {
                    Block::Row(Row {
                        end: End::Buttons(all),
                        ..
                    }) => all.iter().map(|c| c.id.0).collect(),
                    _ => Vec::new(),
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
