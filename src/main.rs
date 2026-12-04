// Builds with only some parts (the extensions' helpers) leave the others' code unused.
#![cfg_attr(not(all(feature = "gui", feature = "remote", feature = "web", feature = "mcp")), allow(dead_code))]
// Tuples named where they are used (a D-Bus reply, a cache, a few results) read better than aliases.
#![allow(clippy::type_complexity)]
#[macro_use]
mod lang;
#[cfg(all(target_os = "linux", feature = "remote"))]
mod console;
#[cfg(all(target_os = "linux", feature = "remote"))]
mod loginscreen;
#[cfg(feature = "remote")]
mod team;
#[cfg(all(feature = "gui", not(target_os = "macos")))]
mod desktop_entry;
#[cfg(feature = "remote")]
mod access;
mod admin;
#[cfg(feature = "remote")]
mod agent;
mod apps;
#[cfg(feature = "remote")]
mod audio;
mod backup;
mod bilevel;
#[cfg(feature = "remote")]
mod capture;
#[cfg(feature = "remote")]
mod chat;
#[cfg(feature = "remote")]
mod display;
#[cfg(feature = "remote")]
mod client;
#[cfg(feature = "remote")]
mod clip;
// What the remote parts use is unused without them.
#[cfg_attr(not(feature = "remote"), allow(dead_code, unused_imports))]
#[cfg(feature = "remote")]
mod av1;
#[cfg(feature = "remote")]
mod hwdec;
#[cfg(feature = "remote")]
mod hwenc;
mod color;
#[cfg(windows)]
#[cfg(feature = "remote")]
mod conpty;
#[cfg(windows)]
mod console_user;
mod computers;
mod ext;
mod exthost;
#[cfg(feature = "remote")]
mod files;
#[cfg(all(feature = "gui", feature = "remote"))]
mod filewin;
#[cfg(feature = "gui")]
#[cfg_attr(not(feature = "remote"), allow(dead_code, unused_imports))]
mod gui;
#[cfg(feature = "remote")]
mod grant;
#[cfg(feature = "remote")]
mod hostctl;
#[cfg(feature = "remote")]
mod print;
#[cfg(feature = "remote")]
mod porttunnel;
#[cfg(feature = "remote")]
mod record;
#[cfg(feature = "remote")]
mod totp;
mod here;
mod hosts;
mod lan;
#[cfg(windows)]
#[cfg(feature = "gui")]
mod keygrab;
#[cfg(feature = "remote")]
mod keys;
mod update;
mod modules;
mod options;
#[cfg(feature = "gui")]
mod markdown;
#[cfg(feature = "mcp")]
mod mcp;
#[cfg(feature = "remote")]
mod net;
#[cfg_attr(not(feature = "remote"), allow(dead_code, unused_imports))]
mod proto;
#[cfg_attr(not(feature = "remote"), allow(dead_code, unused_imports))]
mod proxy;
mod pty;
#[cfg(feature = "remote")]
mod quant;
#[cfg(windows)]
#[cfg(feature = "remote")]
mod relay;
#[cfg_attr(not(feature = "remote"), allow(dead_code))]
mod scroll;
#[cfg(all(windows, feature = "remote"))]
mod service;
#[cfg(feature = "remote")]
mod session;
#[cfg_attr(not(feature = "remote"), allow(dead_code, unused_imports))]
mod shared;
#[cfg(feature = "remote")]
mod shot;
#[cfg(feature = "remote")]
mod sixel;
mod kitty;
#[cfg(feature = "remote")]
mod relaylink;
mod script;
mod sys;
#[cfg(feature = "gui")]
#[cfg_attr(not(feature = "remote"), allow(dead_code, unused_imports))]
mod termwin;
#[cfg(feature = "gui")]
mod tools;
#[cfg(feature = "remote")]
mod pointers;
#[cfg(feature = "remote")]
mod tcppunch;
#[cfg(feature = "remote")]
mod transport;
#[cfg(feature = "remote")]
mod udp;
mod tunnels;
#[cfg(feature = "remote")]
mod ui;
mod vault;
#[cfg(feature = "web")]
mod web;
// Some keys are only sent on to Windows.
#[cfg(feature = "remote")]
mod video;
#[cfg_attr(not(all(windows, feature = "remote")), allow(dead_code))]
mod xk;

