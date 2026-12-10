//! Linux: AT-SPI, the accessibility bus that screen readers such as Orca use.
//! On Wayland it does not reveal screen positions, so elements are operated
//! through their own actions and text interfaces instead of pointer clicks.

use std::time::Duration;

use zbus::{Connection, OwnedObjectPath, Proxy, connection};

use super::{Outcome, Scope, clip, short_role};
use crate::proto::{
    ToClient, UI_CHECKED, UI_DISABLED, UI_EDITABLE, UI_EXPANDED, UI_FOCUSED, UI_SELECTED, UiAction, UiElem,
};

/// An accessible object: its bus name and object path.
type Ref = (String, OwnedObjectPath);

const ACC: &str = "org.a11y.atspi.Accessible";
// AT-SPI state bits.
const ACTIVE: u64 = 1 << 1;
const CHECKED: u64 = 1 << 4;
const EDITABLE: u64 = 1 << 7;
const ENABLED: u64 = 1 << 8;
const EXPANDED: u64 = 1 << 10;
const FOCUSABLE: u64 = 1 << 11;
const FOCUSED: u64 = 1 << 12;
const SELECTED: u64 = 1 << 23;
const SENSITIVE: u64 = 1 << 24;
const SHOWING: u64 = 1 << 25;
/// Nodes looked at in one listing, so a huge web page cannot stall the agent.
const VISIT_LIMIT: usize = 4000;

pub struct Ui {
    conn: Option<Connection>,
    elems: Vec<Ref>,
    windows: Vec<Ref>,
    /// Applications were asked to expose their content (Chrome and Electron wait for that).
    enabled: bool,
    /// While a window or program is shared: that window, or that application, as it was in front then.
    pinned: Option<(Ref, Option<Ref>)>,
    /// The window last brought forward, taken as the one in front until another says it is
    /// (the window manager may not have handed it the focus yet).
    raised: Option<Ref>,
}

/// The desktop's own shells and panels, whose frames are not application windows.
const SHELLS: [&str; 8] = ["gnome-shell", "plasmashell", "xfce4-panel", "mate-panel", "lxqt-panel", "cinnamon", "budgie-panel", "waybar"];

fn err(e: zbus::Error) -> String {
    format!("accessibility bus: {e}")
}

fn interactive(role: &str) -> bool {
    matches!(
        role,
        "push button"
            | "button"
            | "menu button"
            | "switch"
            | "toggle button"
            | "check box"
            | "radio button"
            | "combo box"
            | "entry"
            | "password text"
            | "link"
            | "menu item"
            | "check menu item"
            | "radio menu item"
            | "page tab"
            | "list item"
            | "tree item"
            | "spin button"
            | "slider"
            | "table cell"
            | "terminal"
            | "editbar"
            | "autocomplete"
    )
}

fn informative(role: &str) -> bool {
    matches!(role, "label" | "heading" | "paragraph" | "static" | "status bar" | "caption" | "text")
}

impl Ui {
    pub fn new() -> Self {
        Ui { conn: None, elems: Vec::new(), windows: Vec::new(), enabled: false, pinned: None, raised: None }
    }

    /// Follows what is shared: 1 and 3 a window, 2 and 4 a program, 0 the whole screen; the shared
    /// window's process and title where the capture knows them.
    pub fn pin(&mut self, kind: u8, pid: Option<u32>, title: Option<&str>) {
        self.pinned = None;
        // (Numbers from a listing before are not the shared window's.)
        self.elems.clear();
        self.windows.clear();
        if kind == 0 {
            return;
        }
        let Ok(conn) = self.conn().cloned() else { return };
        let root: Ref =
            ("org.a11y.atspi.Registry".into(), OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root").unwrap());
        self.pinned = zbus::block_on(async {
            // Its program by its process, and in it the window by its title or focus; a process number
            // from elsewhere (another host's X client, a sandbox) names another program, which the
            // title tells.
            if let Some(app) = match pid {
                Some(pid) => Self::app_of(&conn, &root, pid).await,
                None => None,
            } {
                let (window, named, frames) = Self::window_in(&conn, &app, title).await;
                // (With no title to tell, one window of several is not taken for the shared one.)
                if named || title.is_none_or(str::is_empty) && (!matches!(kind, 1 | 3) || frames == 1) {
                    return Some((app, if matches!(kind, 1 | 3) { window } else { None }));
                }
            }
            for app in Self::children(&conn, &root).await {
                for frame in Self::children(&conn, &app).await {
                    if Self::states(&conn, &frame).await & ACTIVE != 0 && Self::holds_something(&conn, &frame).await {
                        let window = matches!(kind, 1 | 3).then_some(frame);
                        return Some((app, window));
                    }
                }
            }
            None
        });
    }

    fn conn(&mut self) -> Result<&Connection, String> {
        if self.conn.is_none() {
            let enable = !self.enabled;
            let conn = zbus::block_on(async {
                let session = Connection::session().await.map_err(err)?;
                let bus = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus").await.map_err(err)?;
                if enable {
                    // Toolkits such as Chrome's only publish their content once assistive technology is on.
                    if let Ok(status) = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status").await {
                        let _ = status.set_property("IsEnabled", true).await;
                    }
                }
                let addr: String = bus.call("GetAddress", &()).await.map_err(err)?;
                connection::Builder::address(addr.as_str()).method_timeout(Duration::from_secs(2)).build().await.map_err(err)
            })?;
            self.enabled = true;
            self.conn = Some(conn);
        }
        Ok(self.conn.as_ref().unwrap())
    }

