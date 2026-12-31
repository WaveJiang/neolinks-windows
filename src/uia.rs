//! Server-side UI Automation providers for the window and its visible buttons.
//!
//! UIA may call these COM methods from arbitrary RPC threads. Providers therefore
//! never touch `RefCell<App>` or `Model`; they only read/write a shared
//! `Arc<Mutex<UiaSnapshot>>` of plain Rust data and post `WM_APP` messages back to
//! the UI thread for Invoke and SetFocus actions.

use crate::{
    view::{Action, ControlId},
    Model,
};
use std::{
    ffi::c_void,
    mem::offset_of,
    ptr,
    sync::{
        atomic::{fence, AtomicU32, Ordering},
        Arc, Mutex, MutexGuard,
    },
};
use windows::{
    core::{IUnknown_Vtbl, Interface, GUID, HRESULT},
    Win32::{
        Foundation::{
            E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER, HWND, LPARAM, LRESULT, POINT, S_OK, WPARAM,
        },
        Graphics::Gdi::ClientToScreen,
        System::{
            Com::SAFEARRAY,
            Ole::{
                SafeArrayAccessData, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayUnaccessData,
            },
            Variant::{VARIANT, VT_I4},
        },
        UI::{
            Accessibility::{
                IInvokeProvider_Vtbl, IRawElementProviderFragmentRoot_Vtbl,
                IRawElementProviderFragment_Vtbl, IRawElementProviderSimple_Vtbl,
                NavigateDirection, NavigateDirection_FirstChild, NavigateDirection_LastChild,
                NavigateDirection_NextSibling, NavigateDirection_Parent,
                NavigateDirection_PreviousSibling, ProviderOptions,
                ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading,
                UIA_AutomationIdPropertyId, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId,
                UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId,
                UIA_IsContentElementPropertyId, UIA_IsControlElementPropertyId,
                UIA_IsEnabledPropertyId, UIA_IsInvokePatternAvailablePropertyId,
                UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_NamePropertyId,
                UIA_NativeWindowHandlePropertyId, UIA_WindowControlTypeId, UiaAppendRuntimeId,
                UiaRect, UiaRootObjectId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
            },
            WindowsAndMessaging::{GetWindowRect, PostMessageW, SetForegroundWindow, WM_APP},
        },
    },
};

pub(crate) const UIA_INVOKE: u32 = WM_APP + 24;
pub(crate) const UIA_FOCUS: u32 = WM_APP + 25;
pub(crate) const ROOT_FOCUS_SENTINEL: u32 = u32::MAX;

const WINDOW_AUTOMATION_ID: &str = "NeoLinks.Window";
const ROOT_RUNTIME_ID: i32 = 0x4E4C_0001;
const BUTTON_RUNTIME_BASE: i32 = 0x4E4C_1000;

const E_OUT_OF_MEMORY: HRESULT = E_OUTOFMEMORY;
const S_OK_VALUE: HRESULT = S_OK;

#[link(name = "uiautomationcore")]
extern "system" {
    fn UiaReturnRawElementProvider(
        hwnd: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
        el: *mut c_void,
    ) -> LRESULT;
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UiaNode {
    pub control_index: u32,
    pub automation_id: String,
    pub name: String,
    pub enabled: bool,
    pub offscreen: bool,
    pub rect: UiaRect,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UiaSnapshot {
    pub window_rect: UiaRect,
    pub window_name: String,
    pub window_focused: bool,
    pub focused: Option<u32>,
    pub nodes: Vec<UiaNode>,
}

impl UiaSnapshot {
    fn position_of(&self, control_index: u32) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| n.control_index == control_index)
    }

    fn node(&self, control_index: u32) -> Option<UiaNode> {
        self.nodes
            .iter()
            .find(|n| n.control_index == control_index)
            .cloned()
    }

    /// Adjacent node action without wrapping at either end.
    fn sibling_control(&self, control_index: u32, step: isize) -> Option<u32> {
        let pos = self.position_of(control_index)?;
        let next = pos.checked_add_signed(step)?;
        self.nodes.get(next).map(|n| n.control_index)
    }

    fn hit_test(&self, x: f64, y: f64) -> Option<u32> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.nodes.iter().find_map(|n| {
            let r = &n.rect;
            if r.width > 0.
                && r.height > 0.
                && x >= r.left
                && x < r.left + r.width
                && y >= r.top
                && y < r.top + r.height
            {
                Some(n.control_index)
            } else {
                None
            }
        })
    }
}

pub(crate) type Shared = Arc<Mutex<UiaSnapshot>>;

pub(crate) fn shared() -> Shared {
    Arc::new(Mutex::new(UiaSnapshot::default()))
}

fn lock_snapshot(shared: &Shared) -> MutexGuard<'_, UiaSnapshot> {
    shared.lock().unwrap_or_else(|err| err.into_inner())
}

pub(crate) fn update_snapshot(shared: &Shared, m: &Model, hwnd: HWND) {
    *lock_snapshot(shared) = build_snapshot(m, hwnd);
}

pub(crate) fn action_key(action: Action) -> &'static str {
    match action {
        Action::Live => "Live",
        Action::Gif => "Gif",
        Action::Mute => "Mute",
        Action::Open => "Open",
        Action::Film => "Film",
        Action::Prev => "Prev",
        Action::Next => "Next",
        Action::Out => "Out",
        Action::Actual => "Actual",
        Action::In => "In",
        Action::Fit => "Fit",
        Action::Rotate => "Rotate",
        Action::Full => "Full",
        Action::Theme => "Theme",
        Action::Info => "Info",
        Action::More => "More",
        Action::CopyImage => "CopyImage",
        Action::CopyName => "CopyName",
        Action::CopyPath => "CopyPath",
        Action::RevealFile => "RevealFile",
        Action::OpenFolder => "OpenFolder",
        Action::Sort => "Sort",
        Action::Back => "Back",
        Action::Forward => "Forward",
        Action::Slideshow => "Slideshow",
        Action::Delete => "Delete",
        Action::Rename => "Rename",
        Action::CloseInfo => "CloseInfo",
        Action::OpenMap => "OpenMap",
        Action::Retry => "Retry",
    }
}

