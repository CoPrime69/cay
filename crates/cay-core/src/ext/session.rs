//! The session after [`super::admit`]: the handshake's version rule, one session per profile, and
//! requests with deadlines. One reader thread per connection; a request blocks only its task's
//! worker. Page text in a reply is data: it comes back as `Text` to be labelled by its reader, and
//! a frame from a connection can only answer a request or report an event (docs/protocol.md).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cay_platform::{Conn, FrameError, Ipc, read_frame, write_frame};
use cay_skill_api::ids::{ElemId, ListVersion, ProfileId, ShortId, TabId};
use cay_skill_api::skill::{
    ElemHint, ElemState, Element, ElementList, ExtError, ExtErrorCode, ExtensionApi, PageAction,
    PageOp, ReadReq, TabInfo, TypeMode, VerifyCheck, WaitCond, estimate_tokens,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Hello, PROTOCOL, Refused, admit, parse_hello};

/// This build's version, and the oldest extension it works with.
#[derive(Clone, Copy, Debug)]
pub struct Versions {
    pub app: &'static str,
    pub min_ext: &'static str,
}

impl Versions {
    pub const THIS_BUILD: Versions = Versions {
        app: env!("CARGO_PKG_VERSION"),
        min_ext: "0.0.0",
    };
}

const WANT_EVENTS: [&str; 4] = ["page.changed", "tab.closed", "perm.granted", "perm.denied"];
const DEADLINE: Duration = Duration::from_secs(2);
const OPEN_DEADLINE: Duration = Duration::from_secs(10);
/// A wait's own timeout runs in the page; this is for the reply to get back.
const WAIT_MARGIN: Duration = Duration::from_millis(500);
/// A reply above this is refused, as the extension itself does.
const MAX_REPLY: usize = 16 * 1024;
const MAX_ELEMS: usize = 60;
const MAX_TOKENS: u32 = 250;
const NAME_MAX: usize = 40;
const ROLES: &[&str] = &[
    "button",
    "link",
    "tab",
    "menuitem",
    "checkbox",
    "switch",
    "radio",
    "textbox",
    "combobox",
    "option",
    "searchbox",
    "frame",
    "generic",
];

/// What a connection tells the coordinator. `Debug` hides origins, which say where the user goes.
pub enum ExtEvent {
    Disconnected(ProfileId),
    /// The handshake failed; the island says which side to update.
    VersionRefused {
        profile: ProfileId,
        ext_too_old: bool,
    },
    PageChanged {
        profile: ProfileId,
        tab: TabId,
        version: ListVersion,
    },
    TabClosed {
        profile: ProfileId,
        tab: TabId,
    },
    PermGranted {
        profile: ProfileId,
        origin: String,
    },
    PermDenied {
        profile: ProfileId,
        origin: String,
    },
}

impl fmt::Debug for ExtEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected(_) => f.write_str("Disconnected"),
            Self::VersionRefused { ext_too_old, .. } => f
                .debug_struct("VersionRefused")
                .field("ext_too_old", ext_too_old)
                .finish(),
            Self::PageChanged { tab, version, .. } => f
                .debug_struct("PageChanged")
                .field("tab", tab)
                .field("version", version)
                .finish(),
            Self::TabClosed { tab, .. } => f.debug_struct("TabClosed").field("tab", tab).finish(),
            Self::PermGranted { .. } => f.write_str("PermGranted"),
            Self::PermDenied { .. } => f.write_str("PermDenied"),
        }
    }
}

type Writer = Arc<Mutex<Box<dyn Write + Send>>>;
type Answer = Result<Value, ExtError>;

struct Pending {
    reply_t: String,
    tx: mpsc::Sender<Answer>,
    /// The tab this `page.act` or `page.type` holds.
    acting: Option<TabId>,
}

struct Live {
    conn: u64,
    writer: Writer,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    acting: HashSet<TabId>,
}

/// A connection whose hello failed: it stays open for a hello only.
struct Failed {
    conn: u64,
    error: ExtError,
}

#[derive(Default)]
struct State {
    live: HashMap<ProfileId, Live>,
    failed: HashMap<ProfileId, Failed>,
    next_conn: u64,
}

struct Inner {
    versions: Versions,
    new_session: Box<dyn Fn() -> String + Send + Sync>,
    events: SyncSender<ExtEvent>,
    state: Mutex<State>,
    changed: Condvar,
}

