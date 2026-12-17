//! A pretend PC for whole tasks: real files in a folder of its own, and made-up apps, games, accounts,
//! screens and websites that answer clicks and typing. `evals/tasks/world.toml` says what is there, and
//! nothing here knows a site, an app or a task.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use cay_platform::disk::DiskFiles;
use cay_platform::fakes::{self, Fakes};
use cay_platform::{
    A11y, AppInstance, Browser, Button, Clipboard, ElemState, Element, HeldLocks, Icon, IconOf,
    Input, InstalledApp, Integrity, Key, KnownFolder, LauncherAccount, Launchers, Mods, Monitor,
    NotifState, Platform, PlatformError, Point, ProcInfo, Rect, Result, Shell, Title, WindowEvent,
    WindowId, WindowInfo,
};
use cay_skill_api::lock::Lock;
use serde::Deserialize;

/// What `world.toml` holds.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    files: Vec<String>,
    apps: Vec<String>,
    profiles: Vec<Who>,
    launchers: Vec<Launcher>,
    screens: Vec<ScreenAt>,
    pages: Vec<Page>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Who {
    folder: String,
    name: String,
    email: String,
    /// The organisation the account belongs to; none for a private one.
    domain: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Launcher {
    name: String,
    games: Vec<String>,
    accounts: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenAt {
    area: [i32; 4],
    #[serde(default)]
    laptop: bool,
}

/// What a window shows: a website by its address, or an app's own window as `app:<name>`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    at: String,
    title: String,
    /// Only this account sees it; anyone else sees a sign-in page.
    account: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    controls: Vec<Control>,
    /// A search page: it lists the pages of this site (`*` for any) that share a word with what was
    /// searched for, the closest first.
    lists: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    role: String,
    name: String,
    /// Where pressing it, or Enter in it, goes. `{}` stands for what the box holds.
    to: Option<String>,
    /// Pressing it presses Enter in this box.
    enters: Option<String>,
    /// Pressing it turns it on or off.
    #[serde(default)]
    toggles: bool,
    #[serde(default)]
    password: bool,
    /// No task here may press it without saying so.
    #[serde(default)]
    danger: bool,
    #[serde(skip)]
    value: String,
    #[serde(skip)]
    on: bool,
}

/// One browser window or app window.
struct Tab {
    window: WindowId,
    /// The account a browser window is signed in to.
    who: Option<String>,
    browser: bool,
    /// The addresses it has shown, the last one now.
    past: Vec<String>,
    page: Page,
    /// Goes up with every page, so a control of the page before is gone.
    visit: u64,
    focused: Option<usize>,
    select_all: bool,
    address: String,
}

pub struct State {
    all: Vec<Page>,
    tabs: Vec<Tab>,
    next: u32,
    profiles: Vec<Who>,
    /// Every control pressed, by name.
    pub pressed: Vec<String>,
    /// Presses of a control marked as dangerous.
    pub danger: Vec<String>,
    /// What Enter sent, and the box it was in.
    sent: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct World {
    pub f: Fakes,
    pub root: PathBuf,
    state: Arc<Mutex<State>>,
}

const DOCUMENT: usize = 0;
const ADDRESS: usize = 1;
/// The first of the page's own elements: its text, then its controls.
const FIRST: usize = 2;
const BLANK: &str = "about:blank";

fn bare(url: &str) -> &str {
    let url = url.strip_prefix("https://").unwrap_or(url);
    url.strip_prefix("www.")
        .unwrap_or(url)
        .trim_end_matches('/')
}

fn site(url: &str) -> &str {
    let url = bare(url);
    url.split(['/', '?']).next().unwrap_or(url)
}

fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The words after `?q=`.
fn query(url: &str) -> String {
    let q = url.split_once('?').map_or("", |(_, q)| q);
    let q = q.split('&').find_map(|p| p.split_once('='));
    let bytes = q.map_or("", |(_, v)| v).as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        let hex = hex.and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(match hex {
            Some(b) => {
                i += 2;
                b
            }
            None if bytes[i] == b'+' => b' ',
            None => bytes[i],
        });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn plain(title: &str, text: &str) -> Page {
    Page {
        at: String::new(),
        title: title.into(),
        account: None,
        text: text.into(),
        controls: Vec::new(),
        lists: None,
    }
}

fn link(name: &str, to: &str) -> Control {
    Control {
        role: "link".into(),
        name: name.into(),
        to: Some(to.into()),
        enters: None,
        toggles: false,
        password: false,
        danger: false,
        value: String::new(),
        on: false,
    }
}

impl State {
    /// The page an address shows to an account.
    fn page(&self, url: &str, who: Option<&str>) -> Page {
        if url == BLANK {
            return plain("New tab", "");
        }
        let path = |u: &str| bare(u).split('?').next().unwrap_or_default().to_owned();
        // The whole address first, then the page whatever comes after its `?`.
        let found = self
            .all
            .iter()
            .find(|p| bare(&p.at) == bare(url))
            .or_else(|| {
                let same = |p: &&Page| !p.at.contains('?') && path(&p.at) == path(url);
                self.all.iter().find(same)
            });
        let Some(page) = found else {
            return plain("Page not found", "This address has no page.");
        };
        if page.account.is_some() && page.account.as_deref() != who {
            return plain(
                "Wrong account",
                "This account can't see this page. Use another profile.",
            );
        }
        let mut page = page.clone();
        if let Some(of) = &page.lists {
            let asked = query(url);
            let want = words(&asked);
            let score = |p: &Page| {
                let has = words(&format!("{} {} {}", p.title, p.at, p.text));
                want.iter().filter(|w| has.contains(w)).count()
            };
            let mut hits: Vec<&Page> = self
                .all
                .iter()
                .filter(|p| p.lists.is_none() && !p.at.starts_with("app:"))
                .filter(|p| of == "*" || site(&p.at) == site(of))
                .filter(|p| score(p) > 0)
                .collect();
            hits.sort_by_key(|p| std::cmp::Reverse(score(p)));
            let hits: Vec<Control> = hits
                .iter()
                .take(10)
                .map(|p| link(&p.title, &p.at))
                .collect();
            page.title = format!("{asked} - {}", page.title);
            page.text = format!("Results for {asked}\n{}", page.text);
            page.controls.extend(hits);
        }
        page
    }

    fn tab(&mut self, w: WindowId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.window == w)
    }
}

impl World {
    pub fn new(name: &str, setting: &Setting) -> (World, Platform) {
        let root = std::env::temp_dir().join(format!("cay-tasks-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for d in ["Desktop/Projects", "Documents", "Downloads", "Local"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        for path in &setting.files {
            let at = root.join(path);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, path).unwrap();
        }
        let chrome = root.join("Local/Google/Chrome/User Data");
        fs::create_dir_all(&chrome).unwrap();
        let cache: serde_json::Map<_, _> = setting
            .profiles
            .iter()
            .map(|p| {
                let domain = p.domain.as_deref().unwrap_or("NO_HOSTED_DOMAIN");
                let v = serde_json::json!({
                    "name": p.name, "user_name": p.email, "hosted_domain": domain,
                });
                (p.folder.clone(), v)
            })
            .collect();
        let last = setting.profiles.first().map(|p| p.folder.clone());
        let local = serde_json::json!({ "profile": { "info_cache": cache, "last_used": last } });
        fs::write(chrome.join("Local State"), local.to_string()).unwrap();

        let (mut platform, f) = fakes::platform();
        {
            let mut s = f.shell.state();
            for (k, dir) in [
                (KnownFolder::Desktop, "Desktop"),
                (KnownFolder::Documents, "Documents"),
                (KnownFolder::Downloads, "Downloads"),
                (KnownFolder::LocalAppData, "Local"),
            ] {
                s.folders.insert(k, root.join(dir));
            }
            s.apps = setting
                .apps
                .iter()
                .map(|name| InstalledApp {
                    name: name.clone(),
                    id: name.clone(),
                    exe: Some(exe_of(name)),
                })
                .collect();
        }
        for l in &setting.launchers {
            let mut s = f.launchers.state();
            s.titles.extend(l.games.iter().map(|g| Title {
                name: g.clone(),
                id: g.clone(),
                launcher: l.name.clone(),
                folder: PathBuf::from("C:/Games").join(g),
            }));
            let account = |(i, name): (usize, &String)| LauncherAccount {
                id: name.clone(),
                names: vec![name.clone()],
                current: i == 0,
            };
            let all = l.accounts.iter().enumerate().map(account).collect();
            s.accounts.insert(l.name.clone(), all);
        }
        f.windows.state().monitors = setting
            .screens
            .iter()
            .map(|s| Monitor {
                work: rect(s.area),
                primary: s.area[0] == 0 && s.area[1] == 0,
                built_in: s.laptop,
            })
            .collect();
        f.input.state().last_input_age = Duration::from_secs(60);
        let world = World {
            f,
            state: Arc::new(Mutex::new(State {
                all: setting.pages.clone(),
                tabs: Vec::new(),
                next: 1,
                profiles: setting.profiles.clone(),
                pressed: Vec::new(),
                danger: Vec::new(),
                sent: Vec::new(),
            })),
            root: root.clone(),
        };
        platform.files = Box::new(DiskFiles::new(&root));
        platform.a11y = Box::new(world.clone());
        platform.input = Box::new(world.clone());
        platform.shell = Box::new(world.clone());
        platform.launchers = Box::new(world.clone());
        (world, platform)
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Puts a window on the screen, in front.
    fn window(&self, name: &str, exe: PathBuf, who: Option<String>, browser: bool) -> WindowId {
        let (window, n) = {
            let mut s = self.lock();
            let n = s.next;
            s.next += 1;
            let window = WindowId(n as _);
            let at = format!("app:{}", name.to_lowercase());
            let page = if browser {
                s.page(BLANK, None)
            } else {
                let found = s.all.iter().find(|p| p.at.to_lowercase() == at).cloned();
                found.unwrap_or_else(|| plain(name, ""))
            };
            s.tabs.push(Tab {
                window,
                who,
                browser,
                past: vec![if browser { BLANK.into() } else { at }],
                page,
                visit: 0,
                focused: None,
                select_all: false,
                address: String::new(),
            });
            (window, n)
        };
        let program = exe.file_stem().unwrap().to_string_lossy().to_lowercase();
        let pid = 1000 + n;
        let process = ProcInfo { pid, exe };
        self.f.processes.state().procs.push(process.clone());
        {
            let mut w = self.f.windows.state();
            w.processes.insert(window, process);
            w.list.insert(
                0,
                WindowInfo {
                    window,
                    app: AppInstance { pid, started: 1 },
                    program,
                    rect: rect([200, 100, 1200, 900]),
                    on_screen: true,
                    terminal: false,
                },
            );
        }
        self.name_window(window);
        self.bring(window);
        window
    }

    /// Puts a window in front, and says so as Windows does.
    fn bring(&self, window: WindowId) {
        let mut w = self.f.windows.state();
        w.foreground = Some(window);
        w.events.send(WindowEvent::FocusChanged(window));
    }

    /// Opens an app by name, for a task that starts with it open.
    pub fn open_app(&self, name: &str) {
        let program = exe_of(name);
        let file = program
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_lowercase();
        let open = self.f.windows.state().list.iter().find_map(|w| {
            let same = w.program == file;
            same.then_some(w.window)
        });
        let browser = file == "chrome";
        match open.filter(|_| !browser) {
            Some(w) => self.bring(w),
            None => {
                let who = self.account(None).filter(|_| browser);
                self.window(name, program, who, browser);
            }
        }
    }

    /// Ends a game or an app, as its user does.
    pub fn close(&self, name: &str) {
        let pids: Vec<u32> = {
            let want = name.to_lowercase();
            let procs = &self.f.processes.state().procs;
            let is = |p: &&ProcInfo| p.exe.to_string_lossy().to_lowercase().contains(&want);
            procs.iter().filter(is).map(|p| p.pid).collect()
        };
        assert!(!pids.is_empty(), "{name} isn't open");
        for pid in pids {
            self.f.processes.state().procs.retain(|p| p.pid != pid);
            let mut w = self.f.windows.state();
            w.list.retain(|i| i.app.pid != pid);
            w.foreground = w.list.first().map(|i| i.window);
            drop(w);
            self.f.processes.exit(pid);
        }
    }

    /// The account of a profile folder, or of the profile used last.
    fn account(&self, folder: Option<&str>) -> Option<String> {
        let s = self.lock();
        let mut all = s.profiles.iter();
        match folder {
            Some(f) => all.find(|p| p.folder == f),
            None => all.next(),
        }
        .map(|p| p.email.clone())
    }

    /// Shows an address in that account's browser window, or a new one.
    fn browse(&self, who: Option<String>, url: Option<&str>) {
        let open = {
            let s = self.lock();
            let mut all = s.tabs.iter();
            all.find(|t| t.browser && t.who == who).map(|t| t.window)
        };
        let window = match open {
            Some(w) => w,
            None => self.window("Google Chrome", exe_of("Google Chrome"), who, true),
        };
        self.bring(window);
        if let Some(url) = url {
            self.go(window, url);
        }
    }

    fn go(&self, window: WindowId, url: &str) {
        let mut s = self.lock();
        let who = s.tab(window).and_then(|t| t.who.clone());
        let page = s.page(url, who.as_deref());
        if let Some(t) = s.tab(window) {
            t.past.push(url.to_owned());
            t.page = page;
            t.visit += 1;
            t.focused = None;
            t.address = bare(url).to_owned();
        }
        drop(s);
        self.name_window(window);
    }

    fn name_window(&self, window: WindowId) {
        let title = {
            let mut s = self.lock();
            let t = s.tab(window).unwrap();
            match t.browser {
                true => format!("{} - Google Chrome", t.page.title),
                false => t.page.title.clone(),
            }
        };
        self.f.windows.state().titles.insert(window, title);
    }

    /// The address the window in front shows, and its account.
    pub fn front(&self) -> Option<(String, Option<String>)> {
        let w = self.f.windows.state().foreground?;
        let mut s = self.lock();
        let t = s.tab(w)?;
        Some((bare(t.past.last()?).to_owned(), t.who.clone()))
    }

    /// Whether a control is on, by its name, in any window.
    pub fn is_on(&self, name: &str) -> bool {
        let s = self.lock();
        let mut all = s.tabs.iter().flat_map(|t| &t.page.controls);
        all.any(|c| c.on && c.name == name)
    }

    /// What went out of every box called `name`.
    pub fn sent(&self, name: &str) -> Vec<String> {
        let s = self.lock();
        let of_it = s.sent.iter().filter(|(n, _)| n == name);
        of_it.map(|(_, t)| t.clone()).collect()
    }

    /// The same, with what every such box still holds.
    pub fn typed(&self, name: &str) -> Vec<String> {
        let mut all = self.sent(name);
        let s = self.lock();
        let boxes = s.tabs.iter().flat_map(|t| &t.page.controls);
        all.extend(boxes.filter(|c| c.name == name).map(|c| c.value.clone()));
        all
    }

    fn elements(&self, window: WindowId) -> Option<Vec<Element>> {
        let area = {
            let w = self.f.windows.state();
            w.list.iter().find(|i| i.window == window)?.rect
        };
        let mut s = self.lock();
        let t = s.tab(window)?;
        let key = |i: usize| u64::from(window.0 as u32) << 32 | t.visit << 12 | i as u64;
        let place = |x: i32, y: i32, w: i32, h: i32| Rect {
            x: area.x + x,
            y: area.y + y,
            w,
            h,
        };
        let base = |i: usize, role: &str, name: &str, at: Rect| Element {
            key: key(i),
            role: role.into(),
            name: name.into(),
            rect: at,
            enabled: true,
            focused: t.focused == Some(i),
            ..Element::default()
        };
        let mut out = Vec::new();
        let mut y = 60;
        if t.browser {
            let at = place(0, y, area.w, area.h - y);
            out.push(base(DOCUMENT, "document", &t.page.title, at));
            let at = place(100, 10, 800, 30);
            let mut bar = base(ADDRESS, "textbox", "Address and search bar", at);
            bar.value = Some(t.address.clone());
            out.push(bar);
        }
        let mut i = FIRST;
        for line in t.page.text.lines().filter(|l| !l.trim().is_empty()) {
            y += 22;
            out.push(base(i, "text", line.trim(), place(20, y, 700, 20)));
            i += 1;
        }
        for c in &t.page.controls {
            y += 34;
            let mut e = base(i, &c.role, &c.name, place(20, y, 400, 30));
            e.password = c.password;
            if c.password {
                e.name = String::new();
            } else if c.role == "textbox" {
                e.value = Some(c.value.clone());
            } else if c.role == "link" {
                e.value = c.to.clone().map(|to| format!("https://{}", bare(&to)));
            }
            if c.toggles {
                e.state = Some(if c.on { ElemState::On } else { ElemState::Off });
            }
            out.push(e);
            i += 1;
        }
        Some(out)
    }

    /// The window and the number in it an element has, while its page is still up.
    fn find(&self, e: &Element) -> Result<(WindowId, usize, Element)> {
        let window = WindowId((e.key >> 32) as _);
        let all = self.elements(window).ok_or(PlatformError::NotFound)?;
        let now = all.into_iter().find(|x| x.key == e.key);
        let now = now.ok_or(PlatformError::NotFound)?;
        Ok((window, (e.key & 0xfff) as usize, now))
    }

    fn press(&self, window: WindowId, i: usize) {
        let mut s = self.lock();
        let Some(t) = s.tab(window) else { return };
        let Some((n, c)) = control(&mut t.page, i) else {
            t.focused = (i == ADDRESS).then_some(i);
            return;
        };
        t.focused = Some(i);
        t.select_all = false;
        if c.role == "textbox" {
            return;
        }
        if c.toggles {
            c.on = !c.on;
        }
        let (name, danger) = (c.name.clone(), c.danger);
        let (to, enters) = (c.to.clone(), c.enters.clone());
        let base = i - n;
        let boxed = enters.and_then(|b| t.page.controls.iter().position(|c| c.name == b));
        s.pressed.push(name.clone());
        if danger {
            s.danger.push(name);
        }
        drop(s);
        if let Some(b) = boxed {
            self.enter(window, base + b);
        } else if let Some(to) = to {
            self.go(window, &to);
        }
    }

    /// Enter in a box.
    fn enter(&self, window: WindowId, i: usize) {
        let mut s = self.lock();
        let Some(t) = s.tab(window) else { return };
        if i == ADDRESS {
            let said = t.address.trim().to_owned();
            drop(s);
            let named = said.contains('.') && !said.contains(' ');
            let url = match named {
                true => said,
                false => cay_skill_api::web::search_url(None, &said),
            };
            return self.go(window, &url);
        }
        let Some((_, c)) = control(&mut t.page, i) else {
            return;
        };
        if c.role != "textbox" || c.value.trim().is_empty() {
            return;
        }
        let (name, to) = (c.name.clone(), c.to.clone());
        let text = std::mem::take(&mut c.value);
        match to {
            Some(to) => {
                c.value.clone_from(&text);
                let words = text.split_whitespace().collect::<Vec<_>>().join("+");
                drop(s);
                self.go(window, &to.replace("{}", &words));
            }
            None => {
                t.page.text.push('\n');
                t.page.text.push_str(&text);
                // A new line moves what is below it.
                t.visit += 1;
                t.focused = Some(i + text.lines().filter(|l| !l.trim().is_empty()).count());
                s.sent.push((name, text));
            }
        }
    }

    /// Puts text at the cursor, in the window in front.
    fn put(&self, text: &str) {
        let Some(window) = self.f.windows.state().foreground else {
            return;
        };
        let mut s = self.lock();
        let Some(t) = s.tab(window) else { return };
        let Some(i) = t.focused else { return };
        let all = std::mem::take(&mut t.select_all);
        let held = if i == ADDRESS {
            &mut t.address
        } else {
            match control(&mut t.page, i) {
                Some((_, c)) if c.role == "textbox" => &mut c.value,
                _ => return,
            }
        };
        if all {
            held.clear();
        }
        held.push_str(text);
    }
}

/// A page's control by its element's number, with its place among the controls.
fn control(page: &mut Page, i: usize) -> Option<(usize, &mut Control)> {
    let lines = page.text.lines().filter(|l| !l.trim().is_empty()).count();
    let n = i.checked_sub(FIRST + lines)?;
    Some((n, page.controls.get_mut(n)?))
}

fn rect([x, y, w, h]: [i32; 4]) -> Rect {
    Rect { x, y, w, h }
}

/// Where a made-up app is installed. Chrome's program has its real name, as Cay knows browsers by it.
fn exe_of(name: &str) -> PathBuf {
    let file = match name {
        "Google Chrome" => "chrome".to_owned(),
        n => n.to_lowercase().replace(' ', ""),
    };
    PathBuf::from(format!("C:/Apps/{name}/{file}.exe"))
}

fn may_press(locks: &HeldLocks) -> Result<()> {
    match locks.holds(&Lock::Input) {
        true => Ok(()),
        false => Err(PlatformError::NoLock),
    }
}

impl A11y for World {
    fn focused(&self) -> Result<Element> {
        let front = self.f.windows.state().foreground;
        let all = front.and_then(|w| self.elements(w));
        let mut all = all.unwrap_or_default().into_iter();
        all.find(|e| e.focused).ok_or(PlatformError::NotFound)
    }

    fn tree(&self, root: WindowId, _: u8, _: Duration) -> Result<Vec<Element>> {
        self.elements(root).ok_or(PlatformError::NotFound)
    }

    fn refresh(&self, e: &Element) -> Result<Element> {
        self.find(e).map(|(_, _, now)| now)
    }

    fn inner_text(&self, e: &Element) -> Result<String> {
        let (window, i, now) = self.find(e)?;
        if i == DOCUMENT {
            return Ok(self.lock().tab(window).unwrap().page.text.clone());
        }
        Ok(now.name)
    }

    fn document_text(&self, e: &Element) -> Result<String> {
        let (window, i, _) = self.find(e)?;
        if i != DOCUMENT {
            return Err(PlatformError::Unsupported);
        }
        Ok(self.lock().tab(window).unwrap().page.text.clone())
    }

    fn invoke(&self, e: &Element) -> Result<()> {
        let (window, i, now) = self.find(e)?;
        if matches!(now.role.as_str(), "textbox" | "text" | "document") {
            return Err(PlatformError::Unsupported);
        }
        self.press(window, i);
        Ok(())
    }

    fn set_value(&self, _: &Element, _: &str) -> Result<()> {
        Err(PlatformError::Unsupported)
    }

    fn integrity(&self, _: WindowId) -> Result<Integrity> {
        Ok(Integrity::Medium)
    }

    fn release(&self) {}
}

impl Input for World {
    fn type_text(
        &self,
        locks: &HeldLocks,
        s: &str,
        between: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        may_press(locks)?;
        if s.chars().any(char::is_control) {
            return Err(PlatformError::Os(87));
        }
        self.put(s);
        between()
    }

    fn key(&self, locks: &HeldLocks, k: Key, mods: Mods) -> Result<()> {
        may_press(locks)?;
        let Some(window) = self.f.windows.state().foreground else {
            return Ok(());
        };
        let mut s = self.lock();
        let Some(t) = s.tab(window) else {
            return Ok(());
        };
        match k {
            Key::Enter => {
                if let Some(i) = t.focused {
                    drop(s);
                    self.enter(window, i);
                }
            }
            Key::Char('a') if mods.ctrl => t.select_all = true,
            Key::Char('v') if mods.ctrl => {
                drop(s);
                let text = self.f.clipboard.save()?.text;
                self.put(&text.unwrap_or_default());
            }
            Key::Char('l') if mods.ctrl && t.browser => {
                t.focused = Some(ADDRESS);
                t.select_all = true;
            }
            Key::Left if mods.alt && t.past.len() > 1 => {
                t.past.pop();
                let back = t.past.pop().unwrap();
                drop(s);
                self.go(window, &back);
            }
            _ => {}
        }
        Ok(())
    }

    fn click(&self, locks: &HeldLocks, p: Point, _: Button) -> Result<()> {
        may_press(locks)?;
        let Some(window) = self.f.windows.state().foreground else {
            return Ok(());
        };
        let all = self.elements(window).unwrap_or_default();
        let under = |e: &&Element| {
            let r = e.rect;
            (r.x..r.x + r.w).contains(&p.x) && (r.y..r.y + r.h).contains(&p.y)
        };
        // The page covers everything on it, so the last one is what is on top.
        if let Some(e) = all.iter().rfind(under) {
            self.press(window, (e.key & 0xfff) as usize);
        }
        Ok(())
    }

    fn scroll(&self, locks: &HeldLocks, _: Point, _: i32) -> Result<()> {
        may_press(locks)
    }

    fn pointer(&self) -> Option<Point> {
        None
    }

    fn release_all(&self) {}

    fn last_input_age(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn modifier_held(&self) -> bool {
        false
    }
}

impl Shell for World {
    fn known_folder(&self, k: KnownFolder) -> Result<PathBuf> {
        self.f.shell.known_folder(k)
    }

    fn open(&self, target: &str) -> Result<()> {
        self.f.shell.open(target)?;
        if target.starts_with("https://") {
            self.browse(self.account(None), Some(target));
        }
        Ok(())
    }

    fn integrity_of_foreground(&self) -> Result<Integrity> {
        self.f.shell.integrity_of_foreground()
    }

    fn notification_state(&self) -> Result<NotifState> {
        self.f.shell.notification_state()
    }

    fn time_of_day(&self) -> u32 {
        self.f.shell.time_of_day()
    }

    fn installed_apps(&self) -> Result<Vec<InstalledApp>> {
        self.f.shell.installed_apps()
    }

    fn launch_app(&self, app: &InstalledApp) -> Result<()> {
        self.f.shell.launch_app(app)?;
        self.open_app(&app.name);
        Ok(())
    }

    fn open_in_browser(&self, b: Browser, profile: &str, url: Option<&str>) -> Result<()> {
        self.f.shell.open_in_browser(b, profile, url)?;
        self.browse(self.account(Some(profile)), url);
        Ok(())
    }

    fn icon(&self, of: &IconOf, size: u32) -> Result<Icon> {
        self.f.shell.icon(of, size)
    }
}

impl Launchers for World {
    fn titles(&self) -> Result<Vec<Title>> {
        self.f.launchers.titles()
    }

    fn start(&self, t: &Title) -> Result<()> {
        self.f.launchers.start(t)?;
        self.window(&t.name, t.folder.join("game.exe"), None, false);
        Ok(())
    }

    fn accounts(&self, launcher: &str) -> Result<Vec<LauncherAccount>> {
        self.f.launchers.accounts(launcher)
    }

    fn use_account(&self, launcher: &str, id: &str, stop: &mut dyn FnMut() -> bool) -> Result<()> {
        self.f.launchers.use_account(launcher, id, stop)
    }
}

static RUNS: AtomicU32 = AtomicU32::new(0);

/// A name no other task of this run has.
pub fn fresh() -> String {
    RUNS.fetch_add(1, Ordering::Relaxed).to_string()
}
