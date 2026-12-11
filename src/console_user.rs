//! The person signed in at this computer's screen, for an agent the service started as SYSTEM:
//! its shells start as them, with their environment and home, and file access goes through their
//! rights, so a viewer gets what that person has, never SYSTEM.

use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_TIMEOUT};
use windows_sys::Win32::Security::{
    GetTokenInformation, ImpersonateLoggedOnUser, IsWellKnownSid, RevertToSelf, TOKEN_QUERY, TOKEN_USER, TokenUser,
    WinLocalSystemSid,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    InitializeProcThreadAttributeList, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

/// Whether this process runs as SYSTEM (an agent the service started).
pub fn running_as_system() -> bool {
    static SYSTEM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SYSTEM.get_or_init(|| unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut buf = vec![0u8; 256];
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as _, buf.len() as u32, &mut len) != 0;
        CloseHandle(token);
        ok && IsWellKnownSid((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, WinLocalSystemSid) != 0
    })
}

/// Who a SYSTEM agent acts as for shells and files.
pub enum Acting {
    /// Not SYSTEM: as itself, which is already a person's.
    Myself,
    /// SYSTEM, with someone signed in at the screen: as them.
    User(User),
    /// SYSTEM, and nobody signed in: nobody's shells or files are handed out.
    Nobody,
}

/// Who a shell or a file operation is done as, now (people sign in and out).
pub fn acting() -> Acting {
    if !running_as_system() {
        return Acting::Myself;
    }
    User::at_console().map_or(Acting::Nobody, Acting::User)
}

/// The SID of the account `token` is of, as its bytes.
fn token_sid(token: HANDLE) -> Option<Vec<u8>> {
    use windows_sys::Win32::Security::GetLengthSid;
    let mut buf = vec![0u8; 256];
    let mut len = 0u32;
    // SAFETY: the token's user read into a buffer of its size; its SID is copied out of it, as
    // long as Windows says it is.
    unsafe {
        if GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as _, buf.len() as u32, &mut len) == 0 {
            return None;
        }
        let sid = (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid;
        Some(std::slice::from_raw_parts(sid as *const u8, GetLengthSid(sid) as usize).to_vec())
    }
}

/// The name of the account `token` is of, without its domain.
fn token_name(token: HANDLE) -> Option<String> {
    use windows_sys::Win32::Security::{LookupAccountSidW, SID_NAME_USE};
    let sid = token_sid(token)?;
    let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
    let (mut n, mut d, mut kind) = (name.len() as u32, domain.len() as u32, SID_NAME_USE::default());
    // SAFETY: the SID looked up into buffers of the sizes given.
    if unsafe { LookupAccountSidW(std::ptr::null(), sid.as_ptr() as _, name.as_mut_ptr(), &mut n, domain.as_mut_ptr(), &mut d, &mut kind) } == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&name[..n as usize]))
}

/// The name of the account this process runs as, without its domain.
pub fn own_name() -> Option<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: this process's token, opened to read and closed again.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let name = token_name(token);
    unsafe { CloseHandle(token) };
    name
}

/// What a viewer is told when nobody is signed in at a computer whose agent runs as SYSTEM.
pub const NOBODY: &str = "Nobody is signed in at that computer's screen: its terminals and files open as the person signed in there.";

/// The user signed in at the console, by their token.
pub struct User {
    token: HANDLE,
    /// Their profile folder (C:\Users\NAME).
    pub profile: PathBuf,
}

// The token is a kernel handle, usable from any thread.
unsafe impl Send for User {}

impl Drop for User {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.token) };
    }
}

/// The sessions someone is signed in to and using now: the console's, and those by Remote Desktop.
pub fn active_sessions() -> Vec<u32> {
    use windows_sys::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSActive, WTSEnumerateSessionsW, WTSFreeMemory};
    let (mut info, mut count): (*mut WTS_SESSION_INFOW, u32) = (null_mut(), 0);
    if unsafe { WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut info, &mut count) } == 0 || info.is_null() {
        return Vec::new();
    }
    let list = unsafe { std::slice::from_raw_parts(info, count as usize) };
    let ids = list.iter().filter(|s| s.State == WTSActive && s.SessionId != 0).map(|s| s.SessionId).collect();
    unsafe { WTSFreeMemory(info as _) };
    ids
}

impl User {
    /// The user signed in at the console now; only SYSTEM may ask.
    pub fn at_console() -> Option<User> {
        User::in_session(unsafe { WTSGetActiveConsoleSessionId() })
    }

