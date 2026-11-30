//! Shells in pseudo-terminals (a pty on Unix, a pseudo console on Windows):
//! on the SSH host for the viewer's terminal (`Terms`, driven by the agent),
//! and on this computer for local shells and `ssh` sessions (`Local`).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::sync::mpsc;

use crate::proto::ToClient;

enum Out {
    Data(Vec<u8>),
    Exit(String),
}

/// What is typed into a program, written on a thread of its own: a program that does not read
/// (a paste into a stopped one, say) holds that thread, never the window or the agent's loop.
struct Input(mpsc::SyncSender<Vec<u8>>, std::sync::Arc<std::sync::atomic::AtomicUsize>);

/// The most typed (or pasted) into one program that waits for it to read, in bytes.
const MOST_TYPED: usize = 16 << 20;

impl Input {
    fn new(mut file: File) -> Input {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(256);
        let waiting = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let written = waiting.clone();
        std::thread::spawn(move || {
            for data in rx {
                let done = file.write_all(&data).and_then(|_| file.flush());
                written.fetch_sub(data.len(), std::sync::atomic::Ordering::Relaxed);
                if done.is_err() {
                    return;
                }
            }
        });
        Input(tx, waiting)
    }

    /// Queues `data`; a program that has not read the last 256 writes (or 16 MB) loses this one,
    /// as keys typed into a frozen program are.
    fn write(&self, data: &[u8]) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.1.load(Relaxed) + data.len() > MOST_TYPED {
            return;
        }
        self.1.fetch_add(data.len(), Relaxed);
        if self.0.try_send(data.to_vec()).is_err() {
            self.1.fetch_sub(data.len(), Relaxed);
        }
    }
}

/// The shells opened by one viewer.
#[derive(Default)]
pub struct Terms {
    open: HashMap<u32, Local>,
    /// Called as output comes, for a loop that waits rather than looks.
    wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl Terms {
    /// Shells whose output calls `wake` as it comes.
    pub fn waking(wake: std::sync::Arc<dyn Fn() + Send + Sync>) -> Terms {
        Terms { open: HashMap::new(), wake: Some(wake) }
    }

    /// Starts a shell; returns a message to send if it failed.
    pub fn open(&mut self, id: u32, cols: u16, rows: u16) -> Option<ToClient> {
        let wake = self.wake.clone();
        match Local::spawn(&[], cols, rows, Box::new(move || wake.iter().for_each(|w| w()))) {
            Ok(shell) => {
                self.open.insert(id, shell);
                None
            }
            Err(e) => Some(ToClient::TermExit { id, text: crate::lang::fill(n!("cannot start a shell: {}"), &[&e]) }),
        }
    }

    pub fn input(&mut self, id: u32, data: &[u8]) {
        if let Some(s) = self.open.get_mut(&id) {
            s.write(data);
        }
    }

    pub fn resize(&mut self, id: u32, cols: u16, rows: u16) {
        if let Some(s) = self.open.get(&id) {
            s.resize(cols, rows);
        }
    }

    pub fn close(&mut self, id: u32) {
        self.open.remove(&id);
    }

    /// Output and exits since the last call.
    pub fn poll(&mut self) -> Vec<ToClient> {
        let mut msgs = Vec::new();
        self.open.retain(|&id, s| {
            let (data, exit) = s.drain();
            if !data.is_empty() {
                msgs.push(ToClient::TermOutput { id, data });
            }
            let Some(text) = exit else { return true };
            msgs.push(ToClient::TermExit { id, text });
            false
        });
        msgs
    }
}

fn read_loop(mut output: File, tx: mpsc::SyncSender<Out>, wake: Box<dyn Fn() + Send>) {
    let mut buf = vec![0u8; 64 << 10];
    loop {
        match output.read(&mut buf) {
            Ok(0) | Err(_) => {
                let _ = tx.send(Out::Exit(n!("the shell ended").into()));
                wake();
                return;
            }
            Ok(n) => {
                if tx.send(Out::Data(buf[..n].to_vec())).is_err() {
                    return;
                }
                wake();
            }
        }
    }
}

/// A program in a pseudo-terminal on this computer: a local shell, or `ssh HOST`.
pub struct Local {
    input: Input,
    out: mpsc::Receiver<Out>,
    sys: sys::Handle,
}

impl Local {
    /// Starts `argv` (the login shell when empty); `wake` is called whenever output arrives.
    pub fn spawn(argv: &[String], cols: u16, rows: u16, wake: Box<dyn Fn() + Send>) -> Result<Local, String> {
        Local::spawn_with(argv, &[], cols, rows, wake)
    }

