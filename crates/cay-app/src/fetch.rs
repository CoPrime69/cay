//! Downloads one pinned file: blocking, resumable, hash-checked, and only from named hosts
//! (docs/architecture.md, "Model files"). A part file becomes the file only after its whole content
//! matched the pin; a mismatch is deleted.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cay_platform::Crypto;
use ureq::Agent;
use ureq::http::Uri;

use crate::install::Pinned;

/// Where a download may start: GitHub's releases and Hugging Face.
const ORIGINS: &[&str] = &["github.com", "huggingface.co"];
/// Where GitHub sends a release's asset on to.
const GITHUB_FILES: &str = "release-assets.githubusercontent.com";
/// Hugging Face's file hosts change by region and storage, and all sit under its own short domain.
const HF_FILES_SUFFIX: &str = ".hf.co";

const MAX_REDIRECTS: usize = 5;
/// Tries for one file; a try that made progress does not count.
const MAX_TRIES: usize = 4;
const CONNECT: Duration = Duration::from_secs(20); // (est.)
const RESPONSE: Duration = Duration::from_secs(60); // (est.)
/// One request's whole body. A stalled connection ends here at the latest, and the next run resumes.
const BODY: Duration = Duration::from_secs(2 * 60 * 60); // (est.)
const CHUNK: usize = 256 * 1024;

/// Why a download stopped.
#[derive(Debug)]
pub enum FetchError {
    /// A URL or redirect outside the named hosts.
    Refused {
        host: String,
    },
    /// The host answered with an error status.
    Status {
        host: String,
        status: u16,
    },
    /// More redirects than a download needs.
    Redirects,
    /// The server sent more than the pin's size; the part file is gone.
    TooLong,
    /// The content did not match the pin; the part file is gone.
    HashMismatch,
    Net(String),
    Disk(io::Error),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::Refused { host } => write!(f, "{host} is not an allowed download host"),
            // Hugging Face answers 401 for a repository that doesn't exist.
            FetchError::Status {
                host,
                status: status @ (401 | 403 | 404),
            } => {
                write!(
                    f,
                    "{host} answered {status}: the file isn't published there"
                )
            }
            FetchError::Status { host, status } => write!(f, "{host} answered {status}"),
            FetchError::Redirects => f.write_str("too many redirects"),
            FetchError::TooLong => f.write_str("the server sent more than the pinned size"),
            FetchError::HashMismatch => {
                f.write_str("the file's SHA-256 doesn't match the pin, so it was deleted")
            }
            FetchError::Net(why) => write!(f, "network: {why}"),
            FetchError::Disk(e) => write!(f, "disk: {e}"),
        }
    }
}

impl From<io::Error> for FetchError {
    fn from(e: io::Error) -> Self {
        FetchError::Disk(e)
    }
}

/// Which hosts a client may talk to. Built only by [`Hosts::named`], so nothing a user types or a
/// server says widens it; tests add a loopback rule of their own.
#[derive(Clone, Debug)]
pub struct Hosts {
    /// Tests only: plain HTTP to 127.0.0.1.
    loopback: bool,
}

impl Hosts {
    pub fn named() -> Hosts {
        Hosts { loopback: false }
    }

    #[cfg(test)]
    pub(crate) fn local() -> Hosts {
        Hosts { loopback: true }
    }

    /// Refuses anything but HTTPS on the default port to a named host. A redirect stays with the host
    /// the download started at (`started_at`): that host again, or its own file servers.
    fn check(&self, url: &str, started_at: Option<&str>) -> Result<Uri, FetchError> {
        let refused = |host: &str| FetchError::Refused { host: host.into() };
        let uri: Uri = url.parse().map_err(|_| refused(url))?;
        let host = uri.host().unwrap_or_default().to_lowercase();
        let userinfo = uri.authority().is_some_and(|a| a.as_str().contains('@'));
        if userinfo {
            return Err(refused(&host));
        }
        if self.loopback {
            let ok = uri.scheme_str() == Some("http") && host == "127.0.0.1";
            return if ok { Ok(uri) } else { Err(refused(&host)) };
        }
        let https = uri.scheme_str() == Some("https") && uri.port_u16().is_none();
        let allowed = match started_at {
            None => ORIGINS.contains(&host.as_str()),
            Some(origin) => host == origin || serves_files_for(origin, &host),
        };
        if https && allowed {
            Ok(uri)
        } else {
            Err(refused(&host))
        }
    }
}