/// Stable AutomationId suffix for a unique control slot. Error-card controls
/// get their own ids so they cannot alias same-action toolbar buttons.
pub(crate) fn control_key(id: ControlId) -> &'static str {
    match id {
        ControlId::Action(action) => action_key(action),
        ControlId::ErrorRetry => "ErrorRetry",
        ControlId::ErrorNext => "ErrorNext",
    }
}

/// UI thread only: snapshot current geometry in physical screen coordinates.
pub(crate) fn build_snapshot(m: &Model, hwnd: HWND) -> UiaSnapshot {
    let mut wr = windows::Win32::Foundation::RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut wr) };
    let window_rect = UiaRect {
        left: wr.left as f64,
        top: wr.top as f64,
        width: (wr.right - wr.left).max(0) as f64,
        height: (wr.bottom - wr.top).max(0) as f64,
    };
    let mut origin = POINT::default();
    let _ = unsafe { ClientToScreen(hwnd, &mut origin) };
    let full = m.layout().full;
    let dark = m.theme.dark();
    let lang = m.lang;
    let chrome_alpha = m.chrome_alpha();
    let layout_empty = m.layout().empty;
    let nodes = m
        .focusables()
        .into_iter()
        .map(|b| {
            let left = origin.x as f64 + (b.x - b.width / 2.) as f64;
            let top = origin.y as f64 + (b.y - b.height / 2.) as f64;
            // Toolbar and LIVE badge buttons fade out with chrome; info panel
            // controls and welcome-screen buttons stay visible independently.
            let stays_visible = matches!(
                b.action,
                Action::CloseInfo
                    | Action::CopyName
                    | Action::CopyPath
                    | Action::RevealFile
                    | Action::OpenMap
            );
            let offscreen = !stays_visible && !layout_empty && chrome_alpha <= 0.01;
            UiaNode {
                control_index: b.id.index() as u32,
                automation_id: format!("NeoLinks.Button.{}", control_key(b.id)),
                name: b.action.caption(lang, full, dark).0.to_string(),
                enabled: true,
                offscreen,
                rect: UiaRect {
                    left,
                    top,
                    width: b.width as f64,
                    height: b.height as f64,
                },
            }
        })
        .collect();
    // UI thread only: real Win32 keyboard focus of our window.
    let window_focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() } == hwnd;
    UiaSnapshot {
        window_rect,
        window_name: "NeoLinks".to_string(),
        window_focused,
        focused: m.focus.map(|id| id.index() as u32),
        nodes,
    }
}

// ---------------------------------------------------------------------------
// Provider COM object (root or button)
// ---------------------------------------------------------------------------

#[repr(C)]
struct Provider {
    // Offset 0: IRawElementProviderSimple interface pointer.
    simple_vtbl: &'static IRawElementProviderSimple_Vtbl,
    frag_vtbl: &'static IRawElementProviderFragment_Vtbl,
    root_vtbl: &'static IRawElementProviderFragmentRoot_Vtbl,
    refs: AtomicU32,
    is_root: bool,
    control_index: u32,
    hwnd: HWND,
    shared: Shared,
    fallback: UiaNode,
}

const FRAG_OFFSET: usize = offset_of!(Provider, frag_vtbl);
const ROOT_OFFSET: usize = offset_of!(Provider, root_vtbl);

fn simple_ptr(base: *mut Provider) -> *mut c_void {
    base.cast::<c_void>()
}

fn frag_ptr(base: *mut Provider) -> *mut c_void {
    unsafe { base.cast::<u8>().add(FRAG_OFFSET).cast::<c_void>() }
}

fn root_ptr(base: *mut Provider) -> *mut c_void {
    unsafe { base.cast::<u8>().add(ROOT_OFFSET).cast::<c_void>() }
}

unsafe fn base_from_frag(this: *mut c_void) -> *mut Provider {
    (this as *mut u8).sub(FRAG_OFFSET).cast::<Provider>()
}

unsafe fn base_from_root(this: *mut c_void) -> *mut Provider {
    (this as *mut u8).sub(ROOT_OFFSET).cast::<Provider>()
}

unsafe fn add_ref_base(base: *mut Provider) -> u32 {
    (*base).refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe fn release_base(base: *mut Provider) -> u32 {
    let prev = (*base).refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        fence(Ordering::Acquire);
        drop(Box::from_raw(base));
        0
    } else {
        prev - 1
    }
}

fn new_root(hwnd: HWND, shared: Shared) -> *mut Provider {
    Box::into_raw(Box::new(Provider {
        simple_vtbl: &SIMPLE_VTBL,
        frag_vtbl: &FRAG_VTBL,
        root_vtbl: &ROOT_VTBL,
        refs: AtomicU32::new(1),
        is_root: true,
        control_index: 0,
        hwnd,
        shared,
        fallback: root_fallback_node(),
    }))
}

fn new_button(hwnd: HWND, shared: Shared, fallback: UiaNode) -> *mut Provider {
    let control_index = fallback.control_index;
    Box::into_raw(Box::new(Provider {
        simple_vtbl: &SIMPLE_VTBL,
        frag_vtbl: &FRAG_VTBL,
        root_vtbl: &ROOT_VTBL,
        refs: AtomicU32::new(1),
        is_root: false,
        control_index,
        hwnd,
        shared,
        fallback,
    }))
}

fn root_fallback_node() -> UiaNode {
    UiaNode {
        control_index: u32::MAX,
        automation_id: WINDOW_AUTOMATION_ID.to_string(),
        name: "NeoLinks".to_string(),
        enabled: true,
        offscreen: false,
        rect: UiaRect::default(),
    }
}

