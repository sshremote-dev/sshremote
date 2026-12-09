//! The home window. On the left, this computer as others reach it; on the right, going out: one
//! address field and the computers known. Settings, a computer's sheet and remote access's
//! settings open over it. Each fact is shown once, and no field hides in a drop-down.

use super::*;
use crate::gui::kit;
use crate::gui::Tip;

pub(super) mod connect;
pub(super) mod quick;
mod sheet;
mod this_computer;

pub(super) use sheet::Sheet;

/// The left column's width.
const LEFT_W: f32 = 320.0;

impl App {
    /// The home window: its title bar, then the two columns, and what opens over them.
    pub(super) fn home(&mut self, ui: &mut egui::Ui) {
        let dark = ui.visuals().dark_mode;
        let mut open_settings = false;
        // A team that makes the app its own: its name in the title bar, and the window's title
        // and icon too.
        #[cfg(feature = "remote")]
        let title = {
            super::team::apply_brand(ui.ctx());
            super::team::team_brand(ui.ctx()).map_or_else(|| "SSH Remote".to_string(), |b| b.0)
        };
        #[cfg(not(feature = "remote"))]
        let title = "SSH Remote".to_string();
        let bar = super::chrome::title_bar(ui, |ui| {
            ui.label(RichText::new(title).size(14.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                open_settings = icon(ui, ic::GEAR, t!("Settings"), false).clicked();
                let (glyph, tip) = if dark { (ic::SUN, t!("Light theme")) } else { (ic::MOON, t!("Dark theme")) };
                if icon(ui, glyph, tip, false).clicked() {
                    set_theme(ui.ctx(), !dark);
                }
                if cfg!(windows) {
                    self.admin_badge(ui);
                }
            });
        });
        if bar.close {
            // Asked first when other windows or people connected by ID would go with it.
            self.closing.clicked = true;
        }
        if open_settings {
            self.settings = Some(super::settings::Settings::new());
        }
        let mut go: Option<Choice> = None;
        let page = kit::PAGE;
        let frame = egui::Frame::new().fill(ui.visuals().panel_fill).inner_margin(egui::Margin { left: page, right: page, top: 20, bottom: 16 });
        // A computer whose team made it incoming only: this computer alone, in the middle.
        #[cfg(feature = "remote")]
        let incoming_only = crate::team::client::policy().is_some_and(|p| p.incoming_only);
        #[cfg(not(feature = "remote"))]
        let incoming_only = false;
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            let full = ui.available_rect_before_wrap();
            if incoming_only {
                let w = (LEFT_W + 80.0).min(full.width());
                let middle = Rect::from_min_size(egui::pos2(full.center().x - w / 2.0, full.min.y), Vec2::new(w, full.height()));
                let mut m = ui.new_child(egui::UiBuilder::new().max_rect(middle).layout(egui::Layout::top_down(egui::Align::Min)));
                self.update_banner(&mut m);
                self.error_banner(&mut m);
                egui::ScrollArea::vertical().id_salt("this-computer").auto_shrink([false, false]).show(&mut m, |ui| self.this_computer(ui));
                return;
            }
            let left = Rect::from_min_size(full.min, Vec2::new(LEFT_W.min(full.width() * 0.42), full.height()));
            let right = full.with_min_x(left.right() + 24.0);
            let mut l = ui.new_child(egui::UiBuilder::new().max_rect(left).layout(egui::Layout::top_down(egui::Align::Min)));
            egui::ScrollArea::vertical().id_salt("this-computer").auto_shrink([false, false]).show(&mut l, |ui| self.this_computer(ui));
            let mut r = ui.new_child(egui::UiBuilder::new().max_rect(right).layout(egui::Layout::top_down(egui::Align::Min)));
            self.update_banner(&mut r);
            self.error_banner(&mut r);
            self.going_out(&mut r, &mut go);
        });
        if let Some(c) = go {
            self.choose(c, Place::Tab);
        }
        let ctx = ui.ctx().clone();
        self.computer_sheet(&ctx);
        self.access_sheet(&ctx);
        self.settings_window(&ctx);
    }

    /// A newer version, over the right column: put in place when asked, then started again.
    fn update_banner(&mut self, ui: &mut egui::Ui) {
        self.update.poll();
        let u = &mut self.update;
        let Some(r) = u.found.clone().filter(|_| !u.dismissed) else { return };
        let ours = env!("CARGO_PKG_VERSION");
        // A copy a package manager keeps is updated by it: its command, not a button.
        let managed = crate::sys::exe().ok().map(|e| e.canonicalize().unwrap_or(e)).and_then(|e| crate::update::managed_by(&e));
        let (mut update, mut later, mut restart) = (false, false, false);
        egui::Frame::new()
            .fill(ACCENT.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.5)))
            .corner_radius(CornerRadius::same(theme::R_MD))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ic::DOWNLOAD).size(16.0).color(ACCENT));
                    let text = match (&u.done, &u.failed, u.installing.is_some()) {
                        (Some(_), _, _) => t!("Updated to {}: start it again to use it.", r.version),
                        (_, Some(e), _) => t!("The update to {} did not go in: {}", r.version, crate::lang::tr_msg(e)),
                        (_, _, true) => t!("Getting {}\u{2026}", r.version),
                        _ if managed.is_some() => t!("SSH Remote {} is out (this is {}): update it with {}", r.version, ours, managed.unwrap_or_default()),
                        _ => t!("SSH Remote {} is out (this is {}).", r.version, ours),
                    };
                    ui.add(egui::Label::new(RichText::new(text).color(ui.visuals().strong_text_color())).wrap());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if u.done.is_some() {
                            restart = ui.add(kit::secondary(t!("Start again"))).on_hover_text(t!("Ends this window's connections and opens the new version")).clicked();
                        } else if let Some(how) = managed {
                            later = ui.add(kit::ghost(t!("Later"))).clicked();
                            if ui.add(kit::secondary(t!("Copy"))).on_hover_text(how).clicked() {
                                ui.ctx().copy_text(how.to_string());
                            }
                        } else if u.installing.is_none() {
                            later = ui.add(kit::ghost(t!("Later"))).clicked();
                            update = ui.add(kit::secondary(t!("Update"))).on_hover_text(t!("Puts the new version in place of this program, checked against sshremote.dev's signed list")).clicked();
                        }
                    });
                });
            });
        ui.add_space(10.0);
        if later {
            u.dismissed = true;
        }
        if update {
            u.install(ui.ctx(), r);
        }
        if restart && let Some(exe) = u.done.clone() {
            let _ = RESTART.set(exe);
            self.quit_session();
            self.closing.agreed = true;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// What went wrong last, over the right column, until dismissed or another thing is done.
    fn error_banner(&mut self, ui: &mut egui::Ui) {
        let Some(e) = self.error.clone() else { return };
        let (what, hint) = friendly(&e);
        let mut close = false;
        egui::Frame::new()
            .fill(bad().gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, bad().gamma_multiply(0.5)))
            .corner_radius(CornerRadius::same(theme::R_MD))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ic::WARNING).size(16.0).color(bad()));
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width() - 30.0);
                        ui.add(egui::Label::new(RichText::new(crate::lang::tr_msg(&what)).color(ui.visuals().strong_text_color())).wrap()).on_hover_text(crate::lang::tr_msg(&e));
                        if !hint.is_empty() {
                            ui.add(egui::Label::new(RichText::new(crate::lang::tr(hint)).weak()).wrap());
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        close = ui.add(egui::Button::new(RichText::new(ic::X).size(13.0)).frame_when_inactive(false)).tip(t!("Dismiss")).clicked();
                    });
                });
            });
        ui.add_space(10.0);
        if close {
            self.error = None;
        }
    }

    /// The command line's connection (`sshremote --gui HOST`, `--local`), opened in the workspace.
    pub(super) fn connect(&mut self, local: bool) {
        let mode = match self.start_with {
            Start::Terminal => PaneMode::Terminal,
            Start::Files => PaneMode::Files,
            Start::Screen => PaneMode::Screen,
        };
        let start = PaneStart { panel: self.start_panels.0, chat: self.start_panels.1, fullscreen: self.start_fullscreen };
        let launch = if local {
            let capture = if self.form.capture == "auto" { "synthetic".to_string() } else { self.form.capture.clone() };
            Launch::Agent { target: Target::Local { capture }, label: t!("Test desktop").into(), ssh_cmd: None, mode }
        } else {
            let host = self.form.host.clone();
            let port = self.form.port.clone();
            // A terminal asked for here goes through the agent, as before.
            match self.host_launch(&host, &port, if mode == PaneMode::Terminal { PaneMode::Screen } else { mode }) {
                Ok(Launch::Agent { target, label, ssh_cmd, .. }) => Launch::Agent { target, label, ssh_cmd, mode },
                Ok(l) => l,
                Err(e) => {
                    self.error = Some(e);
                    return;
                }
            }
        };
        self.queued.push((launch, Place::Tab, start));
    }

    pub(super) fn options(&self) -> Options {
        Options {
            host: None,
            local: false,
            gui: true,
            remote: String::new(),
            capture: String::new(),
            ssh_args: Vec::new(),
            password: None,
            preset: self.form.preset,
            budget: self.budget,
            mode: None,
            scale: None,
            fps: None,
            // The codec chosen in Settings (or from a screen's menu) for new connections.
            codec: crate::hosts::setting("codec").and_then(|v| v.parse().ok()).filter(|c| *c <= crate::proto::CODEC_H265).unwrap_or(crate::proto::CODEC_AUTO),
            cell: None,
            probe: None,
            probe_type: String::new(),
            probe_scroll: 0,
            probe_send: None,
            probe_fetch: None,
            probe_monitor: None,
            sound: false,
            open: String::new(),
        }
    }

    pub(super) fn open_profile(&mut self, profile: crate::termwin::Profile) {
        self.choose((String::new(), String::new(), How::Local(profile)), Place::Tab);
    }

    pub(super) fn system_terminal(&mut self, host: &str, port: &str) {
        let (_, cmd) = ssh_command(host, port);
        if let Err(e) = crate::termwin::spawn_system(&cmd) {
            self.error = Some(t!("Cannot open the system terminal: {}", e));
        }
    }

    /// Administrator or not: a quiet shield when it is, and "Standard user" to click for the rights
    /// when it is not, since that is the one that asks for something.
    pub(super) fn admin_badge(&mut self, ui: &mut egui::Ui) {
        if crate::admin::elevated() {
            ui.label(RichText::new(ic::SHIELD_CHECK).size(15.0).color(ui.visuals().weak_text_color()))
                .on_hover_text(t!("Running as administrator.\n\n{}", crate::lang::tr(crate::admin::ADDS)));
            return;
        }
        let b = egui::Button::new(RichText::new(format!("{}  {}", ic::SHIELD, t!("Standard user"))).size(12.5).color(ui.visuals().weak_text_color())).frame(false);
        let tip = t!("Click to restart with administrator rights.\n\n{}", crate::lang::tr(crate::admin::ADDS));
        if ui.add(b).on_hover_text(tip).clicked() {
            self.restart_elevated(ui.ctx());
        }
    }

    /// A viewer by ID asked for administrator rights (remote access run in this window without
    /// them): its person allows it, and the window opens again as administrator with its tabs
    /// (the viewer comes back by itself), or not.
    #[cfg(all(windows, feature = "remote"))]
    pub(in crate::gui) fn elevation_prompt(&mut self, ctx: &egui::Context) {
        let asked = egui::Id::unique("elevation-asked");
        if crate::access::take_elevation_ask() && !crate::admin::elevated() {
            ctx.data_mut(|d| d.insert_temp(asked, true));
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
        if !ctx.data(|d| d.get_temp::<bool>(asked)).unwrap_or(false) {
            return;
        }
        let (mut allow, mut no) = (false, false);
        let (modal, fit) = super::modal(ctx, "elevation-ask", Vec2::new(460.0, 0.0));
        modal.show(ctx, |ui| {
            ui.set_width(fit.x);
            kit::title(ui, t!("The person connected asks for administrator rights"), t!("With them they can use programs run as administrator and Windows' security prompts here."));
            ui.add(egui::Label::new(RichText::new(t!("SSH Remote opens again as administrator, with its tabs, and the session goes on after a moment. Windows asks you first.")).size(12.5)).wrap());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                allow = ui.add(theme::primary(format!("{}  {}", ic::SHIELD_CHECK, t!("Allow")))).clicked();
                no = ui.add(kit::secondary(t!("No"))).clicked();
            });
        });
        if allow || no {
            ctx.data_mut(|d| d.insert_temp(asked, false));
        }
        if allow {
            self.restart_elevated(ctx);
        }
    }

    pub(super) fn restart_elevated(&mut self, ctx: &egui::Context) {
        // The tabs open now are kept first, for the new window to open: this one would keep them
        // only as it closes, which may be after the new one has looked.
        let main = if let Screen::Work(w) = &self.screen { w.snapshot() } else { Vec::new() };
        let args: Vec<String> = if self.keep_session(main) { vec![crate::admin::AGAIN.into()] } else { Vec::new() };
        match crate::admin::relaunch(&args) {
            Ok(true) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Ok(false) => self.error = Some(t!("Administrator rights were not given; sshremote goes on without them.").into()),
            Err(e) => self.error = Some(t!("Cannot ask for administrator rights: {}", crate::lang::tr_msg(&e))),
        }
    }

    /// Opens what was chosen: in a new tab, or beside the active pane.
    pub(super) fn choose(&mut self, (host, port, how): Choice, place: Place) {
        self.error = None;
        let start = PaneStart::default();
        // Web pages and programs in panes come with their extensions.
        if let Some(e) = needs_extension(&how) {
            self.error = Some(e);
            return;
        }
        let launch = match how {
            How::System => {
                self.system_terminal(&host, &port);
                return;
            }
            How::Local(profile) => Launch::Shell {
                label: profile.name.clone(),
                profile,
                target: Target::Local { capture: "auto".into() },
                ssh_cmd: None,
            },
            How::This(mode) => {
                Launch::Agent { target: Target::Local { capture: "auto".into() }, label: t!("This computer").into(), ssh_cmd: None, mode }
            }
            How::Web(url, label) => Launch::Agent {
                label: if label.is_empty() { crate::computers::get(&url).filter(|c| !c.name.is_empty()).map_or_else(|| web_label(&url), |c| c.name) } else { label },
                target: Target::Local { capture: crate::options::LocalKind::web(&url) },
                ssh_cmd: None,
                mode: PaneMode::Screen,
            },
            How::App(kind, text, name) => Launch::Agent {
                target: Target::Local { capture: crate::options::LocalKind::app(kind, &text) },
                label: name,
                ssh_cmd: None,
                mode: PaneMode::Screen,
            },
            How::TestDesktop => Launch::Agent {
                target: Target::Local { capture: "synthetic".into() },
                label: t!("Test desktop").into(),
                ssh_cmd: None,
                mode: PaneMode::Screen,
            },
            #[cfg(feature = "remote")]
            How::Team { id, name, mode } => match super::team::launch(&id, &name, mode) {
                Ok(l) => l,
                Err(e) => {
                    self.error = Some(e);
                    return;
                }
            },
            How::Terminal | How::Screen | How::Files | How::Ask(_) => {
                let mode = match how {
                    How::Terminal => PaneMode::Terminal,
                    How::Files => PaneMode::Files,
                    How::Ask(m) => m,
                    _ => PaneMode::Screen,
                };
                match self.host_launch_as(&host, &port, mode, matches!(how, How::Ask(_))) {
                    Ok(l) => l,
                    Err(e) => {
                        // Shown over the computers, with the address it was about in the field.
                        self.error = Some(e);
                        if !host.is_empty() && !self.in_field(&host) {
                            self.form.host = with_port(&host, &port);
                            self.form.password.clear();
                        }
                        self.focus_host = true;
                        return;
                    }
                }
            }
        };
        self.queued.push((launch, place, start));
    }

    /// Opens a kept project's tabs in the workspace, each as it was divided; a pane that cannot
    /// open is left out (and said why), a password asked for as when opened by hand.
    pub(in crate::gui) fn open_project(&mut self, p: &crate::gui::project::Project) {
        for tab in &p.tabs {
            if let Some(o) = self.opening_of(tab) {
                self.queued_tabs.push(o);
            }
        }
    }

    fn opening_of(&mut self, t: &crate::gui::project::Tree) -> Option<workspace::Opening> {
        use crate::gui::project::Tree;
        match t {
            Tree::Leaf(item) => self.launch_of(item).map(workspace::Opening::One),
            Tree::Split { below, ratio, a, b } => match (self.opening_of(a), self.opening_of(b)) {
                (Some(a), Some(b)) => Some(workspace::Opening::Split { below: *below, ratio: *ratio, a: Box::new(a), b: Box::new(b) }),
                (a, b) => a.or(b),
            },
        }
    }

    fn launch_of(&mut self, item: &crate::gui::project::Item) -> Option<Launch> {
        use crate::gui::project::Item;
        match item {
            Item::Host { address, port, mode } => match self.host_launch(address, port, *mode) {
                Ok(l) => Some(l),
                Err(e) => {
                    self.error = Some(e);
                    None
                }
            },
            Item::Here { mode } => Some(Launch::Agent { target: Target::Local { capture: "auto".into() }, label: t!("This computer").into(), ssh_cmd: None, mode: *mode }),
            Item::Shell { profile } => {
                let profiles = crate::termwin::local_profiles();
                // A shell this computer has no more (or an extension's command): said, not swapped for another.
                let Some(p) = profiles.iter().find(|p| p.name == *profile).cloned() else {
                    self.error = Some(t!("This computer has no shell named {}: that pane was left out", profile));
                    return None;
                };
                Some(Launch::Shell { label: p.name.clone(), profile: p, target: Target::Local { capture: "auto".into() }, ssh_cmd: None })
            }
            Item::Web { .. } | Item::App { .. } if extension_missing(item).is_some() => {
                self.error = extension_missing(item);
                None
            }
            Item::Web { url, label } => Some(Launch::Agent {
                target: Target::Local { capture: crate::options::LocalKind::web(url) },
                label: if label.is_empty() { web_label(url) } else { label.clone() },
                ssh_cmd: None,
                mode: PaneMode::Screen,
            }),
            Item::App { kind, text, label } => Some(Launch::Agent {
                target: Target::Local { capture: crate::options::LocalKind::app(kind, text) },
                label: label.clone(),
                ssh_cmd: None,
                mode: PaneMode::Screen,
            }),
        }
    }

    /// A launch for `host`: a plain ssh terminal (nothing needed on the host), or the agent. A
    /// password typed in the address row goes to the computer in the field only, never to another
    /// one opened from the list.
    pub(super) fn host_launch(&mut self, host: &str, port: &str, mode: PaneMode) -> Result<Launch, String> {
        self.host_launch_as(host, port, mode, false)
    }

    /// `ask`: a computer by ID is asked to let this one in, its password (saved or typed) not
    /// given; the pane's reconnections and the screens and files opened from it ask too.
    #[cfg_attr(not(feature = "remote"), allow(unused_variables))]
    fn host_launch_as(&mut self, host: &str, port: &str, mode: PaneMode, ask: bool) -> Result<Launch, String> {
        let host = host.trim().to_string();
        if host.is_empty() {
            return Err(t!("Enter a computer: an alias, user@host, an IP or an ID").into());
        }
        let typed = if self.in_field(&host) { std::mem::take(&mut self.form.password) } else { String::new() };
        // Kept once the connection works (a terminal signs in inside itself: kept at once).
        let by_agent = mode != PaneMode::Terminal || host.starts_with("sshremote://");
        if !typed.is_empty() && self.form.remember && crate::vault::worth_keeping(&host, &typed) {
            if by_agent {
                self.pending_passwords.insert(host.clone(), typed.clone());
            } else if let Err(e) = crate::vault::set(&host, &typed) {
                self.error = Some(t!("The password was not saved: {}", crate::lang::tr_msg(&e)));
            }
        }
        // A password typed now wins over a saved one.
        let password = Some(typed).filter(|p| !p.is_empty()).or_else(|| crate::vault::get(&host));
        #[cfg(feature = "remote")]
        if let Some(addr) = crate::net::Address::parse(&host) {
            if mode == PaneMode::Terminal {
                return Err(t!("A computer reached by its ID shows its screen and files, not a terminal.").into());
            }
            // Without a password it asks to be let in; a computer that takes no such requests says
            // so, and the password is asked for then.
            let password = if ask { String::new() } else { password.unwrap_or_default() };
            // In the list once reached, as other computers are.
            self.pending_ports.insert(host.clone(), String::new());
            let label = crate::computers::get(&host).map_or_else(|| t!("ID {}", crate::computers::spaced(&addr.id)), |c| c.label());
            let target = Target::Direct { addr, password };
            return Ok(Launch::Agent { target, label, ssh_cmd: None, mode });
        }
        let (port_n, cmd) = ssh_command(&host, port);
        let target = Target::Ssh {
            host: host.clone(),
            port: port_n,
            args: Vec::new(),
            remote: self.form.remote.clone(),
            capture: self.form.capture.clone(),
            password,
            unattended: true,
        };
        let label = crate::computers::get(&host).map_or_else(|| host.clone(), |c| c.label());
        // A terminal is recorded when opened (it signs in in its tab); the screen and files once
        // the agent is reached, so mistyped hosts do not pile up.
        if mode == PaneMode::Terminal {
            self.remember_host(&host, port.trim());
        } else {
            self.pending_ports.insert(host.clone(), port.trim().to_string());
        }
        Ok(if mode == PaneMode::Terminal {
            Launch::Shell { profile: crate::termwin::ssh_profile(&host, port), label, target, ssh_cmd: Some(cmd) }
        } else {
            Launch::Agent { target, label, ssh_cmd: Some(cmd), mode }
        })
    }

    /// Whether `host` is the computer the address field holds (with a port after it or not): a
    /// password typed there is for it alone.
    fn in_field(&self, host: &str) -> bool {
        match connect::typed(&self.form.host) {
            connect::Typed::Ssh { host: h, .. } => h == host,
            // The ID typed, not one that starts with the same digits.
            connect::Typed::Id { address, id } => address == host || host.ends_with(&format!("//{id}")) || host.contains(&format!("//{id}@")),
            _ => false,
        }
    }

    /// Opened now: first among the recently used, with its port.
    pub(super) fn remember_host(&mut self, host: &str, port: &str) {
        crate::computers::used(host, port.trim().parse().ok());
        self.computers_at = None;
    }
}

