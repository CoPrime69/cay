//! The island for screen readers and other accessibility clients: a pure tree built from the scene,
//! and the COM provider over it. UI Automation may call a provider on any thread, so a provider only
//! reads the shared tree and posts what the client asked for to the UI thread.

#![allow(non_upper_case_globals, non_snake_case)] // Named as Windows names them.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, PoisonError};

use cay_platform::{ControlId, IslandInput, Scene, StepState, View};
use crossbeam_channel::Sender;
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, POINT, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, GetWindowRgnBox};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::{
    Assertive, IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderSimple, IValueProvider,
    IValueProvider_Impl, NavigateDirection, NavigateDirection_FirstChild,
    NavigateDirection_LastChild, NavigateDirection_NextSibling, NavigateDirection_Parent,
    NavigateDirection_PreviousSibling, Polite, ProviderOptions, ProviderOptions_ServerSideProvider,
    UIA_AutomationFocusChangedEventId, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId,
    UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_HasKeyboardFocusPropertyId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsKeyboardFocusablePropertyId,
    UIA_ListItemControlTypeId, UIA_LiveRegionChangedEventId, UIA_LiveSettingPropertyId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_PaneControlTypeId,
    UIA_TextControlTypeId, UIA_ValuePatternId, UiaAppendRuntimeId, UiaClientsAreListening,
    UiaHostProviderFromHwnd, UiaRaiseAutomationEvent, UiaRect, UiaReturnRawElementProvider,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PostMessageW};
use windows::core::{BOOL, BSTR, Error, HRESULT, IUnknown, Interface, PCWSTR, Result as ComResult};
use windows_core::{ComObjectInner, IUnknown_Vtbl, IUnknownImpl, implement, interface};

use super::WM_PUMP;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Text,
    Edit,
    Button,
    ListItem,
    Group,
}

/// One accessible element. `parent` indexes the same list; `None` is the island itself.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Node {
    pub role: Role,
    pub name: String,
    pub parent: Option<usize>,
    pub control: Option<ControlId>,
    /// `Assertive` while listening, `Polite` otherwise; only live text has it.
    pub live: Option<bool>,
    /// The keyboard is on it.
    pub focused: bool,
    /// Its place in the window, in pixels; `None` is the whole island.
    pub at: Option<[i32; 4]>,
}

fn node(role: Role, name: &str, parent: Option<usize>) -> Node {
    Node {
        role,
        name: name.to_string(),
        parent,
        control: None,
        live: None,
        focused: false,
        at: None,
    }
}

fn button(id: ControlId, name: &str, parent: Option<usize>) -> Node {
    Node {
        control: Some(id),
        ..node(Role::Button, name, parent)
    }
}

/// What the island shows, as a screen reader should meet it.
pub(super) fn nodes(scene: &Scene) -> Vec<Node> {
    let mut out = Vec::new();
    let live = |text: &str, assertive| Node {
        live: Some(assertive),
        ..node(Role::Text, text, None)
    };
    match &scene.view {
        View::Empty => {}
        View::Listening { transcript, .. } => out.push(live(transcript, true)),
        View::Typing {
            text, send, mic, ..
        } => {
            out.push(Node {
                focused: scene.focus.is_none(),
                ..node(Role::Edit, text, None)
            });
            out.push(button(mic.id, &mic.label, None));
            out.push(button(send.id, &send.label, None));
        }
        View::Mics { title, rows, .. } => {
            out.push(live(title, false));
            out.extend(rows.iter().map(|r| Node {
                control: Some(r.id),
                ..node(Role::ListItem, &r.label, None)
            }));
        }
        View::Thinking { transcript } => out.push(live(transcript, false)),
        View::Cards {
            header,
            cards,
            note,
            ..
        } => {
            if let Some(h) = header {
                out.push(live(h, false));
            }
            for c in cards {
                let group = Some(out.len());
                out.push(node(Role::Group, &c.title, None));
                if !c.body.is_empty() {
                    out.push(node(Role::Text, &c.body, group));
                }
                for o in &c.options {
                    out.push(Node {
                        control: Some(o.id),
                        ..node(Role::ListItem, &o.label, group)
                    });
                }
                for b in &c.buttons {
                    out.push(button(b.id, &b.label, group));
                }
            }
            if let Some(n) = note {
                out.push(live(n, false));
            }
        }
        View::Folded(open) => out.push(button(open.id, &open.label, None)),
        View::Progress {
            title,
            steps,
            others,
            stops,
            ..
        } => {
            out.push(live(title, false));
            for s in steps {
                let state = match s.state {
                    StepState::Done => "done",
                    StepState::Running => "running",
                    StepState::Todo => "to do",
                };
                out.push(node(Role::Text, &format!("{}, {state}", s.line), None));
            }
            for t in others {
                let group = Some(out.len());
                out.push(node(Role::Group, &t.title, None));
                if !t.note.is_empty() {
                    out.push(node(Role::Text, &t.note, group));
                }
                out.push(button(t.stop.id, &t.stop.label, group));
            }
            for s in stops {
                out.push(button(s.id, &s.label, None));
            }
        }
        View::Done {
            line,
            receipt,
            undo,
        } => {
            out.push(live(line, false));
            if let Some(r) = receipt {
                out.push(node(Role::Text, r, None));
            }
            if let Some(u) = undo {
                out.push(button(u.id, &u.label, None));
            }
        }
        View::Error {
            line,
            details,
            toggle,
        } => {
            out.push(live(line, false));
            for d in details {
                out.push(node(Role::Text, d, None));
            }
            if let Some(t) = toggle {
                out.push(button(t.id, &t.label, None));
            }
        }
    }
    if let Some(t) = scene.tasks.as_ref().filter(|_| !out.is_empty()) {
        out.push(button(t.id, &t.label, None));
    }
    if let Some(t) = scene.live.as_ref().filter(|_| !out.is_empty()) {
        out.push(button(t.id, &t.label, None));
    }
    if let Some(t) = scene.trouble.as_ref().filter(|_| !out.is_empty()) {
        let name = format!("{}. {}", t.line.label, t.why);
        out.push(button(t.line.id, &name, None));
    }
    for n in &mut out {
        n.focused |= n.control.is_some() && n.control == scene.focus;
    }
    out
}