fn serves_files_for(origin: &str, host: &str) -> bool {
    match origin {
        "github.com" => host == GITHUB_FILES,
        "huggingface.co" => host.len() > HF_FILES_SUFFIX.len() && host.ends_with(HF_FILES_SUFFIX),
        _ => false,
    }
}

/// The blocking client: no proxy from the environment, no automatic redirects, so every hop is
/// checked, and TLS through the operating system's own store.
pub struct Client {
    agent: Agent,
    hosts: Hosts,
}

impl Client {
    pub fn new(hosts: Hosts) -> Client {
        let config = Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(None)
            .user_agent("cay-doctor")
            .timeout_connect(Some(CONNECT))
            .timeout_recv_response(Some(RESPONSE))
            .timeout_recv_body(Some(BODY));
        #[cfg(windows)]
        let config = config.tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        );
        Client {
            agent: config.build().into(),
            hosts,
        }
    }

    /// `from` bytes on, following checked redirects.
    fn open(&self, url: &str, from: u64) -> Result<ureq::http::Response<ureq::Body>, FetchError> {
        let mut at = url.to_string();
        let mut origin: Option<String> = None;
        for _ in 0..=MAX_REDIRECTS {
            let uri = self.hosts.check(&at, origin.as_deref())?;
            let mut req = self.agent.get(&at);
            if from > 0 {
                req = req.header("Range", format!("bytes={from}-"));
            }
            let resp = req.call().map_err(|e| FetchError::Net(e.to_string()))?;
            let status = resp.status().as_u16();
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Ok(resp);
            }
            let next = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or(FetchError::Redirects)?;
            at = join(&uri, next);
            origin.get_or_insert_with(|| uri.host().unwrap_or_default().to_lowercase());
        }
        Err(FetchError::Redirects)
    }
}

/// A `Location` may be relative to the host that sent it, or name another host with no scheme.
fn join(base: &Uri, location: &str) -> String {
    let scheme = base.scheme_str().unwrap_or("https");
    if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        let authority = base.authority().map_or("", |a| a.as_str());
        format!("{scheme}://{authority}{location}")
    } else {
        location.to_string()
    }
}

fn host_of(url: &str) -> String {
    url.parse::<Uri>()
        .ok()
        .and_then(|u| u.host().map(String::from))
        .unwrap_or_default()
}