/// What the home window asks to open.
#[derive(Clone)]
pub(super) enum How {
    Terminal,
    Screen,
    Files,
    System,
    TestDesktop,
    Local(crate::termwin::Profile),
    This(PaneMode),
    /// A web app at this address, as a page in a pane, and what the pane is called (empty: its
    /// name in the list, else its site).
    Web(String, String),
    /// A program of this computer's started and shown alone in a pane: how it is named (`apps`),
    /// the name, what the pane is called.
    App(u8, String, String),
    /// A computer by ID, its person asked to let this one in (no password given).
    Ask(PaneMode),
    /// A computer of the person's team, by its ID and name, with a ticket from the team server.
    #[cfg(feature = "remote")]
    Team { id: String, name: String, mode: PaneMode },
}

/// An address, its port, and what to open on it.
pub(super) type Choice = (String, String, How);

/// What a web app's pane is called before it is given a name: its site.
/// What opening `how` needs and is not installed: web pages come with Web apps (or an extension
/// with sites of its own), programs with Programs (or an extension with programs of its own).
fn needs_extension(how: &How) -> Option<String> {
    match how {
        How::Web(..) if !crate::ext::sites_enabled() => Some(crate::lang::tr(WEB_NEEDS).into()),
        How::App(..) if !crate::ext::program_panes_enabled() => Some(crate::lang::tr(PROGRAMS_NEED).into()),
        _ => None,
    }
}

