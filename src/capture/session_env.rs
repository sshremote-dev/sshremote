//! A login without a desktop's variables (over SSH, or as a service) pointed at the person's
//! desktop session: its bus, its display and its Wayland socket.

/// An SSH login has no session bus variables; point them at the user's desktop session.
pub fn ensure_env() {
    let uid = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("Uid:")).and_then(|l| l.split_whitespace().nth(1)).map(str::to_owned)
        })
        .unwrap_or_else(|| "1000".into());
    let run = format!("/run/user/{uid}");
    // SAFETY: called at startup before other threads use the environment.
    unsafe {
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            std::env::set_var("XDG_RUNTIME_DIR", &run);
        }
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            std::env::set_var("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={run}/bus"));
        }
    }
    if std::env::var_os("DISPLAY").is_some() && std::env::var_os("XAUTHORITY").is_some() {
        return;
    }
    // Asked once: a session without an X authority would otherwise ask at every monitor or share.
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // The desktop session's display (Xwayland is not always :0) and its X authority come from the user manager.
    let env = std::process::Command::new("systemctl").args(["--user", "show-environment"]).output();
    if let Ok(out) = env {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((k @ ("DISPLAY" | "WAYLAND_DISPLAY" | "XAUTHORITY" | "XDG_CURRENT_DESKTOP" | "XDG_SESSION_TYPE"), v)) = line.split_once('=')
                && std::env::var_os(k).is_none()
            {
                // SAFETY: as above.
                unsafe { std::env::set_var(k, v) };
            }
        }
    }
    // A desktop that tells the user manager nothing (some X11 ones): the session's own programs
    // know their display.
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        for (k, v) in session_env(&uid) {
            if std::env::var_os(&k).is_none() {
                // SAFETY: as above.
                unsafe { std::env::set_var(k, v) };
            }
        }
    }
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        let run = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| run.clone().into());
        if let Some(socket) = wayland_socket(&run) {
            // SAFETY: as above.
            unsafe {
                std::env::set_var("WAYLAND_DISPLAY", socket);
                if std::env::var_os("XDG_SESSION_TYPE").is_none() {
                    std::env::set_var("XDG_SESSION_TYPE", "wayland");
                }
            }
        }
    }
}

/// The programs a desktop session runs (its shell, compositor, session manager or panel), each
/// with the desktop it tells of: only theirs tell the desktop's display; any other (a test's
/// Xvfb) could point somewhere else.
const DESKTOPS: &[(&str, &str)] = &[
    ("gnome-shell", "GNOME"), ("gnome-session-b", "GNOME"), ("xfce4-session", "XFCE"), ("xfwm4", "XFCE"), ("xfce4-panel", "XFCE"),
    ("plasmashell", "KDE"), ("kwin_x11", "KDE"), ("kwin_wayland", "KDE"), ("ksmserver", "KDE"), ("lxqt-session", "LXQt"),
    ("lxqt-panel", "LXQt"), ("openbox", ""), ("mate-session", "MATE"), ("marco", "MATE"), ("mate-panel", "MATE"),
    ("cinnamon", "X-Cinnamon"), ("cinnamon-sessio", "X-Cinnamon"), ("muffin", "X-Cinnamon"), ("budgie-wm", "Budgie:GNOME"),
    ("budgie-panel", "Budgie:GNOME"), ("i3", "i3"), ("sway", "sway"), ("swaybar", "sway"), ("swaybg", "sway"), ("Hyprland", "Hyprland"),
    ("cosmic-comp", "COSMIC"), ("cosmic-session", "COSMIC"), ("cosmic-panel", "COSMIC"), ("labwc", "labwc"), ("wayfire", "wayfire"),
    ("river", "river"), ("niri", "niri"), ("waybar", ""),
];

/// The display variables of this user's desktop session, as its own programs have them: the
/// newest one that knows its display, else the newest at all (a compositor's own start has no
/// display yet); the desktop's name from which program it is when none says it.
fn session_env(uid: &str) -> Vec<(String, String)> {
    const WANTED: [&str; 5] = ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE"];
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    // (knows its display, pid): the best first.
    type Vars = Vec<(String, String)>;
    let mut best: Option<((bool, u64), Vars)> = None;
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u64>().ok()) else { continue };
        let Some(&(_, name)) = std::fs::read_to_string(e.path().join("comm")).ok().and_then(|c| DESKTOPS.iter().find(|d| d.0 == c.trim())) else {
            continue;
        };
        let mine = std::fs::read_to_string(e.path().join("status")).ok().is_some_and(|s| s.lines().any(|l| l.starts_with("Uid:") && l.split_whitespace().nth(1) == Some(uid)));        let Some(env) = mine.then(|| std::fs::read(e.path().join("environ")).ok()).flatten() else { continue };
        let vars: Vec<(String, String)> = env
            .split(|b| *b == 0)
            .filter_map(|kv| std::str::from_utf8(kv).ok()?.split_once('='))
            .filter(|(k, _)| WANTED.contains(k))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        // Another session's, whose displays are not where this one looks for them.
        let theirs = env.split(|b| *b == 0).find_map(|kv| kv.strip_prefix(b"XDG_RUNTIME_DIR="));
        if let (Some(t), Some(ours)) = (theirs, std::env::var_os("XDG_RUNTIME_DIR"))
            && t != ours.as_encoded_bytes()
        {
            continue;
        }
        let mut vars = vars;
        if !name.is_empty() && !vars.iter().any(|(k, _)| k == "XDG_CURRENT_DESKTOP") {
            vars.push(("XDG_CURRENT_DESKTOP".into(), name.into()));
        }
        let rank = (vars.iter().any(|(k, _)| k == "DISPLAY" || k == "WAYLAND_DISPLAY"), pid);
        if best.as_ref().is_none_or(|(r, _)| rank > *r) {
            best = Some((rank, vars));
        }
    }
    best.map(|(_, v)| v).unwrap_or_default()
}

/// The newest Wayland display of this user's that answers (`wayland-1`): a compositor whose
/// display no program tells of.
fn wayland_socket(run: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::FileTypeExt;
    let mut found: Option<(std::time::SystemTime, String)> = None;
    for e in std::fs::read_dir(run).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("wayland-") || name.ends_with(".lock") || !e.file_type().is_ok_and(|t| t.is_socket()) {
            continue;
        }
        let when = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        if found.as_ref().is_none_or(|(w, _)| when > *w) && std::os::unix::net::UnixStream::connect(e.path()).is_ok() {
            found = Some((when, name));
        }
    }
    found.map(|(_, n)| n)
}