    /// Like `spawn`, with `env` added to the program's environment (never its command line, which
    /// other users of the computer can read).
    pub fn spawn_with(argv: &[String], env: &[(String, String)], cols: u16, rows: u16, wake: Box<dyn Fn() + Send>) -> Result<Local, String> {
        let (input, output, sys) = sys::spawn(cols.max(2), rows.max(1), (!argv.is_empty()).then_some(argv), env)?;
        // Bounded, so a flood of output waits for the reader instead of filling memory.
        let (tx, out) = mpsc::sync_channel(64);
        std::thread::spawn(move || read_loop(output, tx, wake));
        Ok(Local { input: Input::new(input), out, sys })
    }

    pub fn write(&mut self, data: &[u8]) {
        self.input.write(data);
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        self.sys.resize(cols.max(2), rows.max(1));
    }

    /// Output since the last call, and why the program ended once it has.
    pub fn drain(&mut self) -> (Vec<u8>, Option<String>) {
        let mut data = Vec::new();
        for o in self.out.try_iter() {
            match o {
                Out::Data(d) => data.extend_from_slice(&d),
                Out::Exit(text) => return (data, Some(self.sys.exit_text().unwrap_or(text))),
            }
        }
        (data, None)
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::CStr;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::Mutex;

    pub struct Handle {
        master: File,
        child: Mutex<Option<Child>>,
    }

    fn winsize(cols: u16, rows: u16) -> libc::winsize {
        libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 }
    }

