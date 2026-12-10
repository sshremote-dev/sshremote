//! macOS: the Accessibility API (AXUIElement), as VoiceOver reads and operates programs.

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_foundation::{NSNumber, NSString};

use super::{Outcome, Scope, clip, short_role};
use crate::proto::{
    ToClient, UI_CHECKED, UI_DISABLED, UI_EDITABLE, UI_EXPANDED, UI_FOCUSED, UI_SELECTED, UiAction, UiElem,
};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> *const c_void;
    fn AXUIElementCreateSystemWide() -> *const c_void;
    fn AXUIElementCopyAttributeValue(element: *const c_void, attribute: *const c_void, value: *mut *const c_void) -> i32;
    fn AXUIElementSetAttributeValue(element: *const c_void, attribute: *const c_void, value: *const c_void) -> i32;
    fn AXUIElementPerformAction(element: *const c_void, action: *const c_void) -> i32;
    fn AXUIElementSetMessagingTimeout(element: *const c_void, seconds: f32) -> i32;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(value: *const c_void, kind: u32, out: *mut c_void) -> bool;
    fn _AXUIElementGetWindow(element: *const c_void, id: *mut u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: *const c_void) -> bool;
    fn CFNumberGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
}

/// AXValue's kinds of a point and of a size.
const POINT: u32 = 1;
const SIZE: u32 = 2;
/// How many elements one listing looks at, at most (a web page can hold tens of thousands).
const VISIT_LIMIT: usize = 4000;
/// How long an element's program may take over a question before it is passed over, and a
/// whole listing.
const PATIENCE: f32 = 0.5;
const LISTING_WITHIN: std::time::Duration = std::time::Duration::from_secs(4);

/// A Core Foundation object held here (released when dropped): an element, or a value read.
struct Cf(*const c_void);

impl Cf {
    /// One handed over with a reference of its own (a Create or Copy call's).
    fn owned(p: *const c_void) -> Option<Cf> {
        (!p.is_null()).then_some(Cf(p))
    }

    /// One borrowed (from an array), kept with a reference taken here.
    fn retained(p: *const c_void) -> Option<Cf> {
        // SAFETY: a live Core Foundation object, retained once.
        (!p.is_null()).then(|| Cf(unsafe { CFRetain(p) }))
    }

    fn type_is(&self, id: usize) -> bool {
        // SAFETY: a live object held here.
        unsafe { CFGetTypeID(self.0) == id }
    }
}

impl Clone for Cf {
    fn clone(&self) -> Cf {
        // SAFETY: a live object held here, retained once more for the clone.
        Cf(unsafe { CFRetain(self.0) })
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // SAFETY: the one reference this holds.
        unsafe { CFRelease(self.0) }
    }
}

