//! The one door to Cay's store (docs/architecture.md, "Storage"): everything the user told it or it
//! learned, and the log of what can be undone. It is opened at start, its keys only while in use, and
//! what it holds never leaves this PC.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use cay_core::know::retrieve::{MemIndex, RetrievalPath, RetrievalQuery, Retriever};
use cay_core::know::secret::{looks_secret, may_hold_code};
use cay_core::know::writer::{MemoryWriter, Writer};
use cay_core::know::{Candidate, MemKind, MemSource, Uid, WriteDecision};
use cay_core::memory::{
    DbError, FactSource, Label, LearnMode, Learning, MEMORY_KEY_DENIED, MEMORY_KEY_MISSING, Memory,
    NewAlias, Reading, Sealer,
};
use cay_core::planner::way::fit;
use cay_core::router::normalise::Lexicon;
use cay_platform::{Crypto, PlatformError, Secrets};
use cay_skill_api::ids::{AliasId, SkillId, TaskId};
use cay_skill_api::memory::{Kept, Learn, MemoryId, MemoryRow, MemoryView, NotKept, PastStep, Way};
use cay_skill_api::predicates::Predicates;
use cay_skill_api::skill::UndoRecord;

use crate::skills::lexicon;

const LEARNING: Label = Label::new("learning");
/// The kinds a name can have. A kind is a plain column, so only these fixed ones are written.
const KINDS: &[&str] = &[
    "app",
    "audio_device",
    "chrome_profile",
    "email",
    "folder",
    "instagram_thread",
    "name",
    "notion_page",
    "steam_account",
    "whatsapp_chat",
];

pub struct Store {
    inner: Mutex<Inner>,
    lexicon: Arc<Lexicon>,
    preds: Predicates,
    /// `--projects`, which wins over what was learned.
    projects: Option<String>,
    /// Tells this run's tasks from earlier ones in the undo log.
    session: i64,
}

struct Inner {
    mem: Memory,
    sealer: Sealer,
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn gone<E>(_: E) -> NotKept {
    NotKept::Unavailable
}

impl Store {
    /// Opens the store in `data`, or one that lasts only this session, with a line to show when the
    /// user's own could not be opened.
    pub fn open(
        data: Option<&Path>,
        projects: Option<String>,
        crypto: Arc<dyn Crypto>,
        secrets: Arc<dyn Secrets>,
    ) -> (Store, Option<&'static str>) {
        let opened =
            data.map(|d| Memory::open_sealed(&d.join("cay.db"), crypto.clone(), secrets, now()));
        let (inner, line) = match opened {
            Some(Ok(u)) => {
                let line = u.started_fresh.is_some().then_some(MEMORY_KEY_MISSING);
                let (mem, sealer) = (u.mem, u.sealer);
                (Inner { mem, sealer }, line)
            }
            failed => {
                let denied = matches!(failed, Some(Err(DbError::Keys(PlatformError::Denied))));
                let inner = Inner {
                    mem: Memory::open_in_memory().expect("SQLite opens in memory"),
                    sealer: Sealer::session_only(crypto),
                };
                let line = if denied {
                    MEMORY_KEY_DENIED
                } else {
                    "I can't open my memory, so I won't keep anything this session."
                };
                (inner, failed.is_some().then_some(line))
            }
        };
        let store = Store {
            inner: Mutex::new(inner),
            lexicon: Arc::new(lexicon()),
            preds: Predicates::shipped().expect("the built-in predicates parse"),
            projects,
            session: now(),
        };
        (store, line)
    }

    /// One use of the store with its keys in hand.
    fn with<R>(&self, f: impl FnOnce(&Memory, &Sealer) -> Result<R, DbError>) -> Option<R> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Inner { mem, sealer } = &mut *inner;
        sealer.unlock().ok()?;
        f(mem, sealer).ok()
    }

