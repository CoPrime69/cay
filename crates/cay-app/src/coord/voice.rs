//! What Cay says aloud (docs/architecture.md, "Voice session"). Its own voice runs in a worker process,
//! which starts with a session and ends a while after it, or at once when a game starts. Without the
//! voice's files, during a game, or when the worker fails or is too slow, the PC's own voice says the line.

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cay_core::speech::proto::{self, RawFrame, voice as wire};
use cay_platform::{ChildHandle, Platform};
use crossbeam_channel::{Receiver, Sender, after, never, select, unbounded};

use super::models::{WorkerPipes, pipe_handle};
use crate::install::{Installed, Layout, Manifest, Verified};

/// How long the worker stays after a session, so that the next one starts with it (est.).
const REST: Duration = Duration::from_secs(60);
/// A line not begun by then is said by the PC's own voice (est.).
const LATE: Duration = Duration::from_secs(8);
/// How long the next sentence may take to begin (est.).
const BETWEEN: Duration = Duration::from_secs(3);
/// How long a room keeps the end of a line (est.).
pub(super) const DIES_AWAY: Duration = Duration::from_secs(1);
/// How fast the PC's own voice speaks, in characters a second (est.).
const CHARS_A_SECOND: usize = 12;

/// What a line is about, which is how it is said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mood {
    Plain,
    /// Something is done.
    Happy,
    /// Something went wrong.
    Soft,
}

impl Mood {
    fn byte(self) -> u8 {
        match self {
            Mood::Plain => wire::PLAIN,
            Mood::Happy => wire::HAPPY,
            Mood::Soft => wire::SOFT,
        }
    }
}

/// When the room is quiet again after the last line, as far as anyone knows by now.
#[derive(Clone, Default)]
pub(super) struct Quiet(Arc<Mutex<Option<Instant>>>);

impl Quiet {
    fn slot(&self) -> MutexGuard<'_, Option<Instant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, at: Instant) {
        *self.slot() = Some(at);
    }

    pub(super) fn at(&self) -> Option<Instant> {
        *self.slot()
    }
}

/// How long the PC's own voice takes to say a line.
fn takes(line: &str) -> Duration {
    Duration::from_secs((line.chars().count() / CHARS_A_SECOND) as u64)
}

enum Ask {
    /// A session began.
    Wake,
    /// It ended.
    Rest,
    Game(bool),
    Say(String, Mood),
    Hush,
}

/// Where the voice's files and its program are.
pub(super) struct Files {
    pub layout: Layout,
    pub manifest: Manifest,
    pub exe: PathBuf,
}

pub(super) struct Voice {
    platform: Arc<Platform>,
    quiet: Quiet,
    /// `None` with no data folder, so that only the PC's own voice is left.
    asks: Option<Sender<Ask>>,
}

impl Voice {
    pub(super) fn new(platform: Arc<Platform>, files: Option<Files>) -> Voice {
        let quiet = Quiet::default();
        let asks = files.and_then(|files| {
            let (tx, asks) = unbounded();
            let host = Host::new(platform.clone(), files, quiet.clone());
            let thread = thread::Builder::new().name("voice-link".into());
            thread.spawn(move || host.run(&asks)).ok().map(|_| tx)
        });
        Voice {
            platform,
            quiet,
            asks,
        }
    }

    /// Whether the thread is there to do it.
    fn ask(&self, ask: Ask) -> bool {
        self.asks.as_ref().is_some_and(|tx| tx.send(ask).is_ok())
    }

    pub(super) fn wake(&self) {
        self.ask(Ask::Wake);
    }

    pub(super) fn rest(&self) {
        self.ask(Ask::Rest);
    }

    pub(super) fn game(&self, on: bool) {
        self.ask(Ask::Game(on));
    }

    /// Says a line in place of any other. Never waits.
    pub(super) fn say(&self, line: &str, mood: Mood) {
        self.quiet
            .set(Instant::now() + LATE + takes(line) + DIES_AWAY);
        if !self.ask(Ask::Say(line.to_owned(), mood)) {
            by_the_pc(&self.platform, &self.quiet, line);
        }
    }