/// Whether a file on disk matches its pin.
pub fn matches(crypto: &dyn Crypto, path: &Path, pin: &Pinned) -> io::Result<bool> {
    if fs::metadata(path)?.len() != pin.size {
        return Ok(false);
    }
    let mut f = File::open(path)?;
    let hash = crypto.sha256(&mut f).map_err(io::Error::other)?;
    Ok(hex(&hash) == pin.sha256)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// Bytes of a file's part already on disk.
pub fn have(dest: &Path) -> u64 {
    fs::metadata(part_of(dest)).map_or(0, |m| m.len())
}

/// Brings `dest` to the pinned content. A whole file is checked and kept; a part file resumes;
/// `progress` hears the bytes on disk so far.
pub fn fetch(
    client: &Client,
    crypto: &dyn Crypto,
    pin: &Pinned,
    dest: &Path,
    progress: &mut dyn FnMut(u64),
) -> Result<(), FetchError> {
    if dest.exists() {
        if matches(crypto, dest, pin)? {
            return Ok(());
        }
        fs::remove_file(dest)?;
    }
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir)?;
    }
    let part = part_of(dest);
    if have(dest) > pin.size {
        fs::remove_file(&part)?;
    }
    let mut tries = 0;
    loop {
        let before = have(dest);
        if before == pin.size {
            break;
        }
        let failure = match pull(client, pin, &part, before, progress) {
            Ok(()) if have(dest) == pin.size => break,
            // An answer that ended well but short is a try like any other, or it could go on for ever.
            Ok(()) => FetchError::Net("the server ended the file early".into()),
            Err(e @ FetchError::TooLong) => {
                fs::remove_file(&part)?;
                return Err(e);
            }
            // Neither the server's answer nor a full disk changes by asking again, and the part file
            // stays for the next run.
            Err(
                e @ (FetchError::Refused { .. } | FetchError::Status { .. } | FetchError::Disk(_)),
            ) => return Err(e),
            Err(e) => e,
        };
        tries = if have(dest) > before { 1 } else { tries + 1 };
        if tries >= MAX_TRIES {
            return Err(failure);
        }
    }
    if !matches(crypto, &part, pin)? {
        fs::remove_file(&part)?;
        return Err(FetchError::HashMismatch);
    }
    fs::rename(&part, dest)?;
    Ok(())
}

/// One request: appends to the part file up to the pinned size.
fn pull(
    client: &Client,
    pin: &Pinned,
    part: &Path,
    from: u64,
    progress: &mut dyn FnMut(u64),
) -> Result<(), FetchError> {
    let resp = client.open(&pin.url, from)?;
    let status = resp.status().as_u16();
    let start = match status {
        200 => 0,
        206 => content_range_start(&resp).unwrap_or(u64::MAX),
        // The range starts past the end, so what is on disk is not this file's start.
        416 => {
            fs::remove_file(part)?;
            return Err(FetchError::Net("the server refused the resume".into()));
        }
        _ => {
            return Err(FetchError::Status {
                host: host_of(&pin.url),
                status,
            });
        }
    };
    if start > from {
        return Err(FetchError::Net(
            "the server resumed at the wrong place".into(),
        ));
    }
    // Kept as it is: `set_len` below cuts it to where this response starts.
    let mut out = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(part)?;
    out.set_len(start)?;
    out.seek(SeekFrom::Start(start))?;
    let mut at = start;
    let mut body = resp.into_body().into_reader();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) => return Err(FetchError::Net(e.to_string())),
        };
        at += n as u64;
        if at > pin.size {
            return Err(FetchError::TooLong);
        }
        out.write_all(&buf[..n])?;
        progress(at);
    }
}

fn content_range_start(resp: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    let v = resp.headers().get("content-range")?.to_str().ok()?;
    let range = v.strip_prefix("bytes ")?;
    range.split('-').next()?.parse().ok()
}

#[cfg(test)]
pub(crate) mod testserver {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::thread;

    /// One way the server treats a request, by order of arrival; the last one repeats.
    #[derive(Clone, Debug)]
    pub enum Serve {
        /// Honour `Range`.
        Honest,
        /// Send this many bytes of the rest, then drop the connection.
        CutAfter(usize),
        /// Ignore `Range` and send the whole file with a 200.
        IgnoreRange,
        Status(u16),
        RedirectTo(String),
    }

    /// `(path, range header)` of each request, in order.
    pub type Log = Arc<Mutex<Vec<(String, Option<String>)>>>;

    /// A little HTTP/1.1 server for one file's bytes on 127.0.0.1.
    pub struct Server {
        pub port: u16,
        pub requests: Log,
    }

