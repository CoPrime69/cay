//! Sends donated recordings to the maintainer's store (`tools/voice-store`), and takes them back. Off
//! while [`STORE`] is `None`, and then nothing here ever opens a connection.
//!
//! A recording goes a day after it was made, so there is time to play or delete it first, and only if it
//! was made after the user agreed to have recordings sent. What the user takes back is written down
//! before anything else and asked for until the store says it is done, so being offline loses nothing.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ureq::Agent;

use super::{Clip, ClipId, DAY, Donations, EXT, gone};
use crate::cloud;

/// Where recordings go. Set it only once docs/voice-donation-privacy.md is published and the store is
/// open: from then on the user is asked to agree to `consent-sending.txt`.
pub(super) const STORE: Option<&str> = None;

/// One recording is under 1 MB.
const LIMIT: Duration = Duration::from_secs(30); // (est.)
/// The name of the newest recording the store has answered for. Names begin with their time.
const SENT: &str = "sent";

#[derive(Clone)]
pub(super) struct Store {
    agent: Agent,
    base: String,
    /// Held while sending, so one thread does it at a time.
    busy: Arc<Mutex<()>>,
}

/// The store gave no answer it will stand by; ask again later.
struct Later;

impl Store {
    pub(super) fn at(base: &str) -> Store {
        Store {
            agent: cloud::agent(LIMIT),
            base: base.to_owned(),
            busy: Arc::default(),
        }
    }

    fn put(&self, donor: &str, clip: &str, wav: &[u8]) -> Result<u16, Later> {
        let url = format!("{}/clips/{clip}", self.base);
        let answer = self.agent.put(url).header("Authorization", bearer(donor));
        status(answer.header("Content-Type", "audio/wav").send(wav))
    }

    fn delete(&self, donor: &str, clip: Option<&str>) -> Result<u16, Later> {
        let url = match clip {
            Some(clip) => format!("{}/clips/{clip}", self.base),
            None => format!("{}/clips", self.base),
        };
        status(
            self.agent
                .delete(url)
                .header("Authorization", bearer(donor))
                .call(),
        )
    }
}

fn bearer(donor: &str) -> String {
    format!("Bearer {donor}")
}

fn status(answer: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<u16, Later> {
    match answer.map_err(|_| Later)?.status().as_u16() {
        429 | 500.. => Err(Later),
        status => Ok(status),
    }
}

impl Donations {
    /// Does what is due in a thread of its own. With `taken_back` it waits for one already at it, which may
    /// be past the point where it would have seen what the user just deleted.
    pub fn send_soon(&self, taken_back: bool) {
        if self.store.is_none() {
            return;
        }
        let d = self.clone();
        // With no thread it waits for the next time.
        let _ = thread::Builder::new()
            .name("donation".into())
            .spawn(move || d.send(SystemTime::now(), taken_back));
    }

    fn send(&self, now: SystemTime, wait: bool) {
        let Some(store) = &self.store else { return };
        let _busy = match store.busy.try_lock() {
            Ok(held) => held,
            Err(TryLockError::WouldBlock) if !wait => return,
            Err(_) => store.busy.lock().unwrap_or_else(PoisonError::into_inner),
        };
        // Once more at the end, for a recording deleted while it was on its way.
        let _ = self
            .take_back(store)
            .and_then(|()| self.send_due(store, now))
            .and_then(|()| self.take_back(store));
    }

    fn send_due(&self, store: &Store, now: SystemTime) -> Result<(), Later> {
        let mut due = self.clips().map_err(|_| Later)?;
        due.reverse();
        for clip in due {
            // Read again each time: the user may have turned donation off meanwhile.
            let Some(donor) = self.donor() else { break };
            if !self.may_be_sent(&clip, now) || clip.id.0 <= self.sent() {
                continue;
            }
            let Ok(wav) = self.open(&clip.id) else {
                continue;
            };
            let Some(name) = store_name(&clip.id) else {
                continue;
            };
            // Any answer settles it: a recording the store refuses would be refused every time.
            store.put(&donor.id, name, &wav)?;
            let new = self.dir.join("sent.new");
            fs::write(&new, &clip.id.0)
                .and_then(|()| fs::rename(new, self.dir.join(SENT)))
                .map_err(|_| Later)?;
        }
        Ok(())
    }

    fn sent(&self) -> String {
        fs::read_to_string(self.dir.join(SENT)).unwrap_or_default()
    }

    /// Whether it is old enough to go, and was made under the agreement there is now.
    fn may_be_sent(&self, clip: &Clip, now: SystemTime) -> bool {
        self.store.is_some()
            && now.duration_since(clip.at).is_ok_and(|age| age >= DAY)
            && self
                .donor()
                .is_some_and(|d| clip.at >= UNIX_EPOCH + Duration::from_secs(d.at))
    }

    /// Writes down that a recording has to go from the store too, if it may have got there.
    pub(super) fn note_deleted(&self, id: &ClipId, now: SystemTime) -> io::Result<()> {
        let clip = self.clips()?.into_iter().find(|c| c.id == *id);
        match (clip, self.donor(), store_name(id)) {
            (Some(clip), Some(donor), Some(name)) if self.may_be_sent(&clip, now) => {
                self.note(&format!("{}_{name}", donor.id))
            }
            _ => Ok(()),
        }
    }

    /// Writes down that everything has to go from the store.
    pub(super) fn note_withdrawn(&self) -> io::Result<()> {
        match (&self.store, self.any_donor()) {
            (Some(_), Some(donor)) => self.note(&donor.id),
            _ => Ok(()),
        }
    }

    /// An empty file named for what to delete: "donor", or "donor_clip".
    fn note(&self, what: &str) -> io::Result<()> {
        let dir = self.notes();
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(what), "")
    }

    /// Beside the recordings' folder, which goes when the user turns donation off.
    fn notes(&self) -> PathBuf {
        self.dir.with_extension("undo")
    }

    fn take_back(&self, store: &Store) -> Result<(), Later> {
        let Ok(notes) = fs::read_dir(self.notes()) else {
            return Ok(());
        };
        for note in notes.flatten() {
            let what = note.file_name().to_string_lossy().into_owned();
            let (donor, clip) = match what.split_once('_') {
                Some((donor, clip)) => (donor, Some(clip)),
                None => (&what[..], None),
            };
            if store.delete(donor, clip)? == 204 {
                gone(fs::remove_file(note.path())).map_err(|_| Later)?;
            }
        }
        Ok(())
    }
}

