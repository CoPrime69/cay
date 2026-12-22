//! `A11y` on UI Automation (docs/architecture.md, "Windows backend").

#[cfg(test)]
mod tests;
mod walk;

use std::collections::HashMap;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::{size_of, size_of_val};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{
    A11y, ElemState, Element, Integrity, PlatformError, Point, Rect, Result, WindowId,
};
use crossbeam_channel::{Sender, TrySendError, bounded};
use windows::Win32::Foundation::{HWND, POINT, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VariantClear};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationTextPattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, TreeScope_Children, TreeScope_Descendants,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_HasKeyboardFocusPropertyId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_NamePropertyId, UIA_RuntimeIdPropertyId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_TextPatternId, UIA_ToggleToggleStatePropertyId,
    UIA_ValuePatternId, UIA_ValueValuePropertyId,
};
use windows::core::{BSTR, HRESULT};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

use crate::error::{from_hresult, last_error};
use walk::{Node, Props, cut_text, role_name, walk};

/// What a call waits for beyond its own budget before it says `Busy`.
const GRACE: Duration = Duration::from_millis(250);
/// The wait of a call with no budget of its own.
const CALL_LIMIT: Duration = Duration::from_secs(2);
/// The wait for a whole document's text, and how much of one is read.
const DOCUMENT_LIMIT: Duration = Duration::from_secs(5);
const MAX_DOCUMENT_CHARS: i32 = 200_000;
/// UIA's own limits on one call to an app. The defaults are 2 s and 20 s, too long for a step.
const CONNECTION_TIMEOUT_MS: u32 = 1000;
const TRANSACTION_TIMEOUT_MS: u32 = 2000;
/// Editable fields whose value one read asks for, each a call of its own.
const MAX_VALUES: usize = 8;
/// Elements whose state one read asks for, each one or two calls of its own.
const MAX_STATES: usize = 12;
/// Descendants one `inner_text` reads: a control's label is a few words.
const MAX_INNER_ELEMENTS: i32 = 64;
/// How far above an element, or a point, its other holders are looked for.
const MAX_ABOVE: usize = 24;
const HIT_AGAIN: Duration = Duration::from_millis(40);
/// The thread only makes COM calls, but they can run provider code in-process.
const STACK: usize = 512 * 1024;
const UIA_E_ELEMENTNOTENABLED: HRESULT = HRESULT(0x8004_0200_u32 as i32);
const UIA_E_ELEMENTNOTAVAILABLE: HRESULT = HRESULT(0x8004_0201_u32 as i32);
const UIA_E_TIMEOUT: HRESULT = HRESULT(0x8013_1505_u32 as i32);

enum Call {
    Focused,
    Tree {
        root: WindowId,
        depth: u8,
        budget: Duration,
    },
    Refresh(u64),
    InnerText(u64),
    DocumentText(u64),
    Reaches(u64, Point),
    Invoke(u64),
    SetValue(u64, String),
}

enum Answer {
    Yes(bool),
    One(Element),
    Many(Vec<Element>),
    Text(String),
    Done,
}

struct Request {
    call: Call,
    /// A request that waited behind a stuck one past this does nothing: its caller has gone.
    give_up_at: Instant,
    reply: Sender<Result<Answer>>,
}

/// [`A11y`] on UI Automation.
///
/// One MTA thread owns the client and every element, and task workers wait on a channel for its
/// answer, up to the call's budget and a little more, so an app that hangs costs them `Busy` and no
/// more. Only one call waits behind a stuck one; any other is `Busy` at once. The client opens on
/// first use and closes on `release`, because an open one keeps other apps' accessibility trees on.
/// Names and values are what the app wrote; nothing here logs them. A password field has neither.
pub struct WinA11y {
    worker: Mutex<Option<Sender<Request>>>,
}

impl WinA11y {
    /// No thread or client yet.
    pub fn new() -> Self {
        Self {
            worker: Mutex::new(None),
        }
    }

