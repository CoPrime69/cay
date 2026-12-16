//! The first run, in the Settings window's place: six screens, with downloads that go on behind them.
//! Only the last one lets Cay start, and only once everything picked is here.

use cay_platform::{Block, Control, ControlId, Dot, End, Page, Row};

use super::{Act, Window, chord_name, control, size, switch};
use crate::args::DEFAULT_HOTKEY;
use crate::doctor::Picks;
use crate::island::UiCommand;
use crate::strings::{self as k, s};

const SIZE: (u16, u16) = (640, 488);

/// What is true of this PC before Cay is set up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    /// The graphics card Cay would use, with its memory in bytes.
    pub gpu: Option<(String, u64)>,
    /// The graphics card's build holds NVIDIA's runtime.
    pub cuda: bool,
    pub recommended: Picks,
    /// Bytes still to download: what every PC needs, and what each pick adds.
    pub needed: u64,
    pub graphics: u64,
    pub speech: u64,
}

impl Setup {
    fn missing(&self, p: Picks) -> u64 {
        let of = |on, bytes| if on { bytes } else { 0 };
        self.needed + of(p.graphics, self.graphics) + of(p.speech, self.speech)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Download {
    #[default]
    None,
    /// Bytes here and in all; both 0 until what is here has been checked.
    Running {
        got: u64,
        all: u64,
    },
    /// Why, as the downloader says it.
    Failed(String),
    Done,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Screen {
    #[default]
    Welcome,
    Pc,
    Download,
    Hotkeys,
    Voice,
    Ready,
}

const SCREENS: [Screen; 6] = [
    Screen::Welcome,
    Screen::Pc,
    Screen::Download,
    Screen::Hotkeys,
    Screen::Voice,
    Screen::Ready,
];

/// Where the user is in it and what they have picked.
pub(super) struct Flow {
    screen: Screen,
    picks: Picks,
    /// The list of what is downloaded is open.
    custom: bool,
    autostart: bool,
}

const NEXT: ControlId = ControlId(40);
const BACK: ControlId = ControlId(41);
const CUSTOMISE: ControlId = ControlId(42);
const GRAPHICS: ControlId = ControlId(43);
const SPEECH: ControlId = ControlId(44);
const DOWNLOAD: ControlId = ControlId(45);
const FINISH: ControlId = ControlId(46);
const AT_SIGN_IN: ControlId = ControlId(47);

impl Flow {
    /// A window opened again goes back to the download it left behind.
    pub(super) fn new(setup: &Setup, download: &Download) -> Flow {
        Flow {
            screen: match download {
                Download::None => Screen::Welcome,
                _ => Screen::Download,
            },
            picks: setup.recommended,
            custom: false,
            autostart: true,
        }
    }

    fn go(&mut self, back: bool) {
        let at = SCREENS.iter().position(|s| *s == self.screen).unwrap_or(0);
        let to = if back {
            at.saturating_sub(1)
        } else {
            (at + 1).min(SCREENS.len() - 1)
        };
        self.screen = SCREENS[to];
    }

    /// `None` for what isn't the flow's own, which Settings answers.
    pub(super) fn on_press(&mut self, id: ControlId) -> Option<Act> {
        match id {
            NEXT => self.go(false),
            BACK => self.go(true),
            CUSTOMISE => self.custom = !self.custom,
            GRAPHICS => self.picks.graphics = !self.picks.graphics,
            SPEECH => self.picks.speech = !self.picks.speech,
            AT_SIGN_IN => self.autostart = !self.autostart,
            DOWNLOAD => return Some(Act::Send(UiCommand::Download(Some(self.picks)))),
            FINISH => {
                return Some(Act::Finish(UiCommand::FinishSetup {
                    autostart: self.autostart,
                }));
            }
            _ => return None,
        }
        Some(Act::Redraw)
    }
}

impl Window {
    pub(super) fn setup_page(&self, flow: &Flow, setup: &Setup) -> Page {
        let mut page = Page {
            title: s(k::SETUP_TITLE, &[]),
            size: SIZE,
            capture: self.asking.is_some(),
            ..Page::default()
        };
        if flow.screen != Screen::Welcome {
            page.footer.push(control(BACK, k::SETUP_BACK, false));
        }
        match flow.screen {
            Screen::Welcome => {
                page.blocks = vec![
                    heading(k::SETUP_WELCOME, &[]),
                    text(k::SETUP_WHAT),
                    self.keys(),
                    text(k::SETUP_PRIVATE),
                ];
                page.footer.push(control(NEXT, k::SETUP_START, true));
            }
            Screen::Pc => {
                page.blocks.push(heading(k::SETUP_PC, &[]));
                page.blocks.push(Block::Row(pc(setup)));
                page.footer.push(next());
            }
            Screen::Download => self.download_page(&mut page, flow, setup),
            Screen::Hotkeys => {
                page.blocks.push(heading(k::SET_HOTKEYS, &[]));
                self.say_trouble(&mut page);
                self.hotkeys(&mut page);
                page.footer.push(next());
            }
            Screen::Voice => {
                page.blocks.push(heading(k::SET_VOICE, &[]));
                self.say_trouble(&mut page);
                self.voice(&mut page);
                page.footer.push(next());
            }
            Screen::Ready => self.ready_page(&mut page, flow, setup),
        }
        page
    }

    fn keys(&self) -> Block {
        let name = chord_name(self.state.hotkey.unwrap_or(DEFAULT_HOTKEY));
        Block::Keys(name.split('+').map(str::to_owned).collect())
    }

    /// Everything picked is here.
    fn all_here(&self, flow: &Flow, setup: &Setup) -> bool {
        let running = matches!(self.state.download, Download::Running { .. });
        !running && setup.missing(flow.picks) == 0
    }

    fn download_page(&self, page: &mut Page, flow: &Flow, setup: &Setup) {
        let total = size(setup.missing(flow.picks));
        match &self.state.download {
            _ if self.all_here(flow, setup) => {
                page.blocks = vec![heading(k::SETUP_HERE, &[]), text(k::SETUP_HERE_DETAIL)];
                page.footer.push(next());
            }
            d @ Download::Running { .. } => {
                page.blocks = vec![
                    heading(k::SETUP_DOWNLOADING, &[]),
                    Block::Row(progress(d)),
                    text(k::SETUP_GO_ON),
                ];
                page.footer.push(next());
            }
            d => {
                page.blocks = vec![
                    heading(k::SETUP_SIZE, &[("size", &total)]),
                    text(k::SETUP_PICKED),
                ];
                if let Download::Failed(why) = d {
                    page.blocks.push(Block::Row(failed(why)));
                }
                if flow.custom {
                    self.picks(page, flow, setup);
                }
                if flow.picks.graphics && setup.cuda {
                    page.blocks.push(text(k::SETUP_CUDA));
                }
                page.footer
                    .push(control(CUSTOMISE, k::SETUP_CUSTOMISE, false));
                let again = matches!(d, Download::Failed(_));
                let name = if again {
                    k::SETUP_RETRY
                } else {
                    k::SETUP_DOWNLOAD
                };
                page.footer.push(control(DOWNLOAD, name, true));
            }
        }
    }

    fn picks(&self, page: &mut Page, flow: &Flow, setup: &Setup) {
        let row = |title, detail, bytes, end| {
            Block::Row(Row {
                title: s(title, &[]),
                detail: s(detail, &[("size", &size(bytes))]),
                end,
                ..Row::default()
            })
        };
        page.blocks.push(row(
            k::SETUP_NEEDED,
            k::SETUP_NEEDED_DETAIL,
            setup.needed,
            End::Text(s(k::SETUP_NEEDED_END, &[])),
        ));
        if setup.gpu.is_some() {
            page.blocks.push(row(
                k::SETUP_GRAPHICS,
                k::SETUP_GRAPHICS_DETAIL,
                setup.graphics,
                End::Switch {
                    id: GRAPHICS,
                    on: flow.picks.graphics,
                },
            ));
        }
        page.blocks.push(row(
            k::SETUP_SPEECH,
            if flow.picks.graphics {
                k::SETUP_SPEECH_DETAIL
            } else {
                k::SETUP_SPEECH_SLOW
            },
            setup.speech,
            End::Switch {
                id: SPEECH,
                on: flow.picks.speech,
            },
        ));
    }

    fn ready_page(&self, page: &mut Page, flow: &Flow, setup: &Setup) {
        if !self.all_here(flow, setup) {
            let row = match &self.state.download {
                Download::Failed(why) => Row {
                    end: End::Button(control(DOWNLOAD, k::SETUP_RETRY, true)),
                    ..failed(why)
                },
                Download::Running { got, all } if *all > 0 => Row {
                    title: s(
                        k::SETUP_WAITING,
                        &[("left", &size(all.saturating_sub(*got)))],
                    ),
                    ..progress(&self.state.download)
                },
                d @ Download::Running { .. } => progress(d),
                _ => Row {
                    title: s(k::SETUP_NOT_STARTED, &[]),
                    dot: Some(Dot::Attention),
                    end: End::Button(control(DOWNLOAD, k::SETUP_DOWNLOAD, true)),
                    ..Row::default()
                },
            };
            page.blocks = vec![
                heading(k::SETUP_ALMOST, &[]),
                Block::Row(row),
                text(k::SETUP_WAITING_DETAIL),
            ];
            return;
        }
        let speaks = flow.picks.speech || self.state.switches.cloud;
        page.blocks = vec![heading(k::SETUP_READY, &[])];
        if speaks {
            page.blocks.extend([text(k::SETUP_TRY_SAY), self.keys()]);
        } else {
            page.blocks.push(text(k::SETUP_TRY_TYPE));
        }
        page.blocks.extend([
            switch(
                AT_SIGN_IN,
                k::SET_AUTOSTART,
                k::SETUP_AUTOSTART_DETAIL,
                flow.autostart,
            ),
            text(k::SETUP_TRAY),
        ]);
        page.footer.push(control(FINISH, k::SETUP_FINISH, true));
    }
}

fn next() -> Control {
    control(NEXT, k::SETUP_NEXT, true)
}

fn heading(key: &str, args: &[(&str, &str)]) -> Block {
    Block::Heading(s(key, args))
}

fn text(key: &str) -> Block {
    Block::Text(s(key, &[]))
}

fn pc(setup: &Setup) -> Row {
    match &setup.gpu {
        Some((name, vram)) => Row {
            title: name.clone(),
            detail: s(k::SETUP_GPU_DETAIL, &[("size", &size(*vram))]),
            dot: Some(Dot::Good),
            ..Row::default()
        },
        None => Row {
            title: s(k::SETUP_NO_GPU, &[]),
            detail: s(k::SETUP_NO_GPU_DETAIL, &[]),
            dot: Some(Dot::Attention),
            ..Row::default()
        },
    }
}

fn failed(why: &str) -> Row {
    Row {
        title: s(k::SETUP_FAILED, &[]),
        detail: why.to_owned(),
        dot: Some(Dot::Bad),
        ..Row::default()
    }
}

/// A download's row: how far it is, or why it stopped.
pub(super) fn progress(d: &Download) -> Row {
    match d {
        Download::Running { got, all } => Row {
            title: match (*got, *all) {
                (_, 0) => s(k::SETUP_STARTING, &[]),
                (got, all) if got >= all => s(k::SETUP_CHECKING, &[]),
                (got, all) => s(
                    k::SETUP_PROGRESS,
                    &[("got", &size(got)), ("all", &size(all))],
                ),
            },
            progress: Some(if *all == 0 {
                0.0
            } else {
                (*got as f64 / *all as f64) as f32
            }),
            ..Row::default()
        },
        Download::Failed(why) => failed(why),
        Download::None | Download::Done => Row::default(),
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::PageInput;

    use super::super::State;
    use super::*;

    fn window(gpu: bool) -> Window {
        let mut w = Window::default();
        w.set(State {
            hotkey: Some(DEFAULT_HOTKEY),
            setup: Some(Setup {
                gpu: gpu.then(|| ("Card".into(), 6_000_000_000)),
                cuda: gpu,
                recommended: Picks {
                    graphics: gpu,
                    speech: gpu,
                },
                needed: 1_000_000_000,
                graphics: 500_000_000,
                speech: 250_000_000,
            }),
            ..State::default()
        });
        w
    }

    fn press(w: &mut Window, id: ControlId) -> Act {
        w.on_input(PageInput::Press(id))
    }

    fn footer(w: &Window) -> Vec<ControlId> {
        w.page().footer.iter().map(|c| c.id).collect()
    }

    fn title(w: &Window) -> String {
        match w.page().blocks.first() {
            Some(Block::Heading(t)) => t.clone(),
            _ => String::new(),
        }
    }

    fn arrive(w: &mut Window) {
        let mut state = w.state.clone();
        let setup = state.setup.as_mut().unwrap();
        (setup.needed, setup.graphics, setup.speech) = (0, 0, 0);
        state.download = Download::Done;
        w.set(state);
    }

    #[test]
    fn nobody_gets_past_the_download_without_starting_it() {
        let mut w = window(true);
        assert_eq!(footer(&w), [NEXT]);
        press(&mut w, NEXT);
        press(&mut w, NEXT);
        assert!(title(&w).contains("1.8 GB"), "{}", title(&w));
        assert_eq!(footer(&w), [BACK, CUSTOMISE, DOWNLOAD]);
        let picks = Picks {
            graphics: true,
            speech: true,
        };
        assert_eq!(
            press(&mut w, DOWNLOAD),
            Act::Send(UiCommand::Download(Some(picks)))
        );
        w.set_download(Download::Running { got: 1, all: 4 });
        assert_eq!(footer(&w), [BACK, NEXT]);
    }

    #[test]
    fn the_last_screen_finishes_only_when_everything_is_here() {
        let mut w = window(true);
        w.set_download(Download::Running {
            got: 250_000_000,
            all: 1_000_000_000,
        });
        for _ in 0..SCREENS.len() {
            press(&mut w, NEXT);
        }
        assert_eq!(footer(&w), [BACK]);
        let said = |w: &Window, what: &str| {
            let page = w.page();
            page.blocks
                .iter()
                .any(|b| matches!(b, Block::Row(r) if r.title.contains(what)))
        };
        assert!(said(&w, "750 MB left"));
        w.set_download(Download::Failed("network".into()));
        assert_eq!(footer(&w), [BACK]);
        assert!(matches!(
            press(&mut w, DOWNLOAD),
            Act::Send(UiCommand::Download(_))
        ));
        arrive(&mut w);
        assert_eq!(footer(&w), [BACK, FINISH]);
        press(&mut w, AT_SIGN_IN);
        assert_eq!(
            press(&mut w, FINISH),
            Act::Finish(UiCommand::FinishSetup { autostart: false })
        );
    }

    #[test]
    fn a_pc_without_a_graphics_card_is_told_so_and_can_still_add_speech() {
        let mut w = window(false);
        press(&mut w, NEXT);
        press(&mut w, NEXT);
        assert!(title(&w).contains("1.0 GB"), "{}", title(&w));
        press(&mut w, CUSTOMISE);
        press(&mut w, SPEECH);
        assert!(title(&w).contains("1.2 GB"), "{}", title(&w));
        let page = w.page();
        assert!(!page.blocks.iter().any(|b| matches!(
            b,
            Block::Row(Row {
                end: End::Switch { id: GRAPHICS, .. },
                ..
            })
        )));
    }

    #[test]
    fn the_last_screen_shows_the_hotkey_only_to_someone_who_can_speak_to_it() {
        for speech in [true, false] {
            let mut w = window(speech);
            arrive(&mut w);
            for _ in 0..SCREENS.len() {
                press(&mut w, NEXT);
            }
            assert_eq!(title(&w), s(k::SETUP_READY, &[]));
            let page = w.page();
            let keys = page.blocks.iter().any(|b| matches!(b, Block::Keys(_)));
            assert_eq!(keys, speech);
        }
    }

    #[test]
    fn a_window_opened_again_shows_the_download_it_left() {
        let mut w = window(true);
        let mut state = w.state.clone();
        state.download = Download::Running { got: 1, all: 2 };
        w = Window::default();
        w.set(state);
        assert_eq!(title(&w), s(k::SETUP_DOWNLOADING, &[]));
    }

    #[test]
    fn settings_own_rows_work_inside_the_setup() {
        let mut w = window(true);
        w.set_download(Download::Running { got: 1, all: 2 });
        press(&mut w, NEXT);
        press(&mut w, super::super::CHANGE_HOTKEY);
        assert!(w.page().capture);
        // A number that is a group in Settings is nothing here.
        assert_eq!(press(&mut w, ControlId(2)), Act::Nothing);
    }
}