fn name(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// An attribute's value, if the element has it.
fn attr(e: &Cf, key: &str) -> Option<Cf> {
    let mut v: *const c_void = std::ptr::null();
    let key = name(key);
    // SAFETY: a live element and a string toll-free bridged to CFString; the value comes with a
    // reference of its own.
    let err = unsafe { AXUIElementCopyAttributeValue(e.0, Retained::as_ptr(&key) as *const c_void, &mut v) };
    if err != 0 { None } else { Cf::owned(v) }
}

fn string(e: &Cf, key: &str) -> Option<String> {
    // SAFETY: the type's id is asked of the CoreFoundation library.
    let v = attr(e, key).filter(|v| v.type_is(unsafe { CFStringGetTypeID() }))?;
    // SAFETY: a CFString, toll-free bridged to NSString, read while held.
    Some(unsafe { &*(v.0 as *const NSString) }.to_string())
}

/// A yes or no, or a number taken for one (a check box's value).
fn number(e: &Cf, key: &str) -> Option<f64> {
    let v = attr(e, key)?;
    // SAFETY: the value's type is checked before it is read as that type.
    unsafe {
        if v.type_is(CFBooleanGetTypeID()) {
            Some(if CFBooleanGetValue(v.0) { 1.0 } else { 0.0 })
        } else if v.type_is(CFNumberGetTypeID()) {
            Some((*(v.0 as *const NSNumber)).doubleValue())
        } else {
            None
        }
    }
}

fn flag(e: &Cf, key: &str) -> bool {
    number(e, key).is_some_and(|n| n != 0.0)
}

/// A point or a size (`kind`), in the desktop's points.
fn geometry(e: &Cf, key: &str, kind: u32) -> Option<(f64, f64)> {
    // SAFETY: the type's id is asked of the library.
    let v = attr(e, key).filter(|v| v.type_is(unsafe { AXValueGetTypeID() }))?;
    // SAFETY: an AXValue of the kind asked, written into room for a CGPoint or a CGSize.
    let (ok, out) = unsafe {
        match kind {
            POINT => {
                let mut p = CGPoint::new(0.0, 0.0);
                (AXValueGetValue(v.0, POINT, &mut p as *mut CGPoint as *mut c_void), (p.x, p.y))
            }
            _ => {
                let mut s = CGSize::new(0.0, 0.0);
                (AXValueGetValue(v.0, SIZE, &mut s as *mut CGSize as *mut c_void), (s.width, s.height))
            }
        }
    };
    ok.then_some(out)
}

fn children(e: &Cf, key: &str) -> Vec<Cf> {
    // SAFETY: the type's id is asked of the library.
    let Some(list) = attr(e, key).filter(|v| v.type_is(unsafe { CFArrayGetTypeID() })) else { return Vec::new() };
    // SAFETY: a CFArray held here, its items retained as they are taken.
    let n = unsafe { CFArrayGetCount(list.0) };
    (0..n).filter_map(|i| Cf::retained(unsafe { CFArrayGetValueAtIndex(list.0, i) })).collect()
}

fn set(e: &Cf, key: &str, value: *const c_void) -> bool {
    let key = name(key);
    // SAFETY: a live element, a bridged string and a live value.
    unsafe { AXUIElementSetAttributeValue(e.0, Retained::as_ptr(&key) as *const c_void, value) == 0 }
}

fn press(e: &Cf) -> bool {
    let action = name("AXPress");
    // SAFETY: a live element and a bridged string.
    unsafe { AXUIElementPerformAction(e.0, Retained::as_ptr(&action) as *const c_void) == 0 }
}

fn focus(e: &Cf) -> bool {
    let yes = NSNumber::new_bool(true);
    set(e, "AXFocused", Retained::as_ptr(&yes) as *const c_void)
}

/// A program's element.
fn app(pid: i32) -> Option<Cf> {
    // SAFETY: an element made here for the process.
    Cf::owned(unsafe { AXUIElementCreateApplication(pid) })
}

/// Every question this process asks waits little for its answer (set on the system-wide element,
/// it holds for all of them), once.
fn little_patience() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: the system-wide element, made, used and released here.
        if let Some(all) = Cf::owned(unsafe { AXUIElementCreateSystemWide() }) {
            unsafe { AXUIElementSetMessagingTimeout(all.0, PATIENCE) };
        }
    });
}

/// The window server's number of a window element.
fn window_id(w: &Cf) -> Option<u32> {
    let mut id = 0u32;
    // SAFETY: a live element and room for its number.
    (unsafe { _AXUIElementGetWindow(w.0, &mut id) } == 0 && id != 0).then_some(id)
}

/// Short role names, as the other systems' are listed.
fn role_name(role: &str, subrole: &str) -> String {
    match (role, subrole) {
        ("AXRadioButton", "AXTabButton") => "tab".into(),
        ("AXTextField" | "AXTextArea" | "AXSecureTextField" | "AXSearchField", _) => "edit".into(),
        ("AXComboBox" | "AXPopUpButton", _) => "combo".into(),
        ("AXMenuButton" | "AXDisclosureTriangle", _) => "button".into(),
        ("AXIncrementor", _) => "spin".into(),
        ("AXStaticText", _) => "text".into(),
        ("AXRow" | "AXOutlineRow", _) => "item".into(),
        ("AXWebArea", _) => "document".into(),
        (other, _) => short_role(other.strip_prefix("AX").unwrap_or(other)),
    }
}

fn interactive(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXCheckBox"
            | "AXRadioButton"
            | "AXTextField"
            | "AXTextArea"
            | "AXSecureTextField"
            | "AXSearchField"
            | "AXComboBox"
            | "AXPopUpButton"
            | "AXMenuButton"
            | "AXLink"
            | "AXMenuItem"
            | "AXSlider"
            | "AXIncrementor"
            | "AXDisclosureTriangle"
            | "AXRow"
            | "AXOutlineRow"
            | "AXCell"
            | "AXColorWell"
            | "AXDateField"
    )
}

fn informative(role: &str) -> bool {
    matches!(role, "AXStaticText" | "AXHeading" | "AXImage")
}

fn editable(role: &str) -> bool {
    matches!(role, "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox")
}

pub struct Ui {
    /// The elements of the last listing, by number - 1, with their centre in captured pixels.
    elems: Vec<(Cf, i32, i32)>,
    size: (usize, usize),
    /// A window or program is shared: only it is listed and operated.
    scoped: Option<Scope>,
}

