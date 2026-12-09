//! Hosts the user has reached before or named in ~/.ssh/config, offered by both
//! viewers; ssh itself applies each alias's user, port and key.


/// Concrete `Host` names in ~/.ssh/config and the files it includes (patterns with wildcards or
/// negation are skipped).
pub fn ssh_config_hosts() -> Vec<String> {
    let dir = crate::sys::ssh_dir();
    parse_ssh_hosts(&with_includes(&dir.join("config"), &dir, 0))
}

/// A config file's text with the files its `Include` lines name put in their place, as ssh
/// reads them: `~` for the home folder, other relative paths under ~/.ssh, `*` and `?` in file
/// names; at most eight deep, so files that include each other end.
fn with_includes(file: &std::path::Path, ssh: &std::path::Path, depth: usize) -> String {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    if depth >= 8 {
        return text;
    }
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim();
        let Some((key, rest)) = t.split_once(|c: char| c.is_whitespace() || c == '=') else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        if !key.eq_ignore_ascii_case("include") {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        for pattern in rest.split_whitespace().map(|p| p.trim_matches('"')) {
            let path = match pattern.strip_prefix("~/") {
                Some(r) => ssh.parent().map_or_else(|| ssh.join(r), |home| home.join(r)),
                None if std::path::Path::new(pattern).is_absolute() => std::path::PathBuf::from(pattern),
                None => ssh.join(pattern),
            };
            let (folder, name) = (path.parent().map(|p| p.to_path_buf()).unwrap_or_default(), path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            let mut files: Vec<std::path::PathBuf> = if name.contains(['*', '?']) {
                std::fs::read_dir(&folder)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| wildcard(&name, &e.file_name().to_string_lossy()))
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect()
            } else {
                vec![path]
            };
            files.sort();
            for f in files {
                out.push_str(&with_includes(&f, ssh, depth + 1));
                out.push('\n');
            }
        }
    }
    out
}

