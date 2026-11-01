//! The island for screen readers and other accessibility clients: a pure tree built from the scene,
//! and the COM provider over it. UI Automation may call a provider on any thread, so a provider only
//! reads the shared tree and posts what the client asked for to the UI thread.

#![allow(non_upper_case_globals)] // The bindings name UI Automation constants as Windows does.

use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, PoisonError};

use cay_platform::{ControlId, IslandInput, Scene, StepState, View};
use crossbeam_channel::Sender;
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::{
    Assertive, IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, IValueProvider, IValueProvider_Impl, NavigateDirection,
    NavigateDirection_FirstChild, NavigateDirection_LastChild, NavigateDirection_NextSibling,
    NavigateDirection_Parent, NavigateDirection_PreviousSibling, Polite, ProviderOptions,
    ProviderOptions_ServerSideProvider, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId,
    UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsKeyboardFocusablePropertyId, UIA_ListItemControlTypeId, UIA_LiveRegionChangedEventId,
    UIA_LiveSettingPropertyId, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
    UIA_PaneControlTypeId, UIA_TextControlTypeId, UIA_ValuePatternId, UiaAppendRuntimeId,
    UiaClientsAreListening, UiaHostProviderFromHwnd, UiaRaiseAutomationEvent, UiaRect,
    UiaReturnRawElementProvider,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PostMessageW};
use windows::core::{BOOL, BSTR, Error, HRESULT, IUnknown, Interface, PCWSTR, Result as ComResult};
use windows_core::{ComObjectInner, IUnknownImpl, implement};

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
}

fn node(role: Role, name: &str, parent: Option<usize>) -> Node {
    Node {
        role,
        name: name.to_string(),
        parent,
        control: None,
        live: None,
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
        View::Typing { text, send, .. } => {
            out.push(node(Role::Edit, text, None));
            out.push(button(send.id, &send.label, None));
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
        View::Progress { title, steps, stop } => {
            out.push(live(title, false));
            for s in steps {
                let state = match s.state {
                    StepState::Done => "done",
                    StepState::Running => "running",
                    StepState::Todo => "to do",
                };
                out.push(node(Role::Text, &format!("{}, {state}", s.line), None));
            }
            out.push(button(stop.id, &stop.label, None));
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
        View::Error { line } => out.push(live(line, false)),
    }
    out
}

/// What the providers read and where they send what a client asked for.
pub(super) struct Shared {
    hwnd: usize,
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
    pub fn new(hwnd: HWND, actions: Sender<IslandInput>) -> Arc<Shared> {
        Arc::new(Shared {
            hwnd: hwnd.0 as usize,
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
        let mut r = RECT::default();
        // SAFETY: `r` is valid for writing; a dead handle fails and leaves it empty.
        let _ = unsafe { GetWindowRect(self.hwnd(), &mut r) };
        UiaRect {
            left: f64::from(r.left),
            top: f64::from(r.top),
            width: f64::from(r.right - r.left),
            height: f64::from(r.bottom - r.top),
        }
    }

    /// Replaces the tree. With a new kind of view it raises the live-region event once, so a screen
    /// reader announces a change of state and not every key typed.
    pub fn update(self: &Arc<Self>, scene: &Scene, new_state: bool) {
        {
            let mut t = self.tree();
            t.version = scene.version;
            t.nodes = nodes(scene);
        }
        // SAFETY: takes no arguments and only reads.
        if new_state && unsafe { UiaClientsAreListening() }.as_bool() {
            let root: IRawElementProviderSimple = Root {
                shared: self.clone(),
            }
            .into_object()
            .into_interface();
            // SAFETY: the provider is alive for the call.
            let _ = unsafe { UiaRaiseAutomationEvent(&root, UIA_LiveRegionChangedEventId) };
        }
    }

    fn fragment(self: &Arc<Self>, version: u64, index: usize) -> IRawElementProviderFragment {
        Element {
            shared: self.clone(),
            version,
            index,
        }
        .into_object()
        .into_interface()
    }

    fn root_fragment(self: &Arc<Self>) -> IRawElementProviderFragment {
        Root {
            shared: self.clone(),
        }
        .into_object()
        .into_interface()
    }
}

/// Answers `WM_GETOBJECT` for the island's root.
pub(super) fn answer(shared: &Arc<Shared>, hwnd: HWND, wp: WPARAM, lp: LPARAM) -> isize {
    let root: IRawElementProviderSimple = Root {
        shared: shared.clone(),
    }
    .into_object()
    .into_interface();
    // SAFETY: passes the message's own arguments, as this call requires.
    unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, &root) }.0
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

/// The island itself: a `Pane` named "Cay".
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot
)]
struct Root {
    shared: Arc<Shared>,
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> ComResult<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }
    fn GetPatternProvider(&self, _: UIA_PATTERN_ID) -> ComResult<IUnknown> {
        Err(Error::empty())
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> ComResult<VARIANT> {
        Ok(match id {
            UIA_NamePropertyId => v_bstr("Cay"),
            UIA_ControlTypePropertyId => v_i4(UIA_PaneControlTypeId.0),
            _ => VARIANT::default(),
        })
    }
    fn HostRawElementProvider(&self) -> ComResult<IRawElementProviderSimple> {
        // SAFETY: the handle is this island's window; a dead one fails.
        unsafe { UiaHostProviderFromHwnd(self.shared.hwnd()) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> ComResult<IRawElementProviderFragment> {
        let t = self.shared.tree();
        let children: Vec<usize> = (0..t.nodes.len())
            .filter(|&i| t.nodes[i].parent.is_none())
            .collect();
        let pick = match direction {
            NavigateDirection_FirstChild => children.first(),
            NavigateDirection_LastChild => children.last(),
            _ => None,
        };
        match pick {
            Some(&i) => Ok(self.shared.fragment(t.version, i)),
            None => Err(Error::empty()),
        }
    }
    fn GetRuntimeId(&self) -> ComResult<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn BoundingRectangle(&self) -> ComResult<UiaRect> {
        Ok(UiaRect::default())
    }
    fn GetEmbeddedFragmentRoots(&self) -> ComResult<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> ComResult<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> ComResult<IRawElementProviderFragmentRoot> {
        self.shared.root_fragment().cast()
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, _: f64, _: f64) -> ComResult<IRawElementProviderFragment> {
        Ok(self.shared.root_fragment())
    }
    fn GetFocus(&self) -> ComResult<IRawElementProviderFragment> {
        Err(Error::empty())
    }
}

/// One node of the tree, valid for the scene it was made from.
#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider,
    IValueProvider
)]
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
}