impl Ui {
    pub fn new() -> Self {
        Ui { elems: Vec::new(), size: (0, 0), scoped: None }
    }

    /// macOS knows what is shared from the capture: numbers from a listing before go.
    pub fn pin(&mut self, _: u8, _: Option<u32>, _: Option<&str>) {
        self.elems.clear();
    }

    /// The window to list: the shared one, the shared program's front window, or the one in front.
    fn target(scope: &Scope) -> Option<Cf> {
        if let Some(id) = scope.window.and_then(|w| u32::try_from(w).ok()) {
            let a = app(crate::capture::owner_of(id)?)?;
            return children(&a, "AXWindows").into_iter().find(|w| window_id(w) == Some(id));
        }
        let a = match scope.pid.and_then(|p| i32::try_from(p).ok()) {
            Some(pid) => app(pid)?,
            None => {
                // SAFETY: the system-wide element, made here.
                let all = Cf::owned(unsafe { AXUIElementCreateSystemWide() })?;
                let front = attr(&all, "AXFocusedApplication");
                // (No program has the focus: the topmost window's.)
                match front {
                    Some(f) => f,
                    None => app(crate::capture::screen_windows().first()?.1)?,
                }
            }
        };
        attr(&a, "AXFocusedWindow").or_else(|| attr(&a, "AXMainWindow")).or_else(|| children(&a, "AXWindows").into_iter().next())
    }

    pub fn state(&mut self, origin: (i32, i32), size: (usize, usize), scope: &Scope, text: bool, max: usize) -> ToClient {
        self.size = size;
        self.scoped = (scope.window.is_some() || scope.pid.is_some())
            .then(|| Scope { window: scope.window, app: scope.app.clone(), pid: scope.pid, scale: scope.scale });
        self.elems.clear();
        little_patience();
        // SAFETY: asks whether this process may read and operate other programs.
        if !unsafe { AXIsProcessTrusted() } {
            let note = "macOS has not let SSH Remote read programs: System Settings, Privacy & Security, Accessibility".into();
            return ToClient::UiTree { title: String::new(), windows: Vec::new(), elems: Vec::new(), more: 0, note };
        }
        let window = Self::target(scope);
        let title = window.as_ref().and_then(|w| string(w, "AXTitle")).unwrap_or_default();
        let front = window.as_ref().and_then(window_id);
        // While one window is shared there is nothing else to go to; a shared program offers its own windows.
        let windows: Vec<(u64, String)> = if scope.window.is_some() {
            Vec::new()
        } else {
            crate::capture::screen_windows()
                .into_iter()
                .filter(|w| Some(w.0) != front && scope.pid.is_none_or(|p| w.1 as u32 == p))
                .take(20)
                .map(|w| (w.0 as u64, clip(&if w.3.is_empty() { w.2 } else { format!("{}: {}", w.2, w.3) }, 60)))
                .collect()
        };
        let Some(window) = window else {
            let note = "no window in front publishes accessibility information".into();
            return ToClient::UiTree { title, windows, elems: Vec::new(), more: 0, note };
        };
        let (elems, more) = self.list(&window, origin, scope.scale, text, max);
        ToClient::UiTree { title, windows, elems, more, note: String::new() }
    }

