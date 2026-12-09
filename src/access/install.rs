//! Remote access as a service of the system, or run by the open window, and at the login window.

use super::*;

/// Remote access run by this window while it is open, when no service runs it.
pub fn start_in_app() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        thread::spawn(|| loop {
            let on = || recent().filter(|c| c.enabled && !service_runs_cached());
            if on().is_some() {
                run(on);
            }
            thread::sleep(Duration::from_secs(2));
        });
    });
}

/// [`service_runs`], asked again at most every 15 s.
pub fn service_runs_cached() -> bool {
    static LAST: Mutex<Option<(std::time::Instant, bool)>> = Mutex::new(None);
    let mut l = LAST.lock().unwrap_or_else(|e| e.into_inner());
    match *l {
        Some((t, v)) if t.elapsed() < Duration::from_secs(15) => v,
        _ => {
            let v = service_runs();
            *l = Some((std::time::Instant::now(), v));
            v
        }
    }
}


/// Whether a service (Windows) or a user unit (Linux) keeps remote access on at start.
pub fn service_installed() -> bool {
    #[cfg(windows)]
    {
        return crate::admin::service_installed();
    }
    #[cfg(unix)]
    {
        return unit_file().is_some_and(|f| f.exists());
    }
    #[allow(unreachable_code)]
    false
}

/// Whether the installed service runs this very program (an older copy lacks what this has). On
/// Windows it runs its own copy under Program Files, the same as this one when size and time match.
pub fn service_is_this() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Ok(o) = Command::new("sc").args(["qc", crate::service::NAME]).creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW).output() else { return true };
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        // BINARY_PATH_NAME   : "C:\Program Files\SSH Remote\sshremote.exe" --service
        let Some(path) = text.lines().find(|l| l.contains("BINARY_PATH_NAME")).and_then(|l| l.split('"').nth(1)) else { return false };
        let stamp = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.len(), m.modified().ok()));
        return crate::sys::exe().ok().and_then(|e| stamp(&e)).is_some_and(|here| stamp(std::path::Path::new(path)) == Some(here));
    }
    #[cfg(unix)]
    {
        return unit_file()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .is_none_or(|t| t.contains("--service") && crate::sys::exe().is_ok_and(|e| t.contains(&e.display().to_string())));
    }
    #[allow(unreachable_code)]
    true
}

