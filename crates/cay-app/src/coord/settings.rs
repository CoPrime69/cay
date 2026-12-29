//! What the coordinator does for the Settings window: says what is true, makes a change and keeps it.

use std::sync::atomic::Ordering;

use cay_core::speech::Spoken;
use cay_platform::{AudioDevice, Chord, HotkeyId, MicSource, Secret, wipe};
use cay_skill_api::trail;

use super::Coord;
use super::capture::pick_mic;
use crate::args::{DEFAULT_HOTKEY, DEFAULT_STOP, chord_text};
use crate::install::{Build, Installed, Layout, Manifest, builds_for};
use crate::island::{Mics, Switches, UiEvent, setup_menu, tray_menu};
use crate::keys::{self, Provider};
use crate::planner::{Choice, Picked};
use crate::prefs::{self, Sounds};
use crate::settings::{Link, Part, SOURCE, State, Which, chord_name};
use crate::strings::{self, s};

impl Coord {
    pub(super) fn switches(&self) -> Switches {
        Switches {
            preview: self.preview.load(Ordering::SeqCst),
            agents: self.agents.is_some(),
            english: self.spoken == Spoken::English,
            cloud: self.cloud,
            timings: self.timings.is_some(),
            debug_log: trail::on(),
            sounds: self.sounds,
            one_command: self.one_command,
            silent: self.silent,
        }
    }

    /// Something a switch shows has changed: in the tray, and in Settings if it is open.
    pub(super) fn show_switches(&self) {
        self.show_tray();
        self.show_settings(None);
    }

    pub(super) fn show_tray(&self) {
        self.platform.tray.menu(&if self.locked {
            setup_menu()
        } else {
            tray_menu(
                self.switches(),
                self.last_error.is_some(),
                self.front.last.as_ref().map(|(name, _)| name.as_str()),
                &self.folded.iter().map(|c| c.kind).collect::<Vec<_>>(),
            )
        });
    }

    /// `mend`: the status whose page it opens on.
    pub(super) fn open_settings(&mut self, mend: Option<&'static str>) {
        self.settings_open = true;
        let state = State {
            mend,
            ..self.state(None)
        };
        self.tell(UiEvent::OpenSettings(Box::new(state)));
    }

    pub(super) fn show_settings(&self, trouble: Option<String>) {
        if self.settings_open {
            self.tell(UiEvent::Settings(Box::new(self.state(trouble))));
        }
    }

    fn state(&self, trouble: Option<String>) -> State {
        let mics = self.platform.audio.devices().unwrap_or_default();
        State {
            mend: None,
            switches: self.switches(),
            autostart: self.platform.settings.autostarts().ok(),
            hotkey: self.works(self.main_id, self.hotkey),
            stop: self.works(self.stop_id, self.stop),
            mic: self.mic.clone(),
            mics: mics
                .into_iter()
                .filter(|d| !d.output && !d.loopback)
                .map(|d| d.name)
                .collect(),
            planner: self.planner.as_ref().map(|p| p.choice.to_string()),
            keys: Provider::ALL
                .into_iter()
                .filter(|p| keys::get(&*self.platform.secrets, *p).is_some())
                .collect(),
            parts: self.parts(),
            download: self.download.clone(),
            setup: self.setup(),
            donation: self.donation(),
            not_games: self.front.not.clone(),
            memories: self.memory.rows(),
            trouble,
        }
    }

    /// The shortcut, if it is Cay's or, before the first run is over, could be.
    fn works(&self, id: Option<HotkeyId>, chord: Chord) -> Option<Chord> {
        let hotkeys = &self.platform.hotkeys;
        let free = || hotkeys.register(chord).map(|id| hotkeys.unregister(id));
        (id.is_some() || self.locked && free().is_ok()).then_some(chord)
    }

    fn parts(&self) -> Vec<Part> {
        let Some((layout, manifest)) = &self.files else {
            return Vec::new();
        };
        let adapters = self.platform.gpu.adapters().unwrap_or_default();
        parts(layout, manifest, &builds_for(&adapters))
    }