    fn os_err(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    /// The user's shell started as a login shell on a new pseudo-terminal.
    pub fn spawn(cols: u16, rows: u16, argv: Option<&[String]>, env: &[(String, String)]) -> Result<(File, File, Handle), String> {
        unsafe {
            let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            if m < 0 {
                return Err(os_err("posix_openpt"));
            }
            let master = File::from_raw_fd(m);
            libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC);
            if libc::grantpt(m) != 0 || libc::unlockpt(m) != 0 {
                return Err(os_err("grantpt"));
            }
            let name = libc::ptsname(m);
            if name.is_null() {
                return Err(os_err("ptsname"));
            }
            let name = CStr::from_ptr(name).to_owned();
            let s = libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
            if s < 0 {
                return Err(os_err("open the terminal"));
            }
            let slave = File::from_raw_fd(s);
            let ws = winsize(cols, rows);
            libc::ioctl(m, libc::TIOCSWINSZ, &ws);
            let login = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
            // A home folder that is not there would fail the start as if the shell were missing.
            let home: std::ffi::OsString = std::env::var_os("HOME").filter(|h| std::path::Path::new(h).is_dir()).unwrap_or_else(|| "/".into());
            let (shell, args): (String, Vec<String>) = match argv {
                Some([first, rest @ ..]) => (first.clone(), rest.to_vec()),
                _ => (login, vec!["-l".into()]),
            };
            let mut cmd = Command::new(&shell);
            cmd.args(&args)
                .current_dir(home)
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .envs(env.iter().map(|(k, v)| (k, v)))
                .stdin(slave.try_clone().map_err(|e| e.to_string())?)
                .stdout(slave.try_clone().map_err(|e| e.to_string())?)
                .stderr(slave);
            cmd.pre_exec(|| {
                // A session of its own, with this terminal as the controlling one.
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
            let child = cmd.spawn().map_err(|e| format!("{shell}: {e}"))?;
            let reader = master.try_clone().map_err(|e| e.to_string())?;
            let writer = master.try_clone().map_err(|e| e.to_string())?;
            Ok((writer, reader, Handle { master, child: Mutex::new(Some(child)) }))
        }
    }

    impl Handle {
        pub fn resize(&self, cols: u16, rows: u16) {
            let ws = winsize(cols, rows);
            unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        }

        pub fn exit_text(&self) -> Option<String> {
            // Taken, so the drop does not signal a process id that may be reused.
            let status = self.child.lock().ok()?.take()?.wait().ok()?;
            Some(match status.code() {
                Some(c) => crate::lang::fill(n!("the shell exited with code {}"), &[&c]),
                None => n!("the shell was ended by a signal").into(),
            })
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            let Some(mut c) = self.child.lock().ok().and_then(|mut c| c.take()) else { return };
            // The whole session gets the hangup, as when a terminal window closes.
            let group = -(c.id() as i32);
            unsafe { libc::kill(group, libc::SIGHUP) };
            // Reaped on the side; a shell that ignores the hangup is killed after two seconds.
            std::thread::spawn(move || {
                for _ in 0..20 {
                    if matches!(c.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                unsafe { libc::kill(group, libc::SIGKILL) };
                let _ = c.wait();
            });
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
        GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    const PSEUDOCONSOLE_ATTRIBUTE: usize = 0x20016;
    /// The pseudo console leaves reflowing to the terminal on a resize instead of printing its
    /// screen again, which would land in the scrollback a second time (Windows Terminal's flag).
    const PSEUDOCONSOLE_RESIZE_QUIRK: u32 = 0x2;

    pub struct Handle {
        /// The pseudo console, 0 once closed (by the thread that sees the shell end).
        console: std::sync::Arc<std::sync::Mutex<usize>>,
        process: usize,
    }

    fn os_err(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    use crate::sys::wide;

    use crate::sys::command_line;

    /// PowerShell (or cmd) attached to a new pseudo console.
    pub fn spawn(cols: u16, rows: u16, argv: Option<&[String]>, env: &[(String, String)]) -> Result<(File, File, Handle), String> {
        // An agent the service started runs as SYSTEM: its shells are the signed-in person's,
        // never SYSTEM's, and with nobody signed in there are none.
        let user = match crate::console_user::acting() {
            crate::console_user::Acting::Myself => None,
            crate::console_user::Acting::User(u) => Some(u),
            crate::console_user::Acting::Nobody => return Err(crate::console_user::NOBODY.into()),
        };
        unsafe {
            let (mut in_r, mut in_w, mut out_r, mut out_w): (HANDLE, HANDLE, HANDLE, HANDLE) =
                (null_mut(), null_mut(), null_mut(), null_mut());
            if CreatePipe(&mut in_r, &mut in_w, null(), 0) == 0 || CreatePipe(&mut out_r, &mut out_w, null(), 0) == 0 {
                return Err(os_err("CreatePipe"));
            }
            let mut console = std::mem::zeroed();
            let size = COORD { X: cols as i16, Y: rows as i16 };
            let mut hr = CreatePseudoConsole(size, in_r, out_w, PSEUDOCONSOLE_RESIZE_QUIRK, &mut console);
            if hr != 0 {
                // A Windows that does not know the flag.
                hr = CreatePseudoConsole(size, in_r, out_w, 0, &mut console);
            }
            // The pseudo console holds its own copies of these ends.
            CloseHandle(in_r);
            CloseHandle(out_w);
            if hr != 0 {
                CloseHandle(in_w);
                CloseHandle(out_r);
                return Err(format!("CreatePseudoConsole: {hr:#x}"));
            }
            let mut bytes = 0usize;
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes);
            let mut list = vec![0u8; bytes];
            let attrs = list.as_mut_ptr() as _;
            if InitializeProcThreadAttributeList(attrs, 1, 0, &mut bytes) == 0
                || UpdateProcThreadAttribute(
                    attrs,
                    0,
                    PSEUDOCONSOLE_ATTRIBUTE,
                    console as *const c_void,
                    size_of_val(&console),
                    null_mut(),
                    null(),
                ) == 0
            {
                ClosePseudoConsole(console);
                return Err(os_err("UpdateProcThreadAttribute"));
            }
            let mut si: STARTUPINFOEXW = std::mem::zeroed();
            si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Without this the shell can inherit the agent's redirected standard handles.
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
            si.lpAttributeList = attrs;
            let home = match &user {
                Some(u) => u.profile.display().to_string(),
                None => std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".into()),
            };
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let mut started = false;
            let wanted: Vec<String> = match argv {
                Some(a) => vec![command_line(a)],
                None => vec!["powershell.exe -NoLogo".into(), "cmd.exe".into()],
            };
            // This program's environment (the user's own, for a shell started as them) with `env`
            // over it, as a block of "K=V" strings; none given, the program inherits this one's.
            let base: Option<Vec<(String, String)>> = user.as_ref().map(|u| u.environment());
            let block: Option<Vec<u16>> = (!env.is_empty() || base.is_some()).then(|| {
                let base = base.clone().unwrap_or_else(|| std::env::vars().collect());
                let mut vars: Vec<(String, String)> = base.into_iter().filter(|(k, _)| !env.iter().any(|(e, _)| e.eq_ignore_ascii_case(k))).collect();
                vars.extend(env.iter().cloned());
                vars.sort_by_key(|(k, _)| k.to_uppercase());
                let mut b: Vec<u16> = Vec::new();
                for (k, v) in &vars {
                    b.extend(format!("{k}={v}").encode_utf16());
                    b.push(0);
                }
                b.push(0);
                b
            });
            let block_ptr = block.as_ref().map_or(null(), |b| b.as_ptr() as *const core::ffi::c_void);
            // A shell started as the person at the screen runs on their desktop, as one they start
            // themselves would: what it opens appears there, not on the service's hidden one.
            let mut desktop = wide(r"winsta0\default");
            if user.is_some() {
                si.StartupInfo.lpDesktop = desktop.as_mut_ptr();
            }
            for cmd in &wanted {
                let mut line = wide(cmd);
                let dir = wide(&home);
                let flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
                let made = match &user {
                    Some(u) => CreateProcessAsUserW(u.token(), null(), line.as_mut_ptr(), null(), null(), 0, flags, block_ptr, dir.as_ptr(), &si.StartupInfo, &mut pi),
                    None => CreateProcessW(null(), line.as_mut_ptr(), null(), null(), 0, flags, block_ptr, dir.as_ptr(), &si.StartupInfo, &mut pi),
                };
                if made != 0 {
                    started = true;
                    break;
                }
            }
            DeleteProcThreadAttributeList(attrs);
            if !started {
                ClosePseudoConsole(console);
                CloseHandle(in_w);
                CloseHandle(out_r);
                return Err(os_err("CreateProcess"));
            }
            CloseHandle(pi.hThread);
            let (console, process) = (std::sync::Arc::new(std::sync::Mutex::new(console as usize)), pi.hProcess as usize);
            // The output pipe stays open until the pseudo console is closed, so close it when the
            // shell exits; once closed, nothing uses it again (`resize`).
            let closing = console.clone();
            std::thread::spawn(move || {
                if WaitForSingleObject(process as HANDLE, INFINITE) == WAIT_OBJECT_0 {
                    let mut c = closing.lock().unwrap_or_else(|e| e.into_inner());
                    if *c != 0 {
                        ClosePseudoConsole(*c as _);
                        *c = 0;
                    }
                }
            });
            Ok((File::from_raw_handle(in_w), File::from_raw_handle(out_r), Handle { console, process }))
        }
    }

    impl Handle {
        pub fn resize(&self, cols: u16, rows: u16) {
            let c = self.console.lock().unwrap_or_else(|e| e.into_inner());
            if *c != 0 {
                // SAFETY: the pseudo console, open while held here (closing it takes this lock).
                unsafe { ResizePseudoConsole(*c as _, COORD { X: cols as i16, Y: rows as i16 }) };
            }
        }

        pub fn exit_text(&self) -> Option<String> {
            let mut code = 0u32;
            unsafe { GetExitCodeProcess(self.process as HANDLE, &mut code) };
            Some(crate::lang::fill(n!("the shell exited with code {}"), &[&code]))
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // Ending the shell lets the waiting thread close the pseudo console.
            unsafe {
                TerminateProcess(self.process as HANDLE, 0);
                WaitForSingleObject(self.process as HANDLE, 2000);
                CloseHandle(self.process as HANDLE);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, Instant};

    /// A program that does not read holds no one who types into it, and one that reads gets it all.
    #[test]
    fn typing_never_waits_for_the_program() {
        let mut stuck = super::Local::spawn(&["sleep".into(), "5".into()], 80, 24, Box::new(|| {})).unwrap();
        let started = Instant::now();
        for _ in 0..8 {
            stuck.write(&vec![b'x'; 1 << 20]);
        }
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
        let mut cat = super::Local::spawn(&["cat".into()], 80, 24, Box::new(|| {})).unwrap();
        cat.write(b"hello there\n");
        let mut seen = Vec::new();
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && !String::from_utf8_lossy(&seen).matches("hello there").nth(1).is_some() {
            seen.extend(cat.drain().0);
            std::thread::sleep(Duration::from_millis(20));
        }
        // The terminal echoes the line, then cat prints it.
        assert_eq!(String::from_utf8_lossy(&seen).matches("hello there").count(), 2, "{:?}", String::from_utf8_lossy(&seen));
    }
}