fn button_from_snapshot(hwnd: HWND, shared: &Shared, control_index: u32) -> Option<*mut Provider> {
    let node = lock_snapshot(shared).node(control_index)?;
    Some(new_button(hwnd, shared.clone(), node))
}

fn property_variant(p: &Provider, snapshot: &UiaSnapshot, property: i32) -> Option<VARIANT> {
    let node_prop = !p.is_root;
    let node = if node_prop {
        snapshot.node(p.control_index)
    } else {
        None
    };
    match property {
        x if x == UIA_NamePropertyId.0 => {
            if p.is_root {
                Some(VARIANT::from(snapshot.window_name.as_str()))
            } else {
                let name = node
                    .as_ref()
                    .map(|n| n.name.as_str())
                    .unwrap_or(p.fallback.name.as_str());
                Some(VARIANT::from(name))
            }
        }
        x if x == UIA_AutomationIdPropertyId.0 => {
            if p.is_root {
                Some(VARIANT::from(WINDOW_AUTOMATION_ID))
            } else {
                let id = node
                    .as_ref()
                    .map(|n| n.automation_id.as_str())
                    .unwrap_or(p.fallback.automation_id.as_str());
                Some(VARIANT::from(id))
            }
        }
        x if x == UIA_ControlTypePropertyId.0 => Some(VARIANT::from(if p.is_root {
            UIA_WindowControlTypeId.0
        } else {
            UIA_ButtonControlTypeId.0
        })),
        x if x == UIA_IsControlElementPropertyId.0 || x == UIA_IsContentElementPropertyId.0 => {
            Some(VARIANT::from(true))
        }
        x if x == UIA_IsKeyboardFocusablePropertyId.0 => Some(VARIANT::from(if p.is_root {
            true
        } else {
            node.as_ref().map(|n| n.enabled).unwrap_or(false)
        })),
        x if x == UIA_IsEnabledPropertyId.0 => Some(VARIANT::from(if p.is_root {
            true
        } else {
            node.map(|n| n.enabled).unwrap_or(false)
        })),
        x if x == UIA_IsOffscreenPropertyId.0 => Some(VARIANT::from(if p.is_root {
            false
        } else {
            node.as_ref().map(|n| n.offscreen).unwrap_or(true)
        })),
        x if x == UIA_HasKeyboardFocusPropertyId.0 => Some(VARIANT::from(if p.is_root {
            snapshot.window_focused && snapshot.focused.is_none()
        } else {
            snapshot.focused == Some(p.control_index)
        })),
        x if x == UIA_NativeWindowHandlePropertyId.0 && p.is_root => {
            Some(VARIANT::from(p.hwnd.0 as isize as i32))
        }
        x if x == UIA_IsInvokePatternAvailablePropertyId.0 && !p.is_root => {
            Some(VARIANT::from(true))
        }
        _ => None,
    }
}

unsafe fn simple_qi_common(
    base: *mut Provider,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if base.is_null() || iid.is_null() {
        return E_POINTER;
    }
    let iid_ref = &*iid;
    let target =
        if iid_ref == &<windows::core::IUnknown as Interface>::IID || iid_ref == &simple_iid() {
            simple_ptr(base)
        } else if iid_ref == &frag_iid() {
            frag_ptr(base)
        } else if iid_ref == &root_iid() && (*base).is_root {
            root_ptr(base)
        } else {
            return E_NOINTERFACE;
        };
    add_ref_base(base);
    out.write(target);
    S_OK_VALUE
}

fn simple_iid() -> GUID {
    <windows::Win32::UI::Accessibility::IRawElementProviderSimple as Interface>::IID
}

fn frag_iid() -> GUID {
    <windows::Win32::UI::Accessibility::IRawElementProviderFragment as Interface>::IID
}

fn root_iid() -> GUID {
    <windows::Win32::UI::Accessibility::IRawElementProviderFragmentRoot as Interface>::IID
}

fn invoke_iid() -> GUID {
    <windows::Win32::UI::Accessibility::IInvokeProvider as Interface>::IID
}

unsafe extern "system" fn simple_qi(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe { simple_qi_common(this.cast(), iid, out) }
}

unsafe extern "system" fn simple_add_ref(this: *mut c_void) -> u32 {
    unsafe { add_ref_base(this.cast()) }
}

unsafe extern "system" fn simple_release(this: *mut c_void) -> u32 {
    unsafe { release_base(this.cast()) }
}

unsafe extern "system" fn frag_qi(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe { simple_qi_common(base_from_frag(this), iid, out) }
}

unsafe extern "system" fn frag_add_ref(this: *mut c_void) -> u32 {
    unsafe { add_ref_base(base_from_frag(this)) }
}

unsafe extern "system" fn frag_release(this: *mut c_void) -> u32 {
    unsafe { release_base(base_from_frag(this)) }
}

unsafe extern "system" fn root_qi(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe { simple_qi_common(base_from_root(this), iid, out) }
}

unsafe extern "system" fn root_add_ref(this: *mut c_void) -> u32 {
    unsafe { add_ref_base(base_from_root(this)) }
}

unsafe extern "system" fn root_release(this: *mut c_void) -> u32 {
    unsafe { release_base(base_from_root(this)) }
}

unsafe extern "system" fn provider_options(
    this: *mut c_void,
    out: *mut ProviderOptions,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if this.is_null() {
        return E_POINTER;
    }
    out.write(ProviderOptions(
        ProviderOptions_ServerSideProvider.0 | ProviderOptions_UseComThreading.0,
    ));
    S_OK_VALUE
}

unsafe extern "system" fn get_pattern_provider(
    this: *mut c_void,
    patternid: UIA_PATTERN_ID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if this.is_null() {
        return E_POINTER;
    }
    let base = this.cast::<Provider>();
    if !(*base).is_root && patternid.0 == UIA_InvokePatternId.0 {
        let invoke = Box::into_raw(Box::new(Invoke {
            vtbl: &INVOKE_VTBL,
            refs: AtomicU32::new(1),
            hwnd: (*base).hwnd,
            control_index: (*base).control_index,
        }));
        out.write(invoke.cast::<c_void>());
    }
    S_OK_VALUE
}

