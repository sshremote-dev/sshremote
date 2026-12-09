//! SSH helpers on the home screen: key generation and installation, the host entries of
//! ~/.ssh/config, saved passwords, and backups.

use std::path::PathBuf;
use std::process::Command;

use eframe::egui::{self, RichText};

use crate::gui::{bad, choice, combo, good, ic, icon, primary};

use crate::sys::{quiet, ssh_dir};
use crate::gui::Tip;

/// A key pair in ~/.ssh: file stem and the public key line.
pub struct KeyPair {
    pub name: String,
    pub public: String,
}

/// Whether a .pub file holds a public key line (a private key saved under a .pub name does not).
fn is_public_key(text: &str) -> bool {
    let kind = text.split_whitespace().next().unwrap_or("");
    let known = ["ssh-", "ecdsa-sha2-", "sk-ssh-", "sk-ecdsa-sha2-"].iter().any(|p| kind.starts_with(p));
    known && text.split_whitespace().count() >= 2 && !text.contains("PRIVATE KEY")
}

pub fn list_keys() -> Vec<KeyPair> {
    let mut out: Vec<KeyPair> = std::fs::read_dir(ssh_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().is_some_and(|x| x == "pub"))
                .then(|| KeyPair {
                    name: p.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                    public: std::fs::read_to_string(&p).unwrap_or_default().trim().to_string(),
                })
                .filter(|k| is_public_key(&k.public))
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What a key tool asks the home screen to do.
pub enum ToolAction {
    /// Run this in a terminal tab (password prompts appear there).
    Terminal { title: String, argv: Vec<String> },
}

pub struct KeyTool {
    name: String,
    kind: usize,
    comment: String,
    /// Protect the key with a passphrase, typed into ssh-keygen in a terminal tab.
    protect: bool,
    status: Option<(bool, String)>,
    keys: Vec<KeyPair>,
    host: String,
    /// The dialog open: creating a key, or installing the key at this index on a host.
    creating: bool,
    installing: Option<usize>,
    /// When ~/.ssh was last listed: a key made in a terminal (with a passphrase) shows up.
    listed: std::time::Instant,
}

const KINDS: [(&str, &[&str]); 3] = [
    (n!("Ed25519 (recommended)"), &["-t", "ed25519"]),
    ("RSA 4096", &["-t", "rsa", "-b", "4096"]),
    ("ECDSA 521", &["-t", "ecdsa", "-b", "521"]),
];

impl KeyTool {
    pub fn new() -> Self {
        let user = std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap_or_default();
        let host = std::env::var(if cfg!(windows) { "COMPUTERNAME" } else { "HOSTNAME" }).unwrap_or_default();
        let keys = list_keys();
        let name = if keys.iter().any(|k| k.name == "id_ed25519") { String::new() } else { "id_ed25519".into() };
        KeyTool {
            name,
            kind: 0,
            comment: format!("{user}@{host}").to_lowercase(),
            protect: false,
            status: None,
            keys,
            host: String::new(),
            creating: false,
            installing: None,
            listed: std::time::Instant::now(),
        }
    }

    fn generate(&mut self, actions: &mut Vec<ToolAction>) {
        let name = self.name.trim();
        if name.is_empty() || name.contains(['/', '\\']) {
            self.status = Some((false, t!("Give the key a file name, such as id_ed25519_work.").into()));
            return;
        }
        // The private key takes the name itself; ".pub" would make it look like a public key.
        if name.ends_with(".pub") {
            self.status = Some((false, t!("The name is the private key's: leave out .pub (ssh-keygen adds it for the public one).").into()));
            return;
        }
        let dir = ssh_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);
        if path.exists() {
            self.status = Some((false, t!("{} exists already; choose another name.", path.display())));
            return;
        }
        let mut argv: Vec<String> = ["ssh-keygen"].iter().chain(KINDS[self.kind].1).map(|s| s.to_string()).collect();
        argv.extend(["-C".into(), self.comment.clone(), "-f".into(), path.to_string_lossy().into_owned()]);
        // A passphrase given with -N shows in the process list: ssh-keygen asks for it in a terminal instead.
        if self.protect {
            actions.push(ToolAction::Terminal { title: crate::lang::fill(n!("Create key {}"), &[&name]), argv });
            self.status = Some((true, t!("ssh-keygen asks for the passphrase of {} in the terminal.", path.display())));
            return;
        }
        let out = quiet(Command::new(&argv[0]).args(&argv[1..]).arg("-N").arg("")).output();
        self.status = Some(match out {
            Ok(o) if o.status.success() => (true, t!("Created {} and {}.pub", path.display(), path.display())),
            Ok(o) => (false, String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(e) => (false, t!("ssh-keygen: {} (is OpenSSH installed?)", e)),
        });
        self.keys = list_keys();
    }

    /// The page, in Settings: the keys, or the form creating one or installing one
    /// on a host.
    pub fn ui(&mut self, ui: &mut egui::Ui, actions: &mut Vec<ToolAction>) {
        if self.creating || self.installing.is_some() {
            return self.forms(ui, actions);
        }
        if self.listed.elapsed() > std::time::Duration::from_secs(2) {
            self.keys = list_keys();
            self.listed = std::time::Instant::now();
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
        ui.label(RichText::new(t!("Your key pairs in ~/.ssh. Copy a public key, or install it on a host so ssh signs in without a password.")).weak());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.add(primary(format!("{}  {}", ic::PLUS, t!("Create a key")))).clicked() {
                self.creating = true;
                self.status = None;
            }
            if ui.button(format!("{}  {}", ic::FOLDER_OPEN, t!("Open the .ssh folder"))).clicked() {
                open_path(&ssh_dir());
            }
        });
        ui.add_space(8.0);
        if self.keys.is_empty() {
            ui.label(RichText::new(t!("No keys yet.")).weak());
        }
        for (i, k) in self.keys.iter().enumerate() {
            egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(crate::gui::theme::R_MD).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{}  {}", ic::KEY, k.name)).strong());
                    let kind = k.public.split_whitespace().next().unwrap_or("").trim_start_matches("ssh-");
                    ui.label(RichText::new(kind).weak().small());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon(ui, ic::UPLOAD, t!("Install on a host: adds the public key to its ~/.ssh/authorized_keys"), false).clicked() {
                            self.installing = Some(i);
                        }
                        if icon(ui, ic::COPY, t!("Copy the public key"), false).clicked() {
                            ui.ctx().copy_text(k.public.clone());
                            self.status = Some((true, t!("Copied the public key of {}", k.name)));
                        }
                    });
                });
                let comment = k.public.split_whitespace().nth(2).unwrap_or("");
                ui.label(RichText::new(comment).weak().small());
            });
            ui.add_space(4.0);
        }
        status(ui, &self.status);
    }

    /// What the back arrow leads back from, if a form is open.
    pub fn sub_page(&self) -> bool {
        self.creating || self.installing.is_some()
    }

    pub fn back(&mut self) {
        (self.creating, self.installing) = (false, None);
        if self.status.as_ref().is_some_and(|s| !s.0) {
            self.status = None;
        }
    }

    fn forms(&mut self, ui: &mut egui::Ui, actions: &mut Vec<ToolAction>) {
        if self.creating {
            let ready = !self.name.trim().is_empty();
            let answer = form_page(ui, t!("Create a key"), t!("Create key"), ready, &self.status, |ui| {
                egui::Grid::new("keygen").striped(false).num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(t!("Type"));
                    combo("keytype", crate::lang::tr(KINDS[self.kind].0)).width(FIELD_W).show_ui(ui, |ui| {
                        crate::gui::menu_look(ui);
                        for (i, k) in KINDS.iter().enumerate() {
                            ui.selectable_value(&mut self.kind, i, crate::lang::tr(k.0));
                        }
                    });
                    ui.end_row();
                    ui.label(t!("File name"));
                    ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("id_ed25519_work").desired_width(FIELD_W));
                    ui.end_row();
                    ui.label(t!("Comment"));
                    ui.add(egui::TextEdit::singleline(&mut self.comment).desired_width(FIELD_W));
                    ui.end_row();
                    ui.label(t!("Passphrase"));
                    ui.checkbox(&mut self.protect, t!("Ask for one in a terminal"));
                    ui.end_row();
                });
            });
            match answer {
                Some(true) => {
                    self.generate(actions);
                    if self.status.as_ref().is_some_and(|s| s.0) {
                        self.creating = false;
                        // The next key needs a name of its own.
                        self.name.clear();
                    }
                }
                Some(false) => self.back(),
                None => {}
            }
        }
        if let Some(i) = self.installing {
            let name = self.keys.get(i).map_or(String::new(), |k| k.name.clone());
            let ready = !self.host.trim().is_empty();
            let answer = form_page(ui, &t!("Install {} on a host", name), t!("Install"), ready, &None, |ui| {
                ui.label(RichText::new(t!("A terminal opens to sign in once with the password; after that ssh uses the key.")).weak());
                ui.add_space(6.0);
                ui.add(egui::TextEdit::singleline(&mut self.host).hint_text(t!("user@host or alias")).desired_width(FIELD_W + 80.0));
            });
            match answer {
                Some(true) => {
                    if let Some(k) = self.keys.get(i) {
                        let host = self.host.trim().to_string();
                        let key = k.public.replace('\'', "");
                        // The name only in the message, with nothing that could end its quotes.
                        let name: String = k.name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
                        // A file whose last line has no line break gets one first, so the key
                        // does not join that line (and break both keys).
                        let script = format!(
                            "umask 077; mkdir -p ~/.ssh && touch ~/.ssh/authorized_keys && (grep -qxF '{key}' ~/.ssh/authorized_keys || {{ [ -z \"$(tail -c1 ~/.ssh/authorized_keys)\" ] || echo >> ~/.ssh/authorized_keys; echo '{key}' >> ~/.ssh/authorized_keys; }}) && echo 'Key {name} installed on' $(hostname)"
                        );
                        actions.push(ToolAction::Terminal { title: crate::lang::fill(n!("Install key on {}"), &[&host]), argv: vec!["ssh".into(), host, script] });
                    }
                    self.installing = None;
                }
                Some(false) => self.back(),
                None => {}
            }
        }
    }
}