use color::Mode;

/// The licenses of everything built into the program (scripts/licenses.py makes the file).
pub const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");

const USAGE: &str = "\
usage: sshremote                       open the window: connect screen, recent hosts
       sshremote [options] HOST        view HOST's desktop over ssh in this terminal
       sshremote --gui [options] [HOST] the same in a window
       sshremote --term [options]      choose a recent or ~/.ssh/config host, then view it here
       sshremote mcp [options] HOST    MCP server on stdio so an AI agent can see and operate HOST
       sshremote mcp --here            the same for this computer's own screen
       sshremote terminal [HOST [PORT]] [--split HOST] [--split-down HOST] [--view V] [-- CMD...]
                                  the workspace with a terminal pane: a local shell, or ssh to HOST;
                                  --split adds panes beside or below (HOST local: a shell here);
                                  --view text or markdown starts the first in that view; -- runs CMD
       sshremote module [list | on ID | off ID]   turn parts of the app on or off
       sshremote here                  how others reach this computer: its name, addresses and ID
       sshremote find                  computers on this network with remote access on
       sshremote wake MAC|ADDRESS      wake a computer by its network card (Wake-on-LAN)
       sshremote tunnel ADDRESS [-p SSH-PORT] [--password P] -L PORT:HOST:PORT | -R PORT:HOST:PORT | -D PORT ...
                                  port forwards through an SSH computer or one reached by its ID, until
                                  stopped: a port here that leads there (-L), one there that leads here
                                  (-R), a SOCKS proxy here (-D); by ID with its saved password or P
       sshremote web [--listen ADDR] [--password-file F] [--relay HOST] [--id-only]
                                  terminals in a browser: this computer and its ~/.ssh/config hosts,
                                  and computers by ID (--id-only: those alone, no SSH or sign-in)
       sshremote ext list|available|install FILE-OR-ID|update|remove ID|roll-back ID|pack DIR OUT.sshx|new DIR|dev DIR
                                  extensions: style packs from sshremote.dev or a file;
                                  roll-back ID returns to the version before the last update
       sshremote ext run ID COMMAND [TEXT]  run an extension's command and print what it returns
       sshremote --version             which version this is
       sshremote update [--check]      put the newer version from sshremote.dev in place of this one
       sshremote licenses              the licenses of the open-source software built into this program
       sshremote --agent [--capture B] remote side, started by the viewer
       sshremote remote-access [status|log|idle MIN|off|trusted [forget]|proxy URL|off|on|off|run|id|password [NEW]|relay HOST|ask on|off|allow RIGHTS|
                                straight|lan|direct|requests|cameras|record on|off|passwords lasting|one-time|both|one-time|
                                from ADDRESS|RANGE...|anywhere|ids ID...|anyone|viewers|end N|install|uninstall|service start|stop]
                                       this computer reachable by ID and password through a relay
       sshremote --tray                Windows: the icon in the notification area for the service (remote
                                  access, who comes in, the service); started with each sign-in
       sshremote --install-service | --uninstall-service
                                  Windows: add or remove the service alone (remote-access install
                                  also turns remote access on)
       sshremote sshremote://ID[@RELAY[:PORT]] --password P [--code C]  view a computer by its remote access ID
       sshremote sshremote://ID[@RELAY[:PORT]] --team         ... of your team, with a ticket (sshremote team login)
       sshremote team [status | join URL TOKEN | leave | login URL [NAME] | logout | devices]
       sshremote team serve --listen ADDR --data DIR --url URL   the team server (docs/team.md); team admin NAME --data DIR
                                       (C: its authenticator app's code, with two-step sign-in)

options:
  --local         no ssh: an agent on this computer (a synthetic desktop unless --capture)
  --preset P      auto (default), or 0 (black and white, 30 fps) .. 4 (full colour, 60 fps)
  --budget KB/s   traffic auto stays under (default: as much as the link takes without delay)
  --mode M        mono gray4 gray16 16c 256c true
  --scale P       capture scale in percent, 10-100
  --fps N         frame rate cap, 1-120
  --codec C       films in: auto (default), av1, h264, h265 (on both sides' video hardware)
  --cell WxH      terminal cell size in pixels (default: ask the terminal, else 10x20)
  --capture B     agent capture backend: auto gnome windows synthetic
  --remote CMD    agent command on HOST (default: sshremote --agent)
  --ssh ARG       extra ssh argument, repeatable (e.g. --ssh -p --ssh 2222)
  --sound         play the host's sound (about 8 KB/s)
  --fullscreen    window mode: start in full screen (Ctrl+Alt+Enter leaves it)
  --open WHAT     window mode: start with the host's terminal in place of its screen (terminal),
                  its files and the screen paused (files), or beside the screen a terminal panel
                  (panel) and the chat (chat); several in one value, as 'panel chat'
  --probe SECS    run headless for SECS and print traffic (with --view WxH, --dump out.ppm)

keys: Ctrl+] opens the menu (q quit, 0-4 presets, a auto, m colour, +/- scale, f fps, z zoom, r refresh)";

fn parse_client(args: &[String]) -> Result<options::Options, String> {
    let mut o = options::Options {
        host: None,
        local: false,
        gui: false,
        remote: options::REMOTE.into(),
        capture: String::new(),
        ssh_args: Vec::new(),
        password: None,
        preset: None,
        budget: None,
        mode: None,
        scale: None,
        fps: None,
        codec: crate::proto::CODEC_AUTO,
        cell: None,
        probe: None,
        probe_type: String::new(),
        probe_scroll: 0,
        probe_send: None,
        probe_fetch: None,
        probe_monitor: None,
        sound: false,
        open: String::new(),
    };
    let mut view = (1900u16, 1000u16);
    let mut dump = None;
    let mut probe = None;
    let mut code: Option<String> = None;
    let mut here = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--local" => o.local = true,
            // This computer's own screen, through a local agent: for MCP on the machine it runs on.
            "--here" => {
                o.local = true;
                here = true;
            }
            "--gui" => o.gui = true,
            "--term" => {}
            "--preset" => {
                let v = val()?;
                o.preset = if v == "auto" { None } else { Some(v.parse::<usize>().ok().filter(|i| *i < crate::proto::PRESETS.len()).ok_or("bad --preset")?) };
            }
            "--budget" => o.budget = Some(val()?.parse().map_err(|_| "bad --budget")?),
            "--mode" => o.mode = Some(Mode::parse(&val()?).ok_or("bad --mode")?),
            "--scale" => o.scale = Some(val()?.parse().map_err(|_| "bad --scale")?),
            "--fps" => o.fps = Some(val()?.parse().map_err(|_| "bad --fps")?),
            "--codec" => {
                use crate::proto::{CODEC_AUTO, CODEC_AV1, CODEC_H264, CODEC_H265};
                o.codec = match val()?.as_str() {
                    "auto" => CODEC_AUTO,
                    "av1" => CODEC_AV1,
                    "h264" => CODEC_H264,
                    "h265" => CODEC_H265,
                    _ => return Err("bad --codec: auto, av1, h264 or h265".into()),
                }
            }
            "--cell" => {
                let v = val()?;
                let (w, h) = v.split_once('x').ok_or("bad --cell")?;
                o.cell = Some((w.parse().map_err(|_| "bad --cell")?, h.parse().map_err(|_| "bad --cell")?));
            }
            "--capture" => o.capture = val()?,
            "--remote" => o.remote = val()?,
            "--ssh" => o.ssh_args.push(val()?),
            "--password" => o.password = Some(val()?),
            // The password as the first line of the input (never on the command line, which
            // others here may see): as a host opens the viewer's computer when the sides switch.
            "--password-stdin" => {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
                o.password = Some(line.trim_end_matches(['\r', '\n']).to_string());
            }
            // A computer of the person's team: a ticket from the team server instead of a password.
            #[cfg(feature = "remote")]
            "--team" => o.password = Some(net::TEAM_MARK.to_string()),
            // Two-step sign-in: the authenticator app's code, joined to the password.
            "--code" => code = Some(val()?),
            "--sound" => o.sound = true,
            "--fullscreen" => o.open.push_str(" fullscreen"),
            "--open" => o.open = val()?,
            "--probe" => probe = Some(val()?.parse::<f64>().ok().filter(|s| (0.0..=86_400.0).contains(s)).ok_or("bad --probe: 0 to 86400 seconds")?),
            "--view" => {
                let v = val()?;
                let (w, h) = v.split_once('x').ok_or("bad --view")?;
                view = (w.parse().map_err(|_| "bad --view")?, h.parse().map_err(|_| "bad --view")?);
            }
            "--dump" => dump = Some(val()?),
            "--type" => o.probe_type = val()?,
            "--send" => o.probe_send = Some(val()?),
            "--fetch" => o.probe_fetch = Some(val()?),
            "--monitor" => o.probe_monitor = Some(val()?.parse().map_err(|_| "bad --monitor")?),
            "--scroll" => o.probe_scroll = val()?.parse().map_err(|_| "bad --scroll")?,
            "-h" | "--help" => return Err(USAGE.into()),
            s if s.starts_with('-') => return Err(format!("unknown option {s}\n\n{USAGE}")),
            s => o.host = Some(s.into()),
        }
    }
    o.probe = probe.map(|secs| (secs, view, dump));
    #[cfg(not(feature = "remote"))]
    let _ = code;
    #[cfg(feature = "remote")]
    if let (Some(c), Some(p)) = (code, o.password.as_mut()) {
        *p = net::Given::join(p, c.trim());
    }
    if o.capture.is_empty() {
        o.capture = if o.local && !here { "synthetic" } else { "auto" }.into();
    }
    if !o.local && !o.gui && o.host.is_none() {
        // `sshremote --term` without a host: choose one in the terminal.
        if !args.iter().any(|a| a == "--term") {
            return Err(USAGE.into());
        }
        o.host = Some(computers::pick().ok_or("no host chosen")?);
    }
    if let Some(h) = o.host.as_deref().filter(|_| !o.local && o.probe.is_none()) {
        computers::used(h, None);
    }
    // A password handed over by the window that started this one, through the environment (a
    // command line can be read by other users); taken out of it, so nothing started from here
    // inherits it.
    if let Some(p) = std::env::var_os(PASSWORD_VAR) {
        if o.password.is_none() {
            o.password = Some(p.to_string_lossy().into_owned());
        }
        // SAFETY: read and removed while the command line is read, before other threads start.
        unsafe { std::env::remove_var(PASSWORD_VAR) };
    }
    Ok(o)
}