    fn worker(&self) -> MutexGuard<'_, Option<Sender<Request>>> {
        self.worker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ask(&self, call: Call, limit: Duration) -> Result<Answer> {
        let (reply, answer) = bounded(1);
        let give_up_at = Instant::now() + limit;
        let request = Request {
            call,
            give_up_at,
            reply,
        };
        {
            let mut worker = self.worker();
            let tx = match worker.take() {
                Some(tx) => tx,
                None => start()?,
            };
            let sent = tx.try_send(request);
            *worker = Some(tx);
            match sent {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => return Err(PlatformError::Busy),
                // The thread has gone, which only a bug causes; the next call starts another.
                Err(TrySendError::Disconnected(_)) => {
                    *worker = None;
                    return Err(PlatformError::Busy);
                }
            }
        }
        answer
            .recv_deadline(give_up_at)
            .unwrap_or(Err(PlatformError::Busy))
    }
}

impl Default for WinA11y {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WinA11y {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WinA11y")
            .field("open", &self.worker().is_some())
            .finish()
    }
}

impl A11y for WinA11y {
    fn focused(&self) -> Result<Element> {
        match self.ask(Call::Focused, CALL_LIMIT)? {
            Answer::One(e) => Ok(e),
            _ => Err(PlatformError::NotFound),
        }
    }

    fn tree(&self, root: WindowId, depth: u8, budget: Duration) -> Result<Vec<Element>> {
        let call = Call::Tree {
            root,
            depth,
            budget,
        };
        match self.ask(call, budget + GRACE)? {
            Answer::Many(v) => Ok(v),
            _ => Err(PlatformError::NotFound),
        }
    }

    fn refresh(&self, e: &Element) -> Result<Element> {
        match self.ask(Call::Refresh(e.key), CALL_LIMIT)? {
            Answer::One(e) => Ok(e),
            _ => Err(PlatformError::NotFound),
        }
    }

    fn inner_text(&self, e: &Element) -> Result<String> {
        match self.ask(Call::InnerText(e.key), CALL_LIMIT)? {
            Answer::Text(t) => Ok(t),
            _ => Err(PlatformError::NotFound),
        }
    }

    fn document_text(&self, e: &Element) -> Result<String> {
        if e.password {
            return Err(PlatformError::Denied);
        }
        match self.ask(Call::DocumentText(e.key), DOCUMENT_LIMIT)? {
            Answer::Text(t) => Ok(t),
            _ => Err(PlatformError::NotFound),
        }
    }

    fn reaches(&self, e: &Element, p: Point) -> Result<bool> {
        match self.ask(Call::Reaches(e.key, p), CALL_LIMIT)? {
            Answer::Yes(b) => Ok(b),
            _ => Err(PlatformError::NotFound),
        }
    }

    fn invoke(&self, e: &Element) -> Result<()> {
        self.ask(Call::Invoke(e.key), CALL_LIMIT).map(|_| ())
    }

    fn set_value(&self, e: &Element, v: &str) -> Result<()> {
        if e.password {
            return Err(PlatformError::Denied);
        }
        self.ask(Call::SetValue(e.key, v.to_owned()), CALL_LIMIT)
            .map(|_| ())
    }

    fn integrity(&self, w: WindowId) -> Result<Integrity> {
        window_integrity(w)
    }

    fn release(&self) {
        // The thread ends when its channel does, after any call it is stuck in.
        *self.worker() = None;
    }
}

fn start() -> Result<Sender<Request>> {
    let (tx, rx) = bounded::<Request>(1);
    let (ready_tx, ready) = bounded(1);
    thread::Builder::new()
        .name("cay-uia".into())
        .stack_size(STACK)
        .spawn(move || {
            // SAFETY: the first COM call on this new thread; balanced below on success.
            let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if init.is_err() {
                let _ = ready_tx.send(Err(from_hresult(init)));
                return;
            }
            match Reader::new() {
                Ok(mut reader) => {
                    let _ = ready_tx.send(Ok(()));
                    for r in rx {
                        if Instant::now() < r.give_up_at {
                            let _ = r.reply.send(reader.answer(r.call));
                        }
                    }
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
            // SAFETY: CoInitializeEx succeeded on this thread, and `reader`, with every COM object
            // made on it, has dropped.
            unsafe { CoUninitialize() };
        })
        .map_err(|e| crate::error::from_io(&e))?;
    ready.recv().map_err(|_| PlatformError::Busy)??;
    Ok(tx)
}

/// `Busy` for an app that did not answer, `NotFound` for an element that left.
fn map(e: windows::core::Error) -> PlatformError {
    match e.code() {
        UIA_E_ELEMENTNOTAVAILABLE => PlatformError::NotFound,
        UIA_E_ELEMENTNOTENABLED => PlatformError::Denied,
        UIA_E_TIMEOUT => PlatformError::Busy,
        code => from_hresult(code),
    }
}

/// Everything COM, on the reader's thread.
struct Reader {
    uia: IUIAutomation2,
    cache: IUIAutomationCacheRequest,
    view: IUIAutomationCondition,
    parents: IUIAutomationTreeWalker,
    /// What each key names, and the window read it came from. A new read of a window replaces that
    /// window's keys, so this holds one read per window since the reader opened.
    elements: HashMap<u64, (u64, IUIAutomationElement)>,
    next_key: u64,
}

/// One element, for the walk; its cached properties came with it.
struct UiaNode<'a> {
    el: IUIAutomationElement,
    reader: &'a Reader,
}

impl Node for UiaNode<'_> {
    fn props(&self) -> Option<Props> {
        self.reader.props(&self.el)
    }

    fn children(&self) -> Vec<Self> {
        self.reader
            .children(&self.el)
            .into_iter()
            .map(|el| UiaNode {
                el,
                reader: self.reader,
            })
            .collect()
    }
}

