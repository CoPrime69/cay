//! What `cay.exe` can do today: the built-in skills and the rules that reach them. The router only
//! knows skills that exist, so anything else is a miss and says so.

use std::sync::Arc;

use cay_core::router::alias::Aliases;
use cay_core::router::l0::Rules;
use cay_core::router::normalise::Lexicon;
use cay_core::screen::quick::{quick_manifests, quick_skills};
use cay_core::screen::{ScreenStep, Screens};
use cay_core::skills::SkillRegistry;
use cay_skill_api::manifest::{Manifest, ManifestSet};
use cay_skill_api::skill::{MemoryView, RadioKind, Skill};
use cay_skills::apps::{Catalogue, Launch};
use cay_skills::audio::{SetVolume, SwitchOutput};
use cay_skills::close::Close;
use cay_skills::display::Topology;
use cay_skills::fs::Mkdir;
use cay_skills::radio::Switch;
use cay_skills::windows::Arrange;
use cay_skills::{files, memory};

/// The manifests of the skills below; each skill reads the same file.
const MANIFESTS: &[&str] = &[
    include_str!("../../../skills/app.launch.toml"),
    include_str!("../../../skills/fs.mkdir.toml"),
    include_str!("../../../skills/fs.recycle.toml"),
    include_str!("../../../skills/fs.zip.toml"),
    include_str!("../../../skills/display.topology.toml"),
    include_str!("../../../skills/audio.output.toml"),
    include_str!("../../../skills/audio.volume.toml"),
    include_str!("../../../skills/net.wifi.toml"),
    include_str!("../../../skills/net.bluetooth.toml"),
    include_str!("../../cay-skills/window.arrange.toml"),
    include_str!("../../cay-skills/window.close.toml"),
];

const LEXICON: &str = include_str!("../../../evals/lexicon.tsv");

pub fn lexicon() -> Lexicon {
    Lexicon::parse(LEXICON).expect("the built-in lexicon parses")
}

/// The registry, its rules and the empty alias table. A built-in file that does not load is a bug in
/// this build; tests load them all.
pub fn builtin() -> (SkillRegistry, Rules, Aliases) {
    builtin_with(&Screens::new(Vec::new(), None), &Arc::default())
}

/// The same, reading the screen through `screens`, which a planner's goal then shares, and finding apps in
/// `apps`, which the coordinator does too, so that the list is read once for both.
pub fn builtin_with(
    screens: &Arc<Screens>,
    apps: &Arc<Catalogue>,
) -> (SkillRegistry, Rules, Aliases) {
    let manifests: Vec<Manifest> = MANIFESTS
        .iter()
        .chain(files::MANIFESTS)
        .chain(memory::MANIFESTS)
        .map(|t| Manifest::from_toml(t).expect("a built-in manifest parses"))
        .chain(quick_manifests())
        .chain([step_manifest()])
        .collect();
    let set = ManifestSet::new(manifests).expect("the built-in manifests agree");
    let rules = Rules::new(&set, lexicon());
    let aliases = Aliases::new(Vec::new(), rules.lexicon());
    let mut skills: Vec<Arc<dyn Skill>> = vec![
        Arc::new(Launch::new(apps.clone())),
        Arc::new(Arrange::new(apps.clone())),
        Arc::new(Close::new(apps.clone())),
        Arc::new(Switch(RadioKind::Wifi)),
        Arc::new(Switch(RadioKind::Bluetooth)),
        Arc::new(Mkdir),
        Arc::new(Topology),
        Arc::new(SwitchOutput),
        Arc::new(SetVolume),
    ];
    skills.extend(files::skills());
    skills.extend(memory::skills());
    skills.extend(quick_skills(screens));
    skills.push(Arc::new(ScreenStep::new(screens.clone())));
    let Ok(registry) = SkillRegistry::new(skills, set) else {
        unreachable!("every built-in skill has its manifest");
    };
    (registry, rules, aliases)
}

/// Only a planner takes steps with it, so the model that routes one command doesn't know it.
fn step_manifest() -> Manifest {
    let text = include_str!("../../../skills/t16.step.toml");
    let mut m = Manifest::from_toml(text).expect("a built-in manifest parses");
    m.taught = false;
    m.short = '0';
    m
}

/// A memory that knows only where projects go, for tests; `cay.exe` has `crate::memory::Store`.
pub struct Places {
    pub projects: Option<String>,
}

impl MemoryView for Places {
    fn place(&self, app: &str, _: Option<&str>) -> Option<String> {
        (app == "projects").then(|| self.projects.clone()).flatten()
    }
}
