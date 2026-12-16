//! The icon of the app a card is about (docs/island-spec.md, "App icons"). The card shows its letter
//! at once; a thread of its own reads the icon, which follows when it is there. Nothing waits for it.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::thread;

use cay_core::screen::quick::BROWSERS;
use cay_platform::{Icon, IconOf, Platform};
use cay_skill_api::card::{Card, Fingerprint};
use cay_skill_api::ids::CardId;
use cay_skills::apps::{Catalogue, Found};
use cay_skills::names;

use super::chains::Signal;
use super::worker::Job;
use super::{Coord, UiEvent};

/// How many icons are kept, at about 9 KB each.
const KEPT: usize = 8;
/// Pixels a side: the tile at 240%, and a size Windows keeps icons in (est.).
const SIZE: u32 = 48;
/// The channel the executor gives a card that names none.
const NO_CHANNEL: &str = "preview";

/// What a card says about its app. It can hold the user's words, so it has no `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct About {
    /// The app by name: as the user asked for it, or the one a message goes through.
    name: Option<String>,
    /// The program of the window the step acts on.
    exe: Option<PathBuf>,
}

/// The icons read lately, the newest last. `None` is an app found to have none.
#[derive(Default)]
pub(super) struct Icons {
    kept: VecDeque<(About, Option<Icon>)>,
    /// Cards whose icon is being read.
    waiting: Vec<(CardId, About)>,
}

/// What a card's icon needs.
enum Need {
    Show(Option<Icon>),
    Read,
    Wait,
}

impl Icons {
    fn ask(&mut self, card: CardId, about: &About) -> Need {
        if let Some((_, icon)) = self.kept.iter().find(|(a, _)| a == about) {
            return Need::Show(icon.clone());
        }
        let reading = self.waiting.iter().any(|(_, a)| a == about);
        if !self.waiting.iter().any(|(c, a)| *c == card && a == about) {
            self.waiting.push((card, about.clone()));
        }
        if reading { Need::Wait } else { Need::Read }
    }

    /// The cards that were waiting for this one.
    fn arrived(&mut self, about: &About) -> Vec<CardId> {
        let its = self.waiting.extract_if(.., |(_, a)| a == about);
        its.map(|(card, _)| card).collect()
    }

    fn keep(&mut self, about: About, icon: Option<Icon>) {
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back((about, icon));
    }

    /// The island is Dormant: nothing is kept for it.
    pub(super) fn forget(&mut self) {
        self.kept = VecDeque::new();
    }
}

/// Where to look, the likeliest first. `shortcuts`: the names and ids of the OS's app list, for a title
/// whose launcher gives it no icon. A browser's icon is never a website's, which gets its letter.
fn sources(found: Option<&Found>, shortcuts: &[(String, String)], about: &About) -> Vec<IconOf> {
    let mut all = Vec::new();
    match found {
        Some(Found::App(a)) => {
            all.push(IconOf::App(a.id.clone()));
            all.extend(a.exe.clone().map(IconOf::File));
        }
        Some(Found::Title(t)) => {
            let its = shortcuts.iter().filter(|(n, _)| names::same(n, &t.name));
            all.extend(its.map(|(_, id)| IconOf::App(id.clone())));
        }
        None => {}
    }
    let website = about
        .exe
        .as_ref()
        .and_then(|e| e.file_stem())
        .is_some_and(|s| {
            let program = s.to_string_lossy().to_lowercase();
            BROWSERS.contains(&program.as_str())
        });
    if !website {
        all.extend(about.exe.clone().map(IconOf::File));
    }
    all
}

/// Takes as long as the shell does: on a thread of its own.
fn read(about: &About, apps: &Catalogue, p: &Platform) -> Option<Icon> {
    let found = about.name.as_ref().and_then(|n| apps.only_one(n, p));
    let shortcuts = match &found {
        // The catalogue leaves a title's own shortcut out.
        Some(Found::Title(_)) => p.shell.installed_apps().unwrap_or_default(),
        _ => Vec::new(),
    };
    let shortcuts: Vec<_> = shortcuts.into_iter().map(|a| (a.name, a.id)).collect();
    sources(found.as_ref(), &shortcuts, about)
        .iter()
        .find_map(|from| p.shell.icon(from, SIZE).ok())
}