/// One `Host` block of ~/.ssh/config.
#[derive(Default, Clone, PartialEq, Debug)]
pub struct HostEntry {
    pub alias: String,
    pub hostname: String,
    pub user: String,
    pub port: String,
    pub identity: String,
}

/// The block of `alias` in ~/.ssh/config, as a form shows it.
pub fn config_entry(alias: &str) -> Option<HostEntry> {
    parse_config(&std::fs::read_to_string(config_path()).unwrap_or_default()).into_iter().find(|h| h.alias == alias)
}

/// Writes ~/.ssh/config with `change` made to it, keeping the file before as config.bak.
fn rewrite_config(change: impl FnOnce(&str) -> String) -> Result<(), String> {
    let path = config_path();
    let _ = std::fs::create_dir_all(ssh_dir());
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    if path.exists() {
        let _ = std::fs::copy(&path, ssh_dir().join("config.bak"));
    }
    std::fs::write(&path, change(&before)).map_err(|e| format!("{}: {e}", path.display()))
}

/// Puts `entry` in ~/.ssh/config: the block of `was` changed, or a new one at the end.
pub fn save_config_entry(was: &str, entry: &HostEntry) -> Result<(), String> {
    if entry.alias.trim().is_empty() || entry.alias.contains(char::is_whitespace) {
        return Err(n!("A name of one word is needed, such as web1.").into());
    }
    if let Some(p) = host_problem(entry) {
        return Err(p);
    }
    rewrite_config(|text| upsert_host(text, was, entry))
}