    /// Ends the line, if one may still be heard.
    pub(super) fn hush(&self) {
        let now = Instant::now();
        // Asking costs messages to other threads.
        if self.quiet.at().is_some_and(|at| at > now) {
            self.quiet.set(now + DIES_AWAY);
            self.platform.audio.hush();
            self.ask(Ask::Hush);
        }
    }

    /// When the room is quiet again.
    pub(super) fn quiet_at(&self) -> Option<Instant> {
        self.quiet.at()
    }
}

fn by_the_pc(platform: &Platform, quiet: &Quiet, line: &str) {
    quiet.set(Instant::now() + takes(line) + DIES_AWAY);
    platform.audio.speak(line);
}

/// A running worker.
struct Worker {
    /// Dropping it ends the process.
    _process: Option<ChildHandle>,
    to: Box<dyn Write + Send>,
    frames: Receiver<RawFrame>,
    /// It has loaded.
    ready: bool,
    /// Lines it has not finished, the newest last. Only that one is wanted, and an empty one is none.
    lines: VecDeque<String>,
    /// When the newest line must have begun; `None` once it has.
    late_at: Option<Instant>,
    /// When all sound so far has been heard.
    heard_at: Instant,
}

impl Worker {
    fn say(&mut self, line: &str, mood: Mood) -> bool {
        let mut payload = vec![mood.byte()];
        payload.extend_from_slice(line.as_bytes());
        self.lines.push_back(line.to_owned());
        self.late_at = (!line.is_empty()).then(|| Instant::now() + LATE);
        proto::write_raw(&mut self.to, wire::SAY, &payload).is_ok()
    }

    /// The line still to be begun, if any.
    fn unheard(&self) -> Option<&String> {
        let last = self.lines.back().filter(|_| self.late_at.is_some());
        last.filter(|l| !l.is_empty())
    }
}

struct Host {
    platform: Arc<Platform>,
    files: Files,
    seen: Verified,
    quiet: Quiet,
    worker: Option<Worker>,
    /// It failed or was too slow for this PC, so it isn't tried again until Cay starts anew.
    given_up: bool,
    gaming: bool,
    rest_at: Option<Instant>,
}

impl Host {
    fn new(platform: Arc<Platform>, files: Files, quiet: Quiet) -> Host {
        Host {
            platform,
            files,
            seen: Verified::default(),
            quiet,
            worker: None,
            given_up: false,
            gaming: false,
            rest_at: None,
        }
    }

    fn run(mut self, asks: &Receiver<Ask>) {
        loop {
            let worker = self.worker.as_ref();
            let frames = worker.map_or_else(never, |w| w.frames.clone());
            let late = worker.and_then(|w| w.late_at);
            let due = [late, self.rest_at].into_iter().flatten().min();
            let timer = due.map_or_else(never, |at| {
                after(at.saturating_duration_since(Instant::now()))
            });
            select! {
                recv(asks) -> ask => match ask {
                    Ok(ask) => self.on_ask(ask),
                    Err(_) => return,
                },
                recv(frames) -> frame => match frame {
                    Ok(frame) => self.on_frame(&frame),
                    Err(_) => self.give_up(),
                },
                recv(timer) -> _ => self.on_time(Instant::now()),
            }
        }
    }

    fn on_ask(&mut self, ask: Ask) {
        match ask {
            Ask::Wake => {
                self.rest_at = None;
                self.start();
            }
            Ask::Rest => self.rest_at = self.worker.as_ref().map(|_| Instant::now() + REST),
            Ask::Game(on) => {
                self.gaming = on;
                if on {
                    self.worker = None;
                }
            }
            Ask::Say(line, mood) => {
                self.platform.audio.hush();
                self.start();
                match self.worker.as_mut().map(|w| w.say(&line, mood)) {
                    Some(true) => {}
                    Some(false) => self.give_up(),
                    None => by_the_pc(&self.platform, &self.quiet, &line),
                }
            }
            Ask::Hush => {
                let speaking = self.worker.as_mut().filter(|w| !w.lines.is_empty());
                if speaking.is_some_and(|w| !w.say("", Mood::Plain)) {
                    self.give_up();
                }
                // Sound that came since the user began to speak.
                self.platform.audio.hush();
                self.quiet.set(Instant::now() + DIES_AWAY);
            }
        }
    }