/// Whether `name` matches `pattern` with `*` (any run) and `?` (any one character).
fn wildcard(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    // The classic two-pointer match, going back to the last `*` on a mismatch.
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < n.len() {
        if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

/// Services that answer ssh for git only: an alias for one of them is there for git, never a
/// computer to open a terminal or a screen on.
const GIT_HOSTS: [&str; 8] = [
    "github.com",
    "ssh.github.com",
    "gitlab.com",
    "altssh.gitlab.com",
    "bitbucket.org",
    "altssh.bitbucket.org",
    "codeberg.org",
    "ssh.dev.azure.com",
];

/// The `Host` aliases of an ssh config without patterns, and without those for git services
/// (by their name or their `HostName`).
fn parse_ssh_hosts(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut git: Vec<String> = Vec::new();
    // The aliases of the `Host` block being read.
    let mut block: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((key, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else { continue };
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        if key.eq_ignore_ascii_case("host") {
            block = rest.split_whitespace().filter(|n| !n.contains(['*', '?', '!'])).map(String::from).collect();
            for name in &block {
                if !out.contains(name) {
                    out.push(name.clone());
                }
                if GIT_HOSTS.contains(&name.to_lowercase().as_str()) {
                    git.push(name.clone());
                }
            }
        } else if key.eq_ignore_ascii_case("match") {
            block.clear();
        } else if key.eq_ignore_ascii_case("hostname") && GIT_HOSTS.contains(&rest.trim().to_lowercase().as_str()) {
            git.extend(block.iter().cloned());
        }
    }
    out.retain(|n| !git.contains(n));
    out
}

/// Where this program keeps what it writes: the person's settings folder, or root's own for them
/// (`login_dir`) when root runs on their settings (the login screen's copy).
pub(crate) fn config_dir() -> Option<std::path::PathBuf> {
    // Found once: it does not move while the program runs (tests that change HOME run alone).
    #[cfg(not(test))]
    if serving_person() {
        return own_login_dir();
    }
    person_dir()
}

/// The person's settings folder, which root, running on their settings, only reads.
pub(crate) fn person_dir() -> Option<std::path::PathBuf> {
    #[cfg(not(test))]
    {
        static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        DIR.get_or_init(find_config_dir).clone()
    }
    #[cfg(test)]
    find_config_dir()
}

/// Whether this is root running on a person's settings (their folder is theirs, not root's).
pub(crate) fn serving_person() -> bool {
    // (Once so, so for good; not so yet is looked at again: a home mounted at sign-in.)
    #[cfg(not(test))]
    {
        static FOUND: std::sync::Mutex<Option<(bool, std::time::Instant)>> = std::sync::Mutex::new(None);
        let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((yes, at)) = *found
            && (yes || at.elapsed() < std::time::Duration::from_secs(5))
        {
            return yes;
        }
        let yes = find_serving_person();
        *found = Some((yes, std::time::Instant::now()));
        yes
    }
    #[cfg(test)]
    find_serving_person()
}

fn find_serving_person() -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid cannot fail.
        let root = unsafe { libc::geteuid() } == 0;
        // (Only the copy the login screen's service or window starts says so; root run by hand, with
        // sudo say, keeps to the folder it is given as before.)
        let started_so = std::env::var_os("SSHREMOTE_OWNER_EXE").is_some();
        // (Whose it is: the folder's owner, or, not made yet, the owner of the folder it goes in.)
        let owner = person_dir().and_then(|d| d.ancestors().take(3).find_map(|a| std::fs::symlink_metadata(a).ok())).map(|m| m.uid());
        root && started_so && owner.is_some_and(|u| u != 0)
    }
    #[cfg(not(unix))]
    false
}

/// Where root keeps, for each person whose settings it runs on, what it writes.
#[cfg(unix)]
pub(crate) const ROOT_BASE: &str = if cfg!(target_os = "macos") { "/Library/Application Support/SSH Remote" } else { "/var/lib/sshremote" };

/// Root's folder for the person of `uid`: named after their settings' secret, so only they and root find it.
#[cfg(unix)]
fn login_dir_of(uid: u32, token: &str) -> std::path::PathBuf {
    use sha2::Digest;
    let tag = crate::sys::hex(&sha2::Sha256::digest(format!("sshremote login folder {token}"))[..8]);
    std::path::Path::new(ROOT_BASE).join(uid.to_string()).join(tag)
}

/// The settings' own secret (`token`), as kept in the person's folder: read again every few
/// seconds (settings made anew, or put back from a backup, bring another).
#[cfg(unix)]
fn person_token() -> Option<String> {
    static READ: std::sync::Mutex<Option<(std::time::Instant, Option<String>)>> = std::sync::Mutex::new(None);
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, t)) = read.as_ref()
        && at.elapsed() < std::time::Duration::from_secs(5)
    {
        return t.clone();
    }
    let t = (|| {
        use std::io::Read;
        let f = person_dir()?.join("remote-access.json");
        let mut text = String::new();
        // (Root: the person's file as itself only, no link or pipe they put there.)
        if serving_person() {
            crate::sys::open_own(&f, false).ok()?.take(1 << 20).read_to_string(&mut text).ok()?;
        } else {
            text = std::fs::read_to_string(&f).ok()?;
        }
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v["token"].as_str().filter(|t| !t.is_empty()).map(str::to_string)
    })();
    *read = Some((std::time::Instant::now(), t.clone()));
    t
}

/// The uid that owns the person's folder.
#[cfg(unix)]
pub(crate) fn person_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(person_dir()?).ok().map(|m| m.uid())
}

/// Root's folder for this person, made (root's alone, but for what they may read in it); made
/// again for the settings' secret as it is now.
#[cfg(not(test))]
fn own_login_dir() -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        static MADE: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);
        let dir = login_dir_of(person_uid()?, &person_token()?);
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        // (Made again should it have been taken away meanwhile.)
        if made.as_ref() != Some(&dir) || !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            *made = make_login_dir(&dir).then(|| dir.clone());
        }
        made.clone()
    }
    #[cfg(not(unix))]
    None
}