/// Every profile's connection. Clones share one set.
#[derive(Clone)]
pub struct ExtSessions(Arc<Inner>);

/// A number that fails every check is `None`: `X.Y.Z`, or `X.Y.Z.W` as an unreleased build's manifest.
pub(super) fn version(s: &str) -> Option<[u32; 4]> {
    let mut out = [0; 4];
    let parts: Vec<&str> = s.split('.').collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    for (slot, p) in out.iter_mut().zip(&parts) {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    Some(out)
}

/// `Err` says which side must update. A version that does not parse is too old.
fn version_rule(v: Versions, h: &Hello) -> Result<(), ExtError> {
    if version(&h.ext).is_none() || version(&h.ext) < version(v.min_ext) {
        return Err(ExtError::VersionMismatch {
            min_ext: v.min_ext.into(),
        });
    }
    if version(&h.min_app).is_none_or(|min| version(v.app).is_none_or(|app| app < min)) {
        return Err(ExtError::AppTooOld {
            min_app: h.min_app.clone(),
        });
    }
    Ok(())
}

#[derive(Deserialize)]
struct Envelope {
    v: u32,
    #[serde(default)]
    id: u64,
    t: String,
}

impl ExtSessions {
    /// `new_session` makes each session's id, from the platform's random UUIDs. Events that do not
    /// fit in `events` are dropped: a page cannot stall the reader by changing fast.
    pub fn new(
        versions: Versions,
        new_session: Box<dyn Fn() -> String + Send + Sync>,
        events: SyncSender<ExtEvent>,
    ) -> ExtSessions {
        ExtSessions(Arc::new(Inner {
            versions,
            new_session,
            events,
            state: Mutex::default(),
            changed: Condvar::new(),
        }))
    }

    /// Serves one connection from admission to its end; run it on its own thread. `Err` is why it
    /// was refused at the door, and it is closed.
    pub fn serve(
        &self,
        ipc: &dyn Ipc,
        conn: Conn,
        install_dir: &Path,
        profile_exists: impl Fn(&str) -> bool,
    ) -> Result<(), Refused> {
        let (conn, hello) = admit(ipc, conn, install_dir, &profile_exists)?;
        let Conn {
            mut reader, writer, ..
        } = conn;
        let writer: Writer = Arc::new(Mutex::new(writer));
        let id = {
            let mut s = self.0.state();
            s.next_conn += 1;
            s.next_conn
        };
        let mut hello = hello;
        let mut profile;
        // Until a hello passes, nothing else on this connection is read as anything.
        loop {
            profile = ProfileId(hello.profile.as_str().into());
            if self.handshake(id, &hello, &profile, &writer) {
                break;
            }
            let next = loop {
                let frame = match read_frame(&mut reader) {
                    Ok(Some(f)) => f,
                    Ok(None) | Err(_) => {
                        self.0.close_failed(&profile, id);
                        return Ok(());
                    }
                };
                if let Ok(h) = parse_hello(&frame, &profile_exists) {
                    break h;
                }
            };
            self.0.close_failed(&profile, id);
            hello = next;
        }
        while let Ok(Some(frame)) = read_frame(&mut reader) {
            if !self.on_frame(&profile, id, &frame, &writer) {
                break;
            }
        }
        self.0.close_live(&profile, id);
        Ok(())
    }

    /// `true` if a session started. A new session replaces the profile's old one.
    fn handshake(&self, conn: u64, h: &Hello, profile: &ProfileId, writer: &Writer) -> bool {
        let v = self.0.versions;
        match version_rule(v, h) {
            Ok(()) => {
                let session = (self.0.new_session)();
                let frame = json!({"v":PROTOCOL,"id":h.id,"t":"hello.ok","app":v.app,"min_ext":v.min_ext,"session":session,"want_events":WANT_EVENTS});
                let mut s = self.0.state();
                s.failed.remove(profile);
                let old = s.live.insert(
                    profile.clone(),
                    Live {
                        conn,
                        writer: Arc::clone(writer),
                        next_id: 2,
                        pending: HashMap::new(),
                        acting: HashSet::new(),
                    },
                );
                drop(s);
                if let Some(old) = old {
                    fail_all(old);
                }
                self.0.changed.notify_all();
                // Live before the extension can hear it is. A lost pipe ends the session in `serve`.
                write_json(writer, &frame);
                true
            }
            Err(error) => {
                let ext_too_old = matches!(error, ExtError::VersionMismatch { .. });
                let reason = if ext_too_old {
                    "ext_too_old"
                } else {
                    "app_too_old"
                };
                let frame = json!({"v":PROTOCOL,"id":h.id,"t":"hello.fail","reason":reason,"min_ext":v.min_ext});
                write_json(writer, &frame);
                self.0
                    .state()
                    .failed
                    .insert(profile.clone(), Failed { conn, error });
                self.0.send(ExtEvent::VersionRefused {
                    profile: profile.clone(),
                    ext_too_old,
                });
                false
            }
        }
    }

    /// `false` ends the connection.
    fn on_frame(&self, profile: &ProfileId, conn: u64, frame: &[u8], writer: &Writer) -> bool {
        let Ok(env) = serde_json::from_slice::<Envelope>(frame) else {
            return true;
        };
        if env.v != PROTOCOL {
            return false;
        }
        match env.t.as_str() {
            // A hello belongs to a new connection. One here is a bug or a forgery: it changes nothing,
            // and the bridge's reconnect replays the real one.
            "hello" => return false,
            "event" => self.on_event(profile, frame),
            "error" => {
                #[derive(Deserialize)]
                struct E {
                    code: String,
                }
                // `cay_down` with id 0 is the bridge's word to the extension; no request has that id.
                if let Ok(e) = serde_json::from_slice::<E>(frame) {
                    self.0
                        .finish(profile, conn, env.id, None, Err(error_of(&e.code)));
                }
            }
            t if t.ends_with(".ok") => {
                let body = if frame.len() > MAX_REPLY {
                    Err(ExtError::Code(ExtErrorCode::TooLarge))
                } else {
                    serde_json::from_slice(frame)
                        .map_err(|_| ExtError::Code(ExtErrorCode::Malformed))
                };
                self.0.finish(profile, conn, env.id, Some(t), body);
            }
            _ => {
                write_json(
                    writer,
                    &json!({"v":PROTOCOL,"id":env.id,"t":"error","code":"unknown_type","msg_len":0}),
                );
            }
        }
        true
    }

    fn on_event(&self, profile: &ProfileId, frame: &[u8]) {
        #[derive(Deserialize)]
        struct E {
            kind: String,
            tab: Option<i64>,
            version: Option<u64>,
            origin: Option<String>,
        }
        let Ok(e) = serde_json::from_slice::<E>(frame) else {
            return;
        };
        let profile = profile.clone();
        let event = match (e.kind.as_str(), e.tab, e.version, e.origin) {
            ("page.changed", Some(tab), Some(version), _) => ExtEvent::PageChanged {
                profile,
                tab: TabId(tab),
                version: ListVersion(version),
            },
            ("tab.closed", Some(tab), _, _) => ExtEvent::TabClosed {
                profile,
                tab: TabId(tab),
            },
            ("perm.granted", _, _, Some(origin)) => ExtEvent::PermGranted { profile, origin },
            ("perm.denied", _, _, Some(origin)) => ExtEvent::PermDenied { profile, origin },
            _ => return,
        };
        self.0.send(event);
    }

    /// Requests for one profile, whether or not its bridge is connected now.
    pub fn client(&self, profile: &ProfileId) -> ExtClient {
        ExtClient {
            inner: Arc::clone(&self.0),
            profile: profile.clone(),
            deadline: DEADLINE,
        }
    }

    /// The profiles with a live session; the bridge's connection is the signal, with no polling.
    pub fn live_profiles(&self) -> Vec<ProfileId> {
        self.0.state().live.keys().cloned().collect()
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, e: ExtEvent) {
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = self.events.try_send(e)
        {
            // Dropped: `page.changed` says only "read again", and the next one says it too.
        }
    }

    fn finish(
        &self,
        profile: &ProfileId,
        conn: u64,
        id: u64,
        reply_t: Option<&str>,
        answer: Answer,
    ) {
        let mut s = self.state();
        let Some(live) = s.live.get_mut(profile).filter(|l| l.conn == conn) else {
            return;
        };
        // A reply of the wrong type answers nothing; its request runs out its deadline.
        if reply_t.is_some_and(|t| live.pending.get(&id).is_some_and(|p| p.reply_t != t)) {
            return;
        }
        if let Some(p) = live.pending.remove(&id) {
            if let Some(tab) = p.acting {
                live.acting.remove(&tab);
            }
            let _ = p.tx.send(answer);
        }
    }

    fn close_live(&self, profile: &ProfileId, conn: u64) {
        let mut s = self.state();
        if s.live.get(profile).is_some_and(|l| l.conn == conn) {
            let old = s.live.remove(profile);
            drop(s);
            if let Some(old) = old {
                fail_all(old);
            }
            self.send(ExtEvent::Disconnected(profile.clone()));
        }
    }

    fn close_failed(&self, profile: &ProfileId, conn: u64) {
        let mut s = self.state();
        if s.failed.get(profile).is_some_and(|f| f.conn == conn) {
            s.failed.remove(profile);
        }
    }
}

fn fail_all(old: Live) {
    for (_, p) in old.pending {
        let _ = p.tx.send(Err(ExtError::Disconnected));
    }
}

fn write_json(w: &Writer, v: &Value) -> bool {
    let mut w = w.lock().unwrap_or_else(PoisonError::into_inner);
    write_frame(&mut *w, v.to_string().as_bytes()).is_ok()
}

fn error_of(code: &str) -> ExtError {
    use ExtErrorCode as C;
    ExtError::Code(match code {
        "timeout" => return ExtError::Timeout,
        "stale_version" => C::StaleVersion,
        "redacted" => C::Redacted,
        "no_permission" => C::NoPermission,
        "no_tab" => C::NoTab,
        "unknown_type" => C::UnknownType,
        "adapter_missing" => C::AdapterMissing,
        "adapter_failed" => C::AdapterFailed,
        "too_large" => C::TooLarge,
        "cay_down" => C::CayDown,
        // Anything this build does not know was at least not done for it.
        _ => C::Refused,
    })
}

/// Requests to one profile's extension, for a task's `Ctx`.
#[derive(Clone)]
pub struct ExtClient {
    inner: Arc<Inner>,
    profile: ProfileId,
    deadline: Duration,
}

impl ExtClient {
    /// The same client with another default deadline.
    pub fn with_deadline(&self, deadline: Duration) -> ExtClient {
        ExtClient {
            deadline,
            ..self.clone()
        }
    }

    fn call(
        &self,
        t: &str,
        mut fields: Value,
        deadline: Duration,
        acting: Option<TabId>,
    ) -> Result<Value, ExtError> {
        let (tx, rx) = mpsc::channel();
        let (id, writer) = {
            let mut s = self.inner.state();
            let conn = s.live.get_mut(&self.profile);
            let Some(live) = conn else {
                return Err(match s.failed.get(&self.profile) {
                    Some(f) => f.error.clone(),
                    None => ExtError::Disconnected,
                });
            };
            if let Some(tab) = acting
                && !live.acting.insert(tab)
            {
                return Err(ExtError::Code(ExtErrorCode::TabBusy));
            }
            let id = live.next_id;
            live.next_id += 1;
            live.pending.insert(
                id,
                Pending {
                    reply_t: format!("{t}.ok"),
                    tx,
                    acting,
                },
            );
            (id, Arc::clone(&live.writer))
        };
        fields["v"] = json!(PROTOCOL);
        fields["id"] = json!(id);
        fields["t"] = json!(t);
        let bytes = fields.to_string();
        let wrote = {
            let mut w = writer.lock().unwrap_or_else(PoisonError::into_inner);
            write_frame(&mut *w, bytes.as_bytes())
        };
        match wrote {
            Ok(()) => {}
            Err(FrameError::TooLarge { .. }) => {
                self.forget(id, acting);
                return Err(ExtError::Code(ExtErrorCode::TooLarge));
            }
            Err(_) => {
                self.forget(id, acting);
                return Err(ExtError::Disconnected);
            }
        }
        match rx.recv_timeout(deadline) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Timeout) => {
                self.forget(id, acting);
                Err(ExtError::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => Err(ExtError::Disconnected),
        }
    }

    fn forget(&self, id: u64, acting: Option<TabId>) {
        let mut s = self.inner.state();
        if let Some(live) = s.live.get_mut(&self.profile) {
            live.pending.remove(&id);
            if let Some(tab) = acting {
                live.acting.remove(&tab);
            }
        }
    }

    /// A read, never an action, is sent once more if a reconnect comes within its deadline.
    fn read_call(&self, t: &str, fields: Value) -> Result<Value, ExtError> {
        match self.call(t, fields.clone(), self.deadline, None) {
            Err(ExtError::Disconnected) if self.await_session() => {
                self.call(t, fields, self.deadline, None)
            }
            other => other,
        }
    }

    fn await_session(&self) -> bool {
        let end = Instant::now() + self.deadline;
        let mut s = self.inner.state();
        loop {
            if s.live.contains_key(&self.profile) {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            s = self
                .inner
                .changed
                .wait_timeout(s, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

fn malformed() -> ExtError {
    ExtError::Code(ExtErrorCode::Malformed)
}

fn field_version(v: &Value) -> Result<ListVersion, ExtError> {
    v["version"].as_u64().map(ListVersion).ok_or_else(malformed)
}

fn parse_elem(v: &Value, seen: &mut HashSet<ElemId>) -> Result<Element, ExtError> {
    let raw = v["id"].as_str().ok_or_else(malformed)?;
    let mut chars = raw.chars();
    let id = match (chars.next(), chars.next()) {
        (Some(c), None) => ShortId::parse(c).map(ElemId).ok_or_else(malformed)?,
        _ => return Err(malformed()),
    };
    if !seen.insert(id) {
        return Err(malformed());
    }
    let role = v["role"].as_str().unwrap_or("");
    let role = if ROLES.contains(&role) {
        role
    } else {
        "generic"
    };
    let hint = match v["hint"].as_str() {
        Some("focused") => Some(ElemHint::Focused),
        Some("submit") => Some(ElemHint::Submit),
        Some("compose") => Some(ElemHint::Compose),
        Some("search") => Some(ElemHint::Search),
        Some("pay") => Some(ElemHint::Pay),
        Some("password") => Some(ElemHint::Password),
        _ => None,
    };
    let state = match v["state"].as_str() {
        Some("on") => Some(ElemState::On),
        Some("off") => Some(ElemState::Off),
        Some("disabled") => Some(ElemState::Disabled),
        Some("expanded") => Some(ElemState::Expanded),
        Some("selected") => Some(ElemState::Selected),
        _ => None,
    };
    let name = if hint == Some(ElemHint::Password) {
        "<redacted>".to_owned()
    } else {
        v["name"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(NAME_MAX)
            .collect()
    };
    Ok(Element {
        id,
        role: role.to_owned(),
        name,
        state,
        hint,
    })
}

/// The list as this side will trust it: the caps are enforced again, whatever the extension sent.
fn parse_list(v: &Value) -> Result<ElementList, ExtError> {
    let raw = v["elems"].as_array().ok_or_else(malformed)?;
    let mut seen = HashSet::new();
    let mut elems = raw
        .iter()
        .map(|e| parse_elem(e, &mut seen))
        .collect::<Result<Vec<_>, _>>()?;
    elems.truncate(MAX_ELEMS);
    let mut list = ElementList {
        version: field_version(v)?,
        url: v["url"].as_str().ok_or_else(malformed)?.to_owned(),
        elems,
    };
    // Nearest the focus comes first, so the farthest go.
    while estimate_tokens(&list.render()) > MAX_TOKENS {
        list.elems.pop();
    }
    Ok(list)
}

fn op_name(op: PageOp) -> &'static str {
    match op {
        PageOp::Click => "click",
        PageOp::Focus => "focus",
        PageOp::Scroll => "scroll",
        PageOp::Select => "select",
    }
}

impl ExtensionApi for ExtClient {
    fn tabs_list(&self, site: Option<&str>, want_titles: bool) -> Result<Vec<TabInfo>, ExtError> {
        let mut q = json!({"want_titles": want_titles});
        if let Some(s) = site {
            q["site"] = json!(s);
        }
        let r = self.read_call("tabs.list", q)?;
        r["tabs"]
            .as_array()
            .ok_or_else(malformed)?
            .iter()
            .map(|t| {
                Ok(TabInfo {
                    tab: TabId(t["tab"].as_i64().ok_or_else(malformed)?),
                    url: t["url"].as_str().ok_or_else(malformed)?.to_owned(),
                    title: t["title"].as_str().map(str::to_owned),
                    active: t["active"].as_bool().ok_or_else(malformed)?,
                })
            })
            .collect()
    }

    fn tabs_open(&self, url: &str, background: bool) -> Result<TabId, ExtError> {
        let q = json!({"url": url, "background": background});
        let r = self.call("tabs.open", q, self.deadline.max(OPEN_DEADLINE), None)?;
        r["tab"].as_i64().map(TabId).ok_or_else(malformed)
    }

    fn tabs_focus(&self, tab: TabId) -> Result<(), ExtError> {
        self.call("tabs.focus", json!({"tab": tab.0}), self.deadline, None)
            .map(|_| ())
    }

    fn tabs_close(&self, tab: TabId) -> Result<(), ExtError> {
        self.call("tabs.close", json!({"tab": tab.0}), self.deadline, None)
            .map(|_| ())
    }

    fn page_read(&self, tab: TabId, req: &ReadReq) -> Result<ElementList, ExtError> {
        let q = json!({"tab": tab.0, "kind": "elements", "max_elems": req.max_elems, "max_tokens": req.max_tokens});
        parse_list(&self.read_call("page.read", q)?)
    }

    fn page_act(
        &self,
        tab: TabId,
        version: ListVersion,
        actions: &[PageAction],
    ) -> Result<ListVersion, ExtError> {
        let actions: Vec<Value> = actions
            .iter()
            .map(|a| {
                let mut v = json!({"op": op_name(a.op), "id": a.id.0.symbol().to_string()});
                if let Some(arg) = &a.arg {
                    v["arg"] = json!(arg);
                }
                v
            })
            .collect();
        let q = json!({"tab": tab.0, "version": version.0, "actions": actions});
        field_version(&self.call("page.act", q, self.deadline, Some(tab))?)
    }

    fn page_type(
        &self,
        tab: TabId,
        version: ListVersion,
        id: ElemId,
        text: &str,
        mode: TypeMode,
    ) -> Result<ListVersion, ExtError> {
        let mode = match mode {
            TypeMode::Insert => "insert",
            TypeMode::Value => "value",
        };
        // `elem`, because `id` is the envelope's.
        let q = json!({"tab": tab.0, "version": version.0, "elem": id.0.symbol().to_string(), "text": text, "mode": mode});
        field_version(&self.call("page.type", q, self.deadline, Some(tab))?)
    }

    fn page_wait(
        &self,
        tab: TabId,
        until: &WaitCond,
        timeout: Duration,
    ) -> Result<(bool, ListVersion), ExtError> {
        let mut cond = json!({});
        for (k, v) in [
            ("selector", &until.selector),
            ("url_prefix", &until.url_prefix),
            ("text", &until.text),
        ] {
            if let Some(v) = v {
                cond[k] = json!(v);
            }
        }
        let q = json!({"tab": tab.0, "until": cond, "timeout_ms": timeout.as_millis() as u64});
        let r = self.call("page.wait", q, timeout + WAIT_MARGIN, None)?;
        let matched = r["matched"].as_bool().ok_or_else(malformed)?;
        Ok((matched, field_version(&r)?))
    }

    fn page_verify(&self, tab: TabId, check: &VerifyCheck) -> Result<(bool, usize), ExtError> {
        let q = json!({"tab": tab.0, "check": {"kind": check.kind, "arg": check.arg}});
        let r = self.read_call("page.verify", q)?;
        let ok = r["ok"].as_bool().ok_or_else(malformed)?;
        Ok((ok, r["detail_len"].as_u64().unwrap_or(0) as usize))
    }

    fn adapter_run(
        &self,
        tab: TabId,
        site: &str,
        func: &str,
        args: &str,
    ) -> Result<(String, ListVersion), ExtError> {
        let parsed: Value = serde_json::from_str(args).map_err(|_| malformed())?;
        let q = json!({"tab": tab.0, "site": site, "fn": func, "args": parsed});
        let r = self.call("adapter.run", q, self.deadline, Some(tab))?;
        Ok((r["result"].to_string(), field_version(&r)?))
    }

    fn perm_request(&self, origin: &str) -> Result<(), ExtError> {
        self.call(
            "perm.request",
            json!({"origin": origin}),
            self.deadline,
            None,
        )
        .map(|_| ())
    }
}

impl fmt::Debug for ExtClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtClient").finish_non_exhaustive()
    }
}