unsafe extern "system" fn get_property_value(
    this: *mut c_void,
    propertyid: UIA_PROPERTY_ID,
    out: *mut VARIANT,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if this.is_null() {
        out.write(VARIANT::default());
        return E_POINTER;
    }
    let value = {
        let base = &*this.cast::<Provider>();
        let snapshot = lock_snapshot(&base.shared);
        property_variant(base, &snapshot, propertyid.0).unwrap_or_default()
    };
    out.write(value);
    S_OK_VALUE
}

unsafe extern "system" fn host_raw_element_provider(
    _this: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    S_OK_VALUE
}

unsafe extern "system" fn frag_navigate(
    this: *mut c_void,
    direction: NavigateDirection,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if this.is_null() {
        return E_POINTER;
    }
    let base = base_from_frag(this);
    let hwnd = (*base).hwnd;
    let shared = (*base).shared.clone();
    let d = direction.0;
    if (*base).is_root {
        if d == NavigateDirection_FirstChild.0 {
            let first = lock_snapshot(&shared)
                .nodes
                .first()
                .map(|n| n.control_index);
            if let Some(control_index) = first {
                if let Some(btn) = button_from_snapshot(hwnd, &shared, control_index) {
                    out.write(frag_ptr(btn));
                }
            }
        } else if d == NavigateDirection_LastChild.0 {
            let last = lock_snapshot(&shared).nodes.last().map(|n| n.control_index);
            if let Some(control_index) = last {
                if let Some(btn) = button_from_snapshot(hwnd, &shared, control_index) {
                    out.write(frag_ptr(btn));
                }
            }
        }
        return S_OK_VALUE;
    }
    if d == NavigateDirection_Parent.0 {
        let root_base = new_root(hwnd, shared);
        out.write(frag_ptr(root_base));
    } else if d == NavigateDirection_NextSibling.0 || d == NavigateDirection_PreviousSibling.0 {
        let step: isize = if d == NavigateDirection_NextSibling.0 {
            1
        } else {
            -1
        };
        let next_action = lock_snapshot(&shared).sibling_control((*base).control_index, step);
        if let Some(next_action) = next_action {
            if let Some(btn) = button_from_snapshot(hwnd, &shared, next_action) {
                out.write(frag_ptr(btn));
            }
        }
    }
    S_OK_VALUE
}

unsafe fn write_runtime_id(id: i32, out: *mut *mut SAFEARRAY) -> HRESULT {
    let array = SafeArrayCreateVector(VT_I4, 0, 2);
    if array.is_null() {
        return E_OUT_OF_MEMORY;
    }
    let mut data: *mut c_void = ptr::null_mut();
    if SafeArrayAccessData(array, &mut data).is_err() || data.is_null() {
        let _ = SafeArrayDestroy(array);
        return E_OUT_OF_MEMORY;
    }
    let ints = data.cast::<i32>();
    ints.write(UiaAppendRuntimeId as i32);
    ints.add(1).write(id);
    let _ = SafeArrayUnaccessData(array);
    out.write(array);
    S_OK_VALUE
}

unsafe extern "system" fn frag_runtime_id(this: *mut c_void, out: *mut *mut SAFEARRAY) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if this.is_null() {
        return E_POINTER;
    }
    let base = &*base_from_frag(this);
    let id = if base.is_root {
        ROOT_RUNTIME_ID
    } else {
        BUTTON_RUNTIME_BASE.saturating_add(base.control_index as i32)
    };
    unsafe { write_runtime_id(id, out) }
}

unsafe extern "system" fn frag_bounding_rectangle(this: *mut c_void, out: *mut UiaRect) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if this.is_null() {
        return E_POINTER;
    }
    let base = &*base_from_frag(this);
    let snapshot = lock_snapshot(&base.shared);
    let rect = if base.is_root {
        snapshot.window_rect
    } else {
        snapshot
            .node(base.control_index)
            .map(|n| n.rect)
            .unwrap_or(base.fallback.rect)
    };
    out.write(rect);
    S_OK_VALUE
}

unsafe extern "system" fn frag_embedded_fragment_roots(
    _this: *mut c_void,
    out: *mut *mut SAFEARRAY,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    S_OK_VALUE
}

unsafe fn post_uia_message(hwnd: HWND, msg: u32, wp: usize) -> HRESULT {
    match unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(0)) } {
        Ok(()) => S_OK_VALUE,
        Err(err) => err.code(),
    }
}

unsafe extern "system" fn frag_set_focus(this: *mut c_void) -> HRESULT {
    if this.is_null() {
        return E_POINTER;
    }
    let base = &*base_from_frag(this);
    let target = if base.is_root {
        ROOT_FOCUS_SENTINEL as usize
    } else {
        base.control_index as usize
    };
    unsafe { post_uia_message(base.hwnd, UIA_FOCUS, target) }
}

unsafe extern "system" fn frag_fragment_root(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if this.is_null() {
        return E_POINTER;
    }
    let base = base_from_frag(this);
    if (*base).is_root {
        add_ref_base(base);
        out.write(root_ptr(base));
    } else {
        let hwnd = (*base).hwnd;
        let shared = (*base).shared.clone();
        let root_base = new_root(hwnd, shared);
        out.write(root_ptr(root_base));
    }
    S_OK_VALUE
}

unsafe extern "system" fn root_element_from_point(
    this: *mut c_void,
    x: f64,
    y: f64,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if this.is_null() {
        return E_POINTER;
    }
    let base = base_from_root(this);
    let hwnd = (*base).hwnd;
    let shared = (*base).shared.clone();
    let hit = lock_snapshot(&shared).hit_test(x, y);
    if let Some(control_index) = hit {
        if let Some(btn) = button_from_snapshot(hwnd, &shared, control_index) {
            out.write(frag_ptr(btn));
            return S_OK_VALUE;
        }
    }
    add_ref_base(base);
    out.write(frag_ptr(base));
    S_OK_VALUE
}