/// The element a screen reader announces: a live-region event counts only on a live element.
fn live_node(nodes: &[Node]) -> Option<usize> {
    nodes.iter().position(|n| n.live.is_some())
}

/// The element the keyboard is on.
fn focused_node(nodes: &[Node]) -> Option<usize> {
    nodes.iter().position(|n| n.focused)
}

/// The element to say has the keyboard now: only when that is another one, not at each key typed.
fn moved_to(old: &[Node], new: &[Node]) -> Option<usize> {
    let what = |nodes: &[Node]| focused_node(nodes).map(|i| (nodes[i].role, nodes[i].control));
    focused_node(new).filter(|_| what(old) != what(new))
}

/// What the providers read and where they send what a client asked for.
pub(super) struct Shared {
    hwnd: usize,
    /// What a screen reader calls the window, and what pressing a control in it reports.
    name: Mutex<String>,
    press: fn(ControlId) -> IslandInput,
    tree: Mutex<Tree>,
    actions: Sender<IslandInput>,
}

#[derive(Default)]
struct Tree {
    version: u64,
    nodes: Vec<Node>,
}

/// `UIA_E_ELEMENTNOTAVAILABLE`: the scene this element came from has gone.
const ELEMENT_NOT_AVAILABLE: HRESULT = HRESULT(0x8004_0201_u32 as i32);

fn unavailable() -> Error {
    Error::from_hresult(ELEMENT_NOT_AVAILABLE)
}

