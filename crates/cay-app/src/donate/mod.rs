//! Voice donation: recordings kept on this PC to train Cay's own speech model, only once the user has
//! agreed to the text shown on the Voice donation page. Only `send` sends anything, and it is switched off.
//!
//! A recording is kept with no transcript, so a cloud model's words can't end up beside one, which its
//! terms forbid (ADR-0026). Only a sentence read aloud has text, and that is Cay's own.

mod send;

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cay_core::speech::{SAMPLE_RATE, wav};
use cay_platform::Platform;
use serde::{Deserialize, Serialize};

use crate::fetch::hex;

/// What the user agrees to, shown whole. Agreement is to these exact words: after any change to them,
/// nothing is kept until the user agrees again.
const CONSENT: &str = include_str!("consent.txt");
/// The same once recordings are sent to the maintainer.
const CONSENT_SENDING: &str = include_str!("consent-sending.txt");
/// One to a line, for reading aloud. Recordings name theirs by its place, so add only at the end. None
/// may come from a test set, and none names a person.
const SENTENCES: &str = include_str!("sentences.txt");

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// As both texts say.
const KEEP: Duration = Duration::from_secs(30 * DAY.as_secs());
/// The oldest go first past this many: about 250 MB of five-second clips.
const MOST: usize = 1500;
const EXT: &str = "clip";

/// What the user ticked. Both are needed, and neither may be ticked for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ticked {
    pub adult: bool,
    pub in_india: bool,
}

#[derive(Serialize, Deserialize)]
struct Donor {
    /// The hash of the text agreed to.
    agreed: String,
    /// Seconds since 1970.
    at: u64,
    /// Random, and tied to no account.
    id: String,
    /// How many sentences they have read or passed over.
    sentences: usize,
}

/// One recording's file name, made only by this module, so it can't name another file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipId(String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub id: ClipId,
    pub at: SystemTime,
    pub length: Duration,
    /// The sentence they read; `None` for a command.
    pub read: Option<&'static str>,
}

/// What the user asks for on the donation page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wish {
    Agree(Ticked),
    /// Stop donating and delete everything.
    Withdraw,
    /// Record the sentence shown.
    Read,
    Finish,
    Skip,
    Play(ClipId),
    Delete(ClipId),
}

/// A sentence to read aloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sentence {
    place: usize,
    pub text: &'static str,
}

#[derive(Clone)]
pub struct Donations {
    dir: PathBuf,
    platform: Arc<Platform>,
    /// Where recordings are sent; `None` while nothing is.
    store: Option<send::Store>,
}

impl Donations {
    pub fn new(data: &Path, platform: Arc<Platform>) -> Donations {
        Donations {
            dir: data.join("donation"),
            platform,
            store: send::STORE.map(send::Store::at),
        }
    }

    /// Whether recordings leave this PC.
    pub fn sends(&self) -> bool {
        self.store.is_some()
    }

    /// Whether the user agreed to an earlier text and not to this one, so there may be recordings of
    /// theirs to delete.
    pub fn agreed_before(&self) -> bool {
        !self.on() && self.any_donor().is_some()
    }

    /// Whether the user has agreed to the text as it is now.
    pub fn on(&self) -> bool {
        self.donor().is_some()
    }