/// The same for a pane a project kept.
fn extension_missing(item: &crate::gui::project::Item) -> Option<String> {
    use crate::gui::project::Item;
    match item {
        Item::Web { url, .. } if !crate::ext::sites_enabled() => Some(format!("{url}: {}", crate::lang::tr(WEB_NEEDS))),
        Item::App { label, .. } if !crate::ext::program_panes_enabled() => Some(format!("{label}: {}", crate::lang::tr(PROGRAMS_NEED))),
        _ => None,
    }
}

const WEB_NEEDS: &str = n!("web pages open in a pane with the Web apps extension (Settings, Extensions)");
const PROGRAMS_NEED: &str = n!("programs open in a pane with the Programs extension (Settings, Extensions)");

pub(super) fn web_label(url: &str) -> String {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', '?', '#']).next().unwrap_or(url);
    host.trim_start_matches("www.").to_string()
}

/// An address as the field takes it: `host:port`, `[v6]:port`, or the host alone.
fn with_port(host: &str, port: &str) -> String {
    let port = port.trim();
    if port.is_empty() || port == "22" {
        return host.to_string();
    }
    let (user, at) = host.rsplit_once('@').map_or((String::new(), host), |(u, h)| (format!("{u}@"), h));
    if at.contains(':') { format!("{user}[{at}]:{port}") } else { format!("{user}{at}:{port}") }
}