/// Takes the block of `alias` out of ~/.ssh/config.
pub fn remove_config_entry(alias: &str) -> Result<(), String> {
    rewrite_config(|text| remove_host(text, alias))
}

fn parse_config(text: &str) -> Vec<HostEntry> {
    let mut out: Vec<HostEntry> = Vec::new();
    // The block the lines belong to: a Host block, or none under a Match.
    let mut current: Option<usize> = None;
    for line in text.lines() {
        let l = line.trim();
        let Some((k, v)) = l.split_once(|c: char| c.is_whitespace() || c == '=') else { continue };
        let v = v.trim().trim_start_matches('=').trim().to_string();
        let key = k.to_lowercase();
        match key.as_str() {
            "host" => {
                // Several names on one line stay together, as the line has them.
                out.push(HostEntry { alias: v.split_whitespace().collect::<Vec<_>>().join(" "), ..Default::default() });
                current = Some(out.len() - 1);
                continue;
            }
            "match" => {
                current = None;
                continue;
            }
            _ => {}
        }
        let Some(h) = current.map(|i| &mut out[i]) else { continue };
        match key.as_str() {
            "hostname" => h.hostname = v,
            "user" => h.user = v,
            "port" => h.port = v,
            // ssh tries them in order; the form shows the first, without the quotes a path with a
            // space is written in.
            "identityfile" if h.identity.is_empty() => h.identity = v.trim_matches('"').to_string(),
            _ => {}
        }
    }
    out.retain(|h| !h.alias.contains(['*', '?']));
    out
}

/// The keys of a host the form edits; other lines of its block are left alone.
const MANAGED: [&str; 4] = ["hostname", "user", "port", "identityfile"];

fn key_of(line: &str) -> String {
    line.trim().split(|c: char| c.is_whitespace() || c == '=').next().unwrap_or("").to_lowercase()
}

/// The lines of the `Host` block named exactly `alias`: from its Host line to before the next
/// Host or Match line.
fn block(lines: &[&str], alias: &str) -> Option<(usize, usize)> {
    let want: Vec<&str> = alias.split_whitespace().collect();
    let start = lines.iter().position(|l| {
        key_of(l) == "host" && l.trim()[4..].trim().trim_start_matches('=').split_whitespace().eq(want.iter().copied())
    })?;
    let end = (start + 1..lines.len())
        .find(|&i| matches!(key_of(lines[i]).as_str(), "host" | "match"))
        .unwrap_or(lines.len());
    Some((start, end))
}