unsafe extern "system" fn root_get_focus(this: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if this.is_null() {
        return E_POINTER;
    }
    let base = &*base_from_root(this);
    let (focused, window_focused) = {
        let snap = lock_snapshot(&base.shared);
        (snap.focused, snap.window_focused)
    };
    if let Some(control_index) = focused {
        if let Some(btn) = button_from_snapshot(base.hwnd, &base.shared, control_index) {
            out.write(frag_ptr(btn));
        }
    } else if window_focused {
        // Window itself holds keyboard focus (no focused button ring): return the
        // root's own fragment interface (IRawElementProviderFragment*).
        let raw_base = base_from_root(this);
        add_ref_base(raw_base);
        out.write(frag_ptr(raw_base));
    }
    S_OK_VALUE
}

static SIMPLE_VTBL: IRawElementProviderSimple_Vtbl = IRawElementProviderSimple_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: simple_qi,
        AddRef: simple_add_ref,
        Release: simple_release,
    },
    ProviderOptions: provider_options,
    GetPatternProvider: get_pattern_provider,
    GetPropertyValue: get_property_value,
    HostRawElementProvider: host_raw_element_provider,
};

static FRAG_VTBL: IRawElementProviderFragment_Vtbl = IRawElementProviderFragment_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: frag_qi,
        AddRef: frag_add_ref,
        Release: frag_release,
    },
    Navigate: frag_navigate,
    GetRuntimeId: frag_runtime_id,
    BoundingRectangle: frag_bounding_rectangle,
    GetEmbeddedFragmentRoots: frag_embedded_fragment_roots,
    SetFocus: frag_set_focus,
    FragmentRoot: frag_fragment_root,
};

static ROOT_VTBL: IRawElementProviderFragmentRoot_Vtbl = IRawElementProviderFragmentRoot_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: root_qi,
        AddRef: root_add_ref,
        Release: root_release,
    },
    ElementProviderFromPoint: root_element_from_point,
    GetFocus: root_get_focus,
};

// ---------------------------------------------------------------------------
// Invoke pattern provider
// ---------------------------------------------------------------------------

#[repr(C)]
struct Invoke {
    vtbl: &'static IInvokeProvider_Vtbl,
    refs: AtomicU32,
    hwnd: HWND,
    control_index: u32,
}

unsafe extern "system" fn invoke_qi(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    out.write(ptr::null_mut());
    if this.is_null() || iid.is_null() {
        return E_POINTER;
    }
    let iid_ref = &*iid;
    if iid_ref == &invoke_iid() || iid_ref == &<windows::core::IUnknown as Interface>::IID {
        unsafe {
            let invoke = this.cast::<Invoke>();
            (*invoke).refs.fetch_add(1, Ordering::Relaxed);
        }
        out.write(this);
        S_OK_VALUE
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn invoke_add_ref(this: *mut c_void) -> u32 {
    unsafe {
        let invoke = &*this.cast::<Invoke>();
        invoke.refs.fetch_add(1, Ordering::Relaxed) + 1
    }
}

unsafe extern "system" fn invoke_release(this: *mut c_void) -> u32 {
    if this.is_null() {
        return 0;
    }
    unsafe {
        let invoke = this.cast::<Invoke>();
        let prev = (*invoke).refs.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            fence(Ordering::Acquire);
            drop(Box::from_raw(invoke));
            0
        } else {
            prev - 1
        }
    }
}

unsafe extern "system" fn invoke_invoke(this: *mut c_void) -> HRESULT {
    if this.is_null() {
        return E_POINTER;
    }
    let invoke = unsafe { &*this.cast::<Invoke>() };
    unsafe { post_uia_message(invoke.hwnd, UIA_INVOKE, invoke.control_index as usize) }
}

static INVOKE_VTBL: IInvokeProvider_Vtbl = IInvokeProvider_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: invoke_qi,
        AddRef: invoke_add_ref,
        Release: invoke_release,
    },
    Invoke: invoke_invoke,
};

// ---------------------------------------------------------------------------
// Window message entry points (UI thread only)
// ---------------------------------------------------------------------------

/// Handles `WM_GETOBJECT` for `UiaRootObjectId`. Caller refreshes `shared` first.
pub(crate) unsafe fn handle_get_object(
    shared: &Shared,
    hwnd: HWND,
    wp: WPARAM,
    lp: LPARAM,
) -> Option<LRESULT> {
    if lp.0 as i32 != UiaRootObjectId {
        return None;
    }
    let base = new_root(hwnd, shared.clone());
    // UiaReturnRawElementProvider retains its own reference; release ours after return.
    let result = unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, simple_ptr(base)) };
    unsafe { release_base(base) };
    Some(result)
}

/// Releases UI Automation's per-window event-provider cache on `WM_DESTROY`.
pub(crate) unsafe fn cleanup_window(hwnd: HWND) {
    unsafe {
        UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), ptr::null_mut());
    }
}

pub(crate) fn is_root_focus_target(wp: usize) -> bool {
    wp as u32 == ROOT_FOCUS_SENTINEL
}

pub(crate) fn focus_target_control(wp: usize) -> Option<ControlId> {
    if is_root_focus_target(wp) {
        None
    } else {
        ControlId::from_index(wp)
    }
}