    async fn proxy(conn: &Connection, r: &Ref, iface: &'static str) -> zbus::Result<Proxy<'static>> {
        Proxy::new(conn, r.0.clone(), r.1.clone(), iface).await
    }

    /// Calls `method` of `iface` on `r`.
    async fn ask<B, R>(conn: &Connection, r: &Ref, iface: &'static str, method: &str, body: &B) -> zbus::Result<R>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        Self::proxy(conn, r, iface).await?.call(method, body).await
    }

    async fn children(conn: &Connection, r: &Ref) -> Vec<Ref> {
        Self::ask(conn, r, ACC, "GetChildren", &()).await.unwrap_or_default()
    }

    async fn role(conn: &Connection, r: &Ref) -> String {
        Self::ask(conn, r, ACC, "GetRoleName", &()).await.unwrap_or_default()
    }

    async fn states(conn: &Connection, r: &Ref) -> u64 {
        let s: Vec<u32> = Self::ask(conn, r, ACC, "GetState", &()).await.unwrap_or_default();
        s.first().copied().unwrap_or(0) as u64 | (s.get(1).copied().unwrap_or(0) as u64) << 32
    }

    /// The application of process `pid` (asked of the bus, which answers for each one at once).
    async fn app_of(conn: &Connection, root: &Ref, pid: u32) -> Option<Ref> {
        let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
        for app in Self::children(conn, root).await {
            let Ok(name) = zbus::names::BusName::try_from(app.0.as_str()) else { continue };
            if dbus.get_connection_unix_process_id(name).await.ok() == Some(pid) {
                return Some(app);
            }
        }
        None
    }

    /// A program's window: the one with the shared window's title (of several, the one with the
    /// focus), else the one with the focus, else the first shown; a window always, where it has one;
    /// whether one had the title, and how many windows it has.
    async fn window_in(conn: &Connection, app: &Ref, title: Option<&str>) -> (Option<Ref>, bool, usize) {
        let (mut named, mut active, mut shown, mut any) = (Vec::new(), None, None, None);
        let frames = Self::children(conn, app).await;
        let count = frames.len();
        for frame in frames {
            let st = Self::states(conn, &frame).await;
            let is_active = st & ACTIVE != 0;
            if let Some(t) = title.filter(|t| !t.is_empty())
                && Self::name(conn, &frame).await == t
            {
                named.push((frame.clone(), is_active));
            }
            if is_active && active.is_none() {
                active = Some(frame.clone());
            }
            if st & SHOWING != 0 && shown.is_none() {
                shown = Some(frame.clone());
            }
            any.get_or_insert(frame);
        }
        let found = !named.is_empty();
        let named = named.iter().find(|(_, a)| *a).or(named.first()).map(|(f, _)| f.clone());
        (named.or(active).or(shown).or(any), found, count)
    }

    /// Whether `app` is one of this program's connection notices (`--chat-window`), by its process.
    async fn own_notice(conn: &Connection, app: &Ref, name: &str) -> bool {
        if !name.to_lowercase().contains("sshremote") {
            return false;
        }
        let Ok(dbus) = zbus::fdo::DBusProxy::new(conn).await else { return false };
        let Ok(name) = zbus::names::BusName::try_from(app.0.as_str()) else { return false };
        let Ok(pid) = dbus.get_connection_unix_process_id(name).await else { return false };
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.split(|b| *b == 0).any(|a| a == b"--chat-window"))
    }