/// The config text with `h` added, or the block of `was` updated to it.
pub fn upsert_host(text: &str, was: &str, h: &HostEntry) -> String {
    let lines: Vec<&str> = text.lines().collect();
    // A key file in a folder with a space in its name (C:\Users\Jo Ann) is quoted, as ssh reads it.
    let identity = if h.identity.trim().contains(char::is_whitespace) { format!("\"{}\"", h.identity.trim()) } else { h.identity.trim().to_string() };
    let values =
        [h.hostname.trim(), h.user.trim(), if h.port.trim() == "22" { "" } else { h.port.trim() }, identity.as_str()];
    let names = ["HostName", "User", "Port", "IdentityFile"];
    let Some((start, end)) = block(&lines, was).or_else(|| block(&lines, h.alias.trim())) else {
        let mut out = text.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format!("Host {}\n", h.alias.trim()));
        for (n, v) in names.iter().zip(values) {
            if !v.is_empty() {
                out.push_str(&format!("    {n} {v}\n"));
            }
        }
        return out;
    };
    let indent = lines[start + 1..end]
        .iter()
        .find(|l| !l.trim().is_empty())
        .map_or("    ".to_string(), |l| l[..l.len() - l.trim_start().len()].to_string());
    let mut body: Vec<String> = Vec::new();
    let mut done = [false; 4];
    for l in &lines[start + 1..end] {
        match MANAGED.iter().position(|k| *k == key_of(l)) {
            Some(i) if !done[i] && !values[i].is_empty() => {
                body.push(format!("{indent}{} {}", names[i], values[i]));
                done[i] = true;
            }
            // Further keys ssh also tries stay as they were.
            Some(3) if done[3] => body.push(l.to_string()),
            Some(_) => {}
            None => body.push(l.to_string()),
        }
    }
    // Keys that were not there yet go right under the Host line.
    let new: Vec<String> = (0..4)
        .filter(|&i| !done[i] && !values[i].is_empty())
        .map(|i| format!("{indent}{} {}", names[i], values[i]))
        .collect();
    let mut out: Vec<String> = lines[..start].iter().map(|l| l.to_string()).collect();
    out.push(format!("Host {}", h.alias.trim()));
    out.extend(new);
    out.extend(body);
    out.extend(lines[end..].iter().map(|l| l.to_string()));
    out.join("\n") + "\n"
}

/// What is wrong with a host's values, as ssh would refuse them (and with them the whole file,
/// every connection through it): none when they can go in.
pub fn host_problem(h: &HostEntry) -> Option<String> {
    let bad = |v: &str| v.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '#' | '"' | '\''));
    if bad(h.hostname.trim()) {
        return Some(n!("The host name or address cannot hold spaces, quotes or #.").into());
    }
    if bad(h.user.trim()) {
        return Some(n!("The user name cannot hold spaces, quotes or #.").into());
    }
    let port = h.port.trim();
    if !port.is_empty() && !port.parse::<u16>().is_ok_and(|p| p > 0) {
        return Some(n!("The port is a number from 1 to 65535.").into());
    }
    if h.identity.contains(['"', '\n', '\r']) {
        return Some(n!("The key file's path cannot hold quotes or line breaks.").into());
    }
    None
}