impl Shared {
    pub fn new(
        hwnd: HWND,
        actions: Sender<IslandInput>,
        press: fn(ControlId) -> IslandInput,
    ) -> Arc<Shared> {
        Arc::new(Shared {
            hwnd: hwnd.0 as usize,
            name: Mutex::new("Cay".into()),
            press,
            tree: Mutex::new(Tree::default()),
            actions,
        })
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    fn tree(&self) -> std::sync::MutexGuard<'_, Tree> {
        self.tree.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn post(&self, input: IslandInput) -> ComResult<()> {
        self.actions.send(input).map_err(|_| Error::from(E_FAIL))?;
        // SAFETY: posting takes no pointers, and fails on a window that has gone.
        unsafe { PostMessageW(Some(self.hwnd()), WM_PUMP, WPARAM(0), LPARAM(0)) }
    }

    fn rect(&self) -> UiaRect {
        // The window is larger than the island; its region is the part that shows.
        let (mut window, mut part) = (RECT::default(), RECT::default());
        // SAFETY: both are valid for writing; a dead handle fails and leaves them empty.
        unsafe {
            let _ = GetWindowRect(self.hwnd(), &mut window);
            let _ = GetWindowRgnBox(self.hwnd(), &mut part);
        }
        UiaRect {
            left: f64::from(window.left + part.left),
            top: f64::from(window.top + part.top),
            width: f64::from(part.right - part.left),
            height: f64::from(part.bottom - part.top),
        }
    }

    /// Replaces the tree. With a new kind of view it raises the live-region event once, so a screen
    /// reader announces a change of state and not every key typed. It also says where the keyboard
    /// went.
    pub fn update(self: &Arc<Self>, scene: &Scene, new_state: bool) {
        let new = nodes(scene);
        let live = live_node(&new).filter(|_| new_state);
        let focused = moved_to(&self.tree().nodes, &new);
        self.replace(scene.version, new);
        // SAFETY: takes no arguments and only reads.
        if !unsafe { UiaClientsAreListening() }.as_bool() {
            return;
        }
        for (index, event) in [
            (live, UIA_LiveRegionChangedEventId),
            (focused, UIA_AutomationFocusChangedEventId),
        ] {
            let Some(index) = index else { continue };
            let element = self.fragment(scene.version, index);
            if let Ok(element) = element.cast::<IRawElementProviderSimple>() {
                // SAFETY: the provider is alive for the call.
                let _ = unsafe { UiaRaiseAutomationEvent(&element, event) };
            }
        }
    }

    /// The same for a page: its title and what is on it.
    pub fn show_page(&self, title: &str, version: u64, nodes: Vec<Node>) {
        *self.name.lock().unwrap_or_else(PoisonError::into_inner) = title.into();
        self.replace(version, nodes);
    }

    fn replace(&self, version: u64, nodes: Vec<Node>) {
        let mut t = self.tree();
        t.version = version;
        t.nodes = nodes;
    }

    /// The node at a point of the screen; none on the island, whose nodes have no place of their own.
    fn node_at(&self, x: f64, y: f64) -> Option<(u64, usize)> {
        let t = self.tree();
        let found = t.nodes.iter().rposition(|n| {
            n.at.is_some_and(|at| {
                let r = self.on_screen(at);
                x >= r.left && x < r.left + r.width && y >= r.top && y < r.top + r.height
            })
        });
        found.map(|i| (t.version, i))
    }

    fn on_screen(&self, [x, y, w, h]: [i32; 4]) -> UiaRect {
        let mut p = POINT::default();
        // SAFETY: `p` is valid for writing; a dead handle fails and leaves it.
        let _ = unsafe { ClientToScreen(self.hwnd(), &mut p) };
        UiaRect {
            left: f64::from(p.x + x),
            top: f64::from(p.y + y),
            width: f64::from(w),
            height: f64::from(h),
        }
    }

    fn fragment(self: &Arc<Self>, version: u64, index: usize) -> IFragment {
        Element {
            shared: self.clone(),
            version,
            index,
        }
        .into_object()
        .into_interface()
    }

    fn root_fragment(self: &Arc<Self>) -> IFragment {
        Root {
            shared: self.clone(),
        }
        .into_object()
        .into_interface()
    }
}

/// Answers `WM_GETOBJECT` for the island's root.
pub(super) fn answer(shared: &Arc<Shared>, hwnd: HWND, wp: WPARAM, lp: LPARAM) -> isize {
    let root: ISimple = Root {
        shared: shared.clone(),
    }
    .into_object()
    .into_interface();
    match root.cast::<IRawElementProviderSimple>() {
        // SAFETY: passes the message's own arguments, as this call requires.
        Ok(root) => unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, &root) }.0,
        Err(_) => 0,
    }
}

/// Tells UI Automation the window has gone, so it lets go of what it holds for it. Clients still
/// holding an element get "not available" from the tree's version, or an error from the window.
pub(super) fn window_destroyed(hwnd: HWND) {
    // SAFETY: zero arguments and no provider are the documented form of this call for a window
    // being destroyed.
    unsafe {
        UiaReturnRawElementProvider(
            hwnd,
            WPARAM(0),
            LPARAM(0),
            None::<&IRawElementProviderSimple>,
        );
    }
}

fn v_bstr(s: &str) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: writing the tag and its matching union field; `VARIANT` owns the string from here.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BSTR;
        inner.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(s));
    }
    v
}

fn v_i4(n: i32) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: writing the tag and its matching union field.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = n;
    }
    v
}

fn v_bool(b: bool) -> VARIANT {
    let mut v = VARIANT::default();
    // SAFETY: writing the tag and its matching union field.
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = b.into();
    }
    v
}

fn runtime_id(index: i32) -> ComResult<*mut SAFEARRAY> {
    // SAFETY: a new array of two ints, each written within bounds; the caller receives ownership.
    unsafe {
        let array = SafeArrayCreateVector(VT_I4, 0, 2);
        if array.is_null() {
            return Err(E_FAIL.into());
        }
        for (i, v) in [UiaAppendRuntimeId as i32, index].iter().enumerate() {
            let at = i as i32;
            SafeArrayPutElement(array, &at, std::ptr::from_ref(v).cast())?;
        }
        Ok(array)
    }
}

