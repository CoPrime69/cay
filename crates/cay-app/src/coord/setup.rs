//! The coordinator's side of the first run: until the user finishes it, Cay is only the setup window and
//! the tray icon. Downloads run on a thread of their own, also when asked for from Settings later.

use std::time::{Duration, Instant};

use cay_skill_api::ids::TaskId;

use super::Coord;
use super::models::ToModels;
use crate::doctor::{self, Picks};
use crate::fetch::Client;
use crate::install::{Build, Installed, best_gpu, builds_for};
use crate::island::UiEvent;
use crate::prefs;
use crate::settings::{Download, Setup};
use crate::strings::{self, s};

/// How often the window hears how far a download is.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);

impl Coord {
    /// What the setup window shows besides the settings, while Cay is locked.
    pub(super) fn setup(&self) -> Option<Setup> {
        let (layout, manifest) = self.files.as_ref().filter(|_| self.locked)?;
        let adapters = self.platform.gpu.adapters().unwrap_or_default();
        let missing = |graphics, speech| {
            let picks = Picks { graphics, speech };
            doctor::missing(layout, manifest, &adapters, picks)
        };
        let needed = missing(false, false);
        Some(Setup {
            gpu: best_gpu(&adapters).map(|a| (a.name.clone(), a.vram)),
            cuda: builds_for(&adapters).contains(&Build::Cuda),
            recommended: Picks::recommended(&adapters),
            needed,
            graphics: missing(true, false) - needed,
            speech: missing(false, true) - needed,
        })
    }

    /// Fetches what is missing for these picks, or for what suits this PC. One download at a time.
    pub(super) fn start_download(&mut self, picks: Option<Picks>) {
        if matches!(self.download, Download::Running { .. }) {
            return;
        }
        let Some((layout, manifest)) = self.files.clone() else {
            return;
        };
        if self.locked {
            // Closing Cay halfway comes back here, even when what has arrived could already run.
            self.keep(prefs::SETUP_DONE, Some(false.into()));
        }
        let (platform, tx) = (self.platform.clone(), self.fetched_tx.clone());
        let client = Client::new(self.hosts.clone());
        let work = move || {
            let adapters = platform.gpu.adapters().unwrap_or_default();
            let picks = picks.unwrap_or_else(|| Picks::recommended(&adapters));
            let mut told: Option<Instant> = None;
            let done = doctor::fetch_missing(
                &client,
                &*platform.crypto,
                &layout,
                &manifest,
                &adapters,
                picks,
                &mut |got, all| {
                    if got >= all || told.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
                        told = Some(Instant::now());
                        let _ = tx.send(Download::Running { got, all });
                    }
                },
            );
            let _ = tx.send(done.map_or_else(Download::Failed, |()| Download::Done));
        };
        let started = std::thread::Builder::new().name("fetch".into()).spawn(work);
        self.on_fetched(match started {
            Ok(_) => Download::Running { got: 0, all: 0 },
            Err(e) => Download::Failed(e.to_string()),
        });
    }

    pub(super) fn on_fetched(&mut self, d: Download) {
        let ended = !matches!(d, Download::Running { .. });
        self.download = d.clone();
        if matches!(d, Download::Done) {
            // Loads what came. On the CPU the first load reads the router's prefix, which takes most of a
            // minute and is then kept, so the first command doesn't wait for it.
            self.to_models(ToModels::Press);
        }
        if !self.settings_open {
            return;
        }
        if ended {
            // What is installed has changed too.
            self.show_settings(None);
        } else {
            self.tell(UiEvent::Download(d));
        }
    }

    /// The last screen's button: the hotkeys and the island start.
    pub(super) fn finish_setup(&mut self, autostart: bool) {
        let can_run = self
            .files
            .as_ref()
            .is_some_and(|(l, m)| Installed::scan(l, m).can_route());
        if !self.locked || !can_run {
            return self.show_settings(None);
        }
        self.locked = false;
        // Windows refusing the startup entry is no reason to hold Cay back; Settings shows the truth.
        let _ = self.platform.settings.autostart(autostart);
        let kept = self.keep(prefs::SETUP_DONE, Some(true.into()));
        self.main_id = self.register(self.hotkey);
        self.stop_id = self.register(self.stop);
        self.show_switches();
        if let Some(line) = kept {
            self.say(line);
        } else if self.main_id.is_some() && self.stop_id.is_some() {
            let keys = crate::settings::chord_name(self.hotkey);
            self.tell(UiEvent::Done {
                // No task has this number.
                task: TaskId(0),
                line: s(strings::SETUP_STARTED, &[("keys", &keys)]),
                undo: false,
            });
        }
    }
}