impl Coord {
    /// The app a card is about; `None` for one about files, a screen or Cay itself.
    fn about(&self, card: &Card) -> Option<About> {
        if let Some(app) = self.chains.asked_app(card.id) {
            return Some(About {
                name: Some(app.to_owned()),
                exe: None,
            });
        }
        let task = self.tasks.get(&card.task)?;
        let Some(Job::Plan(plan)) = &task.job else {
            return None;
        };
        let line = plan.lines.get(task.step)?;
        if let Some(app) = line.args.text("app") {
            return Some(About {
                name: Some(app.to_owned()),
                exe: None,
            });
        }
        let name = match &card.target_fingerprint {
            Fingerprint::Chat { channel, .. } if channel != NO_CHANNEL => Some(channel.clone()),
            _ => None,
        };
        let manifest = self.registry.manifests().get(&line.skill.0);
        let window = task
            .target
            .filter(|_| manifest.is_some_and(|m| m.needs_foreground));
        let exe = window
            .and_then(|w| self.platform.windows.process(w).ok())
            .map(|p| p.exe);
        (name.is_some() || exe.is_some()).then_some(About { name, exe })
    }

    /// Sends the card's icon if it is at hand, else has it read.
    pub(super) fn find_icon(&mut self, card: &Card) {
        let Some(about) = self.about(card) else {
            return;
        };
        match self.icons.ask(card.id, &about) {
            Need::Show(Some(icon)) => self.tell(UiEvent::Icon(card.id, icon)),
            Need::Show(None) | Need::Wait => {}
            Need::Read => {
                let (apps, platform) = (self.chains.apps.clone(), self.platform.clone());
                let tx = self.chains.tx.clone();
                // Without a thread the card keeps its letter.
                let _ = thread::Builder::new().name("icon".into()).spawn(move || {
                    let icon = read(&about, &apps, &platform);
                    let _ = tx.send(Signal::Icon(about, icon));
                });
            }
        }
    }