/// The config text without the block of `alias`.
pub fn remove_host(text: &str, alias: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let Some((start, end)) = block(&lines, alias) else { return text.to_string() };
    let mut out: Vec<&str> = lines[..start].to_vec();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let rest = &lines[end..];
    if !out.is_empty() && !rest.is_empty() {
        out.push("");
    }
    out.extend(rest);
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

fn config_path() -> PathBuf {
    ssh_dir().join("config")
}

/// Saved SSH passwords, kept in the system's password store.
pub struct VaultTool {
    hosts: Vec<String>,
    host: String,
    password: String,
    status: Option<(bool, String)>,
    adding: bool,
}

impl VaultTool {
    pub fn new(host: &str) -> Self {
        VaultTool { hosts: crate::vault::list(), host: host.to_string(), password: String::new(), status: None, adding: false }
    }

    /// The page, in Settings. `known` are the computers to pick from.
    pub fn ui(&mut self, ui: &mut egui::Ui, known: &[String]) {
        if self.adding {
            return self.form(ui, known);
        }
        {
            let Some(store) = crate::vault::backend() else {
                ui.label(
                    RichText::new(t!("This system has no password store sshremote can use. On Linux, install secret-tool (libsecret-tools)."))
                        .color(bad()),
                );
                return;
            };
            ui.label(
                RichText::new(t!(
                    "Passwords for SSH logins, kept in {}. The remote screen and terminal tabs answer the password prompt with them; SSH keys are still the better choice.",
                    store
                ))
                .weak(),
            );
            ui.add_space(8.0);
            if ui.add(primary(format!("{}  {}", ic::PLUS, t!("Save a password")))).clicked() {
                self.adding = true;
                self.status = None;
            }
            ui.add_space(4.0);
            let mut remove = None;
            if self.hosts.is_empty() {
                ui.label(RichText::new(t!("No saved passwords yet.")).weak().italics());
            }
            egui::Grid::new("vault").striped(true).num_columns(2).spacing([14.0, 2.0]).min_row_height(30.0).show(ui, |ui| {
                for h in &self.hosts {
                    ui.label(RichText::new(h).strong());
                    if icon(ui, ic::TRASH, &t!("Forget the password of {}", h), false).clicked() {
                        remove = Some(h.clone());
                    }
                    ui.end_row();
                }
            });
            if let Some(h) = remove {
                self.status = Some(match crate::vault::delete(&h) {
                    Ok(()) => (true, t!("Removed the password of {}", h)),
                    Err(e) => (false, e),
                });
                self.hosts = crate::vault::list();
            }
            status(ui, &self.status);
        }
    }

    pub fn sub_page(&self) -> bool {
        self.adding
    }

    pub fn back(&mut self) {
        self.adding = false;
        self.password.clear();
        if self.status.as_ref().is_some_and(|s| !s.0) {
            self.status = None;
        }
    }

    /// The form saving a password, in place of the list.
    fn form(&mut self, ui: &mut egui::Ui, known: &[String]) {
        {
            let ready = !self.host.trim().is_empty() && !self.password.is_empty();
            let status = self.status.clone();
            let answer = form_page(ui, t!("Save a password"), t!("Save"), ready, &status, |ui| {
                egui::Grid::new("vault-add").striped(false).num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(t!("Host"));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.add(egui::TextEdit::singleline(&mut self.host).hint_text(t!("user@host or alias")).desired_width(FIELD_W - 34.0));
                        let r = crate::gui::icon_menu(ui, ic::CARET_DOWN, |ui| {
                            for h in known {
                                if ui.button(h).clicked() {
                                    self.host = h.clone();
                                    ui.close();
                                }
                            }
                        });
                        r.tip(t!("A known host"));
                    });
                    ui.end_row();
                    ui.label(t!("Password"));
                    ui.add(egui::TextEdit::singleline(&mut self.password).password(true).desired_width(FIELD_W));
                    ui.end_row();
                });
            });
            match answer {
                Some(true) => {
                    let host = self.host.trim().to_string();
                    self.status = Some(match crate::vault::set(&host, &self.password) {
                        Ok(()) => (true, t!("Saved the password of {}", host)),
                        Err(e) => (false, e),
                    });
                    self.password.clear();
                    self.hosts = crate::vault::list();
                    if self.status.as_ref().is_some_and(|s| s.0) {
                        self.adding = false;
                    }
                }
                Some(false) => self.back(),
                None => {}
            }
        }
    }
}

/// Backups of hosts, settings and ~/.ssh, made by hand or automatically once a day.
pub struct BackupTool {
    passphrase: String,
    restore_pass: String,
    ssh_config: bool,
    ssh_files: bool,
    chosen: Option<PathBuf>,
    list: Vec<(PathBuf, String, bool)>,
    status: Option<(bool, String)>,
    /// The form open in place of the list.
    dialog: Option<BackupForm>,
}

/// What the backup page asks about.
#[derive(Clone, Copy, PartialEq)]
enum BackupForm {
    Save,
    Restore,
    Delete,
}

impl BackupTool {
    pub fn new() -> Self {
        let mut t = BackupTool {
            passphrase: String::new(),
            restore_pass: String::new(),
            ssh_config: false,
            ssh_files: true,
            chosen: None,
            list: Vec::new(),
            status: None,
            dialog: None,
        };
        t.refresh();
        t
    }

    fn refresh(&mut self) {
        self.list = crate::backup::list()
            .into_iter()
            .filter_map(|p| crate::backup::describe(&p).map(|(when, pw)| (p, when, pw)))
            .collect();
    }