    pub fn agree(&self, ticked: Ticked, now: SystemTime) -> io::Result<()> {
        if ticked
            != (Ticked {
                adult: true,
                in_india: true,
            })
        {
            return Err(io::Error::other("only adults in India can donate for now"));
        }
        if self.on() {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        // The id stays through a change of the text, or nothing sent under it could be deleted.
        let (id, sentences) = match self.any_donor() {
            Some(donor) => (donor.id, donor.sentences),
            None => (self.platform.crypto.uuid_v4(), 0),
        };
        self.write_donor(&Donor {
            agreed: self.text_hash()?,
            // Rounded up, so nothing recorded before this counts as after it.
            at: since_1970(now).as_secs() + 1,
            id,
            sentences,
        })
    }

    /// Deletes every recording and the agreement. The agreement goes before the recordings, so a failure
    /// between them never leaves Cay recording.
    pub fn withdraw(&self) -> io::Result<()> {
        self.note_withdrawn()?;
        gone(fs::remove_file(self.donor_file()))?;
        gone(fs::remove_dir_all(&self.dir))
    }

    /// Keeps a command's audio. `None` if the user hasn't agreed.
    pub fn keep(&self, samples: &[i16], now: SystemTime) -> io::Result<Option<ClipId>> {
        if !self.on() {
            return Ok(None);
        }
        self.store(samples, "command", now).map(Some)
    }

    /// Keeps a sentence read aloud and moves on to the next.
    pub fn keep_reading(
        &self,
        sentence: Sentence,
        samples: &[i16],
        now: SystemTime,
    ) -> io::Result<Option<ClipId>> {
        if !self.on() {
            return Ok(None);
        }
        let id = self.store(samples, &format!("read{}", sentence.place), now)?;
        self.pass()?;
        Ok(Some(id))
    }

    /// The sentence to read next; each donor starts at a place of their own, so few donors still cover
    /// them all. `None` if the user hasn't agreed.
    pub fn next_sentence(&self) -> Option<Sentence> {
        let donor = self.donor()?;
        let start: usize = donor.id.bytes().map(usize::from).sum();
        let place = (start + donor.sentences) % SENTENCES.lines().count();
        let text = SENTENCES.lines().nth(place)?;
        Some(Sentence { place, text })
    }

    /// Leaves out a sentence the user would rather not read.
    pub fn pass(&self) -> io::Result<()> {
        let Some(mut donor) = self.donor() else {
            return Ok(());
        };
        donor.sentences += 1;
        self.write_donor(&donor)
    }

    /// Every recording, the newest first.
    pub fn clips(&self) -> io::Result<Vec<Clip>> {
        let entries = match fs::read_dir(&self.dir) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let mut clips = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some((at, read)) = parse(&name) {
                let seconds = entry.metadata()?.len() as f64 / (2 * SAMPLE_RATE) as f64;
                clips.push(Clip {
                    id: ClipId(name),
                    at,
                    length: Duration::from_secs_f64(seconds),
                    read,
                });
            }
        }
        clips.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.id.0.cmp(&a.id.0)));
        Ok(clips)
    }

    /// A recording as a WAV file, to play.
    pub fn open(&self, id: &ClipId) -> io::Result<Vec<u8>> {
        let sealed = fs::read(self.dir.join(&id.0))?;
        let wav = self.platform.crypto.unprotect(&sealed);
        wav.map_err(io::Error::other)
    }

    /// For good: a recording someone takes back must not wait in the Recycle Bin.
    pub fn delete(&self, id: &ClipId, now: SystemTime) -> io::Result<()> {
        self.note_deleted(id, now)?;
        self.remove(id)
    }

    fn remove(&self, id: &ClipId) -> io::Result<()> {
        gone(fs::remove_file(self.dir.join(&id.0)))
    }

    fn store(&self, samples: &[i16], what: &str, now: SystemTime) -> io::Result<ClipId> {
        let crypto = &self.platform.crypto;
        let sealed = crypto.protect(&wav(samples)).map_err(io::Error::other)?;
        let at = since_1970(now).as_millis();
        let id = ClipId(format!("{at:013}_{what}_{}.{EXT}", crypto.uuid_v4()));
        fs::write(self.dir.join(&id.0), sealed)?;
        self.tidy(now)?;
        Ok(id)
    }

    /// Deletes what is past its time or past [`MOST`].
    pub fn tidy(&self, now: SystemTime) -> io::Result<()> {
        for (i, clip) in self.clips()?.iter().enumerate() {
            if i >= MOST || now.duration_since(clip.at).is_ok_and(|age| age > KEEP) {
                self.remove(&clip.id)?;
            }
        }
        Ok(())
    }

    fn donor_file(&self) -> PathBuf {
        self.dir.join("donor.json")
    }

    /// `None` too if the file can't be read: with no sure yes, nothing is kept.
    fn donor(&self) -> Option<Donor> {
        let hash = self.text_hash().ok()?;
        self.any_donor().filter(|d| d.agreed == hash)
    }

    /// Whoever agreed to any text, now or before.
    fn any_donor(&self) -> Option<Donor> {
        serde_json::from_slice(&fs::read(self.donor_file()).ok()?).ok()
    }

    fn write_donor(&self, donor: &Donor) -> io::Result<()> {
        let new = self.dir.join("donor.new");
        fs::write(&new, serde_json::to_vec(donor)?)?;
        fs::rename(new, self.donor_file())
    }

    fn text_hash(&self) -> io::Result<String> {
        let text = consent(self.sends());
        let hash = self.platform.crypto.sha256(&mut text.as_bytes());
        hash.map(|h| hex(&h)).map_err(io::Error::other)
    }
}

/// The text to agree to.
pub fn consent(sends: bool) -> String {
    let text = if sends { CONSENT_SENDING } else { CONSENT };
    // A checkout may have changed the line endings.
    text.replace('\r', "")
}

