//! The relay. Frames pass unchanged between Chrome and `cay.exe`; only their length is read, so a
//! bug here cannot act on a page.

use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use cay_platform::{BRIDGE_PIPE, FrameError, Ipc, read_frame, write_frame};

/// Told to the extension when a message cannot reach `cay.exe`. It has id 0 because the relay
/// never reads a message's own id.
pub const CAY_DOWN: &[u8] = br#"{"v":1,"id":0,"t":"error","code":"cay_down","msg_len":0}"#;

/// The wait before reconnect attempt `n`: 1, 2, 4, 8, 16, then 30 s.
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64.checked_shl(attempt).unwrap_or(30).min(30))
}

/// State the two directions share. One lock, so a connection never appears between a message's
/// check and its forwarding, and the replayed hello always comes first on a new connection.
struct Link<W> {
    state: Mutex<State>,
    wake: Condvar,
    chrome: Mutex<W>,
}

#[derive(Default)]
struct State {
    /// The extension's first frame, which is its `hello`. `cay.exe` admits nothing before a hello,
    /// so it is sent again on each new connection.
    hello: Option<Vec<u8>>,
    to_cay: Option<Box<dyn Write + Send>>,
    /// Chrome closed the port; the reconnect loop ends.
    done: bool,
}

impl<W> Link<W> {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<W: Write> Link<W> {
    fn tell_chrome(&self, frame: &[u8]) -> Result<(), FrameError> {
        let mut chrome = self.chrome.lock().unwrap_or_else(PoisonError::into_inner);
        write_frame(&mut *chrome, frame)
    }
}

/// Relays until Chrome closes stdin (`Ok`) or sends a frame that must be refused (`Err`). Either
/// ends the process, which ends the connection.
pub fn run<W: Write + Send + 'static>(
    ipc: Arc<dyn Ipc>,
    mut chrome_in: impl Read,
    chrome_out: W,
) -> Result<(), FrameError> {
    let link = Arc::new(Link {
        state: Mutex::default(),
        wake: Condvar::new(),
        chrome: Mutex::new(chrome_out),
    });
    let other = Arc::clone(&link);
    thread::spawn(move || from_cay(&*ipc, &other));
    let end = loop {
        match read_frame(&mut chrome_in) {
            Ok(Some(frame)) => {
                if !forward(&link, frame) && link.tell_chrome(CAY_DOWN).is_err() {
                    break Ok(());
                }
            }
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    let mut state = link.state();
    state.done = true;
    state.to_cay = None;
    link.wake.notify_all();
    end
}

/// Sends a frame to `cay.exe`; `false` if it could not. A failed write drops the connection, which
/// wakes the reader to reconnect.
fn forward<W>(link: &Link<W>, frame: Vec<u8>) -> bool {
    let mut state = link.state();
    let sent = match state.to_cay.as_mut() {
        Some(w) => write_frame(w, &frame).is_ok(),
        None => false,
    };
    if !sent {
        state.to_cay = None;
    }
    if state.hello.is_none() {
        state.hello = Some(frame);
    }
    sent
}

/// Keeps a connection to `cay.exe` and copies its frames to Chrome.
fn from_cay<W: Write>(ipc: &dyn Ipc, link: &Link<W>) {
    let mut attempt = 0;
    loop {
        if let Ok(conn) = ipc.connect(BRIDGE_PIPE) {
            attempt = 0;
            let mut reader = conn.reader;
            let mut writer = conn.writer;
            {
                let mut state = link.state();
                if state.done {
                    return;
                }
                let replayed = match &state.hello {
                    Some(hello) => write_frame(&mut writer, hello).is_ok(),
                    None => true,
                };
                if replayed {
                    state.to_cay = Some(writer);
                }
            }
            // A frame `cay.exe` should never send, like one over the limit, is a lost connection.
            while let Ok(Some(frame)) = read_frame(&mut reader) {
                if link.tell_chrome(&frame).is_err() {
                    return;
                }
            }
            link.state().to_cay = None;
            if link.tell_chrome(CAY_DOWN).is_err() {
                return;
            }
        }
        let state = link.state();
        if state.done {
            return;
        }
        let wait = backoff(attempt);
        attempt = attempt.saturating_add(1);
        let (state, _) = link
            .wake
            .wait_timeout_while(state, wait, |s| !s.done)
            .unwrap_or_else(PoisonError::into_inner);
        if state.done {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::mpsc;

    use cay_platform::fakes::FakeIpc;
    use cay_platform::{Acl, Listener, MAX_FRAME};

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    /// Chrome's end of stdin: a pipe a test can write to and close.
    struct ChromeIn(mpsc::Receiver<Vec<u8>>, Vec<u8>);

    impl Read for ChromeIn {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.1.is_empty() {
                match self.0.recv() {
                    Ok(b) => self.1 = b,
                    Err(_) => return Ok(0),
                }
            }
            let n = out.len().min(self.1.len());
            out[..n].copy_from_slice(&self.1[..n]);
            self.1.drain(..n);
            Ok(n)
        }
    }

    /// Chrome's end of stdout: frames as they arrive.
    struct ChromeOut(mpsc::Sender<Vec<u8>>);

    impl Write for ChromeOut {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            let mut r = b;
            let frame = read_frame(&mut r).unwrap().unwrap();
            assert!(r.is_empty(), "one frame per write");
            let _ = self.0.send(frame);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct Bridge {
        to_stdin: Option<mpsc::Sender<Vec<u8>>>,
        from_stdout: mpsc::Receiver<Vec<u8>>,
        done: mpsc::Receiver<Result<(), FrameError>>,
    }

    impl Bridge {
        fn start(ipc: &FakeIpc) -> Self {
            let (to_stdin, stdin) = mpsc::channel();
            let (stdout, from_stdout) = mpsc::channel();
            let (done_tx, done) = mpsc::channel();
            let ipc: Arc<dyn Ipc> = Arc::new(ipc.clone());
            thread::spawn(move || {
                let end = run(ipc, ChromeIn(stdin, Vec::new()), ChromeOut(stdout));
                let _ = done_tx.send(end);
            });
            Self {
                to_stdin: Some(to_stdin),
                from_stdout,
                done,
            }
        }

        fn send(&self, payload: &[u8]) {
            let mut bytes = Vec::new();
            write_frame(&mut bytes, payload).unwrap();
            self.to_stdin.as_ref().unwrap().send(bytes).unwrap();
        }

        fn next(&self) -> Vec<u8> {
            self.from_stdout.recv_timeout(WAIT).unwrap()
        }
    }

    fn listen(ipc: &FakeIpc) -> Listener {
        ipc.listen(BRIDGE_PIPE, Acl::CurrentUser).unwrap()
    }

    fn take(l: &Listener) -> cay_platform::Conn {
        l.incoming.recv_timeout(WAIT).unwrap()
    }

    #[test]
    fn the_backoff_doubles_to_thirty_seconds_and_stays() {
        let got: Vec<u64> = (0..8).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(got, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(backoff(u32::MAX).as_secs(), 30);
    }

    #[test]
    fn frames_pass_unchanged_both_ways() {
        let ipc = FakeIpc::default();
        let l = listen(&ipc);
        let b = Bridge::start(&ipc);
        let mut cay = take(&l);
        // Not JSON, on purpose: the relay never looks inside.
        b.send(b"\xffhello");
        assert_eq!(
            read_frame(&mut cay.reader).unwrap().unwrap(),
            b"\xffhello".to_vec()
        );
        write_frame(&mut cay.writer, b"{\"t\":\"page.read\"}").unwrap();
        assert_eq!(b.next(), b"{\"t\":\"page.read\"}".to_vec());
    }

    #[test]
    fn it_exits_cleanly_when_chrome_closes_stdin() {
        let ipc = FakeIpc::default();
        let _l = listen(&ipc);
        let mut b = Bridge::start(&ipc);
        b.to_stdin.take();
        assert_eq!(b.done.recv_timeout(WAIT).unwrap(), Ok(()));
    }

    #[test]
    fn it_exits_with_an_error_on_an_oversized_or_empty_frame_from_chrome() {
        let cases = [
            (
                (MAX_FRAME as u32 + 1).to_le_bytes(),
                FrameError::TooLarge { len: MAX_FRAME + 1 },
            ),
            (0u32.to_le_bytes(), FrameError::Empty),
        ];
        for (bytes, want) in cases {
            let ipc = FakeIpc::default();
            let b = Bridge::start(&ipc);
            b.to_stdin.as_ref().unwrap().send(bytes.to_vec()).unwrap();
            assert_eq!(b.done.recv_timeout(WAIT).unwrap(), Err(want));
        }
    }

    #[test]
    fn with_cay_down_a_message_gets_cay_down_and_the_stream_stays_open() {
        let ipc = FakeIpc::default();
        let b = Bridge::start(&ipc);
        b.send(b"hello");
        assert_eq!(b.next(), CAY_DOWN.to_vec());
        b.send(b"event");
        assert_eq!(b.next(), CAY_DOWN.to_vec());
        assert!(b.done.try_recv().is_err());
    }

    /// `cay.exe` admits nothing before a hello, so a connection made later must start with it.
    #[test]
    fn the_hello_sent_before_cay_started_is_the_first_frame_when_it_does() {
        let ipc = FakeIpc::default();
        let b = Bridge::start(&ipc);
        b.send(b"hello");
        assert_eq!(b.next(), CAY_DOWN.to_vec());
        b.send(b"dropped");
        assert_eq!(b.next(), CAY_DOWN.to_vec());
        let l = listen(&ipc);
        let mut cay = take(&l);
        assert_eq!(
            read_frame(&mut cay.reader).unwrap().unwrap(),
            b"hello".to_vec()
        );
        write_frame(&mut cay.writer, b"hello.ok").unwrap();
        assert_eq!(b.next(), b"hello.ok".to_vec());
        b.send(b"after");
        assert_eq!(
            read_frame(&mut cay.reader).unwrap().unwrap(),
            b"after".to_vec()
        );
    }

    #[test]
    fn losing_cay_tells_the_extension_and_a_new_connection_replays_the_hello() {
        let ipc = FakeIpc::default();
        let l = listen(&ipc);
        let b = Bridge::start(&ipc);
        let mut cay = take(&l);
        b.send(b"hello");
        assert_eq!(
            read_frame(&mut cay.reader).unwrap().unwrap(),
            b"hello".to_vec()
        );
        b.send(b"second");
        assert_eq!(
            read_frame(&mut cay.reader).unwrap().unwrap(),
            b"second".to_vec()
        );
        drop(cay);
        assert_eq!(b.next(), CAY_DOWN.to_vec());
        let mut again = take(&l);
        assert_eq!(
            read_frame(&mut again.reader).unwrap().unwrap(),
            b"hello".to_vec()
        );
    }

    #[test]
    fn a_bad_frame_from_cay_is_a_lost_connection_not_a_crash() {
        let ipc = FakeIpc::default();
        let l = listen(&ipc);
        let b = Bridge::start(&ipc);
        let mut cay = take(&l);
        cay.writer
            .write_all(&(MAX_FRAME as u32 + 1).to_le_bytes())
            .unwrap();
        assert_eq!(b.next(), CAY_DOWN.to_vec());
    }
}