/// The variable a password for a computer's ID comes in, from the window that started this one.
pub const PASSWORD_VAR: &str = "SSHREMOTE_PASSWORD";

/// Gives command-line use a console: the parent's, or a new one, with the standard handles on it.
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, GetConsoleWindow, GetStdHandle, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        // Redirected (ssh, a pipe, a file) or already on a console: nothing to do.
        if !GetConsoleWindow().is_null() || (!out.is_null() && out != INVALID_HANDLE_VALUE) {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 && AllocConsole() == 0 {
            return;
        }
        let open = |name: &str, access: u32| {
            let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            CreateFileW(
                w.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        let conout = open("CONOUT$", GENERIC_READ | GENERIC_WRITE);
        let conin = open("CONIN$", GENERIC_READ | GENERIC_WRITE);
        if conout != INVALID_HANDLE_VALUE {
            SetStdHandle(STD_OUTPUT_HANDLE, conout);
            SetStdHandle(STD_ERROR_HANDLE, conout);
        }
        if conin != INVALID_HANDLE_VALUE {
            SetStdHandle(STD_INPUT_HANDLE, conin);
        }
    }
}

/// Runs ssh so the saved password of `host` answers its password prompt (once, so a stale password
/// fails fast), and a new host key is accepted as `yes` would.
fn saved_login(host: &str, argv: &[String]) -> i32 {
    let mut cmd = std::process::Command::new(&argv[0]);
    if let Some(secret) = vault::get(host) {
        cmd.args(["-o", "NumberOfPasswordPrompts=1", "-o", "StrictHostKeyChecking=accept-new"]);
        cmd.envs(vault::askpass_env(host, None, &secret));
    }
    cmd.args(&argv[1..]);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = cmd.exec();
        eprintln!("sshremote: {}: {e}", argv[0]);
        1
    }
    #[cfg(windows)]
    match cmd.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("sshremote: {}: {e}", argv[0]);
            1
        }
    }
}