    fn writer<'a>(&'a self, mem: &'a Memory, sealer: &'a Sealer) -> Writer<'a> {
        Writer {
            mem,
            sealer,
            preds: &self.preds,
            lexicon: &self.lexicon,
            now: now(),
        }
    }

    fn mode(&self, mem: &Memory, sealer: &Sealer) -> LearnMode {
        match mem.fact_value(sealer, &LEARNING) {
            Ok(Some(Reading::Value(v))) if &*v == "off" => LearnMode::Off,
            _ => LearnMode::Learn,
        }
    }

    fn names(mem: &Memory, sealer: &Sealer) -> Result<Vec<MemoryRow>, DbError> {
        let mut out = Vec::new();
        for a in mem.known()?.aliases {
            if let Some((Reading::Value(spoken), Reading::Value(target))) =
                mem.alias_value(sealer, a.id)?
            {
                out.push(MemoryRow {
                    id: MemoryId::Name(a.id.0),
                    what: Learn::Name {
                        kind: a.kind.as_str().into(),
                        spoken: spoken.to_string(),
                        target: target.to_string(),
                        not: a.negative,
                    },
                });
            }
        }
        Ok(out)
    }

    fn ways(mem: &Memory, sealer: &Sealer) -> Result<Vec<MemoryRow>, DbError> {
        let row = |(id, way)| MemoryRow {
            id: MemoryId::Way(id),
            what: Learn::Way(way),
        };
        Ok(mem.ways(sealer)?.into_iter().map(row).collect())
    }

    /// The newest way to do something is the one that counts. One the user added to stays until they ask
    /// for that very thing again.
    fn learn_way(way: &Way, mem: &Memory, sealer: &Sealer) -> Result<Kept, DbError> {
        let mut replaced = Self::ways(mem, sealer)?;
        replaced.retain(|r| {
            matches!(&r.what, Learn::Way(old) if fit(old, &way.goal)
                .is_some_and(|(_, same)| same || old.also.is_empty()))
        });
        for r in &replaced {
            if let MemoryId::Way(old) = r.id {
                mem.way_delete(old)?;
            }
        }
        let id = mem.way_add(sealer, way, now())?;
        Ok(Kept {
            id: MemoryId::Way(id),
            replaced,
        })
    }

    fn learn_name(
        &self,
        kind: &str,
        name: &NewAlias<'_>,
        mem: &Memory,
        sealer: &Sealer,
    ) -> Result<Kept, DbError> {
        let mut replaced = Self::names(mem, sealer)?;
        // One name means one thing: the new one takes the old one's place.
        replaced.retain(|r| {
            matches!(&r.what, Learn::Name { kind: k, spoken, target, not } if !not && !name.negative
                && k == kind && spoken.to_lowercase() == name.spoken.to_lowercase() && target != name.target)
        });
        let id = mem.alias_learn(sealer, &self.lexicon, name, now())?;
        for r in &replaced {
            if let MemoryId::Name(old) = r.id {
                mem.alias_delete(AliasId(old))?;
            }
        }
        Ok(Kept {
            id: MemoryId::Name(id.0),
            replaced,
        })
    }
}

impl MemoryView for Store {
    fn aliases(&self, kind: &str) -> Vec<(AliasId, String, String, bool)> {
        let names = self.with(Self::names).unwrap_or_default();
        let of_kind = |r: MemoryRow| match (r.id, r.what) {
            (
                MemoryId::Name(id),
                Learn::Name {
                    kind: k,
                    spoken,
                    target,
                    not,
                },
            ) if k == kind => Some((AliasId(id), spoken, target, not)),
            _ => None,
        };
        names.into_iter().filter_map(of_kind).collect()
    }

    /// Where projects go is the folder the user calls "projects".
    fn place(&self, app: &str, _: Option<&str>) -> Option<String> {
        if app == "projects" && self.projects.is_some() {
            return self.projects.clone();
        }
        let folders = self.aliases("folder").into_iter();
        folders
            .filter(|(_, spoken, _, not)| !not && spoken.eq_ignore_ascii_case(app))
            .map(|(_, _, target, _)| target)
            .next()
    }