/// Whether the service is running now, so this window leaves remote access to it.
pub fn service_runs() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        return Command::new("sc")
            .args(["query", crate::service::NAME])
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("RUNNING"));
    }
    #[cfg(target_os = "macos")]
    {
        return Command::new("launchctl")
            .args(["print", &launchd_target()])
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("state = running"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return Command::new("systemctl").args(["--user", "is-active", "--quiet", UNIT]).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    }
    #[allow(unreachable_code)]
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
const UNIT: &str = "sshremote-access.service";

/// macOS: the launchd agent that runs remote access in the signed-in session, and where it is
/// kept.
#[cfg(target_os = "macos")]
const LAUNCHD_LABEL: &str = "dev.sshremote.access";

#[cfg(target_os = "macos")]
fn launchd_target() -> String {
    // SAFETY: getuid cannot fail.
    format!("gui/{}/{LAUNCHD_LABEL}", unsafe { libc::getuid() })
}

#[cfg(target_os = "macos")]
fn launchctl(args: &[&str]) -> Result<(), String> {
    let o = Command::new("launchctl").args(args).output().map_err(|e| e.to_string())?;
    if o.status.success() { Ok(()) } else { Err(format!("launchctl {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim())) }
}

/// The sign-in entry that starts the icon in the top bar.
#[cfg(all(unix, not(target_os = "macos")))]
fn autostart_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart").join("sshremote-tray.desktop"))
}

#[cfg(target_os = "macos")]
fn unit_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join("Library/LaunchAgents").join(format!("{LAUNCHD_LABEL}.plist")))
}

/// macOS: the system's launch agent that runs remote access at the login window, as root, with
/// the settings of the person who set it up there.
#[cfg(target_os = "macos")]
pub(super) const LOGIN_WINDOW_PLIST: &str = "/Library/LaunchAgents/dev.sshremote.loginwindow.plist";

/// macOS: root's own copy of the program for the login window, which only an administrator can
/// change (the person's app is theirs to change or replace, and never runs as root), and the
/// variable that names the person's program, whose version it follows.
#[cfg(target_os = "macos")]
pub(super) const LOGIN_WINDOW_DIR: &str = "/Library/Application Support/SSH Remote/login-window";
#[cfg(target_os = "macos")]
pub const OWNER_EXE_VAR: &str = "SSHREMOTE_OWNER_EXE";

/// The program root's copy runs: in its app when the person's is one, else the program alone.
#[cfg(target_os = "macos")]
fn login_window_exe(app: bool) -> PathBuf {
    let dir = std::path::Path::new(LOGIN_WINDOW_DIR);
    if app { dir.join("SSH Remote.app/Contents/MacOS/sshremote") } else { dir.join("sshremote") }
}

/// Puts the login window's launch agent in place or takes it away, as root: directly when this
/// runs as root, else through macOS's own question for an administrator's password. Root's copy
/// of the program goes in with it, made from this one.
#[cfg(target_os = "macos")]
pub fn login_window(on: bool) -> Result<(), String> {
    let f = std::path::Path::new(LOGIN_WINDOW_PLIST);
    let dir = std::path::Path::new(LOGIN_WINDOW_DIR);
    // It all goes into a shell line between single quotes (and that into AppleScript's quotes).
    let unsafe_path = |p: &std::path::Path| p.display().to_string().contains(['\'', '"', '\\', '\n']);
    let script = if on {
        let exe = crate::sys::exe().map_err(|e| e.to_string())?;
        // Root's copy running this: the person's program is the one it was made from.
        let ours = exe.starts_with(dir);
        let owner = if ours { std::env::var_os(OWNER_EXE_VAR).map(PathBuf::from).ok_or("whose program to follow was not said")? } else { exe.clone() };
        let app = owner.parent().and_then(|m| m.parent()).and_then(|c| c.parent()).filter(|a| a.extension().is_some_and(|e| e == "app") && owner.parent().is_some_and(|m| m.ends_with("Contents/MacOS")));
        let root_exe = login_window_exe(app.is_some());
        // (The person's, also when root's copy puts its newer self in place.)
        let base = crate::hosts::person_dir().and_then(|d| d.parent().map(PathBuf::from)).ok_or("no settings folder")?;
        let xml = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>dev.sshremote.loginwindow</string>\n<key>ProgramArguments</key><array><string>{}</string><string>remote-access</string><string>run</string><string>--service</string></array>\n<key>EnvironmentVariables</key><dict><key>XDG_CONFIG_HOME</key><string>{}</string><key>{OWNER_EXE_VAR}</key><string>{}</string></dict>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><true/>\n<key>LimitLoadToSessionType</key><string>LoginWindow</string>\n<key>ProcessType</key><string>Interactive</string>\n</dict></plist>\n",
            xml(&root_exe.display().to_string()),
            xml(&base.display().to_string()),
            xml(&owner.display().to_string())
        );
        // Already so (an update, a second install): nothing to ask for. Root's copy follows the
        // person's program by itself from then on.
        if std::fs::read_to_string(f).is_ok_and(|t| t == plist) && root_exe.is_file() {
            return Ok(());
        }
        let tmp = std::env::temp_dir().join(format!("dev.sshremote.loginwindow-{}.plist", std::process::id()));
        let from = app.map_or_else(|| owner.clone(), std::path::Path::to_path_buf);
        let to = if app.is_some() { dir.join("SSH Remote.app") } else { root_exe.clone() };
        if [&tmp, &from, &to].iter().any(|p| unsafe_path(p)) {
            return Err(crate::lang::fill(n!("{}: no place for the setting that can be passed on safely"), &[&tmp.display()]));
        }
        std::fs::write(&tmp, plist).map_err(|e| format!("{}: {e}", tmp.display()))?;
        // A copy owned by root, written whole beside the old one and then put in its place.
        let copy = if ours {
            String::new()
        } else {
            let (from, to, dir) = (from.display(), to.display(), dir.display());
            format!("/bin/mkdir -p '{dir}' && /bin/rm -rf '{to}.new' && /usr/bin/ditto '{from}' '{to}.new' && /usr/sbin/chown -R root:wheel '{to}.new' && /bin/chmod -R go-w '{to}.new' && /bin/rm -rf '{to}' && /bin/mv '{to}.new' '{to}' && ")
        };
        format!("{copy}/usr/bin/install -o root -g wheel -m 644 '{}' '{}'", tmp.display(), f.display())
    } else {
        if !f.exists() && !dir.exists() {
            return Ok(());
        }
        format!("/bin/rm -f '{}' && /bin/rm -rf '{}'", f.display(), dir.display())
    };
    // SAFETY: geteuid cannot fail.
    let out = if unsafe { libc::geteuid() } == 0 {
        Command::new("/bin/sh").args(["-c", &script]).output()
    } else {
        let what = if on { "be reachable at the login window, before anyone signs in" } else { "no longer be reachable at the login window" };
        Command::new("osascript").args(["-e", &format!("do shell script \"{script}\" with prompt \"SSH Remote wants to {what}.\" with administrator privileges")]).output()
    }
    .map_err(|e| e.to_string())?;
    if on {
        let _ = std::fs::remove_file(std::env::temp_dir().join(format!("dev.sshremote.loginwindow-{}.plist", std::process::id())));
    }
    if out.status.success() {
        Ok(())
    } else {
        Err(crate::lang::fill(n!("the login window was not set up: {}"), &[&String::from_utf8_lossy(&out.stderr).trim()]))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn unit_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("systemd").join("user").join(UNIT))
}