impl Reader {
    fn new() -> Result<Self> {
        // SAFETY: plain COM calls on this thread's MTA with live arguments; the results are
        // reference-counted wrappers released on drop.
        unsafe {
            let uia: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(map)?;
            uia.SetConnectionTimeout(CONNECTION_TIMEOUT_MS)
                .map_err(map)?;
            uia.SetTransactionTimeout(TRANSACTION_TIMEOUT_MS)
                .map_err(map)?;
            let cache = uia.CreateCacheRequest().map_err(map)?;
            for p in [
                UIA_ControlTypePropertyId,
                UIA_NamePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_RuntimeIdPropertyId,
            ] {
                cache.AddProperty(p).map_err(map)?;
            }
            // UIA asks an app for the condition's property first and for the rest only on a match, so
            // leaving offscreen children out here is what keeps a long list cheap.
            let mut on_screen = VARIANT::default();
            (*on_screen.Anonymous.Anonymous).vt = VT_BOOL;
            (*on_screen.Anonymous.Anonymous).Anonymous.boolVal = VARIANT_FALSE;
            let visible = uia
                .CreatePropertyCondition(UIA_IsOffscreenPropertyId, &on_screen)
                .map_err(map)?;
            let view = uia
                .CreateAndCondition(&uia.ControlViewCondition().map_err(map)?, &visible)
                .map_err(map)?;
            let parents = uia.RawViewWalker().map_err(map)?;
            Ok(Self {
                uia,
                cache,
                view,
                parents,
                elements: HashMap::new(),
                next_key: 1,
            })
        }
    }