    fn learn(&self, what: &Learn, told: bool) -> Result<Kept, NotKept> {
        let source = if told {
            FactSource::Asked
        } else {
            FactSource::Learned
        };
        let kept = self.with(|mem, sealer| {
            let mode = self.mode(mem, sealer);
            if mode.learning(source) != Learning::Save {
                return Ok(Err(NotKept::Off));
            }
            match what {
                Learn::Name {
                    kind,
                    spoken,
                    target,
                    not,
                } => {
                    if looks_secret(&format!("{spoken} {target}")) {
                        return Ok(Err(NotKept::Secret));
                    }
                    let Some(known) = KINDS.iter().find(|k| *k == kind) else {
                        return Ok(Err(NotKept::Unavailable));
                    };
                    let name = NewAlias {
                        kind: &Label::new(known),
                        spoken,
                        target,
                        negative: *not,
                    };
                    self.learn_name(kind, &name, mem, sealer).map(Ok)
                }
                Learn::Way(way) => {
                    let steps = way.steps.iter().map(ToString::to_string);
                    let all = way.also.iter().chain(&way.commands).cloned().chain(steps);
                    let all: Vec<String> = all.chain([way.goal.clone()]).collect();
                    if all.iter().any(|t| looks_secret(t)) {
                        return Ok(Err(NotKept::Secret));
                    }
                    if all.iter().any(|t| may_hold_code(t)) {
                        return Ok(Err(NotKept::Code));
                    }
                    Self::learn_way(way, mem, sealer).map(Ok)
                }
                Learn::Note(text) => {
                    let note = Candidate {
                        kind: MemKind::Note,
                        subject: None,
                        predicate: None,
                        value: None,
                        text: text.clone(),
                        source: if told {
                            MemSource::Told
                        } else {
                            MemSource::Learned
                        },
                        tainted: false,
                        origin: None,
                        explicit: told,
                        this_task_only: false,
                        valid_to: None,
                    };
                    let done = self.writer(mem, sealer).propose(note, mode);
                    Ok(match done {
                        Ok(WriteDecision::Stored(id)) => Ok(Kept {
                            id: MemoryId::Note(id.0),
                            replaced: Vec::new(),
                        }),
                        // It is there already, which is what was asked.
                        Ok(WriteDecision::Dropped(_)) => {
                            let same = self.notes(mem, sealer).into_iter();
                            let mut same = same.filter(|r| r.what == *what);
                            same.next()
                                .map(|r| Kept {
                                    id: r.id,
                                    replaced: Vec::new(),
                                })
                                .ok_or(NotKept::Unavailable)
                        }
                        Ok(WriteDecision::AskCode) => Err(NotKept::Code),
                        Ok(WriteDecision::RefusedSecret) => Err(NotKept::Secret),
                        _ => Err(NotKept::Unavailable),
                    })
                }
            }
        });
        kept.ok_or(NotKept::Unavailable)?
    }

    fn rows(&self) -> Vec<MemoryRow> {
        let all = self.with(|mem, sealer| {
            let mut all = Self::names(mem, sealer)?;
            all.extend(self.notes(mem, sealer));
            all.extend(Self::ways(mem, sealer)?);
            Ok(all)
        });
        all.unwrap_or_default()
    }