/// Starts remote access with the computer: the Windows service (elevated), a systemd user unit
/// that also runs before anyone opens the window (with lingering, before sign-in), or on macOS a
/// launchd agent of the signed-in session (where the screen is, and the app's permissions count).
pub fn install_service() -> Result<(), String> {
    #[cfg(windows)]
    return crate::service::install();
    #[cfg(target_os = "macos")]
    {
        let f = unit_file().ok_or(n!("no home folder"))?;
        let exe = crate::sys::exe().map_err(|e| e.to_string())?;
        std::fs::create_dir_all(f.parent().ok_or(n!("bad path"))?).map_err(|e| e.to_string())?;
        let xml = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{LAUNCHD_LABEL}</string>\n<key>ProgramArguments</key><array><string>{}</string><string>remote-access</string><string>run</string><string>--service</string></array>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><true/>\n<key>LimitLoadToSessionType</key><string>Aqua</string>\n<key>ProcessType</key><string>Interactive</string>\n</dict></plist>\n",
            xml(&exe.display().to_string())
        );
        std::fs::write(&f, plist).map_err(|e| e.to_string())?;
        let _ = launchctl(&["bootout", &launchd_target()]);
        // SAFETY: getuid cannot fail.
        launchctl(&["bootstrap", &format!("gui/{}", unsafe { libc::getuid() }), &f.display().to_string()])?;
        // Before anyone signs in too, where an administrator lets it (the rest works without).
        if let Err(e) = login_window(true) {
            eprintln!("{e}");
        }
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let f = unit_file().ok_or(n!("no home folder"))?;
        let exe = crate::sys::exe().map_err(|e| e.to_string())?;
        std::fs::create_dir_all(f.parent().ok_or(n!("bad path"))?).map_err(|e| e.to_string())?;
        let unit = format!(
            "[Unit]\nDescription=SSH Remote: remote access by ID\nAfter=network-online.target graphical-session.target\n\n[Service]\nExecStart=\"{}\" remote-access run --service\nRestart=always\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
            exe.display()
        );
        std::fs::write(&f, unit).map_err(|e| e.to_string())?;
        let ok = |args: &[&str]| Command::new("systemctl").args(args).status().map_err(|e| e.to_string()).and_then(|s| if s.success() { Ok(()) } else { Err(format!("systemctl {}", args.join(" "))) });
        ok(&["--user", "daemon-reload"])?;
        ok(&["--user", "enable", "--now", UNIT])?;
        // Lingering starts the user's units at boot, before anyone signs in; it may need rights.
        let _ = Command::new("loginctl").args(["enable-linger"]).status();
        // At the login screen and on a locked screen too, where an administrator lets it (the
        // rest works without).
        #[cfg(target_os = "linux")]
        if let Err(e) = crate::loginscreen::set(true) {
            eprintln!("{e}");
        }
        // Its icon in the top bar, with every sign-in and now.
        if let Some(a) = autostart_file() {
            let _ = std::fs::create_dir_all(a.parent().ok_or(n!("bad path"))?);
            let entry = format!(
                "[Desktop Entry]\nType=Application\nName=SSH Remote\nComment=Remote access by ID: its icon in the top bar\nExec=\"{}\" --tray\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            );
            if std::fs::write(&a, entry).is_ok() {
                let _ = Command::new(&exe).arg("--tray").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            }
        }
        return Ok(());
    }
    #[allow(unreachable_code)]
    Err(n!("not on this system").into())
}