/// A crash leaves its reason in the settings folder: a window started without a console has
/// nowhere else to say it.
fn note_crashes() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        #[cfg(all(any(windows, target_os = "linux"), feature = "gui", feature = "remote"))]
        gui::held::bring_back();
        if let Some(dir) = hosts::config_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let when = sys::now_secs();
            let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
            let text = format!(
                "sshremote {} crashed at {} (unix time {when}), thread {thread}:
{info}
{}

",
                env!("CARGO_PKG_VERSION"),
                sys::local_time(when),
                std::backtrace::Backtrace::force_capture()
            );
            use std::io::Write;
            // As itself only (never through a link): root's copy at the login screen writes in
            // another person's folder.
            if let Ok(mut f) = sys::open_own(&dir.join("crash.txt"), true) {
                let _ = f.write_all(text.as_bytes());
            }
        }
        default(info);
    }));
}

fn main() {
    note_crashes();
    update::tidy();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // A command the notification area's icon runs with administrator rights: no console for it.
    let no_console = args.first().is_some_and(|a| a == "--no-console");
    if no_console {
        args.remove(0);
    }
    // ssh runs this program as its askpass helper with the prompt as the only argument.
    if let Ok(secret) = std::env::var(vault::ASKPASS_SECRET)
        && args.len() == 1
        && !args[0].starts_with("--")
    {
        // Only the destination's password prompt or a passphrase prompt gets the secret; anything
        // else (a jump host's password, a question) is declined.
        if !vault::askpass_answers(&args[0], std::env::var(vault::ASKPASS_FOR).ok().as_deref()) {
            std::process::exit(1);
        }
        println!("{secret}");
        return;
    }
    // Which version this is, for a bug report or to check an update took.
    if args.len() == 1 && (args[0] == "--version" || args[0] == "-V") {
        println!("sshremote {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // `--saved-login HOST -- ssh ...`: ssh with the password saved for HOST answering its prompt.
    if args.first().is_some_and(|a| a == "--saved-login") && args.len() > 3 && args[2] == "--" {
        std::process::exit(saved_login(&args[1], &args[3..]));
    }
    // A sshremote:// link opened from a browser or another program (`--open-link LINK`, or the
    // link alone as it was registered before): the window opens with it, and nothing else on the
    // line is taken (a launcher that passes quotes through cannot add options).
    // Started from the desktop's menu, which gives no link.
    if args.len() == 1 && args[0] == "--open-link" {
        args.clear();
    }
    let link = match args.as_slice() {
        [flag, l] if flag == "--open-link" => Some(l.clone()),
        [l] if l.starts_with("sshremote://") => Some(l.clone()),
        [flag, ..] if flag == "--open-link" => Some(String::new()),
        _ => None,
    };
    if let Some(l) = link {
        #[cfg(feature = "remote")]
        let fine = !l.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"') && net::Address::parse(&l).is_some();
        #[cfg(not(feature = "remote"))]
        let fine = false;
        if !fine {
            eprintln!("sshremote: not a link to a computer: {l}");
            std::process::exit(2);
        }
        let opt = parse_client(&["--gui".to_string(), l]).expect("a link's options");
        if let Err(e) = open_window(opt) {
            eprintln!("sshremote: {e}");
            std::process::exit(1);
        }
        return;
    }
    // Started again with administrator rights, the window before's tabs with it.
    let again = args.len() == 1 && args[0] == admin::AGAIN;
    if args.is_empty() || again {
        // Started from a file manager or a shortcut: open the window.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
            // A console that holds only this process was made for it; drop it rather than show an empty window.
            let mut pids = [0u32; 2];
            if GetConsoleProcessList(pids.as_mut_ptr(), 2) == 1 {
                FreeConsole();
            }
        }
        // Administrator rights are asked for at start only when chosen; without them the window
        // works and asks when something needs them.
        if again {
            admin::note_again();
        } else if admin::ask_at_start() && !admin::elevated() && admin::relaunch(&[]).unwrap_or(false) {
            return;
        }
        let opt = parse_client(&["--gui".to_string()]).expect("default options");
        if let Err(e) = open_window(opt) {
            // No console here: the reason goes beside the settings too.
            if let Some(dir) = hosts::config_dir() {
                let _ = std::fs::write(
                    dir.join("crash.txt"),
                    format!(
                        "sshremote stopped: {e}
"
                    ),
                );
            }
            eprintln!("sshremote: {e}");
            std::process::exit(1);
        }
        return;
    }
    // Without a console of its own (a double click under the manifest's detached policy), command-line
    // use borrows the terminal it was started from, or opens one; window modes and helpers need none.
    #[cfg(windows)]
    if !no_console
        && !args.iter().any(|a| ["--gui", "--service", "--tray", "--chat-window", "--agent", "--stats"].contains(&a.as_str()))
        && !["terminal", "--msi", "--start-service-again"].contains(&args[0].as_str())
    {
        attach_console();
    }
    if let Err(e) = run(&args) {
        let who = if args[0] == "mcp" { "sshremote mcp" } else { "sshremote" };
        // A host's words may be in it: none of its escape sequences reach this terminal.
        let e: String = e.chars().map(|c| if c.is_control() && !matches!(c, '\n' | '\t') { '\u{fffd}' } else { c }).collect();
        eprintln!("{who}: {e}");
        std::process::exit(1);
    }
}

/// Runs what the command line asks for.
fn run(args: &[String]) -> Result<(), String> {
    match args[0].as_str() {
        #[cfg(feature = "gui")]
        "terminal" => terminal(&args[1..]),
        #[cfg(all(windows, feature = "remote"))]
        "--install-service" => service::install(),
        #[cfg(all(windows, feature = "remote"))]
        "--uninstall-service" => service::uninstall(),
        #[cfg(all(windows, feature = "remote"))]
        "--service" => service::dispatch(),
        #[cfg(all(windows, feature = "remote"))]
        "--start-service-again" => service::start_when_stopped(),
        #[cfg(all(windows, feature = "remote"))]
        "--msi" => service::msi(&args[1..]),
        #[cfg(feature = "gui")]
        "--tray" => gui::run_tray(),
        #[cfg(feature = "remote")]
        // Remote access by ID through a relay: its settings, and the loop a service runs.
        #[cfg(feature = "remote")]
        "remote-access" => access::cli(&args[1..]),
        // A team: this computer in one, a person signed in to one, or the team's own server.
        #[cfg(feature = "remote")]
        "team" => team::cli(&args[1..]),
        #[cfg(all(feature = "gui", feature = "remote"))]
        "--chat-window" => {
            let grant = args.iter().position(|a| a == "--grant").and_then(|i| args.get(i + 1)).and_then(|g| g.parse().ok());
            let code = args.iter().position(|a| a == "--code").and_then(|i| args.get(i + 1)).filter(|c| c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit())).cloned();
            let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
            let who = get("--who-how").zip(get("--who-from"));
            chat::run_window(args.get(1).cloned().unwrap_or_else(|| "Viewer".into()), args.iter().any(|a| a == "--by-id"), grant, code, who)
        }
        // The black windows that hide a Mac's screen from whoever sits there (`hostctl`).
        #[cfg(all(target_os = "macos", feature = "remote"))]
        "--cover" => capture::macprivacy::run_cover(),
        // Text typed through GNOME's input method, for an agent.
        #[cfg(all(target_os = "linux", feature = "remote"))]
        capture::ibus::FLAG => capture::ibus::run(),
        // The load and the time every 2 s, for a viewer to show beside this host's terminals.
        #[cfg(feature = "gui")]
        "--stats" => gui::look::print_stats(),
        #[cfg(not(feature = "gui"))]
        "--stats" | "terminal" => Err(NO_WINDOWS.into()),
        // Extensions: list, install from a file or the registry, update, remove, pack.
        "ext" => ext::cli(&args[1..]),
        "update" => update::cli(&args[1..]),
        "licenses" => {
            // Into a pager that may stop reading early.
            let _ = std::io::Write::write_all(&mut std::io::stdout(), NOTICES.as_bytes());
            Ok(())
        }
        "module" => modules::cli(&args[1..]),
        "here" => here::cli(),
        // Computers nearby with remote access on, and waking one by its network card.
        "find" => {
            let found = lan::find(std::time::Duration::from_secs(2));
            if found.is_empty() {
                println!("No computer answered on this network.");
            }
            for f in found {
                println!("{}  {}  {}  {}  {}", computers::spaced(&f.id), f.ip, f.name, f.mac, f.address());
            }
            Ok(())
        }
        "tunnel" => tunnels::cli(&args[1..]),
        "wake" => {
            let what = args.get(1).ok_or("usage: sshremote wake MAC | ADDRESS")?;
            let mac = if lan::parse_mac(what).is_some() { what.clone() } else { computers::get(what).map(|c| c.mac).filter(|m| !m.is_empty()).ok_or("no hardware address is known for it")? };
            lan::wake(&mac).map(|()| println!("Wake-up sent to {mac}."))
        }
        // The gateway browsers reach terminals through (web.sshremote.dev).
        #[cfg(feature = "web")]
        "web" => modules::need("web").and_then(|()| web::run(&args[1..])),
        #[cfg(not(feature = "web"))]
        "web" => Err("this sshremote was built without the web gateway".into()),
        // stdout carries JSON-RPC only; everything else goes to stderr.
        #[cfg(feature = "mcp")]
        "mcp" => modules::need("mcp").and_then(|()| parse_client(&args[1..])).and_then(|o| mcp::run(&o)),
        #[cfg(not(feature = "mcp"))]
        "mcp" => Err("this sshremote was built without the MCP server".into()),
        // The viewer starts the agent as `REMOTE` with options after it; options a newer viewer
        // adds are passed over, so the two versions still meet.
        #[cfg(feature = "remote")]
        _ if args.iter().any(|a| a == "--agent") => {
            let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).map(String::as_str);
            let pipe = get("--pipe");
            // Started for a viewer who came by this computer's ID: the person at the screen is told.
            if args.iter().any(|a| a == "--ports-only") {
                agent::mark_ports_only();
            }
            if args.iter().any(|a| a == "--by-id") {
                agent::mark_by_id(get("--grant").and_then(|g| g.parse().ok()).unwrap_or(grant::ALL), args.iter().any(|a| a == "--cameras"));
                if let Some(c) = get("--code") {
                    agent::set_code(c);
                }
                if let (Some(h), Some(f)) = (get("--who-how"), get("--who-from")) {
                    agent::set_who(h, f);
                }
                let way = |k: &str| get(k).and_then(|w| w.parse::<u8>().ok()).filter(|w| *w <= agent::WAY_IN).unwrap_or(agent::WAY_BOTH);
                agent::set_ways(way("--clip-way"), way("--files-way"));
                if let Some(hf) = get("--who-hex") {
                    agent::set_who_hex(hf);
                }
                agent::set_plain(args.iter().any(|a| a == "--plain-wallpaper"));
                if let Some(c) = get("--cap").and_then(|c| c.parse().ok()) {
                    agent::set_cap(c);
                }
                if let Some(r) = get("--relays") {
                    agent::set_relays(r);
                }
            }
            let r = agent::run(get("--capture").unwrap_or("auto"), pipe);
            // A relay helper has no visible stderr; keep its failure where it can be found: beside
            // the program (the service's copy is in a folder only administrators can write), never
            // under a fixed name in a shared temporary folder another user could plant a link at.
            if let (Err(e), Some(_)) = (&r, pipe)
                && let Some(dir) = crate::sys::exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()))
            {
                let _ = std::fs::write(dir.join("sshremote-agent.log"), e);
            }
            r
        }
        #[cfg(feature = "remote")]
        _ => parse_client(args).and_then(|o| if o.gui { open_window(o) } else { client::run(o) }),
        // A build for the window alone: it opens, and the rest says what is missing.
        #[cfg(not(feature = "remote"))]
        _ => match parse_client(args) {
            Ok(opt) if opt.gui && opt.host.is_none() && !opt.local => open_window(opt),
            _ => Err("this sshremote was built without screens, files and the agent".into()),
        },
    }
}