    /// The user signed in to session `id` (the console's, or one by Remote Desktop).
    pub fn in_session(id: u32) -> Option<User> {
        unsafe {
            let mut token: HANDLE = null_mut();
            if WTSQueryUserToken(id, &mut token) == 0 {
                return None;
            }
            let mut buf = vec![0u16; 260];
            let mut len = buf.len() as u32;
            let profile = if GetUserProfileDirectoryW(token, buf.as_mut_ptr(), &mut len) != 0 {
                PathBuf::from(String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
            } else {
                PathBuf::from(r"C:\Users\Default")
            };
            Some(User { token, profile })
        }
    }

    pub fn token(&self) -> HANDLE {
        self.token
    }

    /// Everyone signed in to this computer, a session each (the console's, Remote Desktop's,
    /// and one switched away from); only SYSTEM may ask.
    pub fn all() -> Vec<User> {
        use windows_sys::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSEnumerateSessionsW, WTSFreeMemory};
        let (mut info, mut count): (*mut WTS_SESSION_INFOW, u32) = (null_mut(), 0);
        // SAFETY: the list Windows gives is read, then freed.
        if unsafe { WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut info, &mut count) } == 0 || info.is_null() {
            return Vec::new();
        }
        let ids: Vec<u32> = unsafe { std::slice::from_raw_parts(info, count as usize) }.iter().map(|s| s.SessionId).filter(|&id| id != 0).collect();
        unsafe { WTSFreeMemory(info as _) };
        ids.into_iter().filter_map(User::in_session).collect()
    }

    /// Their account's name, without its domain ("a" of "PC\a").
    pub fn name(&self) -> Option<String> {
        token_name(self.token)
    }

    /// The SID of their account, which tells two accounts of one name apart (a domain's and
    /// this computer's).
    pub fn sid(&self) -> Option<Vec<u8>> {
        token_sid(self.token)
    }

    /// Their environment, as Windows makes it for their own programs.
    pub fn environment(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        unsafe {
            let mut block: *mut core::ffi::c_void = null_mut();
            if CreateEnvironmentBlock(&mut block, self.token, 0) == 0 || block.is_null() {
                return out;
            }
            let mut p = block as *const u16;
            loop {
                let mut n = 0;
                while *p.add(n) != 0 {
                    n += 1;
                }
                if n == 0 {
                    break;
                }
                let entry = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                // "=C:=C:\..." entries name drives' folders; they are not variables.
                if let Some((k, v)) = entry.split_once('=').filter(|(k, _)| !k.is_empty()) {
                    out.push((k.to_string(), v.to_string()));
                }
                p = p.add(n + 1);
            }
            DestroyEnvironmentBlock(block);
        }
        out
    }

    /// Acts as them on this thread until what it returns goes; it keeps their token open
    /// meanwhile.
    pub fn impersonate(self) -> Option<AsUser> {
        (unsafe { ImpersonateLoggedOnUser(self.token) } != 0).then(|| AsUser { _user: self, _thread: std::marker::PhantomData })
    }
}

/// This thread acts as the user while it lives; it stays on the thread it began on.
pub struct AsUser {
    _user: User,
    _thread: std::marker::PhantomData<*const ()>,
}

impl Drop for AsUser {
    fn drop(&mut self) {
        // Back to SYSTEM before the user's token is closed.
        unsafe { RevertToSelf() };
    }
}

/// A program started as the user, on their desktop.
pub struct Process(HANDLE);

unsafe impl Send for Process {}

impl Process {
    pub fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
    }

    pub fn kill(&self) {
        unsafe { TerminateProcess(self.0, 1) };
    }

    pub fn id(&self) -> u32 {
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.0) }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// Starts `command` (a whole command line) as `user` on their desktop with no console, its input
/// and output joined to the pipes returned: what to write to it and what to read from it.
pub fn spawn_piped(user: &User, command: &str) -> Result<(Process, std::fs::File, std::fs::File), String> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    let err = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    unsafe {
        // The child's ends are inherited, this process's are not.
        let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: null_mut(), bInheritHandle: 1 };
        let (mut in_r, mut in_w, mut out_r, mut out_w): (HANDLE, HANDLE, HANDLE, HANDLE) = (null_mut(), null_mut(), null_mut(), null_mut());
        if CreatePipe(&mut in_r, &mut in_w, &sa, 0) == 0 {
            return Err(err("CreatePipe"));
        }
        if CreatePipe(&mut out_r, &mut out_w, &sa, 0) == 0 {
            CloseHandle(in_r);
            CloseHandle(in_w);
            return Err(err("CreatePipe"));
        }
        SetHandleInformation(in_w, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(out_r, HANDLE_FLAG_INHERIT, 0);
        // The child inherits those two ends and nothing else of this process's (SYSTEM's) that
        // another thread made inheritable meanwhile.
        let inherit = [in_r, out_w];
        let mut bytes = 0usize;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes);
        let mut list = vec![0u8; bytes];
        let attrs = list.as_mut_ptr() as _;
        if InitializeProcThreadAttributeList(attrs, 1, 0, &mut bytes) == 0 {
            for h in [in_r, in_w, out_r, out_w] {
                CloseHandle(h);
            }
            return Err(err("InitializeProcThreadAttributeList"));
        }
        if UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, inherit.as_ptr() as _, size_of_val(&inherit), null_mut(), std::ptr::null()) == 0 {
            DeleteProcThreadAttributeList(attrs);
            for h in [in_r, in_w, out_r, out_w] {
                CloseHandle(h);
            }
            return Err(err("UpdateProcThreadAttribute"));
        }
        let mut desktop = crate::sys::wide(r"winsta0\default");
        let mut six: STARTUPINFOEXW = std::mem::zeroed();
        six.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        six.lpAttributeList = attrs;
        let si = &mut six.StartupInfo;
        si.lpDesktop = desktop.as_mut_ptr();
        si.dwFlags = STARTF_USESTDHANDLES;
        (si.hStdInput, si.hStdOutput, si.hStdError) = (in_r, out_w, out_w);
        let mut env: Vec<u16> = Vec::new();
        for (k, v) in user.environment() {
            env.extend(format!("{k}={v}").encode_utf16());
            env.push(0);
        }
        env.push(0);
        let mut line = crate::sys::wide(command);
        let dir = crate::sys::wide(&user.profile.display().to_string());
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let made = CreateProcessAsUserW(
            user.token,
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr() as *const core::ffi::c_void,
            dir.as_ptr(),
            &six.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(attrs);
        // The child holds its own copies now.
        CloseHandle(in_r);
        CloseHandle(out_w);
        if made == 0 {
            CloseHandle(in_w);
            CloseHandle(out_r);
            return Err(err("CreateProcessAsUserW"));
        }
        CloseHandle(pi.hThread);
        Ok((Process(pi.hProcess), std::fs::File::from_raw_handle(in_w), std::fs::File::from_raw_handle(out_r)))
    }
}
