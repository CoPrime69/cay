//! What `cay.exe` can do today: the built-in skills and the rules that reach them. The router only
//! knows skills that exist, so anything else is a miss and says so.

use std::sync::Arc;

use cay_core::router::alias::Aliases;
use cay_core::router::l0::Rules;
use cay_core::router::normalise::Lexicon;
use cay_core::skills::SkillRegistry;
use cay_skill_api::manifest::{Manifest, ManifestSet};
use cay_skill_api::skill::{MemoryView, Skill};
use cay_skills::apps::Launch;
use cay_skills::audio::SwitchOutput;
use cay_skills::display::Topology;
use cay_skills::fs::Mkdir;

/// The manifests of the skills below; each skill reads the same file.
const MANIFESTS: &[&str] = &[
    include_str!("../../../skills/app.launch.toml"),
    include_str!("../../../skills/fs.mkdir.toml"),
    include_str!("../../../skills/display.topology.toml"),
    include_str!("../../../skills/audio.output.toml"),
];

const LEXICON: &str = include_str!("../../../evals/lexicon.tsv");

/// The registry, its rules and the empty alias table. A built-in file that does not load is a bug in
/// this build; tests load them all.
pub fn builtin() -> (SkillRegistry, Rules, Aliases) {
    let manifests: Vec<Manifest> = MANIFESTS
        .iter()
        .map(|t| Manifest::from_toml(t).expect("a built-in manifest parses"))
        .collect();
    let set = ManifestSet::new(manifests).expect("the built-in manifests agree");
    let lexicon = Lexicon::parse(LEXICON).expect("the built-in lexicon parses");
    let rules = Rules::new(&set, lexicon);
    let aliases = Aliases::new(Vec::new(), rules.lexicon());
    let skills: Vec<Arc<dyn Skill>> = vec![
        Arc::new(Launch::default()),
        Arc::new(Mkdir),
        Arc::new(Topology),
        Arc::new(SwitchOutput),
    ];
    let Ok(registry) = SkillRegistry::new(skills, set) else {
        unreachable!("every built-in skill has its manifest");
    };
    (registry, rules, aliases)
}

/// Memory is not wired yet, so the only thing known is where projects go, if the command line said.
pub struct Places {
    pub projects: Option<String>,
}

impl MemoryView for Places {
    fn fact(&self, _: &str) -> Option<String> {
        None
    }
    fn aliases(&self, _: &str) -> Vec<(cay_skill_api::ids::AliasId, String, String, bool)> {
        Vec::new()
    }
    fn place(&self, app: &str, _: Option<&str>) -> Option<String> {
        (app == "projects").then(|| self.projects.clone()).flatten()
    }
}