/// What a build without windows says when one is asked for.
#[cfg(not(feature = "gui"))]
pub const NO_WINDOWS: &str = "this sshremote has no windows (a build for the command line and services)";

/// The open window: the workspace and its tools.
fn open_window(opt: options::Options) -> Result<(), String> {
    #[cfg(feature = "gui")]
    return gui::run(&opt);
    #[cfg(not(feature = "gui"))]
    {
        let _ = opt;
        Err(NO_WINDOWS.into())
    }
}

#[cfg(feature = "gui")]
/// `terminal [HOST [PORT]] [--split HOST] [--split-down HOST] [--view V] [-- CMD...]`.
fn terminal(args: &[String]) -> Result<(), String> {
    // "local" is a shell here.
    let shell = |host: &str, port: &str| {
        if host == "local" { gui::TermStart::Local } else { gui::TermStart::Host(host.to_string(), port.to_string()) }
    };
    let mut first = None;
    let mut panes = Vec::new();
    let mut view = None;
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--view" => {
                let v = it.next().ok_or("--view needs a value")?;
                if !["terminal", "text", "markdown"].contains(&v.as_str()) {
                    return Err(format!("--view is terminal, text or markdown, not {v}"));
                }
                view = Some(v.clone());
            }
            // Everything after -- is a command to run in the first pane.
            "--" => first = Some(gui::TermStart::Command(it.by_ref().cloned().collect())),
            "--split" | "--split-down" => {
                let host = it.next().ok_or(format!("{a} needs a host (local for a shell here)"))?;
                panes.push((shell(host, ""), a == "--split"));
            }
            s if s.starts_with('-') => return Err(format!("unknown option {s}\n\n{USAGE}")),
            host if first.is_none() => {
                let port = it.next_if(|p| p.parse::<u16>().is_ok()).map_or("", |s| s.as_str());
                first = Some(shell(host, port));
            }
            extra => return Err(format!("one host only, then --split for more panes (not {extra})")),
        }
    }
    gui::run_terminal(first.unwrap_or(gui::TermStart::Local), panes, view)
}