/// When a recording was made and what was read, from its file name.
fn parse(name: &str) -> Option<(SystemTime, Option<&'static str>)> {
    let mut parts = name.strip_suffix(EXT)?.strip_suffix('.')?.split('_');
    let at = UNIX_EPOCH + Duration::from_millis(parts.next()?.parse().ok()?);
    let read = match parts.next()? {
        "command" => None,
        what => {
            let place = what.strip_prefix("read")?.parse().ok()?;
            Some(SENTENCES.lines().nth(place)?)
        }
    };
    Some((at, read))
}

fn since_1970(t: SystemTime) -> Duration {
    t.duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Deleting what is already gone is fine.
fn gone(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::env;

    use cay_platform::fakes;

    use super::*;

    pub(super) const YES: Ticked = Ticked {
        adult: true,
        in_india: true,
    };

    pub(super) fn donations(name: &str) -> Donations {
        let data = env::temp_dir().join(format!("cay-donate-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        Donations::new(&data, Arc::new(fakes::platform().0))
    }

    pub(super) fn day(n: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000) + DAY * n as u32
    }

    #[test]
    fn nothing_is_kept_before_both_boxes_are_ticked() {
        let d = donations("off");
        for ticked in [
            Ticked::default(),
            Ticked {
                adult: true,
                ..Ticked::default()
            },
            Ticked {
                in_india: true,
                ..Ticked::default()
            },
        ] {
            assert!(d.agree(ticked, day(0)).is_err());
        }
        assert!(!d.on());
        assert_eq!(d.keep(&[1; 320], day(0)).unwrap(), None);
        assert_eq!(d.next_sentence(), None);
        assert!(!d.dir.exists());
    }

    #[test]
    fn a_recording_is_sealed_listed_opened_and_deleted() {
        let d = donations("clip");
        d.agree(YES, day(0)).unwrap();
        let id = d.keep(&[7; 32_000], day(0)).unwrap().unwrap();
        let on_disk = fs::read(d.dir.join(&id.0)).unwrap();
        assert!(!on_disk.starts_with(b"RIFF"));
        let clips = d.clips().unwrap();
        assert_eq!((clips.len(), &clips[0].id, clips[0].read), (1, &id, None));
        assert_eq!(clips[0].at, day(0));
        assert_eq!(clips[0].length.as_secs(), 2);
        assert_eq!(d.open(&id).unwrap(), wav(&[7; 32_000]));
        d.delete(&id, day(0)).unwrap();
        d.delete(&id, day(0)).unwrap();
        assert!(d.clips().unwrap().is_empty());
    }

    #[test]
    fn withdrawing_deletes_everything() {
        let d = donations("withdraw");
        d.agree(YES, day(0)).unwrap();
        d.keep(&[1; 320], day(0)).unwrap().unwrap();
        d.withdraw().unwrap();
        d.withdraw().unwrap();
        assert!(!d.on() && !d.dir.exists());
    }

    #[test]
    fn new_words_need_a_new_yes() {
        let d = donations("words");
        d.agree(YES, day(0)).unwrap();
        let mut donor = d.donor().unwrap();
        donor.agreed = "another text's hash".into();
        d.write_donor(&donor).unwrap();
        assert!(!d.on() && d.agreed_before());
        assert_eq!(d.keep(&[1; 320], day(0)).unwrap(), None);
        d.withdraw().unwrap();
        assert!(!d.agreed_before());
    }

    #[test]
    fn a_recording_goes_after_thirty_days() {
        let d = donations("old");
        d.agree(YES, day(0)).unwrap();
        d.keep(&[1; 320], day(0)).unwrap();
        let newer = d.keep(&[1; 320], day(30)).unwrap().unwrap();
        assert_eq!(d.clips().unwrap().len(), 2);
        let newest = d.keep(&[1; 320], day(31)).unwrap().unwrap();
        let left: Vec<ClipId> = d.clips().unwrap().into_iter().map(|c| c.id).collect();
        assert_eq!(left, [newest, newer]);
    }

    #[test]
    fn reading_aloud_goes_through_every_sentence_and_keeps_its_text() {
        let d = donations("read");
        d.agree(YES, day(0)).unwrap();
        let first = d.next_sentence().unwrap();
        assert_eq!(d.next_sentence(), Some(first));
        d.keep_reading(first, &[1; 320], day(0)).unwrap().unwrap();
        assert_eq!(d.clips().unwrap()[0].read, Some(first.text));
        let mut seen = HashSet::from([first.text]);
        for _ in 1..SENTENCES.lines().count() {
            seen.insert(d.next_sentence().unwrap().text);
            d.pass().unwrap();
        }
        assert_eq!(seen.len(), SENTENCES.lines().count());
        assert!(seen.iter().all(|s| !s.trim().is_empty()));
    }
}