/// Starts or stops the service that runs remote access with the computer, without installing or
/// removing it (on Windows through the UAC prompt, unless the rights are held).
pub fn service_control(start: bool) -> Result<(), String> {
    let verb = if start { "start" } else { "stop" };
    #[cfg(windows)]
    {
        let args = [verb.to_string(), crate::service::NAME.to_string()];
        if crate::admin::elevated() {
            let s = crate::sys::quiet(Command::new("sc.exe").args(&args)).output().map_err(|e| e.to_string())?;
            // 1056: already running; 1062: not running. Either way it is as asked.
            let code = s.status.code().unwrap_or(-1);
            return if s.status.success() || code == 1056 || code == 1062 { Ok(()) } else { Err(format!("sc {verb}: {}", String::from_utf8_lossy(&s.stdout).trim())) };
        }
        return match crate::admin::run_elevated("sc.exe", &args, true)? {
            true => Ok(()),
            false => Err(n!("administrator rights were not given").into()),
        };
    }
    #[cfg(target_os = "macos")]
    {
        let _ = verb;
        let f = unit_file().ok_or(n!("no home folder"))?;
        // Kept alive by launchd while loaded: stopping is unloading it, starting loading it again.
        return if start {
            // SAFETY: getuid cannot fail.
            launchctl(&["bootstrap", &format!("gui/{}", unsafe { libc::getuid() }), &f.display().to_string()]).or_else(|_| launchctl(&["kickstart", &launchd_target()]))
        } else {
            launchctl(&["bootout", &launchd_target()])
        };
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let ok = Command::new("systemctl").args(["--user", verb, UNIT]).status().map_err(|e| e.to_string())?;
        return if ok.success() { Ok(()) } else { Err(format!("systemctl --user {verb} {UNIT} failed")) };
    }
    #[allow(unreachable_code)]
    Err(n!("not on this system").into())
}

pub fn uninstall_service() -> Result<(), String> {
    #[cfg(windows)]
    return crate::service::uninstall();
    #[cfg(target_os = "macos")]
    {
        let _ = launchctl(&["bootout", &launchd_target()]);
        if let Some(f) = unit_file() {
            let _ = std::fs::remove_file(f);
        }
        return login_window(false);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("systemctl").args(["--user", "disable", "--now", UNIT]).status();
        if let Some(f) = unit_file() {
            let _ = std::fs::remove_file(f);
        }
        #[cfg(target_os = "linux")]
        if crate::loginscreen::installed()
            && let Err(e) = crate::loginscreen::set(false)
        {
            eprintln!("{e}");
        }
        // The icon notices the service went and goes too.
        if let Some(a) = autostart_file() {
            let _ = std::fs::remove_file(a);
        }
        let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).status();
        return Ok(());
    }
    #[allow(unreachable_code)]
    Err(n!("not on this system").into())
}