// UI Automation's three provider interfaces, declared here over the same IIDs and vtable order as the
// bindings'. A provider says "there is none" with S_OK and a null out-pointer, which the bindings'
// traits cannot express: their one way is `Error::empty()`, which returns S_OK and leaves `*out`
// unwritten. UI Automation passes out-pointers uninitialised, so it would then use whatever the slot
// held as an interface. Here every path writes the out-pointer, through `give`.
#[interface("d6dd68d1-86fd-4332-8666-9abedea2d24c")]
unsafe trait ISimple: IUnknown {
    unsafe fn ProviderOptions(&self, out: *mut ProviderOptions) -> HRESULT;
    unsafe fn GetPatternProvider(&self, id: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT;
    unsafe fn GetPropertyValue(&self, id: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT;
    unsafe fn HostRawElementProvider(&self, out: *mut *mut c_void) -> HRESULT;
}

#[interface("f7063da8-8359-439c-9297-bbc5299a7d87")]
unsafe trait IFragment: IUnknown {
    unsafe fn Navigate(&self, direction: NavigateDirection, out: *mut *mut c_void) -> HRESULT;
    unsafe fn GetRuntimeId(&self, out: *mut *mut SAFEARRAY) -> HRESULT;
    unsafe fn BoundingRectangle(&self, out: *mut UiaRect) -> HRESULT;
    unsafe fn GetEmbeddedFragmentRoots(&self, out: *mut *mut SAFEARRAY) -> HRESULT;
    unsafe fn SetFocus(&self) -> HRESULT;
    unsafe fn FragmentRoot(&self, out: *mut *mut c_void) -> HRESULT;
}

#[interface("620ce2a5-ab8f-40a9-86cb-de3c75599b58")]
unsafe trait IFragmentRoot: IUnknown {
    unsafe fn ElementProviderFromPoint(&self, x: f64, y: f64, out: *mut *mut c_void) -> HRESULT;
    unsafe fn GetFocus(&self, out: *mut *mut c_void) -> HRESULT;
}

/// Writes a COM out-pointer: the interface, or null for "none" and for any failure.
///
/// # Safety
/// `out` is valid for writing, as the COM contract of every caller here requires.
unsafe fn give<T: Interface>(out: *mut *mut c_void, value: ComResult<Option<T>>) -> HRESULT {
    let (raw, code) = match value {
        Ok(found) => (
            found.map_or(std::ptr::null_mut(), Interface::into_raw),
            S_OK,
        ),
        Err(e) => (std::ptr::null_mut(), e.into()),
    };
    // SAFETY: the caller's contract; it holds nothing to release, being passed uninitialised.
    unsafe { out.write(raw) };
    code
}

/// The island itself: a `Pane` named "Cay".
#[implement(ISimple, IFragment, IFragmentRoot)]
struct Root {
    shared: Arc<Shared>,
}

impl ISimple_Impl for Root_Impl {
    unsafe fn ProviderOptions(&self, out: *mut ProviderOptions) -> HRESULT {
        // SAFETY: the COM contract makes `out` valid for writing.
        unsafe { out.write(ProviderOptions_ServerSideProvider) };
        S_OK
    }
    unsafe fn GetPatternProvider(&self, _: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: as above.
        unsafe { give::<IUnknown>(out, Ok(None)) }
    }
    unsafe fn GetPropertyValue(&self, id: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT {
        let value = match id {
            UIA_NamePropertyId => v_bstr(
                &self
                    .shared
                    .name
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            ),
            UIA_ControlTypePropertyId => v_i4(UIA_PaneControlTypeId.0),
            _ => VARIANT::default(),
        };
        // SAFETY: as above; it is passed uninitialised, so nothing is overwritten that needs dropping.
        unsafe { out.write(value) };
        S_OK
    }
    unsafe fn HostRawElementProvider(&self, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: the handle is this island's window, and a dead one fails. `out`: as above.
        unsafe { give(out, UiaHostProviderFromHwnd(self.shared.hwnd()).map(Some)) }
    }
}

impl IFragment_Impl for Root_Impl {
    unsafe fn Navigate(&self, direction: NavigateDirection, out: *mut *mut c_void) -> HRESULT {
        let t = self.shared.tree();
        let children: Vec<usize> = (0..t.nodes.len())
            .filter(|&i| t.nodes[i].parent.is_none())
            .collect();
        let pick = match direction {
            NavigateDirection_FirstChild => children.first(),
            NavigateDirection_LastChild => children.last(),
            _ => None,
        };
        let found = pick.map(|&i| self.shared.fragment(t.version, i));
        // SAFETY: the COM contract makes `out` valid for writing.
        unsafe { give(out, Ok(found)) }
    }
    unsafe fn GetRuntimeId(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        // SAFETY: as above. A root hosted by a window takes its id from the host.
        unsafe { out.write(std::ptr::null_mut()) };
        S_OK
    }
    unsafe fn BoundingRectangle(&self, out: *mut UiaRect) -> HRESULT {
        // SAFETY: as above. A root hosted by a window takes its rectangle from the host.
        unsafe { out.write(UiaRect::default()) };
        S_OK
    }
    unsafe fn GetEmbeddedFragmentRoots(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        // SAFETY: as above.
        unsafe { out.write(std::ptr::null_mut()) };
        S_OK
    }
    unsafe fn SetFocus(&self) -> HRESULT {
        S_OK
    }
    unsafe fn FragmentRoot(&self, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: as above.
        unsafe { give(out, Ok(Some(self.shared.root_fragment()))) }
    }
}

impl IFragmentRoot_Impl for Root_Impl {
    unsafe fn ElementProviderFromPoint(&self, x: f64, y: f64, out: *mut *mut c_void) -> HRESULT {
        let found = match self.shared.node_at(x, y) {
            Some((version, i)) => self.shared.fragment(version, i),
            None => self.shared.root_fragment(),
        };
        // SAFETY: as above.
        unsafe { give(out, Ok(Some(found))) }
    }
    unsafe fn GetFocus(&self, out: *mut *mut c_void) -> HRESULT {
        let t = self.shared.tree();
        let found = focused_node(&t.nodes).map(|i| self.shared.fragment(t.version, i));
        // SAFETY: as above.
        unsafe { give(out, Ok(found)) }
    }
}

/// One node of the tree, valid for the scene it was made from.
#[implement(ISimple, IFragment, IInvokeProvider, IValueProvider)]
struct Element {
    shared: Arc<Shared>,
    version: u64,
    index: usize,
}

impl Element_Impl {
    fn node(&self) -> ComResult<Node> {
        let t = self.shared.tree();
        if t.version != self.version {
            return Err(unavailable());
        }
        t.nodes.get(self.index).cloned().ok_or_else(unavailable)
    }

    fn pattern(&self, id: UIA_PATTERN_ID) -> ComResult<Option<IUnknown>> {
        let n = self.node()?;
        let wanted = match id {
            UIA_InvokePatternId => n.control.is_some(),
            UIA_ValuePatternId => n.role == Role::Edit,
            _ => false,
        };
        if !wanted {
            return Ok(None);
        }
        let me: ISimple = self.to_object().into_interface();
        me.cast().map(Some)
    }

    fn property(&self, id: UIA_PROPERTY_ID) -> ComResult<VARIANT> {
        let n = self.node()?;
        Ok(match id {
            UIA_NamePropertyId => v_bstr(&n.name),
            UIA_ControlTypePropertyId => v_i4(
                match n.role {
                    Role::Text => UIA_TextControlTypeId,
                    Role::Edit => UIA_EditControlTypeId,
                    Role::Button => UIA_ButtonControlTypeId,
                    Role::ListItem => UIA_ListItemControlTypeId,
                    Role::Group => UIA_GroupControlTypeId,
                }
                .0,
            ),
            UIA_LiveSettingPropertyId => match n.live {
                Some(true) => v_i4(Assertive.0),
                Some(false) => v_i4(Polite.0),
                None => VARIANT::default(),
            },
            UIA_IsEnabledPropertyId => v_bool(true),
            UIA_IsKeyboardFocusablePropertyId => {
                v_bool(n.control.is_some() || n.role == Role::Edit)
            }
            UIA_HasKeyboardFocusPropertyId => v_bool(n.focused),
            _ => VARIANT::default(),
        })
    }

    fn navigate(&self, direction: NavigateDirection) -> ComResult<Option<IFragment>> {
        let t = self.shared.tree();
        if t.version != self.version {
            return Err(unavailable());
        }
        let Some(me) = t.nodes.get(self.index) else {
            return Err(unavailable());
        };
        let siblings: Vec<usize> = (0..t.nodes.len())
            .filter(|&i| t.nodes[i].parent == me.parent)
            .collect();
        let children: Vec<usize> = (0..t.nodes.len())
            .filter(|&i| t.nodes[i].parent == Some(self.index))
            .collect();
        let here = siblings.iter().position(|&i| i == self.index);
        let pick = match direction {
            NavigateDirection_Parent => match me.parent {
                Some(p) => Some(p),
                None => return Ok(Some(self.shared.root_fragment())),
            },
            NavigateDirection_NextSibling => here.and_then(|h| siblings.get(h + 1)).copied(),
            NavigateDirection_PreviousSibling => here.filter(|&h| h > 0).map(|h| siblings[h - 1]),
            NavigateDirection_FirstChild => children.first().copied(),
            NavigateDirection_LastChild => children.last().copied(),
            _ => None,
        };
        Ok(pick.map(|i| self.shared.fragment(t.version, i)))
    }
}

impl ISimple_Impl for Element_Impl {
    unsafe fn ProviderOptions(&self, out: *mut ProviderOptions) -> HRESULT {
        // SAFETY: the COM contract makes `out` valid for writing.
        unsafe { out.write(ProviderOptions_ServerSideProvider) };
        S_OK
    }
    unsafe fn GetPatternProvider(&self, id: UIA_PATTERN_ID, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: as above.
        unsafe { give(out, self.pattern(id)) }
    }
    unsafe fn GetPropertyValue(&self, id: UIA_PROPERTY_ID, out: *mut VARIANT) -> HRESULT {
        let (value, code) = match self.property(id) {
            Ok(v) => (v, S_OK),
            Err(e) => (VARIANT::default(), e.into()),
        };
        // SAFETY: as above; it is passed uninitialised, so nothing is overwritten that needs dropping.
        unsafe { out.write(value) };
        code
    }
    unsafe fn HostRawElementProvider(&self, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: as above.
        unsafe { give::<IUnknown>(out, Ok(None)) }
    }
}

impl IFragment_Impl for Element_Impl {
    unsafe fn Navigate(&self, direction: NavigateDirection, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: the COM contract makes `out` valid for writing.
        unsafe { give(out, self.navigate(direction)) }
    }
    unsafe fn GetRuntimeId(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        let (array, code) = match runtime_id(self.index as i32 + 1) {
            Ok(a) => (a, S_OK),
            Err(e) => (std::ptr::null_mut(), e.into()),
        };
        // SAFETY: as above; the caller receives ownership of the array.
        unsafe { out.write(array) };
        code
    }
    unsafe fn BoundingRectangle(&self, out: *mut UiaRect) -> HRESULT {
        let at = self.node().ok().and_then(|n| n.at);
        let rect = at.map_or_else(|| self.shared.rect(), |at| self.shared.on_screen(at));
        // SAFETY: as above.
        unsafe { out.write(rect) };
        S_OK
    }
    unsafe fn GetEmbeddedFragmentRoots(&self, out: *mut *mut SAFEARRAY) -> HRESULT {
        // SAFETY: as above.
        unsafe { out.write(std::ptr::null_mut()) };
        S_OK
    }
    unsafe fn SetFocus(&self) -> HRESULT {
        S_OK
    }
    unsafe fn FragmentRoot(&self, out: *mut *mut c_void) -> HRESULT {
        // SAFETY: as above.
        unsafe { give(out, Ok(Some(self.shared.root_fragment()))) }
    }
}

impl IInvokeProvider_Impl for Element_Impl {
    fn Invoke(&self) -> ComResult<()> {
        let id = self.node()?.control.ok_or_else(unavailable)?;
        self.shared.post((self.shared.press)(id))
    }
}

impl IValueProvider_Impl for Element_Impl {
    fn SetValue(&self, val: &PCWSTR) -> ComResult<()> {
        if self.node()?.role != Role::Edit {
            return Err(unavailable());
        }
        // SAFETY: the client passes a NUL-terminated string that lives for this call.
        let text = unsafe { val.to_string() }.map_err(|_| Error::from(E_FAIL))?;
        self.shared.post(IslandInput::SetText(text))
    }
    fn Value(&self) -> ComResult<BSTR> {
        Ok(BSTR::from(self.node()?.name.as_str()))
    }
    fn IsReadOnly(&self) -> ComResult<BOOL> {
        Ok(BOOL::from(self.node()?.role != Role::Edit))
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::{CardView, Control, StepView, TaskView};
    use windows::Win32::UI::Accessibility::{
        IRawElementProviderFragment, IRawElementProviderFragmentRoot, UIA_ScrollPatternId,
    };

    use super::*;

    /// What UI Automation may leave in an out-pointer: it passes them uninitialised.
    const STALE: *mut c_void = 0xDEAD_BEE0_usize as *mut c_void;

    fn error(line: &str, details: &[&str], toggle: Option<Control>) -> View {
        View::Error {
            line: line.into(),
            details: details.iter().map(|d| d.to_string()).collect(),
            toggle,
        }
    }

    fn two_buttons() -> View {
        View::Cards {
            header: None,
            cards: vec![CardView {
                title: "Delete it".into(),
                options: vec![control(18, "One")],
                buttons: vec![control(17, "Cancel"), control(16, "Delete it")],
                ..CardView::default()
            }],
            note: None,
            reply_line: None,
        }
    }

    fn at(focus: Option<u32>, view: View) -> Vec<Node> {
        nodes(&Scene {
            version: 1,
            focus: focus.map(ControlId),
            view,
            ..Scene::default()
        })
    }

    #[test]
    fn the_element_with_the_ring_has_the_keyboard_and_a_move_is_said_once() {
        let none = at(None, two_buttons());
        assert_eq!(focused_node(&none), None);
        let cancel = at(Some(17), two_buttons());
        let i = focused_node(&cancel).unwrap();
        assert_eq!(cancel[i].name, "Cancel");
        assert_eq!(moved_to(&none, &cancel), Some(i));
        assert_eq!(moved_to(&cancel, &cancel), None);
        let delete = at(Some(16), two_buttons());
        assert_eq!(moved_to(&cancel, &delete), focused_node(&delete));
        assert_eq!(moved_to(&delete, &none), None);
    }

    #[test]
    fn the_text_field_has_the_keyboard_until_tab_leaves_it() {
        let typing = |text: &str| View::Typing {
            text: text.into(),
            caret: 0,
            placeholder: String::new(),
            send: control(1, "Send"),
            mic: control(6, "Mic"),
        };
        let field = at(None, typing(""));
        assert_eq!(field[focused_node(&field).unwrap()].role, Role::Edit);
        assert_eq!(moved_to(&field, &at(None, typing("a"))), None);
        let send = at(Some(1), typing("a"));
        assert_eq!(send[moved_to(&field, &send).unwrap()].name, "Send");
    }

    #[test]
    fn tab_goes_in_the_order_a_screen_reader_reads() {
        let order: Vec<ControlId> = at(None, two_buttons())
            .iter()
            .filter_map(|n| n.control)
            .collect();
        assert_eq!(order, two_buttons().controls());
    }

    fn provider(view: View) -> Arc<Shared> {
        let (actions, _) = crossbeam_channel::unbounded();
        let shared = Shared::new(HWND(std::ptr::null_mut()), actions, IslandInput::Control);
        shared.update(
            &Scene {
                version: 1,
                view,
                ..Scene::default()
            },
            false,
        );
        shared
    }

    fn check(what: &str, call: impl FnOnce(*mut *mut c_void) -> HRESULT) {
        let mut out = STALE;
        assert_eq!(call(&mut out), S_OK, "{what}");
        assert!(out.is_null(), "{what} left the out-pointer as it was");
    }

    /// Every "there is none" must be S_OK with null written, through the real interface's vtable.
    #[test]
    fn a_provider_with_nothing_to_give_writes_null() {
        let shared = provider(error("x", &[], None));
        let root = shared.root_fragment();
        let element = shared.fragment(1, 0);
        let root_fragment: IRawElementProviderFragment = root.cast().unwrap();
        let root_simple: IRawElementProviderSimple = root.cast().unwrap();
        let root_root: IRawElementProviderFragmentRoot = root.cast().unwrap();
        let element_fragment: IRawElementProviderFragment = element.cast().unwrap();
        let element_simple: IRawElementProviderSimple = element.cast().unwrap();
        // SAFETY: each call is through a live interface's own vtable with a valid out-pointer.
        unsafe {
            check("root sibling", |out| {
                (root_fragment.vtable().Navigate)(
                    root_fragment.as_raw(),
                    NavigateDirection_NextSibling,
                    out,
                )
            });
            check("root pattern", |out| {
                (root_simple.vtable().GetPatternProvider)(
                    root_simple.as_raw(),
                    UIA_ScrollPatternId,
                    out,
                )
            });
            check("root focus", |out| {
                (root_root.vtable().GetFocus)(root_root.as_raw(), out)
            });
            check("element sibling", |out| {
                (element_fragment.vtable().Navigate)(
                    element_fragment.as_raw(),
                    NavigateDirection_NextSibling,
                    out,
                )
            });
            check("element child", |out| {
                (element_fragment.vtable().Navigate)(
                    element_fragment.as_raw(),
                    NavigateDirection_FirstChild,
                    out,
                )
            });
            check("element pattern", |out| {
                (element_simple.vtable().GetPatternProvider)(
                    element_simple.as_raw(),
                    UIA_ScrollPatternId,
                    out,
                )
            });
            check("element host", |out| {
                (element_simple.vtable().HostRawElementProvider)(element_simple.as_raw(), out)
            });
        }
    }

    /// A failure writes null too, and what it found still reaches the client.
    #[test]
    fn a_provider_that_fails_still_writes_null() {
        let shared = provider(error("x", &[], None));
        let stale: IRawElementProviderFragment = shared.fragment(99, 0).cast().unwrap();
        let mut out = STALE;
        // SAFETY: through a live interface's own vtable with a valid out-pointer.
        let hr = unsafe {
            (stale.vtable().Navigate)(stale.as_raw(), NavigateDirection_NextSibling, &mut out)
        };
        assert_eq!(hr, ELEMENT_NOT_AVAILABLE);
        assert!(out.is_null());
    }

    fn control(id: u32, label: &str) -> Control {
        Control {
            id: ControlId(id),
            label: label.into(),
            primary: false,
        }
    }

    /// The tree as text, one element a line, indented under its parent.
    fn dump(view: View) -> String {
        let list = nodes(&Scene {
            version: 1,
            view,
            ..Scene::default()
        });
        list.iter()
            .map(|n| {
                let indent = if n.parent.is_some() { "  " } else { "" };
                let invoke = if n.control.is_some() { " invoke" } else { "" };
                let live = match n.live {
                    Some(true) => " assertive",
                    Some(false) => " polite",
                    None => "",
                };
                format!("{indent}{:?} {:?}{invoke}{live}\n", n.role, n.name)
            })
            .collect()
    }

    #[test]
    fn the_announcement_goes_on_the_first_live_element() {
        let list = nodes(&Scene {
            version: 1,
            view: View::Done {
                line: "Done".into(),
                receipt: None,
                undo: None,
            },
            ..Scene::default()
        });
        assert_eq!(live_node(&list), Some(0));
        let list = nodes(&Scene {
            version: 1,
            view: View::Typing {
                text: "x".into(),
                caret: 1,
                placeholder: String::new(),
                send: control(1, "Send"),
                mic: control(6, "Mic"),
            },
            ..Scene::default()
        });
        assert_eq!(live_node(&list), None);
    }

    #[test]
    fn the_tree_of_each_state() {
        assert_eq!(dump(View::Empty), "");
        assert_eq!(
            dump(View::Listening {
                session: false,
                transcript: "open".into()
            }),
            "Text \"open\" assertive\n"
        );
        assert_eq!(
            dump(View::Typing {
                text: "open".into(),
                caret: 4,
                placeholder: "Type".into(),
                send: control(1, "Send"),
                mic: control(6, "Mic"),
            }),
            "Edit \"open\"\nButton \"Mic\" invoke\nButton \"Send\" invoke\n"
        );
        assert_eq!(
            dump(View::Thinking {
                transcript: "open".into()
            }),
            "Text \"open\" polite\n"
        );
        assert_eq!(
            dump(View::Cards {
                header: Some("2 waiting".into()),
                cards: vec![CardView {
                    title: "WhatsApp â†’ Mom".into(),
                    body: "hi".into(),
                    options: vec![control(18, "One")],
                    buttons: vec![control(17, "Cancel"), control(16, "Send it")],
                    ..CardView::default()
                }],
                note: Some("This card needs".into()),
                reply_line: None,
            }),
            "Text \"2 waiting\" polite\nGroup \"WhatsApp â†’ Mom\"\n  Text \"hi\"\n  ListItem \"One\" invoke\n  Button \"Cancel\" invoke\n  Button \"Send it\" invoke\nText \"This card needs\" polite\n"
        );
        assert_eq!(
            dump(View::Folded(control(8, "1 message waiting"))),
            "Button \"1 message waiting\" invoke\n"
        );
        assert_eq!(
            dump(View::Progress {
                open: false,
                title: "Open an app".into(),
                steps: vec![StepView {
                    line: "Open".into(),
                    state: StepState::Running
                }],
                others: vec![TaskView {
                    title: "Copy".into(),
                    note: "step 1 of 2".into(),
                    stop: control(7, "Stop"),
                }],
                stops: vec![control(2, "Stop")],
            }),
            "Text \"Open an app\" polite\nText \"Open, running\"\nGroup \"Copy\"\n  Text \"step 1 of 2\"\n  Button \"Stop\" invoke\nButton \"Stop\" invoke\n"
        );
        assert_eq!(
            dump(View::Done {
                line: "Done".into(),
                receipt: Some("r".into()),
                undo: Some(control(3, "Undo")),
            }),
            "Text \"Done\" polite\nText \"r\"\nButton \"Undo\" invoke\n"
        );
        assert_eq!(dump(error("No", &[], None)), "Text \"No\" polite\n");
        assert_eq!(
            dump(error(
                "No",
                &["Step 1", "Code: busy"],
                Some(control(4, "Hide details"))
            )),
            "Text \"No\" polite\nText \"Step 1\"\nText \"Code: busy\"\nButton \"Hide details\" invoke\n"
        );
    }
}