    /// The page, in Settings: the backups; backing up and restoring ask what they
    /// need in dialogs. Sets `changed` after a restore.
    pub fn ui(&mut self, ui: &mut egui::Ui, changed: &mut bool) {
        if self.dialog.is_some() {
            return self.forms(ui, changed);
        }
        ui.label(
            RichText::new(t!(
                "Your computers, settings, ~/.ssh/config and known_hosts. With a passphrase, also the saved passwords and every file of ~/.ssh, private keys included, all encrypted with it. A copy without those is made automatically each day."
            ))
            .weak(),
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.add(primary(format!("{}  {}", ic::DOWNLOAD, t!("Back up now")))).clicked() {
                self.dialog = Some(BackupForm::Save);
                self.status = None;
            }
            if ui.add_enabled(self.chosen.is_some(), egui::Button::new(format!("{}  {}", ic::UPLOAD, t!("Restore"))).min_size(egui::vec2(0.0, 32.0)))
                .on_disabled_hover_text(t!("Choose a backup below first"))
                .clicked()
            {
                self.dialog = Some(BackupForm::Restore);
                self.status = None;
            }
            if ui.add_enabled(self.chosen.is_some(), egui::Button::new(format!("{}  {}", ic::TRASH, t!("Delete"))).min_size(egui::vec2(0.0, 32.0)))
                .on_disabled_hover_text(t!("Choose a backup below first"))
                .clicked()
            {
                self.dialog = Some(BackupForm::Delete);
                self.status = None;
            }
            if ui.button(format!("{}  {}", ic::FOLDER, t!("Folder"))).clicked() {
                let dir = crate::backup::folder();
                let _ = std::fs::create_dir_all(&dir);
                open_path(&dir);
            }
        });
        ui.add_space(8.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        if self.list.is_empty() {
            ui.label(RichText::new(t!("No backups yet.")).weak().italics());
        }
        for (p, when, pw) in &self.list {
            let auto = p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("auto-"));
            let when = match (auto, *pw) {
                (false, false) => when.clone(),
                (true, false) => t!("{}   automatic", when),
                (false, true) => t!("{}   with passwords", when),
                (true, true) => t!("{}   automatic   with passwords", when),
            };
            let label = format!("{}  {when}", ic::ARCHIVE);
            let on = self.chosen.as_ref() == Some(p);
            let b = choice(label, on).min_size(egui::vec2(ui.available_width(), 30.0));
            if ui.add(b).on_hover_text(p.display().to_string()).clicked() {
                self.chosen = Some(p.clone());
            }
        }
        ui.add_space(6.0);
        status(ui, &self.status);
    }

    pub fn sub_page(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn back(&mut self) {
        self.dialog = None;
        self.passphrase.clear();
        self.restore_pass.clear();
        if self.status.as_ref().is_some_and(|s| !s.0) {
            self.status = None;
        }
    }

    /// Backing up or restoring, in place of the list.
    fn forms(&mut self, ui: &mut egui::Ui, changed: &mut bool) {
        let status = self.status.clone();
        match self.dialog {
            Some(BackupForm::Save) => {
                let min = crate::backup::MIN_PASSPHRASE;
                let answer = form_page(ui, t!("Back up now"), t!("Back up"), true, &status, |ui| {
                    ui.label(RichText::new(t!(
                        "With a passphrase (at least {} characters), saved passwords and all of ~/.ssh, private keys too, are included, encrypted with it. Keep it: without it they cannot be restored.",
                        min
                    )).weak());
                    ui.add_space(6.0);
                    ui.add(egui::TextEdit::singleline(&mut self.passphrase).password(true).hint_text(t!("passphrase (optional)")).desired_width(FIELD_W + 80.0));
                });
                match answer {
                    Some(true) => {
                        if !self.passphrase.is_empty() && self.passphrase.chars().count() < min {
                            self.status = Some((false, t!("Use a passphrase of at least {} characters, or none.", min)));
                        } else {
                            let pass = Some(self.passphrase.as_str()).filter(|p| !p.is_empty());
                            self.status = Some(match crate::backup::save(pass) {
                                Ok(p) => (true, t!("Saved {}", p.display())),
                                Err(e) => (false, e),
                            });
                            self.passphrase.clear();
                            self.refresh();
                            self.dialog = None;
                        }
                    }
                    Some(false) => self.back(),
                    None => {}
                }
            }
            Some(BackupForm::Delete) => {
                let what = self.chosen.as_ref().and_then(|p| self.list.iter().find(|(q, ..)| q == p)).map(|(p, when, _)| (p.clone(), when.clone()));
                let answer = form_page(ui, t!("Delete this backup?"), t!("Delete"), what.is_some(), &status, |ui| {
                    if let Some((p, when)) = &what {
                        ui.label(RichText::new(t!("The backup of {}", when)).strong());
                        ui.label(RichText::new(p.display().to_string()).weak().small());
                        ui.add_space(4.0);
                        ui.label(RichText::new(t!("It is gone for good: it cannot be restored afterwards.")).weak());
                    }
                });
                match answer {
                    Some(true) => {
                        if let Some((p, _)) = &what {
                            self.status = Some(match crate::backup::delete(p) {
                                Ok(()) => (true, t!("Deleted.").to_string()),
                                Err(e) => (false, e),
                            });
                        }
                        if self.status.as_ref().is_some_and(|s| s.0) {
                            self.chosen = None;
                            self.refresh();
                            self.dialog = None;
                        }
                    }
                    Some(false) => self.back(),
                    None => {}
                }
            }
            Some(BackupForm::Restore) => {
                let answer = form_page(ui, t!("Restore this backup"), t!("Restore"), self.chosen.is_some(), &status, |ui| {
                    ui.checkbox(&mut self.ssh_config, t!("Replace ~/.ssh/config with the backup's (the current one is kept as config.bak)"));
                    ui.checkbox(&mut self.ssh_files, t!("Restore the files of ~/.ssh, keys included (needs the passphrase; changed files are kept as .bak)"));
                    ui.add_space(6.0);
                    ui.add(egui::TextEdit::singleline(&mut self.restore_pass).password(true).hint_text(t!("passphrase, for passwords and keys")).desired_width(FIELD_W + 80.0));
                });
                match answer {
                    Some(true) => {
                        if let Some(p) = &self.chosen {
                            let pass = Some(self.restore_pass.as_str()).filter(|p| !p.is_empty());
                            self.status = Some(match crate::backup::restore(p, pass, self.ssh_config, self.ssh_files) {
                                Ok(s) => {
                                    *changed = true;
                                    (true, s)
                                }
                                Err(e) => (false, e),
                            });
                        }
                        if self.status.as_ref().is_some_and(|s| s.0) {
                            self.restore_pass.clear();
                            self.dialog = None;
                        }
                    }
                    Some(false) => self.back(),
                    None => {}
                }
            }
            None => {}
        }
    }
}

