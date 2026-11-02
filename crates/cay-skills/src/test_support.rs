//! What the skills' tests share: a `Ctx` over the platform fakes and argument builders.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use cay_platform::Platform;
use cay_platform::fakes::Fakes;
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::{AliasId, TaskId};
use cay_skill_api::lock::HeldLocks;
use cay_skill_api::skill::{CancelToken, Ctx, MemoryView};

#[derive(Default)]
pub struct Memory {
    pub aliases: Vec<(AliasId, String, String, bool)>,
    pub projects: Option<String>,
}

impl MemoryView for Memory {
    fn fact(&self, _: &str) -> Option<String> {
        None
    }
    fn aliases(&self, _: &str) -> Vec<(AliasId, String, String, bool)> {
        self.aliases.clone()
    }
    fn place(&self, app: &str, _: Option<&str>) -> Option<String> {
        (app == "projects").then(|| self.projects.clone()).flatten()
    }
}

pub struct World {
    pub platform: Platform,
    pub fakes: Fakes,
    pub memory: Memory,
    pub cancel: CancelToken,
    locks: HeldLocks,
}

impl World {
    pub fn new() -> World {
        let (platform, fakes) = cay_platform::fakes::platform();
        World {
            platform,
            fakes,
            memory: Memory::default(),
            cancel: CancelToken::new(),
            locks: HeldLocks::none(),
        }
    }

    pub fn ctx(&self) -> Ctx<'_> {
        Ctx {
            task: TaskId(1),
            platform: &self.platform,
            memory: &self.memory,
            ext: None,
            cancel: self.cancel.clone(),
            deadline: Instant::now() + Duration::from_secs(8),
            locks: &self.locks,
            bench: false,
            profile: None,
            target: None,
            turns: None,
        }
    }
}

pub fn said() -> ArgProvenance {
    ArgProvenance::Memory {
        fact_key: "said".into(),
    }
}

pub fn args(items: Vec<(&str, ArgValue, ArgProvenance)>) -> Args {
    Args(BTreeMap::from_iter(items.into_iter().map(|(n, v, p)| {
        (n.into(), Arg::new(v, p).expect("a valid argument"))
    })))
}