    pub fn serve(blob: Vec<u8>, script: Vec<Serve>) -> Server {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let Ok(stream) = stream else { return };
                let way = script[n.min(script.len() - 1)].clone();
                answer(stream, &blob, &way, &log);
            }
        });
        Server { port, requests }
    }

    fn answer(stream: TcpStream, blob: &[u8], way: &Serve, log: &Log) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let path = first.split(' ').nth(1).unwrap_or_default().to_string();
        let mut range = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let l = line.trim();
            if l.is_empty() {
                break;
            }
            if let Some(v) = l.to_lowercase().strip_prefix("range: bytes=") {
                range = v.strip_suffix('-').and_then(|v| v.parse::<usize>().ok());
            }
        }
        log.lock()
            .unwrap()
            .push((path, range.map(|r| format!("bytes={r}-"))));
        let mut s = stream;
        let close = "Connection: close\r\n";
        match way {
            Serve::Status(code) => {
                let _ = write!(s, "HTTP/1.1 {code} X\r\nContent-Length: 0\r\n{close}\r\n");
            }
            Serve::RedirectTo(to) => {
                let _ = write!(
                    s,
                    "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n{close}\r\n"
                );
            }
            Serve::IgnoreRange => {
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{close}\r\n",
                    blob.len()
                );
                let _ = s.write_all(blob);
            }
            Serve::Honest | Serve::CutAfter(_) => {
                let from = range.unwrap_or(0);
                let rest = &blob[from..];
                let head = match range {
                    Some(_) => format!(
                        "HTTP/1.1 206 Partial\r\nContent-Range: bytes {from}-{}/{}\r\n",
                        blob.len() - 1,
                        blob.len()
                    ),
                    None => "HTTP/1.1 200 OK\r\n".to_string(),
                };
                let _ = write!(s, "{head}Content-Length: {}\r\n{close}\r\n", rest.len());
                let send = match way {
                    Serve::CutAfter(n) => &rest[..(*n).min(rest.len())],
                    _ => rest,
                };
                let _ = s.write_all(send);
            }
        }
        let _ = s.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::time::Duration;

    use cay_platform::fakes;

    use super::testserver::{Serve, serve};
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("cay-fetch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn blob() -> Vec<u8> {
        (0..100_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn crypto() -> fakes::FakeCrypto {
        fakes::platform().1.crypto
    }

    fn pin(port: u16, bytes: &[u8]) -> Pinned {
        let hash = crypto().sha256(&mut &bytes[..]).unwrap();
        Pinned {
            file: "m.gguf".into(),
            url: format!("http://127.0.0.1:{port}/m.gguf"),
            sha256: hex(&hash),
            size: bytes.len() as u64,
        }
    }

    fn get(_port: u16, p: &Pinned, dest: &Path) -> Result<(), FetchError> {
        let client = Client::new(Hosts::local());
        fetch(&client, &crypto(), p, dest, &mut |_| ())
    }

    #[test]
    fn a_whole_download_lands_under_its_name_with_no_part_left() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Honest]);
        let dest = temp("whole").join("m.gguf");
        get(s.port, &pin(s.port, &b), &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b);
        assert!(!part_of(&dest).exists());
    }

    #[test]
    fn a_cut_connection_resumes_from_where_it_stopped() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::CutAfter(30_000), Serve::Honest]);
        let dest = temp("resume").join("m.gguf");
        get(s.port, &pin(s.port, &b), &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b);
        let reqs = s.requests.lock().unwrap();
        assert_eq!(reqs[0].1, None);
        assert_eq!(reqs[1].1.as_deref(), Some("bytes=30000-"));
    }

    #[test]
    fn a_part_file_from_an_earlier_run_is_resumed_not_refetched() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Honest]);
        let dest = temp("earlier").join("m.gguf");
        fs::write(part_of(&dest), &b[..12_345]).unwrap();
        get(s.port, &pin(s.port, &b), &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b);
        assert_eq!(
            s.requests.lock().unwrap()[0].1.as_deref(),
            Some("bytes=12345-")
        );
    }

    #[test]
    fn a_server_that_ignores_the_range_starts_the_file_over() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::IgnoreRange]);
        let dest = temp("ignore").join("m.gguf");
        fs::write(part_of(&dest), &b[..500]).unwrap();
        get(s.port, &pin(s.port, &b), &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b);
    }

    #[test]
    fn a_wrong_hash_is_deleted_and_never_takes_the_name() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Honest]);
        let dest = temp("hash").join("m.gguf");
        let mut p = pin(s.port, &b);
        p.sha256 = "00".repeat(32);
        assert!(matches!(
            get(s.port, &p, &dest),
            Err(FetchError::HashMismatch)
        ));
        assert!(!dest.exists());
        assert!(!part_of(&dest).exists());
    }

    #[test]
    fn a_tampered_part_file_fails_the_hash_after_the_resume() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Honest]);
        let dest = temp("tamper").join("m.gguf");
        fs::write(part_of(&dest), vec![0xAAu8; 40_000]).unwrap();
        assert!(matches!(
            get(s.port, &pin(s.port, &b), &dest),
            Err(FetchError::HashMismatch)
        ));
        assert!(!dest.exists());
    }

    #[test]
    fn more_bytes_than_the_pin_stop_the_download() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Honest]);
        let dest = temp("long").join("m.gguf");
        let mut p = pin(s.port, &b);
        p.size = 1_000;
        assert!(matches!(get(s.port, &p, &dest), Err(FetchError::TooLong)));
        assert!(!dest.exists());
        assert!(!part_of(&dest).exists());
    }

    #[test]
    fn a_good_file_already_there_makes_no_request() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Status(500)]);
        let dest = temp("have").join("m.gguf");
        fs::write(&dest, &b).unwrap();
        get(s.port, &pin(s.port, &b), &dest).unwrap();
        assert!(s.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn a_bad_file_already_there_is_replaced() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Honest]);
        let dest = temp("bad").join("m.gguf");
        fs::write(&dest, vec![1u8; b.len()]).unwrap();
        get(s.port, &pin(s.port, &b), &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b);
    }

    #[test]
    fn a_missing_file_says_it_is_not_published() {
        let b = blob();
        for status in [401, 404] {
            let s = serve(b.clone(), vec![Serve::Status(status)]);
            let dest = temp("missing").join("m.gguf");
            let e = get(s.port, &pin(s.port, &b), &dest).unwrap_err();
            assert!(e.to_string().contains("isn't published"), "{e}");
        }
    }

    #[test]
    fn a_relative_redirect_is_followed() {
        let b = blob();
        let s = serve(
            b.clone(),
            vec![Serve::RedirectTo("/cdn/m.gguf".into()), Serve::Honest],
        );
        let dest = temp("relative").join("m.gguf");
        get(s.port, &pin(s.port, &b), &dest).unwrap();
        assert_eq!(s.requests.lock().unwrap()[1].0, "/cdn/m.gguf");
    }

    #[test]
    fn a_redirect_off_the_allowed_hosts_is_refused_before_any_request() {
        let b = blob();
        let s = serve(
            b.clone(),
            vec![Serve::RedirectTo("http://127.0.0.2:9/evil".into())],
        );
        let dest = temp("evil").join("m.gguf");
        assert!(matches!(
            get(s.port, &pin(s.port, &b), &dest),
            Err(FetchError::Refused { .. })
        ));
        assert_eq!(s.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_redirect_loop_ends() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::RedirectTo("/again".into())]);
        let dest = temp("loop").join("m.gguf");
        assert!(matches!(
            get(s.port, &pin(s.port, &b), &dest),
            Err(FetchError::Redirects)
        ));
    }

    #[test]
    fn an_answer_that_ends_early_every_time_stops_after_its_tries() {
        let b = blob();
        // A 200 with an empty body, which reads as a clean end of the file.
        let s = serve(b.clone(), vec![Serve::Status(200)]);
        let dest = temp("empty").join("m.gguf");
        let p = pin(s.port, &b);
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(get(0, &p, &dest).map_err(|e| e.to_string()));
        });
        let result = ended
            .recv_timeout(Duration::from_secs(20))
            .expect("it ended");
        assert!(result.unwrap_err().contains("early"));
        assert_eq!(s.requests.lock().unwrap().len(), MAX_TRIES);
    }

    #[test]
    fn a_disk_that_refuses_the_file_is_not_asked_of_the_server_again() {
        let b = blob();
        let s = serve(b.clone(), vec![Serve::Honest]);
        let dest = temp("disk").join("m.gguf");
        // A folder where the part file goes: every write fails, as on a full disk.
        fs::create_dir_all(part_of(&dest)).unwrap();
        assert!(matches!(
            get(s.port, &pin(s.port, &b), &dest),
            Err(FetchError::Disk(_))
        ));
        assert_eq!(s.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_redirect_with_no_scheme_is_checked_as_the_host_it_names() {
        let b = blob();
        let s = serve(
            b.clone(),
            vec![Serve::RedirectTo("//127.0.0.2:9/evil".into())],
        );
        let dest = temp("noscheme").join("m.gguf");
        assert!(matches!(
            get(s.port, &pin(s.port, &b), &dest),
            Err(FetchError::Refused { .. })
        ));
        assert_eq!(s.requests.lock().unwrap().len(), 1);
    }

    fn started(url: &str) -> bool {
        Hosts::named().check(url, None).is_ok()
    }

    fn from_github(url: &str) -> bool {
        Hosts::named().check(url, Some("github.com")).is_ok()
    }

    fn from_hf(url: &str) -> bool {
        Hosts::named().check(url, Some("huggingface.co")).is_ok()
    }

    #[test]
    fn only_https_to_a_named_host_may_start_a_download() {
        assert!(started("https://github.com/ggml-org/llama.cpp/x.zip"));
        assert!(started("https://huggingface.co/cay-ai/models/x"));
        for bad in [
            "http://github.com/x",
            "https://github.com:8443/x",
            "https://user@github.com/x",
            "https://github.com.evil.example/x",
            "https://evil.example/github.com",
            "https://127.0.0.1/x",
            "ftp://github.com/x",
            // A file host is reached only through a named host's redirect.
            "https://release-assets.githubusercontent.com/x",
            "https://us.aws.cdn.hf.co/x",
        ] {
            assert!(!started(bad), "{bad}");
        }
    }

    #[test]
    fn a_redirect_may_reach_only_the_starting_hosts_own_file_servers() {
        assert!(from_github(
            "https://release-assets.githubusercontent.com/x"
        ));
        assert!(from_github("https://github.com/other/path"));
        assert!(from_hf("https://huggingface.co/api/resolve-cache/x"));
        assert!(from_hf("https://us.aws.cdn.hf.co/xet-bridge-us/x"));
        assert!(from_hf("https://cas-bridge.xethub.hf.co/x"));
        for bad in [
            "https://evil.example/x",
            "https://hf.co/x",
            "https://hf.co.evil.example/x",
            "https://evil-hf.co/x",
            "https://evilhf.co/x",
            "https://.hf.co/x",
            "https://evil.example#.hf.co/x",
            "https://evil.example?.hf.co/x",
            "https://evil.example%2f.hf.co/x",
            "https://evil.example\\.hf.co/x",
            "https://a.hf.co@evil.example/x",
            "https://evil.example@a.hf.co/x",
            "https://a.hf.co:8443/x",
            "http://us.aws.cdn.hf.co/x",
            "https://github.com/x",
            "https://release-assets.githubusercontent.com/x",
        ] {
            assert!(!from_hf(bad), "{bad}");
        }
        for bad in [
            "https://raw.githubusercontent.com/x",
            "https://objects.githubusercontent.com/x",
            "https://github.com.evil.example/x",
            "https://us.aws.cdn.hf.co/x",
            "https://huggingface.co/x",
            "http://release-assets.githubusercontent.com/x",
        ] {
            assert!(!from_github(bad), "{bad}");
        }
    }
}