/// Makes root's folder `dir` and the two above it, each root's own with its mode.
#[cfg(all(unix, not(test)))]
fn make_login_dir(dir: &std::path::Path) -> bool {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    (|| {
        let person = dir.parent()?;
        for (d, mode) in [(std::path::Path::new(ROOT_BASE), 0o755), (person, 0o711), (dir, 0o755)] {
            let _ = std::fs::DirBuilder::new().mode(mode).create(d);
            // Root's own folder, as made: not a link, not someone else's.
            let m = std::fs::symlink_metadata(d).ok()?;
            if !m.is_dir() || m.uid() != 0 {
                return None;
            }
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode)).ok()?;
        }
        Some(())
    })()
    .is_some()
}

/// Root's folder for this person, where it notes what it did on their settings: read here.
pub(crate) fn login_dir() -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        // SAFETY: getuid cannot fail.
        let dir = login_dir_of(unsafe { libc::getuid() }, &person_token()?);
        dir.is_dir().then_some(dir)
    }
    #[cfg(not(unix))]
    None
}

fn find_config_dir() -> Option<std::path::PathBuf> {
    let base: Option<std::path::PathBuf> = if cfg!(windows) {
        std::env::var_os("APPDATA").map(Into::into)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(Into::into)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config")))
    };
    // Tests keep to folders they made (under the temporary folder), never the settings of
    // whoever runs them.
    #[cfg(test)]
    let base = base
        .filter(|b| b.starts_with(std::env::temp_dir()))
        .or_else(|| Some(std::env::temp_dir().join(format!("sshremote-test-{}", std::process::id()))));
    let base = base?;
    let dir = base.join("sshremote");
    // Hosts, favorites and settings kept under the program's former name move over once.
    let old = base.join("desk");
    if !dir.exists() && old.join("recent.txt").exists() {
        let _ = std::fs::rename(&old, &dir);
    }
    Some(dir)
}