    fn answer(&mut self, call: Call) -> Result<Answer> {
        match call {
            Call::Focused => {
                // SAFETY: a COM call with a live cache request; see `new`.
                let el =
                    unsafe { self.uia.GetFocusedElementBuildCache(&self.cache) }.map_err(map)?;
                let mut e = self
                    .props(&el)
                    .ok_or(PlatformError::NotFound)?
                    .element(0, 0);
                e.value = read_value(&el, &e);
                // Root 0 holds only the latest focused element.
                self.elements.retain(|_, (r, _)| *r != 0);
                e.key = self.keep(0, el);
                Ok(Answer::One(e))
            }
            Call::Tree {
                root,
                depth,
                budget,
            } => self.tree(root, depth, budget).map(Answer::Many),
            Call::Refresh(key) => {
                let (root, el) = self.element(key)?;
                // SAFETY: as above.
                let fresh = unsafe { el.BuildUpdatedCache(&self.cache) }.map_err(map)?;
                let props = self.props(&fresh).ok_or(PlatformError::NotFound)?;
                if props.gone() {
                    return Err(PlatformError::NotFound);
                }
                let mut e = props.element(key, 0);
                e.value = read_value(&fresh, &e);
                if holds_state(&e.role) {
                    e.state = read_state(&fresh, &e.role);
                }
                self.elements.insert(key, (root, fresh));
                Ok(Answer::One(e))
            }
            Call::InnerText(key) => {
                let (_, el) = self.element(key)?;
                // SAFETY: as above; `i` stays below the array's own length.
                let names = unsafe {
                    let found = el
                        .FindAllBuildCache(TreeScope_Descendants, &self.view, &self.cache)
                        .map_err(map)?;
                    let n = found.Length().map_err(map)?.min(MAX_INNER_ELEMENTS);
                    (0..n)
                        .filter_map(|i| found.GetElement(i).ok())
                        .filter_map(|x| read_props(&x))
                        .filter(|p| !p.password && matches!(p.role, "text" | "image"))
                        .map(|p| p.name)
                        .collect::<Vec<_>>()
                };
                Ok(Answer::Text(cut_text(names.join(" "))))
            }
            Call::DocumentText(key) => {
                let (_, el) = self.element(key)?;
                // SAFETY: as above. The pattern and the range are released on drop.
                let text = unsafe {
                    let p: IUIAutomationTextPattern = el
                        .GetCurrentPatternAs(UIA_TextPatternId)
                        .map_err(|_| PlatformError::Unsupported)?;
                    let all = p.DocumentRange().map_err(map)?;
                    all.GetText(MAX_DOCUMENT_CHARS).map_err(map)?
                };
                Ok(Answer::Text(text.to_string()))
            }
            Call::Reaches(key, p) => {
                let (_, el) = self.element(key)?;
                if self.reaches(&el, p) {
                    return Ok(Answer::Yes(true));
                }
                // Chromium answers the first question about a point from what it drew before, and the next
                // one from the page as it is.
                thread::sleep(HIT_AGAIN);
                Ok(Answer::Yes(self.reaches(&el, p)))
            }
            Call::Invoke(key) => {
                let (_, el) = self.element(key)?;
                // SAFETY: as above. The pattern object is released on drop.
                unsafe {
                    let p: IUIAutomationInvokePattern = el
                        .GetCurrentPatternAs(UIA_InvokePatternId)
                        .map_err(|_| PlatformError::Unsupported)?;
                    p.Invoke().map_err(map)?;
                }
                Ok(Answer::Done)
            }
            Call::SetValue(key, text) => {
                let (_, el) = self.element(key)?;
                // SAFETY: as above; the BSTR holds a copy of the text and frees it on drop.
                unsafe {
                    if el.CurrentIsPassword().map_err(map)?.as_bool() {
                        return Err(PlatformError::Denied);
                    }
                    let p: IUIAutomationValuePattern = el
                        .GetCurrentPatternAs(UIA_ValuePatternId)
                        .map_err(|_| PlatformError::Unsupported)?;
                    p.SetValue(&BSTR::from(text.as_str())).map_err(map)?;
                }
                Ok(Answer::Done)
            }
        }
    }

    fn props(&self, el: &IUIAutomationElement) -> Option<Props> {
        let mut p = read_props(el)?;
        p.same = self.same_id(el);
        Some(p)
    }

    fn element(&self, key: u64) -> Result<(u64, IUIAutomationElement)> {
        self.elements
            .get(&key)
            .cloned()
            .ok_or(PlatformError::NotFound)
    }

    /// See [`A11y::reaches`].
    fn reaches(&self, el: &IUIAutomationElement, p: Point) -> bool {
        // SAFETY: COM calls with live elements; see `new`.
        unsafe {
            let same = |a: &IUIAutomationElement, b: &IUIAutomationElement| {
                self.uia.CompareElements(a, b).is_ok_and(|s| s.as_bool())
            };
            let above = |e: &IUIAutomationElement| self.parents.GetParentElement(e).ok();
            let Ok(hit) = self.uia.ElementFromPoint(POINT { x: p.x, y: p.y }) else {
                return true;
            };
            let mut at = Some(hit.clone());
            for _ in 0..MAX_ABOVE {
                let Some(e) = at else { break };
                if same(&e, el) {
                    return true;
                }
                // Another control inside it takes the press for itself.
                if e.CurrentControlType()
                    .is_ok_and(|t| walk::takes_a_press(t.0))
                {
                    break;
                }
                at = above(&e);
            }
            // An app that knows no more of the point than what the element is in says nothing against it.
            let mut at = above(el);
            for _ in 0..MAX_ABOVE {
                let Some(e) = at else { break };
                if same(&e, &hit) {
                    return true;
                }
                at = above(&e);
            }
            false
        }
    }