    /// An icon for cards that have all gone is dropped, so none is kept for an island that may be
    /// Dormant by now.
    pub(super) fn icon_read(&mut self, about: About, icon: Option<Icon>) {
        let mut cards = self.icons.arrived(&about);
        cards.retain(|id| self.has_card(*id));
        if cards.is_empty() {
            return;
        }
        if let Some(icon) = &icon {
            for id in cards {
                self.tell(UiEvent::Icon(id, icon.clone()));
            }
        }
        self.icons.keep(about, icon);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cay_platform::fakes::{self, Fakes};
    use cay_platform::{InstalledApp, Title};

    use super::*;

    fn pixels(shade: u8) -> Icon {
        Icon::Pixels {
            size: 1,
            bgra: Arc::new([shade, shade, shade, 255]),
        }
    }

    fn named(name: &str) -> About {
        About {
            name: Some(name.into()),
            exe: None,
        }
    }

    fn at(exe: &str) -> About {
        About {
            name: None,
            exe: Some(exe.into()),
        }
    }

    fn app(name: &str, exe: Option<&str>) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            id: format!("id-{name}"),
            exe: exe.map(Into::into),
        }
    }

    fn title(name: &str) -> Title {
        Title {
            name: name.into(),
            id: "7".into(),
            launcher: "Arcade".into(),
            folder: r"C:\Apps\Arcade\Star Farm".into(),
        }
    }

    fn look(about: &About, set_up: impl FnOnce(&Fakes)) -> Option<Icon> {
        let (p, f) = fakes::platform();
        set_up(&f);
        read(about, &Catalogue::default(), &p)
    }

    #[test]
    fn the_app_list_comes_first_then_its_program_then_the_window() {
        let found = Found::App(app("Mailer", Some(r"C:\Apps\mailer.exe")));
        let about = About {
            name: Some("mailer".into()),
            exe: Some(r"C:\Apps\helper.exe".into()),
        };
        assert_eq!(
            sources(Some(&found), &[], &about),
            [
                IconOf::App("id-Mailer".into()),
                IconOf::File(r"C:\Apps\mailer.exe".into()),
                IconOf::File(r"C:\Apps\helper.exe".into()),
            ]
        );
    }

    #[test]
    fn a_launchers_title_has_only_its_own_shortcuts_icon() {
        let found = Found::Title(title("Star Farm"));
        let listed = [("Arcade", "a"), ("Star Farm", "s")].map(|(n, i)| (n.into(), i.into()));
        let about = named("star farm");
        let from = sources(Some(&found), &listed, &about);
        assert_eq!(from, [IconOf::App("s".into())]);
        assert_eq!(sources(Some(&found), &[], &about), []);
    }

    #[test]
    fn a_browsers_icon_never_stands_for_a_website() {
        assert_eq!(sources(None, &[], &at(r"C:\Apps\Chrome.exe")), []);
        assert_eq!(sources(None, &[], &at(r"C:\Apps\notes.exe")).len(), 1);
    }

    #[test]
    fn what_cannot_be_read_falls_back_to_the_next_and_then_to_none() {
        let exe = r"C:\Apps\mailer.exe";
        let list = |f: &Fakes| f.shell.state().apps.push(app("Mailer", Some(exe)));
        let both = look(&named("mailer"), |f| {
            list(f);
            let mut s = f.shell.state();
            s.icons.push((IconOf::File(exe.into()), pixels(2)));
            s.icons.push((IconOf::App("id-Mailer".into()), pixels(1)));
        });
        assert!(both == Some(pixels(1)));
        let file = look(&named("mailer"), |f| {
            list(f);
            let icon = (IconOf::File(exe.into()), pixels(2));
            f.shell.state().icons.push(icon);
        });
        assert!(file == Some(pixels(2)));
        assert!(look(&named("mailer"), list).is_none());
        assert!(look(&named("nothing like it"), list).is_none());
    }

    #[test]
    fn a_name_that_fits_two_apps_has_no_icon() {
        let icon = look(&named("mail"), |f| {
            let mut s = f.shell.state();
            for name in ["Mail One", "Mail Two"] {
                s.apps.push(app(name, None));
                s.icons.push((IconOf::App(format!("id-{name}")), pixels(1)));
            }
        });
        assert!(icon.is_none());
    }

    #[test]
    fn an_app_is_read_once_for_all_the_cards_that_wait_for_it() {
        let mut icons = Icons::default();
        let about = named("mailer");
        assert!(matches!(icons.ask(CardId(1), &about), Need::Read));
        assert!(matches!(icons.ask(CardId(1), &about), Need::Wait));
        assert!(matches!(icons.ask(CardId(2), &about), Need::Wait));
        assert_eq!(icons.arrived(&about), [CardId(1), CardId(2)]);
        // One with no icon is not looked for again either.
        icons.keep(about.clone(), None);
        assert!(matches!(icons.ask(CardId(3), &about), Need::Show(None)));
    }

    #[test]
    fn the_oldest_goes_first_and_a_dormant_island_keeps_none() {
        let mut icons = Icons::default();
        for n in 0..=KEPT {
            icons.keep(named(&n.to_string()), Some(pixels(1)));
        }
        assert_eq!(icons.kept.len(), KEPT);
        assert!(matches!(icons.ask(CardId(1), &named("0")), Need::Read));
        assert!(matches!(
            icons.ask(CardId(1), &named("1")),
            Need::Show(Some(_))
        ));
        icons.forget();
        assert!(matches!(icons.ask(CardId(2), &named("1")), Need::Read));
        assert_eq!(icons.kept.capacity(), 0);
    }
}