    /// Whether a window has anything in it: a window manager's own (Xfce's) can be the one marked
    /// active, empty, while the window really in front is not marked.
    async fn holds_something(conn: &Connection, r: &Ref) -> bool {
        !Self::children(conn, r).await.is_empty()
    }

    async fn name(conn: &Connection, r: &Ref) -> String {
        match Self::proxy(conn, r, ACC).await {
            Ok(p) => p.get_property::<String>("Name").await.unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    async fn text(conn: &Connection, r: &Ref) -> String {
        Self::ask(conn, r, "org.a11y.atspi.Text", "GetText", &(0i32, 200i32)).await.unwrap_or_default()
    }

    /// Whether `r` took the focus.
    async fn grab_focus(conn: &Connection, r: &Ref) -> bool {
        Self::ask(conn, r, "org.a11y.atspi.Component", "GrabFocus", &()).await.unwrap_or(false)
    }

    pub fn state(&mut self, _: (i32, i32), _: (usize, usize), _: &Scope, text: bool, max: usize) -> ToClient {
        match self.list(text, max) {
            Ok(t) => t,
            Err(note) => {
                ToClient::UiTree { title: String::new(), windows: Vec::new(), elems: Vec::new(), more: 0, note }
            }
        }
    }

    fn list(&mut self, text: bool, max: usize) -> Result<ToClient, String> {
        let conn = self.conn()?.clone();
        zbus::block_on(self.list_on(&conn, text, max))
    }

    async fn list_on(&mut self, conn: &Connection, text: bool, max: usize) -> Result<ToClient, String> {
        let root: Ref =
            ("org.a11y.atspi.Registry".into(), OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root").unwrap());
        // Every application's top-level windows; the active one is listed in full.
        let mut active: Option<Ref> = None;
        let mut windows = Vec::new();
        let pinned = self.pinned.clone();
        for app in Self::children(conn, &root).await {
            // The shell's own panels and overlays are not application windows.
            let name = Self::name(conn, &app).await;
            if SHELLS.contains(&name.as_str()) {
                continue;
            }
            // Sharing a program: only its windows.
            if pinned.as_ref().is_some_and(|p| p.0 != app) {
                continue;
            }
            // A connection notice: in front only when it has the focus, else no window to go to.
            let notice = Self::own_notice(conn, &app, &name).await;
            for frame in Self::children(conn, &app).await {
                let st = Self::states(conn, &frame).await;
                if st & ACTIVE != 0 && active.is_none() && Self::holds_something(conn, &frame).await {
                    active = Some(frame.clone());
                } else if st & SHOWING != 0 && !notice {
                    windows.push(frame);
                }
            }
        }
        // Nothing marked active (no focus yet): the window just brought forward, else the most
        // recently opened window on screen.
        if let Some(r) = active.as_ref() {
            if self.raised.as_ref() != Some(r) {
                self.raised = None;
            }
        } else if let Some(i) = self.raised.as_ref().and_then(|r| windows.iter().position(|w| w == r)) {
            active = Some(windows.remove(i));
        } else {
            active = windows.pop();
        }
        // Sharing one window: that window, and nothing else to go to.
        if let Some((_, Some(w))) = &pinned {
            active = Some(w.clone());
            windows.clear();
        }
        let mut names: Vec<(u64, String)> = Vec::new();
        for (i, w) in windows.iter().take(20).enumerate() {
            let name = clip(&Self::name(conn, w).await, 60);
            if !name.is_empty() {
                names.push((i as u64 + 1, name));
            }
        }
        self.windows = windows;
        let Some(frame) = active else {
            return Ok(ToClient::UiTree {
                title: String::new(),
                windows: names,
                elems: Vec::new(),
                more: 0,
                note: "no window in front publishes accessibility information".into(),
            });
        };
        let title = Self::name(conn, &frame).await;
        let mut elems = Vec::new();
        let mut kept = Vec::new();
        let mut more = 0u32;
        let mut visited = 0;
        let mut stack = vec![frame];
        while let Some(node) = stack.pop() {
            visited += 1;
            if visited > VISIT_LIMIT {
                break;
            }
            let st = Self::states(conn, &node).await;
            if st & SHOWING == 0 && visited > 1 {
                // Hidden (a closed menu, another tab): nothing below it shows either.
                continue;
            }
            let role = Self::role(conn, &node).await;
            let editable = st & EDITABLE != 0;
            let take = interactive(&role) || (editable && role != "document web") || (text && informative(&role));
            if take {
                let name = Self::name(conn, &node).await;
                let value = if editable || role == "entry" || role == "terminal" {
                    Self::text(conn, &node).await
                } else {
                    String::new()
                };
                let label = role != "table cell" || !name.is_empty() || st & FOCUSABLE != 0;
                // A button wrapping the real, focusable one is listed once, through the inner one.
                let wrapper =
                    role.contains("button") && st & FOCUSABLE == 0 && !Self::children(conn, &node).await.is_empty();
                if label && !wrapper && (!name.trim().is_empty() || !value.is_empty() || interactive(&role) || editable)
                {
                    if elems.len() >= max {
                        more += 1;
                    } else {
                        let mut flags = 0;
                        for (bit, f) in [
                            (FOCUSED, UI_FOCUSED),
                            (CHECKED, UI_CHECKED),
                            (SELECTED, UI_SELECTED),
                            (EXPANDED, UI_EXPANDED),
                        ] {
                            if st & bit != 0 {
                                flags |= f;
                            }
                        }
                        if st & (ENABLED | SENSITIVE) == 0 {
                            flags |= UI_DISABLED;
                        }
                        if editable {
                            flags |= UI_EDITABLE;
                        }
                        let value = if role == "password text" { String::new() } else { value };
                        elems.push(UiElem {
                            id: elems.len() as u32 + 1,
                            role: short_role(&role),
                            name: clip(&name, 80),
                            value: clip(&value, 80),
                            x: -1,
                            y: -1,
                            flags,
                        });
                        kept.push(node.clone());
                    }
                }
            }
            // Children in reverse, so the list keeps the visual order.
            let mut kids = Self::children(conn, &node).await;
            kids.reverse();
            stack.extend(kids);
        }
        self.elems = kept;
        let note = if visited > VISIT_LIMIT {
            "only the first part of a very large window was read".into()
        } else {
            String::new()
        };
        Ok(ToClient::UiTree { title, windows: names, elems, more, note })
    }

    pub fn act(&mut self, target: u64, act: UiAction, text: &str) -> Result<Outcome, String> {
        let conn = self.conn()?.clone();
        let done = zbus::block_on(self.act_on(&conn, target, act, text));
        if matches!(done, Ok(Outcome::Raise { .. })) {
            self.raised = self.windows.get((target as usize).wrapping_sub(1)).cloned();
        }
        done
    }

    async fn act_on(&self, conn: &Connection, target: u64, act: UiAction, text: &str) -> Result<Outcome, String> {
        if act == UiAction::FocusWindow {
            let w = self
                .windows
                .get((target as usize).wrapping_sub(1))
                .cloned()
                .ok_or("no such window; call state again")?;
            let focused = Self::grab_focus(conn, &w).await;
            return Ok(Outcome::Raise { title: Self::name(conn, &w).await, focused });
        }
        let e =
            self.elems.get((target as usize).wrapping_sub(1)).cloned().ok_or("no such element; call state again")?;
        match act {
            UiAction::Click => {
                let action = Self::proxy(conn, &e, "org.a11y.atspi.Action").await.map_err(err)?;
                let n: i32 = action.get_property("NActions").await.unwrap_or(0);
                if n > 0 {
                    let _: bool = action.call("DoAction", &(0i32,)).await.map_err(err)?;
                    return Ok(Outcome::Done("activated".into()));
                }
                if Self::grab_focus(conn, &e).await {
                    return Ok(Outcome::Done("focused (it has no click action)".into()));
                }
                Err("the element has no action; take a screenshot and click it by position".into())
            }
            UiAction::DoubleClick | UiAction::RightClick => {
                Err("GNOME does not tell where elements are; take a screenshot and click by position".into())
            }
            UiAction::Focus => {
                if Self::grab_focus(conn, &e).await {
                    Ok(Outcome::Done("focused".into()))
                } else {
                    Err("the element cannot take the focus".into())
                }
            }
            UiAction::SetText => {
                let set: bool = Self::ask(conn, &e, "org.a11y.atspi.EditableText", "SetTextContents", &(text,)).await.unwrap_or(false);
                if set {
                    return Ok(Outcome::Done("text set".into()));
                }
                Self::grab_focus(conn, &e).await;
                Ok(Outcome::Type { text: text.to_string(), replace: true })
            }
            UiAction::Type => {
                Self::grab_focus(conn, &e).await;
                Ok(Outcome::Type { text: text.to_string(), replace: false })
            }
            UiAction::FocusWindow => unreachable!(),
        }
    }
}