    /// Starts the worker unless it runs, or shouldn't.
    fn start(&mut self) {
        if self.worker.is_some() || self.given_up || self.gaming {
            return;
        }
        let Files {
            layout,
            manifest,
            exe,
        } = &self.files;
        let crypto = &*self.platform.crypto;
        let line = Installed::voice_line(layout, manifest, crypto, &mut self.seen, exe);
        let Some((mut line, pipes)) = line.zip(WorkerPipes::new().ok()) else {
            return;
        };
        line.stdin = Some(pipe_handle(&pipes.child_in));
        line.stdout = Some(pipe_handle(&pipes.child_out));
        let Ok(process) = self.platform.processes.launch(&line) else {
            return;
        };
        // The worker's own ends close here, so that its exit reads as an end of file.
        let WorkerPipes {
            to_child,
            mut from_child,
            ..
        } = pipes;
        let (tx, frames) = unbounded();
        let reads = move || {
            while let Ok(Some(raw)) = proto::read_raw(&mut from_child) {
                if tx.send(raw).is_err() {
                    break;
                }
            }
        };
        let reader = thread::Builder::new().name("voice-reader".into());
        if reader.spawn(reads).is_ok() {
            self.worker = Some(Worker {
                _process: Some(process),
                to: Box::new(to_child),
                frames,
                ready: false,
                lines: VecDeque::new(),
                late_at: None,
                heard_at: Instant::now(),
            });
        }
    }