    /// See [`Element::same`]. A hash, since only two ids being alike says anything.
    fn same_id(&self, el: &IUIAutomationElement) -> u64 {
        // SAFETY: reads a property cached with the element. The array lives as long as `v`, and the copy of
        // it is UIA's to allocate and ours to free.
        unsafe {
            let Ok(v) = el.GetCachedPropertyValue(UIA_RuntimeIdPropertyId) else {
                return 0;
            };
            let v = Var(v);
            if v.0.Anonymous.Anonymous.vt.0 != VT_ARRAY.0 | VT_I4.0 {
                return 0;
            }
            let mut ids = std::ptr::null_mut();
            let array = v.0.Anonymous.Anonymous.Anonymous.parray;
            let Ok(n) = self.uia.IntSafeArrayToNativeArray(array, &mut ids) else {
                return 0;
            };
            if ids.is_null() {
                return 0;
            }
            let mut h = DefaultHasher::new();
            std::slice::from_raw_parts(ids, n.max(0) as usize).hash(&mut h);
            CoTaskMemFree(Some(ids.cast()));
            h.finish().max(1)
        }
    }

    fn keep(&mut self, root: u64, el: IUIAutomationElement) -> u64 {
        let key = self.next_key;
        self.next_key += 1;
        self.elements.insert(key, (root, el));
        key
    }

    fn children(&self, el: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
        // SAFETY: COM calls with live arguments; `i` stays below the array's own length.
        unsafe {
            let Ok(found) = el.FindAllBuildCache(TreeScope_Children, &self.view, &self.cache)
            else {
                return Vec::new();
            };
            let n = found.Length().unwrap_or(0).min(walk::MAX_NODES as i32);
            (0..n).filter_map(|i| found.GetElement(i).ok()).collect()
        }
    }

    fn tree(&mut self, root: WindowId, depth: u8, budget: Duration) -> Result<Vec<Element>> {
        let hwnd = HWND(root.0 as *mut _);
        // SAFETY: UIA checks the handle, and a dead one is an error; see `new` for the rest.
        let top =
            unsafe { self.uia.ElementFromHandleBuildCache(hwnd, &self.cache) }.map_err(map)?;
        let start = Instant::now();
        let top = UiaNode {
            el: top,
            reader: self,
        };
        let found = walk(top, depth, budget, &Instant::now).into_iter();
        let found: Vec<_> = found.map(|(node, props, d)| (node.el, props, d)).collect();
        self.elements.retain(|_, (r, _)| *r != root.0);
        let mut out = Vec::with_capacity(found.len());
        let (mut values, mut states) = (0, 0);
        for (el, props, d) in found {
            let mut e = props.element(0, d);
            let in_time = start.elapsed() < budget;
            if values < MAX_VALUES && in_time && holds_value(&e) {
                values += 1;
                e.value = read_value(&el, &e);
            }
            if states < MAX_STATES && in_time && holds_state(&e.role) {
                states += 1;
                e.state = read_state(&el, &e.role);
            }
            e.key = self.keep(root.0, el);
            out.push(e);
        }
        Ok(out)
    }
}

fn holds_value(e: &Element) -> bool {
    !e.password && matches!(e.role.as_str(), "textbox" | "combobox")
}

/// What an editable field holds, or where a link goes: Chromium gives a link's `href` as its value.
/// Asked for on its own so that a password field is never asked.
fn read_value(el: &IUIAutomationElement, e: &Element) -> Option<String> {
    if !holds_value(e) && (e.role != "link" || e.password) {
        return None;
    }
    // SAFETY: a COM call on a live element, whose variant `Var` clears.
    let v = Var(unsafe { el.GetCurrentPropertyValue(UIA_ValueValuePropertyId) }.ok()?);
    // SAFETY: the tag says which union member is set, and `v` keeps it alive here.
    unsafe {
        (v.0.Anonymous.Anonymous.vt == VT_BSTR)
            .then(|| cut_text(v.0.Anonymous.Anonymous.Anonymous.bstrVal.to_string()))
    }
}

fn read_props(el: &IUIAutomationElement) -> Option<Props> {
    // SAFETY: reads properties cached with the element, in this process. One missing from the cache
    // is an error, which ends the read of this element.
    unsafe {
        let rect = el.CachedBoundingRectangle().ok()?;
        Some(Props {
            role: role_name(el.CachedControlType().ok()?.0),
            name: el.CachedName().map(|b| b.to_string()).unwrap_or_default(),
            rect: Rect {
                x: rect.left,
                y: rect.top,
                w: rect.right.saturating_sub(rect.left),
                h: rect.bottom.saturating_sub(rect.top),
            },
            focused: el.CachedHasKeyboardFocus().is_ok_and(|b| b.as_bool()),
            enabled: el.CachedIsEnabled().is_ok_and(|b| b.as_bool()),
            password: el.CachedIsPassword().is_ok_and(|b| b.as_bool()),
            offscreen: el.CachedIsOffscreen().is_ok_and(|b| b.as_bool()),
            state: None,
            same: 0,
        })
    }
}