fn lines_in(dir: Option<std::path::PathBuf>, name: &str) -> Vec<String> {
    dir.map(|d| std::fs::read_to_string(d.join(name)).unwrap_or_default().lines().map(str::to_string).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
}

/// What this program reads: root at the login screen reads the person's choices after its own
/// (their language), but for those it took away (its lines "!PREFIX").
fn read_lines(name: &str) -> Vec<String> {
    let (masks, mut lines): (Vec<String>, Vec<String>) = lines_in(config_dir(), name).into_iter().partition(|l| l.starts_with('!'));
    if serving_person() {
        // (The person's file as itself, no link or pipe they put there, and not much of it.)
        let theirs = (|| {
            use std::io::Read;
            let mut bytes = Vec::new();
            crate::sys::open_own(&person_dir()?.join(name), false).ok()?.take((1 << 20) + 1).read_to_end(&mut bytes).ok()?;
            // (Whole lines only, should it be longer.)
            if bytes.len() > 1 << 20 {
                bytes.truncate(1 << 20);
                bytes.truncate(bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
            }
            Some(String::from_utf8_lossy(&bytes).into_owned())
        })()
        .unwrap_or_default();
        lines.extend(theirs.lines().filter(|l| !l.is_empty() && !masks.iter().any(|m| l.starts_with(&m[1..]))).map(str::to_string));
    }
    lines
}

fn write_lines(name: &str, lines: &[String]) {
    if let Some(d) = config_dir() {
        let _ = std::fs::create_dir_all(&d);
        let f = d.join(name);
        // Its user's alone: settings may hold a proxy's password.
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        if crate::sys::write_whole(&f, text.as_bytes(), true, false).is_err() {
            let _ = std::fs::write(&f, text);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600));
        }
    }
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
pub fn ago(when: u64) -> String {
    let d = crate::sys::now_secs().saturating_sub(when);
    match d {
        0..60 => t!("just now").into(),
        60..3600 => t!("{} min ago", d / 60),
        3600..86_400 => t!("{} h ago", d / 3600),
        86_400..172_800 => t!("yesterday").into(),
        _ => t!("{} days ago", d / 86_400),
    }
}

/// A small persisted preference such as the theme.
pub fn setting(key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    with_settings(|lines| lines.iter().find_map(|l| l.strip_prefix(&prefix).map(str::to_string)))
}

/// A preference as the file has it now, past what this process read before (another one may
/// have changed it: the command line, the window, for a service that runs on).
pub fn setting_now(key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    read_lines("settings.txt").iter().find_map(|l| l.strip_prefix(&prefix).map(str::to_string))
}

/// Sets a preference; the file is written at once, so a crash loses nothing. The others are
/// taken as the file has them now: another process (the command line, a second window) may have
/// changed one since this one read them, and writing the old ones back would undo that.
pub fn set_setting(key: &str, value: &str) {
    let prefix = format!("{key}=");
    with_settings(|lines| {
        // (Its own lines only: root keeps no copy of the person's.)
        let mut own = lines_in(config_dir(), "settings.txt");
        own.retain(|l| !l.starts_with(&prefix));
        let line = format!("{prefix}{value}");
        own.push(line.clone());
        write_lines("settings.txt", &own);
        *lines = read_lines("settings.txt");
        // (Kept for this run even should it not be written.)
        if !lines.contains(&line) {
            lines.retain(|l| !l.starts_with(&prefix));
            lines.insert(0, line);
        }
    });
}

/// Forgets the preferences whose line starts with `prefix` ("key=" for one key).
pub fn remove_settings(prefix: &str) {
    with_settings(|lines| {
        let mut own = lines_in(config_dir(), "settings.txt");
        let before = own.clone();
        own.retain(|l| !l.starts_with(prefix));
        // (Root: the person's too, taken away for itself.)
        let mask = format!("!{prefix}");
        if serving_person() && !own.contains(&mask) {
            own.push(mask);
        }
        if own != before {
            write_lines("settings.txt", &own);
        }
        *lines = read_lines("settings.txt");
        // (Gone for this run even should it not be written.)
        lines.retain(|l| !l.starts_with(prefix));
    });
}

/// The settings, read from disk once and kept: windows ask for them every frame.
static SETTINGS: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

fn with_settings<R>(f: impl FnOnce(&mut Vec<String>) -> R) -> R {
    let mut cache = SETTINGS.lock().unwrap_or_else(|e| e.into_inner());
    f(cache.get_or_insert_with(|| read_lines("settings.txt")))
}

/// Reads the settings from disk again (after a restore wrote them).
pub fn reload_settings() {
    *SETTINGS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hosts in files the config includes are found: by a relative path, `~`, and a pattern;
    /// files that include each other end.
    #[test]
    fn included_files_bring_their_hosts() {
        let home = std::env::temp_dir().join(format!("sshremote-include-{}", std::process::id()));
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("config"), "Include config.d/*.conf\ninclude ~/.ssh/extra\nHost main\n  HostName 10.0.0.1\n").unwrap();
        std::fs::write(ssh.join("config.d").join("a.conf"), "Host alpha\n  HostName 10.0.0.2\n").unwrap();
        std::fs::write(ssh.join("config.d").join("b.conf"), "Host beta\n").unwrap();
        std::fs::write(ssh.join("config.d").join("skip.txt"), "Host nope\n").unwrap();
        std::fs::write(ssh.join("extra"), "Host gamma\nInclude extra\n").unwrap();
        let hosts = super::parse_ssh_hosts(&super::with_includes(&ssh.join("config"), &ssh, 0));
        assert_eq!(hosts, ["alpha", "beta", "gamma", "main"]);
        assert!(super::wildcard("*.conf", "a.conf") && !super::wildcard("*.conf", "a.txt") && super::wildcard("h?st", "host"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn ssh_config_hosts_skip_patterns() {
        let cfg = "Host ubuntu\n  HostName 192.168.40.10\nHost *.corp !bad web1 web2\nhost=db\nMatch all\n";
        assert_eq!(parse_ssh_hosts(cfg), ["ubuntu", "web1", "web2", "db"]);
    }

    /// Aliases for git services are for git, not computers to open: by name or by HostName.
    #[test]
    fn ssh_config_hosts_leave_out_git_services() {
        let cfg = "Host github.com
  User git
Host github-443
  HostName ssh.github.com
  Port 443
Host work
  HostName = 10.0.0.5
Host gl
  hostname GitLab.com
";
        assert_eq!(parse_ssh_hosts(cfg), ["work"]);
    }
}