impl IRawElementProviderSimple_Impl for Element_Impl {
    fn ProviderOptions(&self) -> ComResult<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }
    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> ComResult<IUnknown> {
        let n = self.node()?;
        let wanted = match id {
            UIA_InvokePatternId => n.control.is_some(),
            UIA_ValuePatternId => n.role == Role::Edit,
            _ => false,
        };
        if !wanted {
            return Err(Error::empty());
        }
        let me: IRawElementProviderSimple = self.to_object().into_interface();
        me.cast()
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> ComResult<VARIANT> {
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
            UIA_IsKeyboardFocusablePropertyId => v_bool(n.control.is_some()),
            _ => VARIANT::default(),
        })
    }
    fn HostRawElementProvider(&self) -> ComResult<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IRawElementProviderFragment_Impl for Element_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> ComResult<IRawElementProviderFragment> {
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
                None => return Ok(self.shared.root_fragment()),
            },
            NavigateDirection_NextSibling => here.and_then(|h| siblings.get(h + 1)).copied(),
            NavigateDirection_PreviousSibling => here.filter(|&h| h > 0).map(|h| siblings[h - 1]),
            NavigateDirection_FirstChild => children.first().copied(),
            NavigateDirection_LastChild => children.last().copied(),
            _ => None,
        };
        match pick {
            Some(i) => Ok(self.shared.fragment(t.version, i)),
            None => Err(Error::empty()),
        }
    }
    fn GetRuntimeId(&self) -> ComResult<*mut SAFEARRAY> {
        runtime_id(self.index as i32 + 1)
    }
    fn BoundingRectangle(&self) -> ComResult<UiaRect> {
        Ok(self.shared.rect())
    }
    fn GetEmbeddedFragmentRoots(&self) -> ComResult<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> ComResult<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> ComResult<IRawElementProviderFragmentRoot> {
        self.shared.root_fragment().cast()
    }
}

impl IInvokeProvider_Impl for Element_Impl {
    fn Invoke(&self) -> ComResult<()> {
        let id = self.node()?.control.ok_or_else(unavailable)?;
        self.shared.post(IslandInput::Control(id))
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
    use cay_platform::{CardView, Control, StepView};

    use super::*;

    fn control(id: u32, label: &str) -> Control {
        Control {
            id: ControlId(id),
            label: label.into(),
            primary: false,
        }
    }

    /// The tree as text, one element a line, indented under its parent.
    fn dump(view: View) -> String {
        let list = nodes(&Scene { version: 1, view });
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
            }),
            "Edit \"open\"\nButton \"Send\" invoke\n"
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
                    title: "WhatsApp → Mom".into(),
                    body: "hi".into(),
                    options: vec![control(18, "One")],
                    buttons: vec![control(17, "Cancel"), control(16, "Send it")],
                    ..CardView::default()
                }],
                note: Some("This card needs".into()),
                reply_line: None,
            }),
            "Text \"2 waiting\" polite\nGroup \"WhatsApp → Mom\"\n  Text \"hi\"\n  ListItem \"One\" invoke\n  Button \"Cancel\" invoke\n  Button \"Send it\" invoke\nText \"This card needs\" polite\n"
        );
        assert_eq!(
            dump(View::Progress {
                title: "Open an app".into(),
                steps: vec![StepView {
                    line: "Open".into(),
                    state: StepState::Running
                }],
                stop: control(2, "Stop"),
            }),
            "Text \"Open an app\" polite\nText \"Open, running\"\nButton \"Stop\" invoke\n"
        );
        assert_eq!(
            dump(View::Done {
                line: "Done".into(),
                receipt: Some("r".into()),
                undo: Some(control(3, "Undo")),
            }),
            "Text \"Done\" polite\nText \"r\"\nButton \"Undo\" invoke\n"
        );
        assert_eq!(
            dump(View::Error { line: "No".into() }),
            "Text \"No\" polite\n"
        );
    }
}