    fn about(&self, words: &str) -> Vec<String> {
        let words: Vec<String> = words
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 2)
            .map(str::to_string)
            .collect();
        let found = self.with(|mem, sealer| {
            let mut out: Vec<String> = Self::names(mem, sealer)?
                .iter()
                .map(|r| r.what.shown())
                .filter(|s| {
                    let s = s.to_lowercase();
                    words
                        .iter()
                        .any(|w| s.split(|c: char| !c.is_alphanumeric()).any(|x| x == w))
                })
                .collect();
            let index = MemIndex::build(mem, sealer, &self.preds, self.lexicon.clone(), None);
            if let Ok(Some(index)) = index {
                let path = RetrievalPath::Planning;
                let q = RetrievalQuery {
                    words: &words,
                    entities: &[],
                    domain: None,
                    path,
                    now: now(),
                };
                let lines = index.context(&q, path.budget_tokens()).lines;
                out.extend(lines.iter().map(|l| {
                    // A prompt's lines are numbered: "m1 ...".
                    let (_, text) = l.text.split_once(' ').unwrap_or_default();
                    text.to_string()
                }));
            }
            Ok(out)
        });
        found.unwrap_or_default()
    }

    fn forget(&self, id: &MemoryId) -> bool {
        let done = self.with(|mem, sealer| match id {
            MemoryId::Name(id) => mem.alias_delete(AliasId(*id)),
            MemoryId::Way(id) => mem.way_delete(*id),
            MemoryId::Note(uid) => Ok(self.writer(mem, sealer).delete(Uid(*uid)).is_ok()),
        });
        done.unwrap_or(false)
    }

    fn forget_everything(&self) -> Result<(), NotKept> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Inner { mem, sealer } = &mut *inner;
        mem.forget_everything(sealer).map_err(gone)
    }

    fn set_learning(&self, on: bool) -> Result<(), NotKept> {
        let value = if on { "on" } else { "off" };
        self.with(|mem, sealer| mem.fact_set(sealer, &LEARNING, value, FactSource::Asked, now()))
            .ok_or(NotKept::Unavailable)
    }

    fn log_step(&self, task: TaskId, skill: &SkillId, record: &UndoRecord) -> Option<i64> {
        // Task numbers begin again with each run, so a time goes before them.
        let task = self.session * 4096 + i64::from(task.0 % 4096);
        self.with(|mem, sealer| mem.undo_add(sealer, task, &skill.0, record, now()))
    }

    fn past_steps(&self) -> Vec<PastStep> {
        let found = self.with(|mem, sealer| mem.undo_latest(sealer, now()));
        let step = |u: cay_core::memory::Undoable| PastStep {
            id: u.id,
            skill: SkillId(u.skill.into()),
            record: u.record,
        };
        found.unwrap_or_default().into_iter().map(step).collect()
    }

    fn step_undone(&self, id: i64) {
        self.with(|mem, _| mem.undo_done(id));
    }

    fn rest(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.sealer.lock();
    }
}