pub(crate) unsafe fn focus_window(hwnd: HWND) {
    let _ = unsafe { SetForegroundWindow(hwnd) };
    let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(hwnd)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> UiaSnapshot {
        let nodes = [(10u32, "A"), (11, "B"), (12, "C")]
            .into_iter()
            .enumerate()
            .map(|(i, (control_index, name))| {
                let left = 100. + i as f64 * 50.;
                UiaNode {
                    control_index,
                    automation_id: format!("NeoLinks.Button.{name}"),
                    name: name.to_string(),
                    enabled: true,
                    offscreen: false,
                    rect: UiaRect {
                        left,
                        top: 20.,
                        width: 40.,
                        height: 30.,
                    },
                }
            })
            .collect();
        UiaSnapshot {
            window_rect: UiaRect {
                left: 10.,
                top: 20.,
                width: 600.,
                height: 400.,
            },
            window_name: "NeoLinks".to_string(),
            window_focused: true,
            focused: Some(11),
            nodes,
        }
    }

    fn button_fallback(control_index: u32, name: &str, left: f64) -> UiaNode {
        UiaNode {
            control_index,
            automation_id: format!("NeoLinks.Button.{name}"),
            name: name.to_string(),
            enabled: true,
            offscreen: false,
            rect: UiaRect {
                left,
                top: 20.,
                width: 40.,
                height: 30.,
            },
        }
    }

    fn shared_with_sample() -> Shared {
        let shared = shared();
        *lock_snapshot(&shared) = sample_snapshot();
        shared
    }

    unsafe fn property_string(base: *mut Provider, id: i32) -> Option<String> {
        let mut v = VARIANT::default();
        let hr = unsafe { get_property_value(base.cast(), UIA_PROPERTY_ID(id), &mut v) };
        assert_eq!(hr, S_OK);
        if v.vt() != windows::Win32::System::Variant::VT_BSTR {
            return None;
        }
        windows::core::BSTR::try_from(&v)
            .ok()
            .map(|bs| bs.to_string())
    }

    unsafe fn read_runtime_id(frag: *mut c_void) -> i32 {
        let mut array: *mut SAFEARRAY = ptr::null_mut();
        assert_eq!(unsafe { frag_runtime_id(frag, &mut array) }, S_OK);
        assert!(!array.is_null());
        let mut data: *mut c_void = ptr::null_mut();
        assert!(unsafe { SafeArrayAccessData(array, &mut data) }.is_ok());
        assert!(!data.is_null());
        let ints = data.cast::<i32>();
        let header = unsafe { ints.read() };
        let id = unsafe { ints.add(1).read() };
        assert_eq!(header, UiaAppendRuntimeId as i32);
        assert!(unsafe { SafeArrayUnaccessData(array) }.is_ok());
        assert!(unsafe { SafeArrayDestroy(array) }.is_ok());
        id
    }

    #[test]
    fn snapshot_navigation_never_wraps_and_hit_test_is_bounded() {
        let snap = sample_snapshot();
        assert_eq!(snap.sibling_control(10, 1), Some(11));
        assert_eq!(snap.sibling_control(12, 1), None);
        assert_eq!(snap.sibling_control(10, -1), None);
        assert_eq!(snap.sibling_control(999, 1), None);
        assert_eq!(snap.sibling_control(11, isize::MIN), None);
        assert_eq!(snap.sibling_control(11, isize::MAX), None);
        assert_eq!(snap.hit_test(100., 20.), Some(10));
        assert_eq!(snap.hit_test(139.9, 49.9), Some(10));
        assert_eq!(snap.hit_test(145., 30.), None); // 10px gap between buttons
        assert_eq!(snap.hit_test(150., 30.), Some(11));
        assert_eq!(snap.hit_test(99.9, 30.), None);
        assert_eq!(snap.hit_test(f64::NAN, 30.), None);
        assert_eq!(snap.hit_test(f64::INFINITY, 30.), None);
    }

    #[test]
    fn action_keys_cover_all_actions_uniquely() {
        let mut seen = std::collections::BTreeSet::new();
        for action in Action::ALL {
            assert!(seen.insert(action_key(action)), "duplicate key");
        }
        assert_eq!(seen.len(), Action::COUNT);
    }

    #[test]
    fn root_qi_lifetime_and_vtable_abi_are_exact() {
        unsafe {
            let shared = shared_with_sample();
            let root = new_root(HWND::default(), shared);
            assert_eq!((*root).refs.load(Ordering::Relaxed), 1);

            let mut frag_out: *mut c_void = ptr::null_mut();
            assert_eq!(
                simple_qi(simple_ptr(root), &frag_iid(), &mut frag_out),
                S_OK
            );
            assert_eq!(frag_out, frag_ptr(root));
            assert_eq!((*root).refs.load(Ordering::Relaxed), 2);

            let mut root_out: *mut c_void = ptr::null_mut();
            assert_eq!(frag_qi(frag_out, &root_iid(), &mut root_out), S_OK);
            assert_eq!(root_out, root_ptr(root));
            assert_eq!((*root).refs.load(Ordering::Relaxed), 3);

            let mut bad_out: *mut c_void = ptr::dangling_mut::<c_void>();
            assert_eq!(
                simple_qi(simple_ptr(root), &invoke_iid(), &mut bad_out),
                E_NOINTERFACE
            );
            assert!(bad_out.is_null());
            assert_eq!(
                simple_qi(simple_ptr(root), ptr::null(), &mut bad_out),
                E_POINTER
            );
            assert_eq!(
                simple_qi(simple_ptr(root), &frag_iid(), ptr::null_mut()),
                E_POINTER
            );

            assert_eq!(frag_release(frag_out), 2);
            assert_eq!(root_release(root_out), 1);
            assert_eq!(simple_release(simple_ptr(root)), 0);
        }
    }

    #[test]
    fn button_qi_rejects_fragment_root_and_properties_match_snapshot() {
        unsafe {
            let shared = shared_with_sample();
            let btn = new_button(
                HWND::default(),
                shared.clone(),
                button_fallback(11, "FallbackName", 999.),
            );
            let mut root_out: *mut c_void = ptr::null_mut();
            assert_eq!(
                simple_qi(simple_ptr(btn), &root_iid(), &mut root_out),
                E_NOINTERFACE
            );
            assert!(root_out.is_null());
            assert_eq!(
                property_string(btn, UIA_NamePropertyId.0),
                Some("B".to_string())
            );
            assert_eq!(
                property_string(btn, UIA_AutomationIdPropertyId.0),
                Some("NeoLinks.Button.B".to_string())
            );

            let stale = new_button(HWND::default(), shared, button_fallback(77, "Stale", 0.));
            assert_eq!(
                property_string(stale, UIA_NamePropertyId.0),
                Some("Stale".to_string())
            );
            let mut enabled = VARIANT::default();
            assert_eq!(
                get_property_value(stale.cast(), UIA_IsEnabledPropertyId, &mut enabled),
                S_OK
            );
            assert_eq!(enabled.vt(), windows::Win32::System::Variant::VT_BOOL);
            assert_eq!(enabled.Anonymous.Anonymous.Anonymous.boolVal.0, 0);

            assert_eq!(simple_release(simple_ptr(stale)), 0);
            assert_eq!(simple_release(simple_ptr(btn)), 0);
        }
    }

    #[test]
    fn uia_offscreen_and_root_focus_track_snapshot_state() {
        unsafe {
            let snap = sample_snapshot();
            let shared = shared();
            *lock_snapshot(&shared) = snap.clone();
            let root = new_root(HWND::default(), shared.clone());
            let btn = new_button(HWND::default(), shared, button_fallback(11, "B", 150.));

            let prop_bool = |p: *mut Provider, id: i32| -> bool {
                let snap_ref = &*lock_snapshot(&(*p).shared);
                let v = property_variant(&*p, snap_ref, id).expect("property supported");
                assert_eq!(v.vt(), windows::Win32::System::Variant::VT_BOOL);
                v.Anonymous.Anonymous.Anonymous.boolVal.0 != 0
            };

            // Root has internal button focus (11): root itself is not focused.
            assert!(!prop_bool(root, UIA_HasKeyboardFocusPropertyId.0));
            // Focused button reports focus.
            assert!(prop_bool(btn, UIA_HasKeyboardFocusPropertyId.0));

            // No internal button focus + real window focus -> root is focused.
            {
                let mut s = lock_snapshot(&(*root).shared);
                s.focused = None;
                s.window_focused = true;
            }
            assert!(prop_bool(root, UIA_HasKeyboardFocusPropertyId.0));

            // Window not focused + no button focus -> root NOT focused.
            lock_snapshot(&(*root).shared).window_focused = false;
            assert!(!prop_bool(root, UIA_HasKeyboardFocusPropertyId.0));

            // Offscreen property reflects node snapshot; root is never offscreen.
            assert!(!prop_bool(root, UIA_IsOffscreenPropertyId.0));
            assert!(!prop_bool(btn, UIA_IsOffscreenPropertyId.0));
            lock_snapshot(&(*root).shared).nodes[1].offscreen = true;
            assert!(prop_bool(btn, UIA_IsOffscreenPropertyId.0));

            assert_eq!(simple_release(simple_ptr(btn)), 0);
            assert_eq!(simple_release(simple_ptr(root)), 0);
        }
    }

    #[test]
    fn fragment_navigation_runtime_ids_and_root_interfaces() {
        unsafe {
            let shared = shared_with_sample();
            let root = new_root(HWND::default(), shared);

            let mut child: *mut c_void = ptr::null_mut();
            assert_eq!(
                frag_navigate(
                    frag_ptr(root),
                    NavigateDirection(NavigateDirection_FirstChild.0),
                    &mut child,
                ),
                S_OK
            );
            assert!(!child.is_null());
            assert_eq!(read_runtime_id(child), BUTTON_RUNTIME_BASE + 10);

            let mut prev: *mut c_void = ptr::dangling_mut::<c_void>();
            assert_eq!(
                frag_navigate(
                    child,
                    NavigateDirection(NavigateDirection_PreviousSibling.0),
                    &mut prev,
                ),
                S_OK
            );
            assert!(prev.is_null());

            let mut next: *mut c_void = ptr::null_mut();
            assert_eq!(
                frag_navigate(
                    child,
                    NavigateDirection(NavigateDirection_NextSibling.0),
                    &mut next,
                ),
                S_OK
            );
            assert!(!next.is_null());
            assert_ne!(next, child);
            assert_eq!(read_runtime_id(next), BUTTON_RUNTIME_BASE + 11);

            // FragmentRoot() hands out the 5-slot root_vtbl pointer, and QI from it
            // still recovers IRrawElementProviderFragment on that root object.
            let mut btn_root_iface: *mut c_void = ptr::null_mut();
            assert_eq!(frag_fragment_root(child, &mut btn_root_iface), S_OK);
            assert!(!btn_root_iface.is_null());
            let root_vtbl = *(btn_root_iface as *mut *const *const c_void);
            assert_eq!(
                *root_vtbl.add(3),
                root_element_from_point as *const () as *const c_void
            );
            let mut root_frag_iface: *mut c_void = ptr::null_mut();
            assert_eq!(
                root_qi(btn_root_iface, &frag_iid(), &mut root_frag_iface),
                S_OK
            );
            assert!(!root_frag_iface.is_null());
            assert_eq!(frag_release(root_frag_iface), 1);
            assert_eq!(root_release(btn_root_iface), 0);

            // Parent of a button is a Fragment interface that can QI to FragmentRoot.
            let mut parent_frag: *mut c_void = ptr::null_mut();
            assert_eq!(
                frag_navigate(
                    child,
                    NavigateDirection(NavigateDirection_Parent.0),
                    &mut parent_frag,
                ),
                S_OK
            );
            assert!(!parent_frag.is_null());
            let mut parent_root_iface: *mut c_void = ptr::null_mut();
            assert_eq!(
                frag_qi(parent_frag, &root_iid(), &mut parent_root_iface),
                S_OK
            );
            assert_eq!(root_release(parent_root_iface), 1);
            assert_eq!(frag_release(parent_frag), 0);

            // Root's own FragmentRoot() returns root_ptr(root) with +1 ref.
            let mut self_root_iface: *mut c_void = ptr::null_mut();
            assert_eq!(
                frag_fragment_root(frag_ptr(root), &mut self_root_iface),
                S_OK
            );
            assert_eq!(self_root_iface, root_ptr(root));
            assert_eq!(root_release(self_root_iface), 1);

            // ElementProviderFromPoint: inside node 12 vs outside all nodes.
            let mut from_pt: *mut c_void = ptr::null_mut();
            assert_eq!(
                root_element_from_point(root_ptr(root), 210., 30., &mut from_pt),
                S_OK
            );
            assert_eq!(read_runtime_id(from_pt), BUTTON_RUNTIME_BASE + 12);
            assert_eq!(frag_release(from_pt), 0);

            let mut outside: *mut c_void = ptr::null_mut();
            assert_eq!(
                root_element_from_point(root_ptr(root), 5., 5., &mut outside),
                S_OK
            );
            assert_eq!(outside, frag_ptr(root));
            assert_eq!(frag_release(outside), 1);

            // GetFocus returns node 11 from snapshot.
            let mut focused_frag: *mut c_void = ptr::null_mut();
            assert_eq!(root_get_focus(root_ptr(root), &mut focused_frag), S_OK);
            assert_eq!(read_runtime_id(focused_frag), BUTTON_RUNTIME_BASE + 11);
            assert_eq!(frag_release(focused_frag), 0);

            assert_eq!(frag_release(next), 0);
            assert_eq!(frag_release(child), 0);
            assert_eq!(simple_release(simple_ptr(root)), 0);
        }
    }

    #[test]
    fn pattern_provider_and_invoke_com_lifetime() {
        unsafe {
            let shared = shared_with_sample();
            let btn = new_button(
                HWND::default(),
                shared.clone(),
                button_fallback(11, "B", 150.),
            );
            let root = new_root(HWND::default(), shared);

            let mut root_pat: *mut c_void = ptr::dangling_mut::<c_void>();
            assert_eq!(
                get_pattern_provider(simple_ptr(root), UIA_InvokePatternId, &mut root_pat),
                S_OK
            );
            assert!(root_pat.is_null());

            let mut invoke_ptr: *mut c_void = ptr::null_mut();
            assert_eq!(
                get_pattern_provider(simple_ptr(btn), UIA_InvokePatternId, &mut invoke_ptr),
                S_OK
            );
            assert!(!invoke_ptr.is_null());
            let invoke_vtbl = *(invoke_ptr as *mut *const *const c_void);
            assert_eq!(
                *invoke_vtbl.add(3),
                invoke_invoke as *const () as *const c_void
            );

            let mut extra: *mut c_void = ptr::null_mut();
            assert_eq!(invoke_qi(invoke_ptr, &invoke_iid(), &mut extra), S_OK);
            assert_eq!(extra, invoke_ptr);
            assert_eq!(
                invoke_qi(invoke_ptr, &simple_iid(), &mut extra),
                E_NOINTERFACE
            );
            assert_eq!(invoke_add_ref(invoke_ptr), 3);
            assert_eq!(invoke_release(invoke_ptr), 2);
            assert_eq!(invoke_release(invoke_ptr), 1);
            assert_eq!(invoke_release(invoke_ptr), 0);

            assert_eq!(simple_release(simple_ptr(btn)), 0);
            assert_eq!(simple_release(simple_ptr(root)), 0);

            assert!(is_root_focus_target(ROOT_FOCUS_SENTINEL as usize));
            assert_eq!(focus_target_control(ROOT_FOCUS_SENTINEL as usize), None);
            assert_eq!(
                focus_target_control(12),
                Action::from_index(12).map(ControlId::Action)
            );
            assert_eq!(
                focus_target_control(Action::COUNT),
                Some(ControlId::ErrorRetry)
            );
            assert_eq!(
                focus_target_control(Action::COUNT + 1),
                Some(ControlId::ErrorNext)
            );
            assert_eq!(focus_target_control(Action::COUNT + 2), None);
        }
    }

    #[test]
    fn control_keys_cover_all_focus_slots_uniquely() {
        let mut seen = std::collections::BTreeSet::new();
        for action in Action::ALL {
            assert!(seen.insert(control_key(ControlId::Action(action))));
        }
        assert!(seen.insert(control_key(ControlId::ErrorRetry)));
        assert!(seen.insert(control_key(ControlId::ErrorNext)));
        assert_eq!(seen.len(), Action::COUNT + 2);
    }

    #[test]
    fn bounded_bidirectional_traversal_visits_each_snapshot_node_once() {
        let mut snap = sample_snapshot();
        snap.nodes.push(button_fallback(
            ControlId::ErrorRetry.index() as u32,
            "ErrorRetry",
            300.,
        ));
        snap.nodes.push(button_fallback(
            ControlId::ErrorNext.index() as u32,
            "ErrorNext",
            360.,
        ));
        let ids: Vec<u32> = snap.nodes.iter().map(|n| n.control_index).collect();
        let unique: std::collections::BTreeSet<u32> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "control indices must be unique");
        let limit = ids.len() + 1;

        let mut forward = Vec::new();
        let mut cursor = ids.first().copied();
        for _ in 0..limit {
            let Some(id) = cursor else { break };
            forward.push(id);
            cursor = snap.sibling_control(id, 1);
        }
        assert_eq!(forward, ids);
        assert!(cursor.is_none());
        assert_eq!(snap.sibling_control(ids[0], -1), None);
        assert_eq!(snap.sibling_control(*ids.last().unwrap(), 1), None);

        let mut backward = Vec::new();
        let mut cursor = ids.last().copied();
        for _ in 0..limit {
            let Some(id) = cursor else { break };
            backward.push(id);
            cursor = snap.sibling_control(id, -1);
        }
        backward.reverse();
        assert_eq!(backward, ids);
        assert!(cursor.is_none());
        assert_eq!(UiaSnapshot::default().sibling_control(7, 1), None);
        assert_eq!(UiaSnapshot::default().sibling_control(7, -1), None);
    }
}
