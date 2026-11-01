//! The skill objects, beside the manifests they run under.

use std::collections::HashMap;
use std::sync::Arc;

use cay_skill_api::ids::SkillId;
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::skill::Skill;

pub struct SkillRegistry {
    skills: HashMap<SkillId, Arc<dyn Skill>>,
    manifests: ManifestSet,
}

impl SkillRegistry {
    /// Errs with the id of a skill the manifest set does not hold, since its supervision would be
    /// unknown. A manifest with no skill object is fine: composites have none, and a line naming
    /// one fails when it runs.
    pub fn new(
        skills: Vec<Arc<dyn Skill>>,
        manifests: ManifestSet,
    ) -> Result<SkillRegistry, SkillId> {
        let mut map = HashMap::new();
        for s in skills {
            let id = s.manifest().id.clone();
            if manifests.get(&id.0).is_none() {
                return Err(id);
            }
            map.insert(id, s);
        }
        Ok(SkillRegistry {
            skills: map,
            manifests,
        })
    }

    pub fn get(&self, id: &SkillId) -> Option<&Arc<dyn Skill>> {
        self.skills.get(id)
    }

    pub fn manifests(&self) -> &ManifestSet {
        &self.manifests
    }
}