    fn on_frame(&mut self, frame: &RawFrame) {
        let Some(w) = &mut self.worker else { return };
        let now = Instant::now();
        match frame.ty {
            wire::READY => {
                w.ready = true;
                w.late_at = w.late_at.map(|_| now + LATE);
            }
            // Sound of a line before the newest is no longer wanted.
            wire::SOUND if w.lines.len() == 1 && !w.lines[0].is_empty() => {
                let (samples, _) = frame.payload.as_chunks::<2>();
                let sound: Vec<i16> = samples.iter().map(|b| i16::from_le_bytes(*b)).collect();
                let long = Duration::from_secs_f64(sound.len() as f64 / f64::from(wire::RATE));
                w.late_at = None;
                w.heard_at = w.heard_at.max(now) + long;
                self.quiet.set(w.heard_at + BETWEEN);
                self.platform.audio.play(sound, wire::RATE);
            }
            wire::SAID => {
                let newest = w.lines.len() == 1;
                let line = w.lines.pop_front().filter(|l| newest && !l.is_empty());
                if let Some(line) = line {
                    // It had nothing to say of it, which the PC's own voice may.
                    if w.late_at.take().is_some() {
                        by_the_pc(&self.platform, &self.quiet, &line);
                    } else {
                        self.quiet.set(w.heard_at + DIES_AWAY);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_time(&mut self, now: Instant) {
        if self.rest_at.is_some_and(|at| now >= at) {
            (self.worker, self.rest_at) = (None, None);
        }
        let late = |w: &&mut Worker| w.late_at.is_some_and(|at| now >= at);
        let Some(w) = self.worker.as_mut().filter(late) else {
            return;
        };
        if w.ready {
            return self.give_up();
        }
        // It may load yet, for the next line.
        if let Some(line) = w.unheard().cloned() {
            w.say("", Mood::Plain);
            by_the_pc(&self.platform, &self.quiet, &line);
        }
    }

    /// Ends the worker for good, and has the PC's own voice say what it had not begun.
    fn give_up(&mut self) {
        self.given_up = true;
        let Some(w) = self.worker.take() else { return };
        if let Some(line) = w.unheard() {
            by_the_pc(&self.platform, &self.quiet, line);
        }
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::fakes;

    use super::*;

    /// What was written to the worker, as its lines.
    #[derive(Clone, Default)]
    struct Pipe(Arc<Mutex<Vec<u8>>>);

    impl Write for Pipe {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Pipe {
        fn lines(&self) -> Vec<(u8, String)> {
            let bytes = self.0.lock().unwrap().clone();
            let mut rest = &bytes[..];
            let next = || proto::read_raw(&mut rest).unwrap();
            let line = |f: RawFrame| {
                assert_eq!(f.ty, wire::SAY);
                (
                    f.payload[0],
                    String::from_utf8(f.payload[1..].to_vec()).unwrap(),
                )
            };
            std::iter::from_fn(next).map(line).collect()
        }
    }

    fn host() -> (Host, fakes::Fakes, Pipe) {
        let (platform, f) = fakes::platform();
        let files = Files {
            layout: Layout {
                root: "no such folder".into(),
            },
            manifest: Manifest::shipped(),
            exe: PathBuf::new(),
        };
        let mut h = Host::new(Arc::new(platform), files, Quiet::default());
        let pipe = Pipe::default();
        h.worker = Some(Worker {
            _process: None,
            to: Box::new(pipe.clone()),
            frames: never(),
            ready: true,
            lines: VecDeque::new(),
            late_at: None,
            heard_at: Instant::now(),
        });
        (h, f, pipe)
    }

    fn say(h: &mut Host, line: &str) {
        h.on_ask(Ask::Say(line.into(), Mood::Happy));
    }

    fn frame(h: &mut Host, ty: u8, samples: usize) {
        let payload = vec![0; samples * 2];
        h.on_frame(&RawFrame { ty, payload });
    }

    /// What was played or said, in order.
    fn aloud(f: &fakes::Fakes) -> Vec<String> {
        let calls = f.audio.log.calls().into_iter();
        let aloud = |c: &String| c.starts_with("play") || c.starts_with("speak");
        calls.filter(aloud).collect()
    }

    #[test]
    fn a_line_goes_to_the_worker_and_its_sound_is_played() {
        let (mut h, f, pipe) = host();
        say(&mut h, "Done!");
        assert_eq!(pipe.lines(), [(wire::HAPPY, "Done!".into())]);
        frame(&mut h, wire::SOUND, 48_000);
        frame(&mut h, wire::SAID, 0);
        assert_eq!(aloud(&f), ["play(48000 samples, 24000)"]);
        // Two seconds of sound, and one for the room.
        let left = h.quiet.at().unwrap() - Instant::now();
        assert!((2500..=3000).contains(&left.as_millis()), "{left:?}");
        assert!(h.worker.unwrap().lines.is_empty());
    }

    #[test]
    fn sound_of_a_line_that_was_ended_is_never_played() {
        let (mut h, f, pipe) = host();
        say(&mut h, "one");
        h.on_ask(Ask::Hush);
        frame(&mut h, wire::SOUND, 10);
        frame(&mut h, wire::SAID, 0);
        frame(&mut h, wire::SAID, 0);
        assert!(aloud(&f).is_empty());
        say(&mut h, "two");
        say(&mut h, "three");
        frame(&mut h, wire::SOUND, 10);
        frame(&mut h, wire::SAID, 0);
        assert!(aloud(&f).is_empty());
        frame(&mut h, wire::SOUND, 20);
        assert_eq!(aloud(&f), ["play(20 samples, 24000)"]);
        let lines: Vec<_> = pipe.lines().into_iter().map(|l| l.1).collect();
        assert_eq!(lines, ["one", "", "two", "three"]);
    }

    #[test]
    fn the_pcs_own_voice_says_what_the_worker_does_not() {
        // It ended before the line began.
        let (mut h, f, _) = host();
        say(&mut h, "one");
        h.give_up();
        say(&mut h, "two");
        assert_eq!(aloud(&f), ["speak(one)", "speak(two)"]);

        // It is too slow for this PC.
        let (mut h, f, _) = host();
        say(&mut h, "one");
        h.on_time(Instant::now());
        assert!(aloud(&f).is_empty());
        h.on_time(Instant::now() + LATE);
        assert_eq!(aloud(&f), ["speak(one)"]);
        assert!(h.given_up);

        // It has yet to load, and may for the next line.
        let (mut h, f, _) = host();
        h.worker.as_mut().unwrap().ready = false;
        say(&mut h, "one");
        h.on_time(Instant::now() + LATE);
        assert_eq!(aloud(&f), ["speak(one)"]);
        assert!(!h.given_up && h.worker.is_some());

        // There was a word in it that it could not say.
        let (mut h, f, _) = host();
        say(&mut h, "::");
        frame(&mut h, wire::SAID, 0);
        assert_eq!(aloud(&f), ["speak(::)"]);
    }

    #[test]
    fn the_worker_ends_for_a_game_and_a_while_after_a_session() {
        let (mut h, f, _) = host();
        h.on_ask(Ask::Game(true));
        assert!(h.worker.is_none());
        say(&mut h, "one");
        assert_eq!(aloud(&f), ["speak(one)"]);

        let (mut h, ..) = host();
        h.on_ask(Ask::Rest);
        h.on_time(Instant::now());
        assert!(h.worker.is_some());
        h.on_time(Instant::now() + REST);
        assert!(h.worker.is_none() && h.rest_at.is_none());

        let (mut h, ..) = host();
        h.on_ask(Ask::Rest);
        h.on_ask(Ask::Wake);
        assert_eq!(h.rest_at, None);
    }

    /// The real worker behind a fake loudspeaker. `CAY_VOICE_DATA` is a data folder with the voice's files
    /// and `CAY_VOICE_STT` the worker.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs the voice's files and the variables above"]
    fn the_real_worker_speaks_stops_and_ends() {
        let var = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
        let (mut platform, f) = fakes::platform();
        platform.processes = Box::new(cay_platform_windows::WinProcesses);
        platform.crypto = Box::new(cay_platform_windows::WinCrypto);
        let files = Files {
            layout: Layout {
                root: var("CAY_VOICE_DATA"),
            },
            manifest: Manifest::shipped(),
            exe: var("CAY_VOICE_STT"),
        };
        let voice = Voice::new(Arc::new(platform), Some(files));
        let wait = |what: &str, done: &dyn Fn(&[String]) -> bool| {
            let start = Instant::now();
            while !done(&aloud(&f)) {
                assert!(start.elapsed() < Duration::from_secs(20), "{what}");
                thread::sleep(Duration::from_millis(5));
            }
            println!("{what}: {} ms", start.elapsed().as_millis());
        };
        voice.wake();
        voice.say("Done. The episode is playing.", Mood::Happy);
        wait("the first line, with the start", &|c| !c.is_empty());
        let room = || voice.quiet_at().unwrap() - Instant::now();
        thread::sleep(Duration::from_secs(3));
        let before = aloud(&f).len();
        voice.say("Ho gaya! Message bhej diya.", Mood::Happy);
        wait("a line", &|c| c.len() > before);
        assert!(room() > Duration::from_secs(1));
        voice.hush();
        assert!(room() <= DIES_AWAY);
        thread::sleep(Duration::from_millis(100));
        let stopped = aloud(&f).len();
        thread::sleep(Duration::from_secs(3));
        let calls = aloud(&f);
        assert_eq!(
            calls.len(),
            stopped,
            "nothing more of a line that was ended"
        );
        assert!(calls.iter().all(|c| c.starts_with("play")), "{calls:?}");
        voice.game(true);
        voice.say("In a game.", Mood::Plain);
        wait("a line in a game", &|c| {
            c.last().unwrap() == "speak(In a game.)"
        });
    }
}