/// Roles with a state worth a call of its own: asking every element for its patterns doubles a read.
fn holds_state(role: &str) -> bool {
    matches!(
        role,
        "checkbox"
            | "radio"
            | "combobox"
            | "tab"
            | "menuitem"
            | "treeitem"
            | "listitem"
            | "button"
            | "splitbutton"
    )
}

fn read_state(el: &IUIAutomationElement, role: &str) -> Option<ElemState> {
    let current = |p| {
        // SAFETY: a COM call on a live element, whose variant `Var` clears. A pattern the element
        // lacks gives a value of another type, which the readers below refuse.
        unsafe { el.GetCurrentPropertyValue(p) }.ok().map(Var)
    };
    let int = |p| current(p).and_then(|v| as_i32(&v));
    match role {
        "checkbox" | "button" | "splitbutton" | "menuitem" => {
            match int(UIA_ToggleToggleStatePropertyId) {
                Some(0) => return Some(ElemState::Off),
                Some(1) => return Some(ElemState::On),
                _ => {}
            }
        }
        _ => {}
    }
    if matches!(
        role,
        "combobox" | "menuitem" | "treeitem" | "button" | "splitbutton"
    ) && matches!(
        int(UIA_ExpandCollapseExpandCollapseStatePropertyId),
        Some(1 | 2)
    ) {
        return Some(ElemState::Expanded);
    }
    let selectable = matches!(role, "radio" | "tab" | "treeitem" | "listitem");
    (selectable && current(UIA_SelectionItemIsSelectedPropertyId).is_some_and(|v| as_true(&v)))
        .then_some(ElemState::Selected)
}

/// A variant from UIA, which owns what it points to.
struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        // SAFETY: this value owns the variant, and clearing frees what it holds, once.
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}

fn as_i32(v: &Var) -> Option<i32> {
    // SAFETY: the tag says which union member is set.
    unsafe { (v.0.Anonymous.Anonymous.vt == VT_I4).then(|| v.0.Anonymous.Anonymous.Anonymous.lVal) }
}

fn as_true(v: &Var) -> bool {
    // SAFETY: the tag says which union member is set.
    unsafe {
        v.0.Anonymous.Anonymous.vt == VT_BOOL
            && v.0.Anonymous.Anonymous.Anonymous.boolVal == VARIANT_TRUE
    }
}

fn window_integrity(w: WindowId) -> Result<Integrity> {
    let hwnd = w.0 as windows_sys::Win32::Foundation::HWND;
    let mut pid = 0;
    // SAFETY: both only read; a dead handle fails and `pid` is a live out-parameter.
    unsafe {
        if IsWindow(hwnd) == 0 || GetWindowThreadProcessId(hwnd, &mut pid) == 0 {
            return Err(PlatformError::NotFound);
        }
    }
    // SAFETY: a handle or an error comes back; the handle closes in `Owned`.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        // A process Cay may not even query runs above it.
        return Ok(Integrity::High);
    }
    let process = Owned(process);
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is live and `token` a live out-parameter.
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } == 0 {
        return Ok(Integrity::High);
    }
    let token = Owned(token);
    let mut buf = [0u64; 16];
    let mut used = 0;
    // SAFETY: `buf` is valid for the length given, and aligned for the label it receives.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut used,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    debug_assert!(used as usize >= size_of::<TOKEN_MANDATORY_LABEL>());
    // SAFETY: the call filled `buf` with a TOKEN_MANDATORY_LABEL whose SID lives in `buf`, and a SID
    // has at least the sub-authority read here.
    let rid = unsafe {
        let label = &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        *GetSidSubAuthority(sid, u32::from(count) - 1)
    };
    Ok(match rid {
        0..0x2000 => Integrity::Low,
        0x2000..0x3000 => Integrity::Medium,
        0x3000..0x4000 => Integrity::High,
        _ => Integrity::System,
    })
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: this value owns the handle, which came from a successful open.
        unsafe { CloseHandle(self.0) };
    }
}