    /// Keeps a choice for the next start. Returns the line to show when it could not be kept: the change
    /// holds until Cay closes either way.
    pub(super) fn keep(&self, key: &str, value: Option<toml::Value>) -> Option<String> {
        let data = self.data.as_deref()?;
        prefs::set(&prefs::file(data), key, value)
            .err()
            .map(|_| s(strings::SET_NOT_KEPT, &[]))
    }

    /// Keeps a switch, which is off when its line is missing.
    pub(super) fn keep_switch(&self, key: &str, on: bool) {
        let trouble = self.keep(key, on.then_some(true.into()));
        if trouble.is_some() {
            self.show_settings(trouble);
        }
    }

    pub(super) fn toggle_autostart(&self) {
        let settings = &self.platform.settings;
        let done = settings.autostarts().and_then(|on| settings.autostart(!on));
        self.show_settings(done.err().map(|_| s(strings::SET_AUTOSTART_FAILED, &[])));
    }

    pub(super) fn list_mics(&self) {
        let devices = self.platform.audio.devices().unwrap_or_default();
        let name_of = |source| match source {
            MicSource::Device(id) => devices.iter().find(|d| d.id == id),
            _ => devices.iter().find(|d| !d.output && d.default_for.console),
        };
        let default = name_of(pick_mic(&devices, None)).map(|d| d.name.clone());
        let mics = devices.iter().filter(|d| !d.output && !d.loopback);
        // As the capture finds it: a choice that isn't connected falls back to Windows' own.
        let wanted = self.mic.as_ref().map(|m| m.to_lowercase());
        let picked = wanted.and_then(|w| {
            let has = |d: &AudioDevice| d.name.to_lowercase().contains(&w);
            mics.clone().position(has)
        });
        self.tell(UiEvent::Mics(Mics {
            default,
            names: mics.map(|d| d.name.clone()).collect(),
            picked,
        }));
    }

    pub(super) fn set_mic(&mut self, name: Option<String>) {
        self.mic = name.clone();
        let trouble = self.keep(prefs::MICROPHONE, name.map(Into::into));
        self.show_settings(trouble);
    }

    pub(super) fn set_sounds(&mut self, sounds: Sounds) {
        self.sounds = sounds;
        let value = (sounds != Sounds::default()).then(|| sounds.name().into());
        let trouble = self.keep(prefs::SOUNDS, value);
        self.show_settings(trouble);
    }

    /// The next command already has it; a goal under way keeps the planner it began with.
    pub(super) fn set_planner(&mut self, text: Option<String>) {
        let choice = text.as_deref().and_then(Choice::read);
        if let (Some(text), None) = (text, &choice) {
            // It may be a key pasted in the wrong box.
            wipe(&mut text.into_bytes());
            return self.show_settings(Some(s(strings::SET_PLANNER_BAD, &[])));
        }
        let trouble = self.keep(
            prefs::PLANNER,
            choice.as_ref().map(|c| c.to_string().into()),
        );
        self.planner = choice.map(|c| Picked::new(c, &self.platform));
        // What one planner was told is not the next one's to know.
        self.lasts.clear();
        self.show_settings(trouble);
    }

    /// Saving a key turns nothing on: the switch beside it does.
    pub(super) fn save_key(&mut self, provider: Provider, mut key: Secret) {
        let saved = std::str::from_utf8(&key.0)
            .is_ok_and(|text| keys::save(&*self.platform.secrets, provider, text).is_ok());
        wipe(&mut key.0);
        self.show_settings(
            (!saved).then(|| s(strings::SET_KEY_BAD, &[("company", provider.name())])),
        );
    }

    pub(super) fn forget_key(&mut self, provider: Provider) {
        let failed = keys::forget(&*self.platform.secrets, provider).is_err();
        if !failed && provider == Provider::OpenAi {
            self.cloud = false;
            self.keep_switch(prefs::CLOUD_SPEECH, false);
        }
        let plans = |p: &Picked| matches!(p.choice, Choice::Company(who, _) if who == provider);
        if !failed && self.planner.as_ref().is_some_and(plans) {
            self.set_planner(None);
        }
        self.show_switches();
        if failed {
            self.show_settings(Some(s(strings::SET_KEY_STUCK, &[])));
        }
    }