/// The program to start once this one has closed, after an update.
pub(super) static RESTART: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// A newer version: looked for once a day (unless the setting `updates` is `off`), then got and
/// put in place on a thread of its own.
#[derive(Default)]
pub(super) struct Update {
    looking: Option<mpsc::Receiver<Result<Option<crate::update::Release>, String>>>,
    found: Option<crate::update::Release>,
    installing: Option<mpsc::Receiver<Result<std::path::PathBuf, String>>>,
    done: Option<std::path::PathBuf>,
    failed: Option<String>,
    dismissed: bool,
}

impl Update {
    /// Pictures: a newer version as if it had been found.
    #[cfg(test)]
    pub(in crate::gui) fn offer(&mut self, r: crate::update::Release) {
        self.found = Some(r);
    }

    pub(super) fn look(&mut self, ctx: &egui::Context) {
        if crate::hosts::setting("updates").is_some_and(|v| v == "off") {
            return;
        }
        let last = crate::hosts::setting("update_checked").and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
        if crate::sys::now_secs().saturating_sub(last) < 86_400 {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::update::check());
            ctx.request_repaint();
        });
        self.looking = Some(rx);
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.looking
            && let Ok(got) = rx.try_recv()
        {
            self.looking = None;
            // Looked at again tomorrow; a network that failed tries again at the next start.
            if let Ok(found) = got {
                crate::hosts::set_setting("update_checked", &crate::sys::now_secs().to_string());
                self.found = found;
            }
        }
        if let Some(rx) = &self.installing
            && let Ok(got) = rx.try_recv()
        {
            self.installing = None;
            match got {
                Ok(exe) => self.done = Some(exe),
                Err(e) => self.failed = Some(e),
            }
        }
    }

    fn install(&mut self, ctx: &egui::Context, r: crate::update::Release) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::update::install(&r));
            ctx.request_repaint();
        });
        (self.installing, self.failed) = (Some(rx), None);
    }
}