/// A form shown in place of the tool's list, as a web page opens an "add" page: its title,
/// the fields, a status line, then the main button and Cancel. Some(true) for the main button
/// (or Enter once `ready`), Some(false) for Cancel, None while it is being filled in; the tool
/// page's back arrow and Escape lead back to the list too.
fn form_page(
    ui: &mut egui::Ui,
    title: &str,
    ok: &str,
    ready: bool,
    status_line: &Option<(bool, String)>,
    fields: impl FnOnce(&mut egui::Ui),
) -> Option<bool> {
    let mut answer = None;
    ui.label(RichText::new(title).size(15.0).strong());
    ui.add_space(10.0);
    fields(ui);
    if let Some((ok, text)) = status_line.as_ref().filter(|s| !s.0) {
        ui.add_space(6.0);
        ui.label(RichText::new(crate::lang::tr_msg(text)).color(if *ok { good() } else { bad() }));
    }
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        if ui.add_enabled(ready, primary(ok)).clicked() {
            answer = Some(true);
        }
        if ui.add(egui::Button::new(t!("Cancel")).min_size(egui::vec2(0.0, 32.0))).clicked() {
            answer = Some(false);
        }
    });
    // Enter in a text field submits; on a focused button or check box it presses that instead.
    let focus = ui.memory(|m| m.focused());
    let in_text = focus.is_none_or(|id| egui::text_edit::TextEditState::load(ui.ctx(), id).is_some());
    if ready && in_text && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
        answer = Some(true);
    }
    answer
}

/// The width of the tools' text fields and drop-downs.
const FIELD_W: f32 = 300.0;

fn status(ui: &mut egui::Ui, s: &Option<(bool, String)>) {
    if let Some((ok, text)) = s {
        // Errors from elsewhere come in English.
        ui.label(RichText::new(crate::lang::tr_msg(text)).color(if *ok { good() } else { bad() }));
    }
}

/// Opens a file or folder with the system's default program.
pub fn open_path(p: &std::path::Path) {
    if cfg!(windows) {
        if p.is_file() {
            let _ = quiet(Command::new("notepad.exe").arg(p)).spawn();
        } else {
            let _ = Command::new("explorer.exe").arg(p).spawn();
        }
    } else if cfg!(target_os = "macos") {
        // A file in the text editor, as on Windows; a folder in the Finder.
        let mut c = Command::new("/usr/bin/open");
        if p.is_file() {
            c.arg("-t");
        }
        let _ = c.arg(p).spawn();
    } else {
        let _ = Command::new("xdg-open").arg(p).spawn();
    }
}