    fn list(&mut self, window: &Cf, origin: (i32, i32), scale: f64, text: bool, max: usize) -> (Vec<UiElem>, u32) {
        let mut out = Vec::new();
        let mut more = 0u32;
        let mut stack = vec![window.clone()];
        let mut visited = 0;
        let until = std::time::Instant::now() + LISTING_WITHIN;
        while let Some(e) = stack.pop() {
            visited += 1;
            // (A program slow to answer, or a page of many thousands: what was found so far.)
            if visited > VISIT_LIMIT || std::time::Instant::now() > until {
                break;
            }
            // Children in reading order: the first one comes off the stack first.
            let mut kids = children(&e, "AXChildren");
            kids.reverse();
            stack.extend(kids);
            let role = string(&e, "AXRole").unwrap_or_default();
            let subrole = string(&e, "AXSubrole").unwrap_or_default();
            let label = string(&e, "AXTitle")
                .filter(|t| !t.trim().is_empty())
                .or_else(|| string(&e, "AXDescription").filter(|t| !t.trim().is_empty()))
                .or_else(|| (role == "AXStaticText").then(|| string(&e, "AXValue")).flatten())
                .unwrap_or_default();
            let keep = interactive(&role) || (text && informative(&role) && !label.trim().is_empty());
            if !keep {
                continue;
            }
            let (Some((x, y)), Some((w, h))) = (geometry(&e, "AXPosition", POINT), geometry(&e, "AXSize", SIZE)) else { continue };
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            let cx = ((x + w / 2.0) * scale).round() as i32 - origin.0;
            let cy = ((y + h / 2.0) * scale).round() as i32 - origin.1;
            // Sharing part of the screen: what lies outside it is not offered.
            if self.scoped.is_some() && !self.on_screen(cx, cy) {
                continue;
            }
            if out.len() >= max {
                more += 1;
                continue;
            }
            let mut flags = 0;
            if flag(&e, "AXFocused") {
                flags |= UI_FOCUSED;
            }
            if number(&e, "AXEnabled") == Some(0.0) {
                flags |= UI_DISABLED;
            }
            if matches!(role.as_str(), "AXCheckBox" | "AXRadioButton") && number(&e, "AXValue").is_some_and(|v| v != 0.0) {
                flags |= UI_CHECKED;
            }
            if flag(&e, "AXSelected") {
                flags |= UI_SELECTED;
            }
            if flag(&e, "AXExpanded") {
                flags |= UI_EXPANDED;
            }
            let mut value = String::new();
            if editable(&role) || role == "AXSecureTextField" {
                flags |= UI_EDITABLE;
                // A password field's value is not read.
                if role != "AXSecureTextField" {
                    value = string(&e, "AXValue").unwrap_or_default();
                }
            }
            out.push(UiElem { id: out.len() as u32 + 1, role: role_name(&role, &subrole), name: clip(&label, 80), value: clip(&value, 80), x: cx, y: cy, flags });
            self.elems.push((e, cx, cy));
        }
        (out, more)
    }

    /// A point inside the captured picture, where the pointer can click.
    fn on_screen(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && (x as usize) < self.size.0 && (y as usize) < self.size.1
    }

    pub fn act(&mut self, target: u64, act: UiAction, text: &str) -> Result<Outcome, String> {
        if act == UiAction::FocusWindow {
            let id = u32::try_from(target).map_err(|_| "no such window; call state again")?;
            let w = crate::capture::screen_windows().into_iter().find(|w| w.0 == id).ok_or("no such window; call state again")?;
            // (A shared window alone; a shared program, its own windows.)
            if let Some(s) = &self.scoped
                && (s.window.is_some_and(|shared| shared != id as u64) || s.window.is_none() && s.pid != Some(w.1 as u32))
            {
                return Err("only the shared window or program can be used; share the whole screen first".into());
            }
            crate::capture::raise_window(w.1, id);
            return Ok(Outcome::Done(format!("brought \"{}\" to the front", if w.3.is_empty() { &w.2 } else { &w.3 })));
        }
        let (e, x, y) = self.elems.get((target as usize).wrapping_sub(1)).cloned().ok_or("no such element; call state again")?;
        let here = self.on_screen(x, y);
        if self.scoped.is_some() && !here {
            return Err("that control is outside the shared window; share the whole screen first".into());
        }
        // (One gone meanwhile, or its program, answers nothing.)
        if string(&e, "AXRole").is_none() {
            return Err("no such element; call state again".into());
        }
        match act {
            UiAction::Click | UiAction::DoubleClick | UiAction::RightClick if here => Ok(Outcome::ClickAt {
                x: x as f64,
                y: y as f64,
                button: if act == UiAction::RightClick { 3 } else { 1 },
                double: act == UiAction::DoubleClick,
            }),
            // Not in the picture (scrolled away or another display): operated directly.
            UiAction::Click if press(&e) => Ok(Outcome::Done("activated".into())),
            UiAction::Click => Err("the element is off screen and has no action".into()),
            UiAction::DoubleClick | UiAction::RightClick => Err("the element is not in the picture".into()),
            UiAction::Focus if focus(&e) => Ok(Outcome::Done("focused".into())),
            UiAction::Focus => Err("the element cannot take the focus".into()),
            UiAction::SetText => {
                focus(&e);
                let value = NSString::from_str(text);
                if set(&e, "AXValue", Retained::as_ptr(&value) as *const c_void) {
                    return Ok(Outcome::Done("text set".into()));
                }
                Ok(Outcome::Type { text: text.to_string(), replace: true })
            }
            UiAction::Type => {
                focus(&e);
                Ok(Outcome::Type { text: text.to_string(), replace: false })
            }
            UiAction::FocusWindow => unreachable!(),
        }
    }
}