/// Its file name without the time, which would say when they use their PC.
fn store_name(id: &ClipId) -> Option<&str> {
    let name = id.0.strip_suffix(EXT)?.strip_suffix('.')?;
    Some(name.split_once('_')?.1)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};

    use super::super::tests::{YES, day, donations};
    use super::*;

    const SOON: Duration = Duration::from_secs(20);

    /// A store that answers each request with the next status, then hangs up on the rest. It tells the
    /// request line, the donor and the body's length.
    fn store(answers: &'static [u16]) -> (Store, Receiver<(String, String, usize)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = channel();
        thread::spawn(move || {
            for status in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap());
                let mut head = Vec::new();
                loop {
                    let mut line = String::new();
                    lines.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    head.push(line.trim().to_owned());
                }
                let field = |name: &str| {
                    let found = head.iter().find_map(|l| {
                        let (n, v) = l.split_once(": ")?;
                        n.eq_ignore_ascii_case(name).then(|| v.to_owned())
                    });
                    found.unwrap_or_default()
                };
                let mut body = vec![0; field("content-length").parse().unwrap_or(0)];
                lines.read_exact(&mut body).unwrap();
                let asked = head[0].trim_end_matches(" HTTP/1.1").to_owned();
                tx.send((asked, field("authorization"), body.len()))
                    .unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status} x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        (Store::at(&base), rx)
    }

    fn sending(
        name: &str,
        answers: &'static [u16],
    ) -> (Donations, Receiver<(String, String, usize)>) {
        let mut d = donations(name);
        let _ = fs::remove_dir_all(d.notes());
        let (store, asked) = store(answers);
        d.store = Some(store);
        (d, asked)
    }

    /// A moment before `t`, so a recording made at `t` is after it.
    fn agree(d: &Donations, t: SystemTime) {
        d.agree(YES, t - Duration::from_secs(1)).unwrap();
    }

    fn path(id: &ClipId) -> String {
        format!("/clips/{}", store_name(id).unwrap())
    }

    #[test]
    fn a_recording_goes_once_a_day_after_it_was_made() {
        let (d, asked) = sending("send", &[204, 204]);
        agree(&d, day(0));
        let first = d.keep(&[7; 320], day(0)).unwrap().unwrap();
        let second = d.keep(&[7; 640], day(1)).unwrap().unwrap();
        d.send(day(1) - Duration::from_secs(1), true);
        assert!(
            asked.try_recv().is_err(),
            "they still have time to delete it"
        );
        d.send(day(1), true);
        let donor = format!("Bearer {}", d.donor().unwrap().id);
        let put = |id| format!("PUT {}", path(id));
        assert_eq!(
            asked.recv_timeout(SOON).unwrap(),
            (put(&first), donor.clone(), 684)
        );
        d.send(day(1), true);
        assert!(asked.try_recv().is_err(), "it went already");
        d.send(day(2), true);
        assert_eq!(
            asked.recv_timeout(SOON).unwrap(),
            (put(&second), donor, 1324)
        );
        assert_eq!(d.clips().unwrap().len(), 2, "both can still be played");
    }

    #[test]
    fn the_store_is_not_told_when_they_spoke() {
        let (d, _) = sending("name", &[]);
        agree(&d, day(0));
        let id = d.keep(&[7; 320], day(0)).unwrap().unwrap();
        let name = store_name(&id).unwrap();
        assert!(name.starts_with("command_") && !name.contains("1800000000"));
    }

    #[test]
    fn what_was_recorded_before_this_agreement_never_goes() {
        let (mut d, asked) = sending("before", &[204]);
        let store = d.store.take();
        agree(&d, day(0));
        d.keep(&[7; 320], day(0)).unwrap().unwrap();
        let id = d.donor().unwrap().id;
        d.store = store;
        assert!(!d.on(), "sending is a new thing to agree to");
        d.send(day(5), true);
        agree(&d, day(5));
        assert_eq!(
            d.donor().unwrap().id,
            id,
            "or nothing sent under it could be deleted"
        );
        let after = d.keep(&[7; 640], day(5)).unwrap().unwrap();
        d.send(day(6), true);
        assert_eq!(
            asked.recv_timeout(SOON).unwrap().0,
            format!("PUT {}", path(&after))
        );
    }

    #[test]
    fn a_store_that_is_away_is_asked_again_and_one_that_refuses_is_not() {
        let (d, asked) = sending("away", &[503, 400, 204]);
        agree(&d, day(0));
        let first = d.keep(&[7; 320], day(0)).unwrap().unwrap();
        let second = d.keep(&[7; 320], day(0) + Duration::from_secs(1)).unwrap();
        let put = |id| format!("PUT {}", path(id));
        d.send(day(2), true);
        assert_eq!(asked.recv_timeout(SOON).unwrap().0, put(&first));
        assert!(asked.try_recv().is_err());
        d.send(day(2), true);
        assert_eq!(asked.recv_timeout(SOON).unwrap().0, put(&first));
        assert_eq!(asked.recv_timeout(SOON).unwrap().0, put(&second.unwrap()));
    }

    #[test]
    fn deleting_one_that_may_have_gone_deletes_it_from_the_store() {
        let (d, asked) = sending("delete", &[204, 500, 204]);
        agree(&d, day(0));
        let old = d.keep(&[7; 320], day(0)).unwrap().unwrap();
        let new = d.keep(&[7; 320], day(1)).unwrap().unwrap();
        d.send(day(1), true);
        asked.recv_timeout(SOON).unwrap();
        d.delete(&new, day(1)).unwrap();
        d.delete(&old, day(1)).unwrap();
        assert!(d.clips().unwrap().is_empty());
        let delete = format!("DELETE {}", path(&old));
        d.send(day(1), true);
        assert_eq!(asked.recv_timeout(SOON).unwrap().0, delete);
        d.send(day(1), true);
        assert_eq!(
            asked.recv_timeout(SOON).unwrap().0,
            delete,
            "until the store says it is done"
        );
        d.send(day(1), true);
        assert!(asked.try_recv().is_err());
    }

    #[test]
    fn turning_it_off_deletes_everything_from_the_store() {
        let (d, asked) = sending("off-sent", &[500, 204]);
        agree(&d, day(0));
        d.keep(&[7; 320], day(0)).unwrap().unwrap();
        let donor = format!("Bearer {}", d.donor().unwrap().id);
        d.withdraw().unwrap();
        assert!(!d.on() && !d.dir.exists());
        for _ in 0..2 {
            d.send(day(3), true);
            assert_eq!(
                asked.recv_timeout(SOON).unwrap(),
                ("DELETE /clips".into(), donor.clone(), 0)
            );
        }
        assert_eq!(fs::read_dir(d.notes()).unwrap().count(), 0);
    }

    #[test]
    fn with_no_store_nothing_is_noted_or_sent() {
        let d = donations("no-store");
        let _ = fs::remove_dir_all(d.notes());
        assert!(STORE.is_none() && d.store.is_none());
        agree(&d, day(0));
        let id = d.keep(&[7; 320], day(0)).unwrap().unwrap();
        d.send(day(2), true);
        d.delete(&id, day(2)).unwrap();
        d.withdraw().unwrap();
        assert!(!d.notes().exists());
    }
}