    /// Takes a new shortcut, or goes back to the old one when another app holds it.
    pub(super) fn set_hotkey(&mut self, which: Which, new: Chord) {
        let (id, now, key, shipped) = match which {
            Which::Command => (
                &mut self.main_id,
                &mut self.hotkey,
                prefs::HOTKEY,
                DEFAULT_HOTKEY,
            ),
            Which::Stop => (&mut self.stop_id, &mut self.stop, prefs::STOP, DEFAULT_STOP),
        };
        let hotkeys = &self.platform.hotkeys;
        if id.is_some() && *now == new {
            return self.show_settings(None);
        }
        // The new one first: if it is taken, the old one was never let go of.
        let Ok(got) = hotkeys.register(new) else {
            let line = s(strings::SET_KEY_BUSY, &[("chord", &chord_name(new))]);
            return self.show_settings(Some(line));
        };
        // Before the first run is over this only shows that it could be had.
        let old = if self.locked {
            Some(got)
        } else {
            id.replace(got)
        };
        if let Some(old) = old {
            hotkeys.unregister(old);
        }
        *now = new;
        let value = (new != shipped).then(|| chord_text(new).into());
        let trouble = self.keep(key, value);
        self.show_settings(trouble);
    }

    /// Each in an order where neither is ever the other's chord.
    pub(super) fn default_hotkeys(&mut self) {
        if self.hotkey == DEFAULT_STOP {
            self.set_hotkey(Which::Command, DEFAULT_HOTKEY);
        }
        self.set_hotkey(Which::Stop, DEFAULT_STOP);
        self.set_hotkey(Which::Command, DEFAULT_HOTKEY);
    }

    pub(super) fn open_link(&self, link: Link) {
        let target = match link {
            Link::Source => Some(SOURCE.to_string()),
            Link::DataFolder => self.data.as_ref().map(|d| d.display().to_string()),
        };
        if let Some(t) = target {
            let failed = self.platform.shell.open(&t).is_err();
            self.show_settings(failed.then(|| s(strings::SET_NOT_OPENED, &[])));
        }
    }
}

/// What this PC should have and whether it is there, by name and size; the hashes are checked before
/// anything runs.
fn parts(layout: &Layout, manifest: &Manifest, builds: &[Build]) -> Vec<Part> {
    let there = Installed::scan(layout, manifest);
    let zips = |b: Build| manifest.zips(b).iter().map(|z| z.size).sum::<u64>();
    let gpu = builds.iter().copied().find(|b| *b != Build::Cpu);
    let mut out = vec![
        Part {
            name: strings::PART_SMALL_ROUTER,
            does: strings::PART_SMALL_ROUTER_DOES,
            size: manifest.small_router.size,
            here: there.small_router.is_some(),
        },
        Part {
            name: strings::PART_CPU,
            does: strings::PART_BUILD_DOES,
            size: zips(Build::Cpu),
            here: there.cpu_exe.is_some(),
        },
    ];
    let Some(gpu) = gpu else { return out };
    out.push(Part {
        name: strings::PART_ROUTER,
        does: strings::PART_ROUTER_DOES,
        size: manifest.best_router().size,
        here: there.router.is_some(),
    });
    if let Some(p) = &manifest.speech {
        out.push(Part {
            name: strings::PART_SPEECH,
            does: strings::PART_SPEECH_DOES,
            size: p.srota.size + p.mmproj.size + p.xlit.iter().map(|x| x.size).sum::<u64>(),
            here: there.srota.is_some(),
        });
        out.push(Part {
            name: strings::PART_VOICE,
            does: strings::PART_VOICE_DOES,
            size: p.voice.iter().map(|v| v.size).sum(),
            here: there.voice,
        });
    }
    out.push(Part {
        name: strings::PART_GPU,
        does: strings::PART_BUILD_DOES,
        size: zips(gpu),
        here: there.gpu_exe.is_some_and(|(b, _)| b == gpu),
    });
    out
}