#[cfg(test)]
mod tests {
    use crate::gui::snapshot::RunTest;
    /// Values ssh would refuse (and with them every connection through the file) are not written;
    /// a key file in a folder with a space is quoted.
    #[test]
    fn host_values_are_checked_and_paths_quoted() {
        use super::{HostEntry, host_problem, upsert_host};
        let h = |host: &str, user: &str, port: &str| HostEntry { alias: "w".into(), hostname: host.into(), user: user.into(), port: port.into(), ..Default::default() };
        assert!(host_problem(&h("10.0.0.5", "ana", "2222")).is_none());
        assert!(host_problem(&h("10.0.0.5", "ana", "")).is_none());
        assert!(host_problem(&h("10.0.0.5 evil", "ana", "22")).is_some());
        assert!(host_problem(&h("10.0.0.5", "ana#x", "22")).is_some());
        assert!(host_problem(&h("10.0.0.5", "ana", "70000")).is_some());
        assert!(host_problem(&h("10.0.0.5", "ana", "0")).is_some());
        let mut e = h("10.0.0.5", "ana", "22");
        e.identity = r"C:\Users\Jo Ann\.ssh\id_ed25519".into();
        assert!(upsert_host("", "", &e).contains(r#"IdentityFile "C:\Users\Jo Ann\.ssh\id_ed25519""#));
    }

    /// A private key under a .pub name is never taken for a public key.
    #[test]
    fn only_public_key_lines_count_as_public_keys() {
        assert!(super::is_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB me@pc"));
        assert!(super::is_public_key("ecdsa-sha2-nistp521 AAAAE2VjZHNh"));
        assert!(super::is_public_key("sk-ssh-ed25519@openssh.com AAAAGnNr"));
        assert!(!super::is_public_key("-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n-----END OPENSSH PRIVATE KEY-----"));
        assert!(!super::is_public_key(""));
        assert!(!super::is_public_key("ssh-ed25519"));
    }

    #[test]
    fn config_blocks_are_read() {
        let text = "Host web1
  HostName 10.0.0.5
  User ana
  Port=2222
Host *
  ServerAliveInterval 30
";
        let hosts = super::parse_config(text);
        assert_eq!(hosts.len(), 1);
        let h = &hosts[0];
        assert_eq!(
            (h.alias.as_str(), h.hostname.as_str(), h.user.as_str(), h.port.as_str()),
            ("web1", "10.0.0.5", "ana", "2222")
        );
    }

    /// A key path with a space goes in quoted and comes back as it was typed, so it can be saved
    /// again.
    #[test]
    fn a_quoted_key_path_round_trips() {
        let h = super::HostEntry { alias: "jo".into(), hostname: "10.0.0.9".into(), user: "jo".into(), port: String::new(), identity: r"C:\Users\Jo Ann\.ssh\id_ed25519".into() };
        let text = super::upsert_host("", "", &h);
        assert!(text.contains("\"C:\\Users\\Jo Ann"));
        let back = super::parse_config(&text).remove(0);
        assert_eq!(back, h);
        assert!(super::host_problem(&back).is_none());
    }

    #[test]
    fn hosts_are_added_changed_and_removed_in_place() {
        use super::{HostEntry, remove_host, upsert_host};
        let text = "# mine\nHost web1\n  HostName 10.0.0.5\n  User ana\n  ForwardAgent yes\n\nHost *\n  ServerAliveInterval 30\n";
        let h = |alias: &str, host: &str, user: &str, port: &str| HostEntry {
            alias: alias.into(),
            hostname: host.into(),
            user: user.into(),
            port: port.into(),
            identity: String::new(),
        };
        let changed = upsert_host(text, "web1", &h("web2", "10.0.0.6", "", "2222"));
        assert_eq!(
            changed,
            "# mine\nHost web2\n  Port 2222\n  HostName 10.0.0.6\n  ForwardAgent yes\n\nHost *\n  ServerAliveInterval 30\n"
        );
        let added = upsert_host(text, "", &h("db", "10.0.0.9", "root", "22"));
        assert!(
            added.ends_with("ServerAliveInterval 30\n\nHost db\n    HostName 10.0.0.9\n    User root\n"),
            "{added}"
        );
        assert_eq!(remove_host(text, "web1"), "# mine\n\nHost *\n  ServerAliveInterval 30\n");
        assert_eq!(remove_host(text, "nothere"), text);
    }

    /// A Host line with several names is one entry, changed and removed whole; lines under a
    /// Match belong to no host; a second IdentityFile stays when the host is saved.
    #[test]
    fn several_names_match_blocks_and_keys_are_kept() {
        use super::{parse_config, remove_host, upsert_host};
        let text = "Host a b
  HostName 10.0.0.1
  IdentityFile ~/.ssh/one
  IdentityFile ~/.ssh/two
Match host x
  User other
Host c
  User me
";
        let hosts = parse_config(text);
        assert_eq!(hosts.len(), 2);
        assert_eq!((hosts[0].alias.as_str(), hosts[0].user.as_str(), hosts[0].identity.as_str()), ("a b", "", "~/.ssh/one"));
        assert_eq!(hosts[1].user, "me", "the Match's User is not c's or a's");
        let saved = upsert_host(text, "a b", &hosts[0]);
        assert!(saved.contains("Host a b
") && saved.contains("IdentityFile ~/.ssh/two"), "{saved}");
        assert_eq!(saved.matches("Host a b").count(), 1, "changed in place, not added again");
        assert!(!remove_host(text, "a b").contains("10.0.0.1"));
    }

    /// Every tool window draws for a few frames, in both views of the hosts window, without
    /// panicking (it reads ~/.ssh, the password store and the backup folders, and writes nothing).
    #[test]
    fn tool_windows_draw() {
        let ctx = eframe::egui::Context::default();
        crate::gui::style(&ctx);
        let mut keys = super::KeyTool::new();
        let mut vault = super::VaultTool::new("user@host");
        let mut backup = super::BackupTool::new();
        for _ in 0..4 {
            let input = eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    Default::default(),
                    eframe::egui::vec2(1200.0, 900.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run_test(input, |ui| {
                let mut actions = Vec::new();
                let mut changed = false;
                keys.ui(ui, &mut actions);
                vault.ui(ui, &["a".into(), "b".into()]);
                backup.ui(ui, &mut changed);
                assert!(!changed, "drawing changes nothing");
            });
        }
    }
}