impl Store {
    fn notes(&self, mem: &Memory, sealer: &Sealer) -> Vec<MemoryRow> {
        let rows = self.writer(mem, sealer).rows().unwrap_or_default();
        rows.into_iter()
            .filter(|r| r.status == "active")
            .filter_map(|r| match r.text {
                Reading::Value(text) => Some(MemoryRow {
                    id: MemoryId::Note(r.uid.0),
                    what: Learn::Note(text.to_string()),
                }),
                Reading::Unreadable => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use cay_platform::fakes;
    use cay_skill_api::memory::Went;

    use super::*;

    fn name(kind: &str, spoken: &str, target: &str) -> Learn {
        Learn::Name {
            kind: kind.into(),
            spoken: spoken.into(),
            target: target.into(),
            not: false,
        }
    }

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn what_is_kept_comes_back_after_a_restart_and_goes_when_forgotten() {
        let dir = Dir(std::env::temp_dir().join(format!("cay-store-{}", std::process::id())));
        let secrets: Arc<dyn Secrets> = Arc::new(fakes::FakeSecrets::default());
        let open = || {
            let crypto = Arc::new(fakes::FakeCrypto::default());
            let (s, line) = Store::open(Some(&dir.0), None, crypto, secrets.clone());
            assert_eq!(line, None);
            s
        };
        let s = open();
        s.learn(&name("folder", "projects", r"D:\old"), true)
            .unwrap();
        let kept = s
            .learn(&name("folder", "projects", r"D:\code"), true)
            .unwrap();
        assert_eq!(kept.replaced.len(), 1);
        s.learn(&name("steam_account", "main", "someone"), false)
            .unwrap();
        s.learn(&Learn::Note("I like tea in the evening".into()), true)
            .unwrap();
        s.rest();
        let record = UndoRecord::CreatedPath(r"D:\code\x".into());
        let step = s
            .log_step(TaskId(1), &SkillId("fs.mkdir".into()), &record)
            .unwrap();
        drop(s);

        let s = open();
        assert_eq!(s.place("projects", None).as_deref(), Some(r"D:\code"));
        assert_eq!(s.aliases("steam_account").len(), 1);
        assert_eq!(s.about("what tea do I like"), ["I like tea in the evening"]);
        assert_eq!(s.about("steam"), ["your main steam account is someone"]);
        assert_eq!(s.past_steps()[0].record, record);
        s.step_undone(step);
        assert!(s.past_steps().is_empty());
        assert_eq!(s.rows().len(), 3);
        assert!(s.forget(&kept.id) && !s.forget(&kept.id));
        assert_eq!(s.place("projects", None), None);
        s.forget_everything().unwrap();
        assert!(s.rows().is_empty());
    }

    #[test]
    fn a_way_takes_the_place_of_the_one_it_betters() {
        let crypto = Arc::new(fakes::FakeCrypto::default());
        let secrets = Arc::new(fakes::FakeSecrets::default());
        let (s, _) = Store::open(None, None, crypto, secrets);
        let way = |song: &str, also: &[&str]| {
            Learn::Way(Way {
                goal: format!("play {song} on youtube"),
                also: also.iter().map(|a| (*a).into()).collect(),
                steps: vec![
                    Went::Open {
                        what: "youtube.com".into(),
                        account: None,
                    },
                    Went::Search(song.into()),
                ],
                ..Way::default()
            })
        };
        let goals = |s: &Store| -> Vec<String> {
            let rows = s.rows().into_iter();
            rows.filter_map(|r| match r.what {
                Learn::Way(w) => Some(w.goal),
                _ => None,
            })
            .collect()
        };
        s.learn(&way("jazz", &[]), false).unwrap();
        s.learn(&way("lofi beats", &["the live one"]), false)
            .unwrap();
        assert_eq!(goals(&s), ["play lofi beats on youtube"]);
        // What the user added holds for that song, not for the next.
        s.learn(&way("rain sounds", &[]), false).unwrap();
        assert_eq!(goals(&s).len(), 2);
        s.learn(&way("lofi beats", &[]), false).unwrap();
        assert_eq!(goals(&s), ["play lofi beats on youtube"]);
        let secret = way("the song with password hunter2", &[]);
        assert_eq!(s.learn(&secret, false), Err(NotKept::Secret));
        let code = way("the new song", &["482913"]);
        assert_eq!(s.learn(&code, false), Err(NotKept::Code));
        s.set_learning(false).unwrap();
        assert_eq!(s.learn(&way("jazz", &[]), false), Err(NotKept::Off));
        let row = s.rows().pop().unwrap();
        assert!(s.forget(&row.id) && s.rows().is_empty());
    }

    #[test]
    fn learning_off_keeps_only_what_was_asked_and_a_secret_never() {
        let crypto = Arc::new(fakes::FakeCrypto::default());
        let secrets = Arc::new(fakes::FakeSecrets::default());
        let (s, _) = Store::open(None, None, crypto, secrets);
        s.set_learning(false).unwrap();
        let n = name("app", "vs", "Visual Studio Code");
        assert_eq!(s.learn(&n, false), Err(NotKept::Off));
        assert!(s.learn(&n, true).is_ok());
        let secret = Learn::Note("my email password is hunter2".into());
        assert_eq!(s.learn(&secret, true), Err(NotKept::Secret));
    }
}
