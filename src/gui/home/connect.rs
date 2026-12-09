//! The right column: going out. One address field that knows what is typed into it (an SSH
//! address, a remote access ID, or words to find a computer by) and says what it can open there;
//! under it the computers known, this computer first, then the favorites and the last opened.

use super::*;
use crate::computers::Computer;
use crate::gui::kit;

/// What the address field holds.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::gui) enum Typed {
    Empty,
    /// A remote access ID, with the address it is reached at.
    Id { address: String, id: String },
    /// An SSH address (an alias, a name, `user@host`, an IP), with the port typed after it.
    Ssh { host: String, port: String },
    /// A web address (`https://…`): a web app, opened in a pane as a page of a browser run with
    /// no window (`capture::browser`).
    Web { url: String },
    /// Words that are no address: they only find computers in the list.
    Words,
}

/// Reads the address field.
pub(in crate::gui) fn typed(text: &str) -> Typed {
    let t = text.trim();
    if t.is_empty() {
        return Typed::Empty;
    }
    let lower = t.to_ascii_lowercase();
    if (lower.starts_with("https://") || lower.starts_with("http://")) && !t.contains(char::is_whitespace) && t.len() > 9 {
        return Typed::Web { url: t.to_string() };
    }
    let digits: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    if (6..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        return Typed::Id { address: id_address(&digits), id: digits };
    }
    if let Some(rest) = t.strip_prefix("sshremote://") {
        let id = rest.split('@').next().unwrap_or("").trim_end_matches('/');
        return if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) { Typed::Id { address: crate::computers::canonical(t), id: id.into() } } else { Typed::Words };
    }
    if t.contains(char::is_whitespace) || t.starts_with('-') {
        return Typed::Words;
    }
    // A port after the host: host:2222, or [v6]:2222; a bare IPv6 address has no port.
    let (user, at) = match t.rsplit_once('@') {
        Some((u, h)) => (format!("{u}@"), h),
        None => (String::new(), t),
    };
    let (host, port) = if let Some(v6) = at.strip_prefix('[') {
        match v6.split_once(']') {
            Some((h, rest)) => (h.to_string(), rest.strip_prefix(':').unwrap_or("").to_string()),
            None => (v6.to_string(), String::new()),
        }
    } else {
        match at.split_once(':') {
            Some((h, p)) if !p.contains(':') && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (h.to_string(), p.to_string()),
            _ => (at.to_string(), String::new()),
        }
    };
    if host.is_empty() {
        return Typed::Words;
    }
    Typed::Ssh { host: format!("{user}{host}"), port }
}

/// The address an ID is reached at, through the relay this computer uses.
fn id_address(id: &str) -> String {
    #[cfg(feature = "remote")]
    return crate::access::address(id, &crate::access::relay());
    #[cfg(not(feature = "remote"))]
    return format!("sshremote://{id}");
}

/// Whether `c` is found by the words `q` (lower case): its name, its address, its ID's digits.
fn finds(c: &Computer, q: &str) -> bool {
    let digits: String = q.chars().filter(|c| !c.is_whitespace()).collect();
    c.name.to_lowercase().contains(q)
        || c.address.to_lowercase().contains(q)
        || c.tags.iter().any(|t| t.to_lowercase().contains(q))
        || (!digits.is_empty() && c.id().is_some_and(|id| id.contains(&digits)))
}

/// A tag as a small rounded label, in a row of the list: as tall as its text and a little room,
/// centred on the line (a frame there would take the line's whole height).
fn tag_pill(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let brand = super::super::brand();
    let galley = ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(10.5), brand);
    let pad = egui::vec2(6.0, 1.5);
    let (rect, r) = ui.allocate_exact_size(galley.size() + 2.0 * pad, egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(7), brand.gamma_multiply(0.12));
    ui.painter().galley(rect.min + pad, galley, brand);
    r
}

/// A tag over the list, to pick its computers; `on`: the one the list is showing.
fn tag_chip(ui: &mut egui::Ui, text: &str, on: bool) -> egui::Response {
    let brand = super::super::brand();
    let ink = if ui.visuals().dark_mode { ui.visuals().extreme_bg_color } else { egui::Color32::WHITE };
    let (fill, color) = if on { (brand, ink) } else { (brand.gamma_multiply(0.14), brand) };
    let r = egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(10, 3))
        .show(ui, |ui| ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).selectable(false)))
        .response
        .interact(egui::Sense::click());
    if r.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    r
}

/// Whether a computer of the list is a web app (`Typed::Web`).
pub(in crate::gui) fn is_web(c: &Computer) -> bool {
    matches!(typed(&c.address), Typed::Web { .. })
}

/// A row of the list, the room over its name, and between its name and the line under it.
const ROW_H: f32 = 60.0;
const ROW_TEXT_TOP: f32 = 9.0;
const ROW_LINE_GAP: f32 = 3.0;

/// A line of the list.
#[derive(Clone)]
// Without the team's kinds a computer is the one large line (a few of them in a list).
#[cfg_attr(not(feature = "remote"), allow(clippy::large_enum_variant))]
enum Entry {
    Here,
    Computer(Computer),
    /// A computer of the person's team.
    #[cfg(feature = "remote")]
    Team(crate::team::client::Device),
    /// A computer of an address book the team shares with the person: the book's ID, the computer.
    #[cfg(feature = "remote")]
    Book(String, crate::team::client::BookEntry),
}

/// What a row of the list asks for.
enum RowAct {
    Pick,
    Open(How),
    Star(bool),
    Edit,
    Remove,
    ForgetPassword,
    Wake,
    Rdp,
}

/// Looking for computers on this network: the answer coming, what answered, and what to say.
#[derive(Default)]
pub(in crate::gui) struct Lan {
    coming: Option<std::sync::mpsc::Receiver<Vec<crate::lan::Found>>>,
    found: Vec<crate::lan::Found>,
    looked: bool,
    said: String,
}

impl App {
    /// The computers as kept, read again now and then (~/.ssh/config can change under the app).
    pub(super) fn load_computers(&mut self) {
        if self.computers_at.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(5)) {
            self.computers = crate::computers::all();
            self.computers_at = Some(std::time::Instant::now());
        }
    }

    /// The field, what it holds, and the computers.
    pub(super) fn going_out(&mut self, ui: &mut egui::Ui, go: &mut Option<Choice>) {
        self.load_computers();
        let what = typed(&self.form.host);
        #[cfg(feature = "remote")]
        let team = crate::gui::team::listed(ui.ctx());
        #[cfg(feature = "remote")]
        let entries = self.entries(&what, team.as_ref());
        #[cfg(not(feature = "remote"))]
        let entries = self.entries(&what);
        let r = ui.add(
            egui::TextEdit::singleline(&mut self.form.host)
                .hint_text(format!("{}  {}", ic::SEARCH, t!("user@host, an alias, an IP or an ID")))
                .desired_width(f32::INFINITY)
                .font(FontId::proportional(15.0))
                .margin(egui::Margin::symmetric(12, 11)),
        );
        if std::mem::take(&mut self.focus_host) {
            r.request_focus();
        }
        if r.changed() {
            self.picked = None;
            self.ssh_password = false;
        }
        let mut enter = false;
        // The field lets go of the keyboard on Esc and Enter itself: it is still the one asked.
        if r.has_focus() || r.lost_focus() {
            let mut cleared = false;
            ui.input_mut(|i| {
                let last = entries.len().checked_sub(1);
                let before = self.picked;
                if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                    self.picked = match (self.picked, last) {
                        (_, None) => None,
                        (None, Some(_)) => Some(0),
                        (Some(p), Some(l)) => Some((p + 1).min(l)),
                    };
                }
                if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                    self.picked = self.picked.and_then(|p| p.checked_sub(1));
                }
                self.picked_moved = self.picked != before;
                // Esc clears the field first; on an empty one it closes what holds it.
                let clears = self.picked.is_some() || !self.form.host.is_empty();
                if clears && i.consume_key(egui::Modifiers::NONE, Key::Escape) {
                    if self.picked.is_some() {
                        self.picked = None;
                    } else {
                        self.form.host.clear();
                        self.form.password.clear();
                    }
                    cleared = true;
                }
            });
            if cleared {
                self.focus_host = true;
            }
            enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if enter {
                self.focus_host = true;
            }
        }
        ui.add_space(8.0);
        self.what_is_typed(ui, &what, enter && self.picked.is_none(), go);
        ui.add_space(kit::GAP);
        let picked = self.picked.filter(|p| *p < entries.len());
        if enter && let Some(p) = picked {
            *go = self.default_open(&entries[p]);
        }
        if what == Typed::Empty {
            self.projects(ui);
            self.tools(ui, go);
        } else {
            // Typing finds computers: the computers come back.
            self.launcher_for = None;
        }
        // One part or the other in the same place: the computers, or the way of opening a program
        // chosen under Tools.
        if self.launcher_for.is_some() && crate::ext::programs_enabled() {
            self.programs_part(ui, go);
        } else {
            self.computer_list(
                ui,
                &what,
                &entries,
                picked,
                go,
                #[cfg(feature = "remote")]
                team.as_ref(),
            );
        }
    }

    /// The lines of the list for what is typed: this computer, then the computers found, then
    /// the team's and those of the address books it shares, book by book (not under a tag:
    /// those are the person's own).
    fn entries(&self, what: &Typed, #[cfg(feature = "remote")] team: Option<&crate::gui::team::Listed>) -> Vec<Entry> {
        // An address finds itself without the port typed after it.
        let q = match what {
            Typed::Empty => String::new(),
            Typed::Id { id, .. } => id.clone(),
            Typed::Ssh { host, .. } => host.to_lowercase(),
            Typed::Web { url } => url.to_lowercase(),
            Typed::Words => self.form.host.trim().to_lowercase(),
        };
        let here = self.here.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|h| h.name.to_lowercase()).unwrap_or_default();
        let mut out = Vec::new();
        let tag = self.tag.as_deref();
        if tag.is_none() && (q.is_empty() || "this computer".contains(&q) || here.contains(&q)) {
            out.push(Entry::Here);
        }
        let tagged = |c: &&Computer| tag.is_none_or(|t| c.tags.iter().any(|k| k.eq_ignore_ascii_case(t)));
        out.extend(self.computers.iter().filter(tagged).filter(|c| q.is_empty() || finds(c, &q)).cloned().map(Entry::Computer));
        #[cfg(feature = "remote")]
        if tag.is_none()
            && let Some(team) = team
        {
            out.extend(team.devices.iter().filter(|d| q.is_empty() || crate::gui::team::finds(d, &q)).cloned().map(Entry::Team));
            for b in &team.books {
                out.extend(b.entries.iter().filter(|e| q.is_empty() || crate::gui::team::finds_entry(e, &q)).map(|e| Entry::Book(b.id.clone(), e.clone())));
            }
        }
        out
    }

    /// Under the field: what it holds, and the ways to open it.
    fn what_is_typed(&mut self, ui: &mut egui::Ui, what: &Typed, enter: bool, go: &mut Option<Choice>) {
        let weak = ui.visuals().weak_text_color();
        let (address, port, by_id) = match what {
            Typed::Empty => {
                ui.label(RichText::new(t!("Type where to go, or pick a computer below. Enter opens it; the arrow keys pick one in the list.")).color(weak).size(12.5));
                return;
            }
            Typed::Words => {
                ui.label(RichText::new(format!("{}  {}", ic::SEARCH, t!("Finding computers by these words."))).color(weak).size(12.5));
                return;
            }
            Typed::Web { url } => return self.web_typed(ui, url, enter, go),
            Typed::Id { address, .. } => (address.clone(), String::new(), true),
            Typed::Ssh { host, port } => (host.clone(), port.clone(), false),
        };
        let known = self.computers.iter().find(|c| c.address == address).cloned();
        // A computer in the list opens on its own port unless another is typed.
        let port = if port.is_empty() { known.as_ref().and_then(|c| c.port).map(|p| p.to_string()).unwrap_or_default() } else { port };
        let mut open: Option<PaneMode> = None;
        kit::card(ui, |ui| {
                ui.horizontal(|ui| {
                    let chip = if by_id { t!("ID") } else { "SSH" };
                    egui::Frame::new().fill(super::super::brand().gamma_multiply(0.16)).corner_radius(CornerRadius::same(4)).inner_margin(egui::Margin::symmetric(7, 3)).show(ui, |ui| {
                        ui.label(RichText::new(chip).size(11.0).strong().color(super::super::brand()));
                    });
                    let shown = match what {
                        Typed::Id { id, .. } => crate::computers::spaced(id),
                        _ if port.is_empty() => address.clone(),
                        _ => t!("{}  port {}", address, port),
                    };
                    // The lesser ways first, from the right edge, so a long address is cut before them.
                    let mut right = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).layout(egui::Layout::right_to_left(egui::Align::Center)));
                    right.spacing_mut().item_spacing.x = 2.0;
                    if known.is_none() && icon(&mut right, ic::PLUS, t!("Add it to the computers, with a name, a key and tunnels"), false).clicked() {
                        self.sheet = Some(Sheet::new(what));
                    }
                    if !by_id {
                        let tip = if self.ssh_password { t!("Sign in with SSH keys") } else { t!("Sign in with a password instead of SSH keys") };
                        if icon(&mut right, ic::KEY, tip, self.ssh_password).clicked() {
                            self.ssh_password = !self.ssh_password;
                        }
                        if icon(&mut right, ic::ARROW_SQUARE_OUT, t!("Open ssh in the system's own terminal"), false).clicked() {
                            *go = Some((address.clone(), port.clone(), How::System));
                        }
                    }
                    let room = (right.min_rect().left() - ui.cursor().left() - 8.0).max(60.0);
                    ui.allocate_ui_with_layout(Vec2::new(room, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(shown).strong().size(14.0)).truncate());
                        if let Some(c) = known.as_ref().filter(|c| !c.name.is_empty()) {
                            ui.add(egui::Label::new(RichText::new(format!("\u{00b7} {}", c.name)).color(weak)).truncate());
                        }
                    });
                });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let default = self.default_mode(by_id);
                    for m in PaneMode::ALL.into_iter().filter(|m| m.on() && !(by_id && *m == PaneMode::Terminal)) {
                        let text = format!("{}  {}", m.glyph(), crate::lang::tr(m.name()));
                        let b = if m == default { theme::primary(text) } else { kit::secondary(text) };
                        let tip = match (m, m == default) {
                            (PaneMode::Terminal, true) => t!("Open terminal on it (Enter)"),
                            (PaneMode::Terminal, false) => t!("Open terminal on it"),
                            (PaneMode::Screen, true) => t!("Open screen sharing on it (Enter)"),
                            (PaneMode::Screen, false) => t!("Open screen sharing on it"),
                            (PaneMode::Files, true) => t!("Open files on it (Enter)"),
                            (PaneMode::Files, false) => t!("Open files on it"),
                        };
                        if ui.add(b.min_size(Vec2::new(104.0, kit::CONTROL_H))).on_hover_text(tip).clicked() {
                            open = Some(m);
                        }
                    }
                });
                // An ID needs the password set on that computer; SSH only when asked for, or
                // when the computer refused the keys.
                let saved = crate::vault::has(&address);
                let refused = self.error.as_deref().is_some_and(|e| e.to_lowercase().contains("permission denied"));
                if by_id || self.ssh_password || refused {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let hint = match (by_id, saved) {
                            (true, true) => t!("Password saved; type another to replace it"),
                            (true, false) => t!("Password set on that computer"),
                            (false, true) => t!("Password saved for it"),
                            (false, false) => t!("Password on that computer"),
                        };
                        let r = ui.add(egui::TextEdit::singleline(&mut self.form.password).password(true).hint_text(hint).desired_width(260.0).margin(egui::Margin::symmetric(8, 7)));
                        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            open = Some(self.default_mode(by_id));
                        }
                        let r = ui
                            .add_enabled(crate::vault::backend().is_some(), egui::Checkbox::new(&mut self.form.remember, t!("Remember")))
                            .on_hover_text(t!("Keep it in the system's password store, so it is not asked again"));
                        if r.changed() {
                            crate::hosts::set_setting("remember_password", if self.form.remember { "yes" } else { "no" });
                        }
                    });
                    if by_id && !saved && self.form.password.is_empty() {
                        ui.add_space(4.0);
                        ui.label(RichText::new(t!("A one-time password works too. Without any, the person there is asked to let you in, where that computer allows it.")).small().color(weak));
                    }
                    if by_id && saved && self.form.password.is_empty() {
                        ui.add_space(4.0);
                        if ui.add(egui::Button::new(RichText::new(format!("{}  {}", ic::USER, t!("Ask the person there instead"))).small()).frame_when_inactive(false)).on_hover_text(crate::lang::tr(ASK_TIP)).clicked() {
                            *go = Some((address.clone(), port.clone(), How::Ask(self.default_mode(by_id))));
                        }
                    }
                }
        });
        if enter {
            open = Some(self.default_mode(by_id));
        }
        if let Some(m) = open {
            if m != PaneMode::Terminal || !by_id {
                self.form.mode = m;
                crate::hosts::set_setting("connect_mode", m.key());
            }
            *go = Some((address, port, how(m)));
        }
    }

    /// A web address typed: it opens in a pane as a web app, and can be kept in the list.
    fn web_typed(&mut self, ui: &mut egui::Ui, url: &str, enter: bool, go: &mut Option<Choice>) {
        let weak = ui.visuals().weak_text_color();
        // Web pages in panes come with an extension (Web apps); without one, said where to get it.
        if !crate::ext::sites_enabled() {
            kit::card(ui, |ui| {
                ui.label(RichText::new(url).strong());
                ui.add_space(4.0);
                ui.label(RichText::new(t!("Web pages open in a pane with the Web apps extension.")).color(weak));
                ui.add_space(6.0);
                if ui.add(kit::secondary(format!("{}  {}", ic::PUZZLE_PIECE, t!("Extensions\u{2026}")))).on_hover_text(t!("Settings, Extensions: install Web apps")).clicked() {
                    crate::gui::ask_settings("extensions");
                }
            });
            return;
        }
        let known = self.computers.iter().any(|c| c.address == url);
        let mut open = enter;
        kit::card(ui, |ui| {
            ui.horizontal(|ui| {
                egui::Frame::new().fill(super::super::brand().gamma_multiply(0.16)).corner_radius(CornerRadius::same(4)).inner_margin(egui::Margin::symmetric(7, 3)).show(ui, |ui| {
                    ui.label(RichText::new(t!("Web")).size(11.0).strong().color(super::super::brand()));
                });
                ui.add(egui::Label::new(RichText::new(url)).truncate());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !known && ui.add(kit::ghost(ic::PLUS)).tip(t!("Keep it in the list, to open again with a click")).clicked() {
                        crate::computers::update(url, |c| c.last_used = crate::sys::now_secs());
                        self.computers_at = None;
                    }
                });
            });
            ui.add_space(8.0);
            if ui.add(theme::primary(format!("{}  {}", ic::APP_WINDOW, t!("Open in a pane"))).min_size(Vec2::new(150.0, kit::CONTROL_H))).on_hover_text(t!("Open it here (Enter)")).clicked() {
                open = true;
            }
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(t!("A page of Chrome, Edge or Chromium run with no window of its own, beside your other panes; its sign-ins stay in SSH Remote's own profile for this site."))
                        .small()
                        .color(weak),
                )
                .wrap(),
            );
        });
        if open {
            *go = Some((url.to_string(), String::new(), How::Web(url.to_string(), String::new())));
        }
    }

    /// What Enter and a double click open: the last one chosen, a screen for an ID.
    pub(in crate::gui) fn default_mode(&self, by_id: bool) -> PaneMode {
        let m = self.form.mode;
        if (by_id && m == PaneMode::Terminal) || !m.on() { PaneMode::ALL.into_iter().find(|m| m.on() && *m != PaneMode::Terminal).unwrap_or(PaneMode::Screen) } else { m }
    }

    fn default_open(&self, e: &Entry) -> Option<Choice> {
        Some(match e {
            Entry::Here => match self.default_mode(false) {
                PaneMode::Terminal => (String::new(), String::new(), How::Local(crate::termwin::local_profiles().into_iter().next()?)),
                m => (String::new(), String::new(), How::This(m)),
            },
            Entry::Computer(c) if is_web(c) => (c.address.clone(), String::new(), How::Web(c.address.clone(), String::new())),
            Entry::Computer(c) => (c.address.clone(), c.port.map(|p| p.to_string()).unwrap_or_default(), how(self.default_mode(c.id().is_some()))),
            #[cfg(feature = "remote")]
            Entry::Team(d) => (String::new(), String::new(), How::Team { id: d.id.clone(), name: d.name.clone(), mode: self.default_mode(true) }),
            #[cfg(feature = "remote")]
            Entry::Book(_, b) => {
                let (address, port, by_id) = book_target(&b.address)?;
                (address, port, how(self.default_mode(by_id)))
            }
        })
    }

    /// Over the list, when computers have tags: one each, to show only its computers.
    fn tag_chips(&mut self, ui: &mut egui::Ui) {
        let all = crate::computers::all_tags(&self.computers);
        if self.tag.as_ref().is_some_and(|t| !all.iter().any(|a| a.eq_ignore_ascii_case(t))) {
            self.tag = None;
        }
        if all.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            if tag_chip(ui, t!("All"), self.tag.is_none()).on_hover_text(t!("Every computer")).clicked() {
                self.tag = None;
                self.picked = None;
            }
            for t in all {
                let on = self.tag.as_ref().is_some_and(|k| k.eq_ignore_ascii_case(&t));
                if tag_chip(ui, &t, on).on_hover_text(if on { t!("Show every computer") } else { t!("Show only the computers with this tag") }).clicked() {
                    self.tag = if on { None } else { Some(t) };
                    self.picked = None;
                }
            }
        });
        ui.add_space(6.0);
    }

    /// A program of this computer's in a pane, and the tools installed extensions open in one (a
    /// translator, a chat): one click opens one.
    fn tools(&mut self, ui: &mut egui::Ui, go: &mut Option<Choice>) {
        let tools = crate::ext::panes();
        // Each comes with an extension: the menu that opens programs with Programs, web apps with
        // Web apps; with none of them installed there are no tools.
        let programs = crate::ext::programs_enabled();
        if tools.is_empty() && !programs {
            return;
        }
        // This computer's programs read once, in the background, by the time a menu needs them.
        let wants_list = programs || tools.iter().any(|(_, t)| t.program.is_some());
        if wants_list && self.apps.is_none() && self.apps_coming.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(crate::apps::list());
                ctx.request_repaint();
            });
            self.apps_coming = Some(rx);
        }
        if let Some(list) = self.apps_coming.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.apps = Some(list);
            self.apps_coming = None;
        }
        kit::heading(ui, t!("Tools"));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            // Three ways, each a button that puts its part in the computers' place (covering
            // nothing): find it by name, run a command line, pick a file. Pressed again, the
            // computers come back.
            if programs {
                for mode in crate::gui::launcher::Mode::ALL {
                    let on = self.launcher_for == Some(mode);
                    let button = kit::secondary(mode.button()).min_size(Vec2::new(0.0, kit::CONTROL_H)).selected(on);
                    let tip = match mode {
                        crate::gui::launcher::Mode::Search => t!("Find one of this computer's programs by its name, as the Start menu does, and open it in a pane of its own (the Programs extension)"),
                        crate::gui::launcher::Mode::Command => t!("Run a command line, or open a folder, a file or an address, in a pane of its own (the Programs extension)"),
                        crate::gui::launcher::Mode::File => t!("Pick a file or a folder of this computer's and open it with its program in a pane of its own (the Programs extension)"),
                    };
                    if ui.add(button).on_hover_text(tip).clicked() {
                        if on {
                            self.launcher_for = None;
                        } else {
                            self.launcher.start(mode);
                            self.launcher_for = Some(mode);
                        }
                    }
                }
            }
            for (ext, t) in tools {
                // What it opens: a site, or which program of this computer's.
                let what = match &t.program {
                    Some((k, names)) if *k == crate::apps::APP => names.join(", "),
                    Some((_, names)) => names.first().cloned().unwrap_or_default(),
                    None => t.url.clone(),
                };
                let tip = if t.description.is_empty() { format!("{what} ({ext})") } else { format!("{}\n{what} ({ext})", t.description) };
                let glyph = if t.program.is_some() { ic::APP_WINDOW } else { ic::GLOBE };
                if !ui.add(kit::secondary(format!("{glyph}  {}", t.title)).min_size(Vec2::new(0.0, kit::CONTROL_H))).on_hover_text(tip).clicked() {
                    continue;
                }
                match &t.program {
                    None => *go = Some((t.url.clone(), String::new(), How::Web(t.url.clone(), t.title.clone()))),
                    // The first of its names installed here.
                    Some((k, names)) if *k == crate::apps::APP => {
                        let list = self.apps.get_or_insert_with(crate::apps::list);
                        match names.iter().find_map(|n| list.iter().find(|a| a.name.eq_ignore_ascii_case(n) || a.id == *n)) {
                            Some(a) => *go = Some((String::new(), String::new(), How::App(crate::apps::APP, a.id.clone(), t.title.clone()))),
                            None => self.error = Some(t!("{} is not installed on this computer (looked for {})", t.title, names.join(", "))),
                        }
                    }
                    Some((k, names)) => {
                        if let Some(text) = names.first() {
                            *go = Some((String::new(), String::new(), How::App(*k, text.clone(), t.title.clone())));
                        }
                    }
                }
            }
        });
        ui.add_space(10.0);
    }

    /// In the computers' place, as their part of the page (the same box, the same margins): the
    /// way chosen under Tools to open a program, the Programs extension's own part. Back to the
    /// computers with Close, Esc, or the way's button again.
    fn programs_part(&mut self, ui: &mut egui::Ui, go: &mut Option<Choice>) {
        ui.horizontal(|ui| {
            kit::heading(ui, t!("Programs"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(kit::ghost(format!("{}  {}", ic::X, t!("Close")))).on_hover_text(t!("Back to the computers (Esc)")).clicked() {
                    self.launcher_for = None;
                }
            });
        });
        kit::list(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin::same(10)).show(ui, |ui| self.launch_menu(ui, go));
        });
        // Esc goes back, as it closes a menu.
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.launcher_for = None;
        }
    }

    /// What opens a program of this computer's in a pane: by its name, a command line, or a file
    /// picked from its folders.
    fn launch_menu(&mut self, ui: &mut egui::Ui, go: &mut Option<Choice>) {
        use crate::gui::launcher::{Ask, Programs, Prog};
        let programs = match &self.apps {
            None => Programs::Coming,
            Some(list) => Programs::Listed(list.iter().map(|a| Prog { id: &a.id, name: &a.name, detail: &a.detail }).collect()),
        };
        match self.launcher.ui(ui, programs) {
            Some(Ask::Open((kind, text, name))) => {
                self.launcher_for = None;
                *go = Some((String::new(), String::new(), How::App(kind, text, name)));
            }
            Some(Ask::List(path)) => {
                let (path, entries, error) = crate::gui::launcher::list_here(&path);
                self.launcher.set_folder(path, entries, error);
            }
            None => {}
        }
    }

    /// The projects kept (the last session first): one click opens its tabs as they were; its
    /// menu removes it.
    fn projects(&mut self, ui: &mut egui::Ui) {
        let all = crate::gui::project::list();
        if all.is_empty() {
            return;
        }
        kit::heading(ui, t!("Projects"));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            for p in all {
                let last = p.name == crate::gui::project::LAST;
                let panes: usize = p.tabs.iter().map(crate::gui::project::Tree::panes).sum();
                let (tabs, kept) = (p.tabs.len(), crate::lang::tr_msg(&crate::hosts::ago(p.saved)).into_owned());
                let tip = match (tabs == 1, panes == 1) {
                    (true, true) => t!("{} tab, {} pane, kept {}", tabs, panes, kept),
                    (true, false) => t!("{} tab, {} panes, kept {}", tabs, panes, kept),
                    (false, true) => t!("{} tabs, {} pane, kept {}", tabs, panes, kept),
                    (false, false) => t!("{} tabs, {} panes, kept {}", tabs, panes, kept),
                };
                let glyph = if last { ic::CLOCK_COUNTER_CLOCKWISE } else { ic::ARCHIVE };
                let name = if last { crate::lang::tr(crate::gui::project::LAST) } else { p.name.as_str() };
                let r = ui.add(kit::secondary(format!("{glyph}  {name}")).min_size(Vec2::new(0.0, kit::CONTROL_H))).on_hover_text(tip);
                if r.clicked() {
                    self.open_project(&p);
                }
                r.context_menu(|ui| {
                    crate::gui::menu_look(ui);
                    if ui.button(format!("{}  {}", ic::ARROW_SQUARE_OUT, t!("Open"))).clicked() {
                        self.open_project(&p);
                        ui.close();
                    }
                    if ui.button(format!("{}  {}", ic::TRASH, t!("Remove"))).clicked() {
                        if let Err(e) = crate::gui::project::remove(&p.name) {
                            self.error = Some(e);
                        }
                        ui.close();
                    }
                });
            }
        });
        ui.add_space(10.0);
    }

    /// The computers: a heading with a way to add one, then a row each.
    fn computer_list(
        &mut self,
        ui: &mut egui::Ui,
        what: &Typed,
        entries: &[Entry],
        picked: Option<usize>,
        go: &mut Option<Choice>,
        #[cfg(feature = "remote")] team: Option<&crate::gui::team::Listed>,
    ) {
        // What opening Remote Desktop came to.
        match self.rdp_said.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(Ok(label)) => self.lan.said = t!("Remote Desktop to {} is open in its own window.", label),
            Some(Err((label, e))) => {
                self.lan.said.clear();
                self.error = Some(t!("Remote Desktop to {} did not open: {}", label, crate::lang::tr_msg(&e)));
            }
            None => {}
        }
        let count = entries.iter().filter(|e| matches!(e, Entry::Computer(_))).count();
        let mut add = false;
        let mut look = false;
        let busy = self.lan.coming.is_some();
        let buttons = |ui: &mut egui::Ui, add: &mut bool, look: &mut bool| {
            *add |= ui.add(kit::ghost(format!("{}  {}", ic::PLUS, t!("Add a computer")))).on_hover_text(t!("By SSH or by its ID, with a name, a key, a password and tunnels")).clicked();
            *look |= ui.add_enabled(!busy, kit::ghost(format!("{}  {}", ic::SEARCH, t!("On this network")))).on_hover_text(t!("Computers nearby with remote access on, found without typing their ID")).clicked();
        };
        // The heading with its buttons on the right; in a narrow window the buttons under it, not
        // over it.
        if ui.available_width() >= 470.0 {
            ui.horizontal(|ui| {
                kit::heading(ui, &t!("Computers  {}", count));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| buttons(ui, &mut add, &mut look));
            });
        } else {
            kit::heading(ui, &t!("Computers  {}", count));
            ui.horizontal(|ui| buttons(ui, &mut add, &mut look));
        }
        if add {
            self.sheet = Some(Sheet::new(what));
        }
        if look {
            self.look_on_network(ui.ctx());
        }
        self.network_card(ui);
        self.tag_chips(ui);
        let searching = !matches!(what, Typed::Empty) || self.tag.is_some();
        let mut act: Option<(Entry, RowAct)> = None;
        // The person's own computers first, the team's in a list of their own under them.
        let own = entries.iter().position(|e| !matches!(e, Entry::Here | Entry::Computer(_))).unwrap_or(entries.len());
        egui::ScrollArea::vertical().id_salt("computers").auto_shrink([false, false]).show(ui, |ui| {
          kit::list(ui, |ui| {
            self.rows(ui, entries, 0..own, picked, &mut act);
            let note = if self.computers.is_empty() && !searching {
                t!("The computers you open show here, with the aliases of ~/.ssh/config. Star the ones you use most to keep them first.")
            } else if searching && own == entries.len() && entries.iter().all(|e| matches!(e, Entry::Here)) {
                if self.tag.is_some() { t!("No computer with this tag matches.") } else { t!("No computer in the list matches.") }
            } else {
                ""
            };
            if !note.is_empty() {
                egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 12)).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(note).weak().size(12.5)).wrap());
                });
            }
          });
          #[cfg(feature = "remote")]
          if let Some(team) = team
              && self.tag.is_none()
              && (!searching || own < entries.len())
          {
              self.team_part(ui, team, entries, own..entries.len(), picked, &mut act);
          }
        });
        let Some((e, a)) = act else { return };
        let Entry::Computer(c) = e else {
            if let RowAct::Open(h) = a {
                *go = Some((String::new(), String::new(), h));
            }
            return;
        };
        let port = c.port.map(|p| p.to_string()).unwrap_or_default();
        match a {
            RowAct::Pick => {}
            RowAct::Open(how) => *go = Some((c.address.clone(), port, how)),
            RowAct::Star(on) => {
                crate::computers::update(&c.address, |k| k.favorite = on);
                self.computers_at = None;
            }
            RowAct::Edit => self.sheet = Some(Sheet::open(&c)),
            RowAct::Remove => {
                crate::tunnels::stop_others(&c.address, &[]);
                crate::computers::forget(&c.address);
                self.computers_at = None;
                self.picked = None;
            }
            RowAct::ForgetPassword => {
                if let Err(e) = crate::vault::delete(&c.address) {
                    self.error = Some(t!("The password was not forgotten: {}", crate::lang::tr_msg(&e)));
                }
            }
            RowAct::Rdp => {
                let (said, ctx, address, label) = (self.rdp_said.clone(), ui.ctx().clone(), c.address.clone(), crate::lang::tr_msg(&c.label()).into_owned());
                self.lan.said = t!("Remote Desktop to {} opens\u{2026}", label);
                std::thread::spawn(move || {
                    let r = crate::tunnels::open_rdp(&address, c.port).map(|()| label.clone()).map_err(|e| (label, e));
                    *said.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                    ctx.request_repaint();
                });
            }
            RowAct::Wake => match crate::lan::wake(&c.mac) {
                Ok(()) => self.lan.said = t!("Wake-up sent to {}: it may take a minute to come up.", crate::lang::tr_msg(&c.label())),
                Err(e) => self.error = Some(t!("{} was not woken: {}", crate::lang::tr_msg(&c.label()), crate::lang::tr_msg(&e))),
            },
        }
    }

    /// The rows of `entries` in `range`, a hairline between them; what one asks for goes to `act`.
    fn rows(&mut self, ui: &mut egui::Ui, entries: &[Entry], range: std::ops::Range<usize>, picked: Option<usize>, act: &mut Option<(Entry, RowAct)>) {
        let line = ui.visuals().widgets.noninteractive.bg_stroke;
        let first = range.start;
        for i in range {
            let e = &entries[i];
            if i > first {
                ui.painter().hline(ui.max_rect().x_range().shrink(14.0), ui.cursor().top(), line);
            }
            let a = match e {
                Entry::Here => self.here_row(ui, picked == Some(i)),
                Entry::Computer(c) => self.computer_row(ui, c, picked == Some(i)),
                #[cfg(feature = "remote")]
                Entry::Team(d) => self.team_row(ui, d, picked == Some(i)),
                #[cfg(feature = "remote")]
                Entry::Book(book, b) => self.book_row(ui, book, b, picked == Some(i)),
            };
            if let Some(a) = a {
                if matches!(a, RowAct::Pick) {
                    self.picked = Some(i);
                }
                *act = Some((e.clone(), a));
            }
        }
    }

    /// The team's computers the person may reach: a heading with a way to ask again, then a row
    /// each, or why there is none; then the address books the team shares with them.
    #[cfg(feature = "remote")]
    fn team_part(&mut self, ui: &mut egui::Ui, team: &crate::gui::team::Listed, entries: &[Entry], range: std::ops::Range<usize>, picked: Option<usize>, act: &mut Option<(Entry, RowAct)>) {
        // The team's computers come first, then the books' entries, book by book.
        let books = range.start + entries[range.clone()].iter().take_while(|e| matches!(e, Entry::Team(_))).count();
        let searching = typed(&self.form.host) != Typed::Empty;
        if !searching || books > range.start {
            ui.add_space(kit::GAP);
            let count = books - range.start;
            ui.horizontal(|ui| {
                kit::heading(ui, &t!("Team computers  {}", count));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icon(ui, ic::ARROWS_CLOCKWISE, t!("Ask the team server again"), false).clicked() {
                        crate::gui::team::refresh(ui.ctx());
                    }
                });
            });
            kit::list(ui, |ui| {
                self.rows(ui, entries, range.start..books, picked, act);
                let note = match &team.problem {
                    Some(e) => t!("The team's computers could not be listed: {}", crate::lang::tr_msg(e)),
                    None if team.coming => t!("Asking the team server\u{2026}").to_string(),
                    None if count == 0 && team.devices.is_empty() => t!("The team lets you reach no computer yet.").to_string(),
                    None => String::new(),
                };
                if !note.is_empty() {
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 12)).show(ui, |ui| {
                        let colour = if team.problem.is_some() { bad() } else { ui.visuals().weak_text_color() };
                        ui.add(egui::Label::new(RichText::new(note).color(colour).size(12.5)).wrap());
                    });
                }
            });
        }
        self.book_parts(ui, team, entries, books..range.end, picked, act, searching);
    }

    /// The address books the team shares with the person, each under its name: its computers,
    /// or that it has none. Searching, only the books with a computer found are shown.
    #[cfg(feature = "remote")]
    #[allow(clippy::too_many_arguments)]
    fn book_parts(&mut self, ui: &mut egui::Ui, team: &crate::gui::team::Listed, entries: &[Entry], range: std::ops::Range<usize>, picked: Option<usize>, act: &mut Option<(Entry, RowAct)>, searching: bool) {
        let mut at = range.start;
        for b in &team.books {
            let end = at + entries[at..range.end].iter().take_while(|e| matches!(e, Entry::Book(id, _) if *id == b.id)).count();
            if searching && end == at {
                continue;
            }
            ui.add_space(kit::GAP);
            kit::heading(ui, &format!("{}  {}", b.name, end - at));
            if !b.description.is_empty() {
                ui.add(egui::Label::new(RichText::new(b.description.lines().next().unwrap_or("")).size(12.0).weak()).truncate()).on_hover_text(&b.description);
                ui.add_space(4.0);
            }
            kit::list(ui, |ui| {
                self.rows(ui, entries, at..end, picked, act);
                if end == at {
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 12)).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(t!("No computer is in this address book yet.")).weak().size(12.5)).wrap());
                    });
                }
            });
            at = end;
        }
        if let Some(e) = &team.books_problem {
            ui.add_space(kit::GAP);
            ui.add(egui::Label::new(RichText::new(t!("The team's shared address books could not be listed: {}", crate::lang::tr_msg(e))).color(bad()).size(12.5)).wrap());
        }
        // An entry opens as its address typed in the field would: handed on as a computer by it.
        let open = match act.as_ref() {
            Some((Entry::Book(_, b), RowAct::Open(_))) => book_target(&b.address).map(|(address, port, _)| Computer { address, port: port.parse().ok(), ..Default::default() }),
            _ => None,
        };
        if let (Some(c), Some((e, _))) = (open, act.as_mut()) {
            *e = Entry::Computer(c);
        }
    }

    /// One of the team's computers: online or not, its name, its ID and its group; under the
    /// mouse, its screen, its files, and a menu.
    #[cfg(feature = "remote")]
    fn team_row(&mut self, ui: &mut egui::Ui, d: &crate::team::client::Device, picked: bool) -> Option<RowAct> {
        let mut act = None;
        let key = format!("team:{}", d.id);
        let (r, mut row, lit) = self.row_frame(ui, picked, &key);
        if crate::gui::read_aloud(&r) {
            let name = if d.name.is_empty() { t!("ID {}", crate::computers::spaced(&d.id)) } else { d.name.clone() };
            crate::gui::named_as(&r, &name, egui::Role::ListItem, None);
        }
        let weak = row.visuals().weak_text_color();
        kit::mark(&mut row, ic::DESKTOP, if d.online { super::super::brand() } else { weak });
        // Online or not, on the mark's edge.
        let m = row.min_rect();
        let at = egui::pos2(m.right() - 5.0, m.center().y + 11.0);
        row.painter().circle_filled(at, 5.5, if row.visuals().dark_mode { row.visuals().faint_bg_color } else { egui::Color32::WHITE });
        row.painter().circle_filled(at, 4.0, if d.online { good() } else { weak });
        let open = |m: PaneMode| RowAct::Open(How::Team { id: d.id.clone(), name: d.name.clone(), mode: m });
        let files = d.rights & crate::grant::FILES != 0;
        let mut right = row.new_child(egui::UiBuilder::new().max_rect(row.max_rect()).layout(egui::Layout::right_to_left(egui::Align::Center)));
        right.spacing_mut().item_spacing.x = 2.0;
        if lit {
            let (dots, menu) = egui::containers::menu::MenuButton::from_button(tool_button(ic::DOTS, false)).ui(&mut right, |ui| {
                crate::gui::menu_look(ui);
                ui.set_min_width(220.0);
                if PaneMode::Screen.on() && ui.button(format!("{}  {}", ic::MONITOR, t!("Screen sharing"))).clicked() {
                    act = Some(open(PaneMode::Screen));
                }
                if PaneMode::Files.on() && files && ui.button(format!("{}  {}", ic::FOLDER, t!("Files"))).clicked() {
                    act = Some(open(PaneMode::Files));
                }
                if d.rights & crate::grant::TERMINAL != 0 && ui.button(format!("{}  {}", ic::TERMINAL, t!("Terminal"))).clicked() {
                    act = Some(open(PaneMode::Terminal));
                }
                if ui.button(format!("{}  {}", ic::COPY, t!("Copy ID"))).clicked() {
                    ui.ctx().copy_text(d.id.clone());
                }
            });
            crate::gui::named(&dots, t!("More"));
            self.menu_open(&key, menu.is_some());
            if PaneMode::Files.on() && files && icon(&mut right, ic::FOLDER, t!("Files"), false).clicked() {
                act = Some(open(PaneMode::Files));
            }
            if PaneMode::Screen.on() && icon(&mut right, ic::MONITOR, t!("Screen"), false).clicked() {
                act = Some(open(PaneMode::Screen));
            }
        }
        let room = (right.min_rect().left() - row.cursor().left() - 8.0).max(40.0);
        row.allocate_ui_with_layout(Vec2::new(room, ROW_H - 8.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add_space(ROW_TEXT_TOP);
            ui.spacing_mut().item_spacing.y = ROW_LINE_GAP;
            let id = t!("ID {}", crate::computers::spaced(&d.id));
            ui.add(egui::Label::new(RichText::new(if d.name.is_empty() { id.as_str() } else { d.name.as_str() }).strong()).truncate());
            let mut sub: Vec<String> = Vec::new();
            if !d.name.is_empty() {
                sub.push(id.clone());
            }
            if !d.group.is_empty() {
                sub.push(d.group.clone());
            }
            sub.push(if d.online { t!("online").into() } else { t!("offline").into() });
            if d.ask {
                sub.push(t!("asks the person there").into());
            }
            ui.add(egui::Label::new(RichText::new(sub.join("  \u{00b7}  ")).small().weak()).truncate());
        });
        if act.is_none() {
            if r.double_clicked() {
                act = Some(open(self.default_mode(true)));
            } else if r.clicked() {
                act = Some(RowAct::Pick);
            }
        }
        r.on_hover_text(t!("Double-click to open; a ticket from the team server lets you in, no password needed"));
        act
    }

    /// One computer of a shared address book, in the team's rows' look: its name, its ID or SSH
    /// address, its tags and the start of its note; under the mouse, what opens on it and a menu.
    #[cfg(feature = "remote")]
    fn book_row(&mut self, ui: &mut egui::Ui, book: &str, b: &crate::team::client::BookEntry, picked: bool) -> Option<RowAct> {
        let mut act = None;
        let key = format!("book:{book}:{}", b.id);
        let (r, mut row, lit) = self.row_frame(ui, picked, &key);
        crate::gui::named_as(&r, if b.name.is_empty() { &b.address } else { &b.name }, egui::Role::ListItem, None);
        let weak = row.visuals().weak_text_color();
        let target = book_target(&b.address);
        let by_id = target.as_ref().is_some_and(|t| t.2);
        kit::mark(&mut row, if by_id { ic::GLOBE } else { ic::HARD_DRIVES }, weak);
        let mut right = row.new_child(egui::UiBuilder::new().max_rect(row.max_rect()).layout(egui::Layout::right_to_left(egui::Align::Center)));
        right.spacing_mut().item_spacing.x = 2.0;
        if lit && target.is_some() {
            let (dots, menu) = egui::containers::menu::MenuButton::from_button(tool_button(ic::DOTS, false)).ui(&mut right, |ui| {
                crate::gui::menu_look(ui);
                ui.set_min_width(220.0);
                if PaneMode::Screen.on() && ui.button(format!("{}  {}", ic::MONITOR, t!("Screen sharing"))).clicked() {
                    act = Some(RowAct::Open(How::Screen));
                }
                if PaneMode::Files.on() && ui.button(format!("{}  {}", ic::FOLDER, t!("Files"))).clicked() {
                    act = Some(RowAct::Open(How::Files));
                }
                if !by_id && ui.button(format!("{}  {}", ic::TERMINAL, t!("Terminal"))).clicked() {
                    act = Some(RowAct::Open(How::Terminal));
                }
                if ui.button(format!("{}  {}", ic::COPY, t!("Copy address"))).clicked() {
                    ui.ctx().copy_text(b.address.clone());
                }
            });
            crate::gui::named(&dots, t!("More"));
            self.menu_open(&key, menu.is_some());
            if PaneMode::Files.on() && icon(&mut right, ic::FOLDER, t!("Files"), false).clicked() {
                act = Some(RowAct::Open(How::Files));
            }
            if PaneMode::Screen.on() && icon(&mut right, ic::MONITOR, t!("Screen"), false).clicked() {
                act = Some(RowAct::Open(How::Screen));
            }
            if !by_id && icon(&mut right, ic::TERMINAL, t!("Terminal"), false).clicked() {
                act = Some(RowAct::Open(How::Terminal));
            }
        }
        let room = (right.min_rect().left() - row.cursor().left() - 8.0).max(40.0);
        row.allocate_ui_with_layout(Vec2::new(room, ROW_H - 8.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add_space(ROW_TEXT_TOP);
            ui.spacing_mut().item_spacing.y = ROW_LINE_GAP;
            let shown = book_shown(&b.address, by_id);
            ui.add(egui::Label::new(RichText::new(if b.name.is_empty() { shown.as_str() } else { b.name.as_str() }).strong()).truncate());
            let mut sub: Vec<String> = Vec::new();
            if !b.name.is_empty() {
                sub.push(shown.clone());
            }
            if let Some(line) = b.note.lines().map(str::trim).find(|l| !l.is_empty()) {
                sub.push(line.to_string());
            }
            if sub.is_empty() {
                sub.push(if by_id { t!("by ID").into() } else { "SSH".into() });
            }
            // As tall as its text and tags, as the person's own computers' line.
            ui.spacing_mut().interact_size.y = 0.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for t in &b.tags {
                    tag_pill(ui, t);
                }
                if !b.tags.is_empty() {
                    ui.add_space(2.0);
                }
                ui.add(egui::Label::new(RichText::new(sub.join("  \u{00b7}  ")).small().weak()).truncate());
            });
        });
        if act.is_none() {
            if r.double_clicked() && target.is_some() {
                act = Some(RowAct::Open(how(self.default_mode(by_id))));
            } else if r.clicked() {
                act = Some(RowAct::Pick);
            }
        }
        let tip = t!("Double-click to open; the buttons open a terminal, the screen or the files");
        r.on_hover_text(if b.note.is_empty() { tip.to_string() } else { format!("{}\n\n{tip}", b.note) });
        act
    }

    /// Asks this network who is there, in the background.
    fn look_on_network(&mut self, ctx: &egui::Context) {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(crate::lan::refresh_known(std::time::Duration::from_millis(1500)));
            ctx.request_repaint();
        });
        self.lan = Lan { coming: Some(rx), ..Default::default() };
    }

    /// What answered on this network, each with a way to add it; or that nothing did.
    fn network_card(&mut self, ui: &mut egui::Ui) {
        if let Some(found) = self.lan.coming.as_ref().and_then(|rx| rx.try_recv().ok()) {
            (self.lan.coming, self.lan.found, self.lan.looked) = (None, found, true);
        }
        if self.lan.coming.is_none() && !self.lan.looked && self.lan.said.is_empty() {
            return;
        }
        let mut close = false;
        let mut add = None;
        kit::card(ui, |ui| {
            // What was said of something else (Remote Desktop, a wake-up) stands without the title.
            let titled = self.lan.coming.is_some() || self.lan.looked;
            let said = |ui: &mut egui::Ui| ui.add(egui::Label::new(RichText::new(&self.lan.said).color(super::super::brand())).wrap());
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    close = ui.add(egui::Button::new(RichText::new(ic::X).size(13.0)).frame_when_inactive(false)).tip(t!("Close")).clicked();
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        if titled {
                            ui.label(RichText::new(t!("On this network")).strong());
                        } else {
                            said(ui);
                        }
                    });
                });
            });
            if titled && !self.lan.said.is_empty() {
                said(ui);
            }
            if self.lan.coming.is_some() {
                kit::loading(ui, t!("Asking the computers nearby\u{2026}"));
                return;
            }
            if !self.lan.looked {
                return;
            }
            if self.lan.found.is_empty() {
                ui.add(egui::Label::new(RichText::new(t!("No computer answered. Those with remote access on, and finding allowed in its settings, answer here; a firewall may keep the question out.")).weak().size(12.5)).wrap());
                return;
            }
            for f in &self.lan.found {
                ui.horizontal(|ui| {
                    kit::mark(ui, ic::GLOBE, super::super::brand());
                    ui.vertical(|ui| {
                        ui.label(RichText::new(if f.name.is_empty() { t!("A computer") } else { &f.name }).strong());
                        ui.label(RichText::new(format!("{}  ·  {}", t!("ID {}", crate::computers::spaced(&f.id)), f.ip)).weak().size(12.0));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let known = self.computers.iter().any(|c| c.id() == Some(f.id.as_str()));
                        if known {
                            ui.label(RichText::new(t!("In the list")).weak().size(12.5));
                        } else if ui.add(kit::secondary(t!("Add"))).clicked() {
                            add = Some(f.clone());
                        }
                    });
                });
            }
        });
        ui.add_space(kit::GAP);
        if let Some(f) = add {
            crate::computers::update(&f.address(), |c| {
                c.name = f.name.clone();
                c.mac = f.mac.clone();
                c.direct = f.direct();
            });
            self.computers_at = None;
            self.lan.said = if f.name.is_empty() { t!("The computer was added: open it with its password.").to_string() } else { t!("{} was added: open it with its password.", f.name) };
        }
        if close {
            self.lan = Lan::default();
        }
    }

    /// Notes whose menu is open (`key`: a computer's address, empty for this computer).
    fn menu_open(&mut self, key: &str, open: bool) {
        if open {
            self.row_menu = Some(key.to_string());
        } else if self.row_menu.as_deref() == Some(key) {
            self.row_menu = None;
        }
    }

    /// A row: where it is drawn, its look when picked or under the mouse, and the
    /// space for its buttons on the right. Returns the row's response and its inner ui.
    fn row_frame(&mut self, ui: &mut egui::Ui, picked: bool, key: &str) -> (egui::Response, egui::Ui, bool) {
        let (rect, r) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), egui::Sense::click());
        // (The one picked, as a screen reader is told: one in the list.)
        if picked && crate::gui::read_aloud(&r) {
            r.ctx.accesskit_node_builder(r.id, |node| node.set_selected(true));
        }
        // Its menu open keeps its buttons there, the pointer gone over to the menu.
        let picked = picked || self.row_menu.as_deref() == Some(key);
        // Brought into view when the arrow keys reach it, not while the wheel scrolls past it.
        if picked && std::mem::take(&mut self.picked_moved) {
            r.scroll_to_me(None);
        }
        let lit = picked || r.hovered() || r.contains_pointer();
        if picked {
            ui.painter().rect_filled(rect, CornerRadius::same(theme::R_SM), selected_fill());
        } else if lit {
            ui.painter().rect_filled(rect, CornerRadius::same(theme::R_SM), ui.visuals().widgets.hovered.weak_bg_fill);
        }
        // Reached with the keyboard: seen where it is.
        if r.has_focus() {
            ui.painter().rect_stroke(rect.shrink(1.0), CornerRadius::same(theme::R_SM), ui.visuals().selection.stroke, egui::StrokeKind::Inside);
        }
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(8.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        row.style_mut().interaction.selectable_labels = false;
        (r, row, lit)
    }

    /// This computer as the first row: its terminals, its screen and its files.
    fn here_row(&mut self, ui: &mut egui::Ui, picked: bool) -> Option<RowAct> {
        let mut act = None;
        let (r, mut row, lit) = self.row_frame(ui, picked, "");
        crate::gui::named_as(&r, t!("This computer"), egui::Role::ListItem, None);
        kit::mark(&mut row, ic::HOUSE, super::super::brand());
        let mut right = row.new_child(egui::UiBuilder::new().max_rect(row.max_rect()).layout(egui::Layout::right_to_left(egui::Align::Center)));
        right.spacing_mut().item_spacing.x = 2.0;
        let profiles = crate::termwin::local_profiles();
        if lit {
            if profiles.len() > 1 || cfg!(feature = "test-desktop") {
                let (dots, open) = egui::containers::menu::MenuButton::from_button(tool_button(ic::DOTS, false)).ui(&mut right, |ui| {
                    crate::gui::menu_look(ui);
                    ui.set_min_width(200.0);
                    for p in &profiles {
                        if ui.button(format!("{}  {}", p.icon, crate::lang::tr_msg(&p.name))).clicked() {
                            act = Some(RowAct::Open(How::Local(p.clone())));
                        }
                    }
                    if cfg!(feature = "test-desktop") && ui.button(format!("{}  {}", ic::APP_WINDOW, t!("Test desktop"))).clicked() {
                        act = Some(RowAct::Open(How::TestDesktop));
                    }
                });
                crate::gui::named(&dots, t!("More"));
                self.menu_open("", open.is_some());
            }
            if PaneMode::Files.on() && icon(&mut right, ic::FOLDER, t!("This computer's files"), false).clicked() {
                act = Some(RowAct::Open(How::This(PaneMode::Files)));
            }
            if PaneMode::Screen.on() && icon(&mut right, ic::MONITOR, t!("This computer's screen"), false).clicked() {
                act = Some(RowAct::Open(How::This(PaneMode::Screen)));
            }
            if let Some(p) = profiles.first()
                && icon(&mut right, ic::TERMINAL, &t!("A terminal here ({})", crate::lang::tr_msg(&p.name)), false).clicked()
            {
                act = Some(RowAct::Open(How::Local(p.clone())));
            }
        }
        let room = (right.min_rect().left() - row.cursor().left() - 8.0).max(40.0);
        row.allocate_ui_with_layout(Vec2::new(room, ROW_H - 8.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add_space(ROW_TEXT_TOP);
            ui.spacing_mut().item_spacing.y = ROW_LINE_GAP;
            ui.add(egui::Label::new(RichText::new(t!("This computer")).strong()).truncate());
            ui.add(egui::Label::new(RichText::new(t!("Its own terminals, screen and files")).small().weak()).truncate());
        });
        if act.is_none() {
            if r.double_clicked() {
                act = self.default_open(&Entry::Here).map(|c| RowAct::Open(c.2));
            } else if r.clicked() {
                act = Some(RowAct::Pick);
            }
        }
        act
    }

    /// One computer: its mark, its name, how it is reached and when it was last opened; under
    /// the mouse, what can be opened on it, the star and a menu.
    fn computer_row(&mut self, ui: &mut egui::Ui, c: &Computer, picked: bool) -> Option<RowAct> {
        let mut act = None;
        let (r, mut row, lit) = self.row_frame(ui, picked, &c.address);
        if crate::gui::read_aloud(&r) {
            crate::gui::named_as(&r, &crate::lang::tr_msg(&c.label()), egui::Role::ListItem, None);
        }
        let by_id = c.id().is_some();
        let web = is_web(c);
        let weak = row.visuals().weak_text_color();
        // A computer by ID: whether its relay sees it now (looked up in the background).
        #[cfg(feature = "remote")]
        let online = if by_id { online_now(ui.ctx(), &c.address) } else { None };
        #[cfg(not(feature = "remote"))]
        let online: Option<bool> = None;
        kit::mark(&mut row, if web { ic::APP_WINDOW } else if by_id { ic::GLOBE } else { ic::HARD_DRIVES }, if online == Some(true) { super::super::brand() } else { weak });
        if let Some(on) = online {
            let m = row.min_rect();
            let at = egui::pos2(m.right() - 5.0, m.center().y + 11.0);
            row.painter().circle_filled(at, 5.5, if row.visuals().dark_mode { row.visuals().faint_bg_color } else { egui::Color32::WHITE });
            row.painter().circle_filled(at, 4.0, if on { good() } else { weak });
        }
        let mut right = row.new_child(egui::UiBuilder::new().max_rect(row.max_rect()).layout(egui::Layout::right_to_left(egui::Align::Center)));
        right.spacing_mut().item_spacing.x = 2.0;
        // (Always there: a finger or a pen never hovers.)
        {
            let (dots, open) = egui::containers::menu::MenuButton::from_button(tool_button(ic::DOTS, false)).ui(&mut right, |ui| {
                crate::gui::menu_look(ui);
                ui.set_min_width(220.0);
                if ui.button(format!("{}  {}", ic::PENCIL, t!("Edit\u{2026}"))).clicked() {
                    act = Some(RowAct::Edit);
                }
                if !by_id && !web && ui.button(format!("{}  {}", ic::ARROW_SQUARE_OUT, t!("System terminal"))).clicked() {
                    act = Some(RowAct::Open(How::System));
                }
                if ui.button(format!("{}  {}", ic::COPY, t!("Copy address"))).clicked() {
                    ui.ctx().copy_text(c.id().map_or_else(|| c.address.clone(), str::to_string));
                }
                if by_id {
                    for m in [PaneMode::Screen, PaneMode::Files].into_iter().filter(|m| m.on()) {
                        let what = if m == PaneMode::Screen { t!("Ask for its screen sharing") } else { t!("Ask for its files") };
                        if ui.button(format!("{}  {}", ic::USER, what)).on_hover_text(crate::lang::tr(ASK_TIP)).clicked() {
                            act = Some(RowAct::Open(How::Ask(m)));
                        }
                    }
                }
                if crate::vault::has(&c.address) && ui.button(format!("{}  {}", ic::LOCK_KEY, t!("Forget the saved password"))).clicked() {
                    act = Some(RowAct::ForgetPassword);
                }
                if !web
                    && ui
                        .button(format!("{}  {}", ic::MONITOR, t!("Remote Desktop (RDP)")))
                        .on_hover_text(t!("Windows' own Remote Desktop there, through a tunnel from this computer, in this computer's RDP client"))
                        .clicked()
                {
                    act = Some(RowAct::Rdp);
                }
                if !c.mac.is_empty() && ui.button(format!("{}  {}", ic::LIGHTNING, t!("Wake it up"))).on_hover_text(t!("Wake-on-LAN to {}, on this network", c.mac)).clicked() {
                    act = Some(RowAct::Wake);
                }
                if !c.in_ssh_config && ui.button(format!("{}  {}", ic::TRASH, t!("Remove from the list"))).clicked() {
                    act = Some(RowAct::Remove);
                }
            });
            crate::gui::named(&dots, t!("More"));
            self.menu_open(&c.address, open.is_some());
        }
        if lit || c.favorite {
            let mut star = RichText::new(ic::STAR).size(16.0);
            star = if c.favorite { star.family(filled()).color(warn()) } else { star.color(right.visuals().weak_text_color()) };
            let tip = if c.favorite { t!("Remove from favorites") } else { t!("Add to favorites") };
            if right.add(egui::Button::new(star).frame_when_inactive(false).min_size(Vec2::splat(28.0))).tip(tip).clicked() {
                act = Some(RowAct::Star(!c.favorite));
            }
        }
        if lit && web {
            if icon(&mut right, ic::APP_WINDOW, t!("Open in a pane"), false).clicked() {
                act = Some(RowAct::Open(How::Web(c.address.clone(), String::new())));
            }
        } else if lit {
            if PaneMode::Files.on() && icon(&mut right, ic::FOLDER, t!("Files"), false).clicked() {
                act = Some(RowAct::Open(How::Files));
            }
            if PaneMode::Screen.on() && icon(&mut right, ic::MONITOR, t!("Screen"), false).clicked() {
                act = Some(RowAct::Open(How::Screen));
            }
            if !by_id && icon(&mut right, ic::TERMINAL, t!("Terminal"), false).clicked() {
                act = Some(RowAct::Open(How::Terminal));
            }
        }
        let room = (right.min_rect().left() - row.cursor().left() - 8.0).max(40.0);
        row.allocate_ui_with_layout(Vec2::new(room, ROW_H - 8.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add_space(ROW_TEXT_TOP);
            ui.spacing_mut().item_spacing.y = ROW_LINE_GAP;
            ui.add(egui::Label::new(RichText::new(crate::lang::tr_msg(&c.label())).strong()).truncate());
            let mut sub: Vec<String> = Vec::new();
            if !c.name.is_empty() {
                sub.push(c.id().map_or_else(|| c.address.clone(), |id| t!("ID {}", crate::computers::spaced(id))));
            }
            sub.push(match (by_id, c.port) {
                _ if web => t!("Web app, {}", super::web_label(&c.address)),
                (true, _) if !c.name.is_empty() => String::new(),
                (true, _) => t!("by ID").into(),
                (false, Some(p)) => t!("SSH, port {}", p),
                (false, None) if c.in_ssh_config => "SSH, ~/.ssh/config".into(),
                (false, None) => "SSH".into(),
            });
            sub.push(if c.last_used > 0 { crate::lang::tr_msg(&crate::hosts::ago(c.last_used)).into_owned() } else { t!("never opened").into() });
            sub.retain(|s| !s.is_empty());
            let open = crate::tunnels::open_count(&c.address, &c.tunnels);
            if open > 0 {
                sub.push(if open == 1 { t!("{} tunnel open", open) } else { t!("{} tunnels open", open) });
            }
            // As tall as its text and tags, not as a button: the line keeps the room under it
            // that This computer's has.
            ui.spacing_mut().interact_size.y = 0.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for t in &c.tags {
                    tag_pill(ui, t);
                }
                if !c.tags.is_empty() {
                    ui.add_space(2.0);
                }
                ui.add(egui::Label::new(RichText::new(sub.join("  \u{00b7}  ")).small().weak()).truncate());
            });
        });
        if act.is_none() {
            if r.double_clicked() {
                act = Some(RowAct::Open(how(self.default_mode(by_id))));
            } else if r.clicked() {
                act = Some(RowAct::Pick);
            }
        }
        r.on_hover_text(t!("Double-click to open; the buttons open a terminal, the screen or the files"));
        act
    }
}

/// What an entry of a shared address book opens, as its address typed in the field would: an ID
/// through the relay it names (else as typed IDs go), or an SSH address with its port; and
/// whether it is by ID.
#[cfg(feature = "remote")]
fn book_target(address: &str) -> Option<(String, String, bool)> {
    let a = address.trim();
    if let Some((id, relay)) = a.split_once('@') {
        let digits: String = id.chars().filter(|c| !c.is_whitespace()).collect();
        if crate::access::valid_id(&digits) && !relay.trim().is_empty() {
            return Some((crate::computers::canonical(&format!("sshremote://{digits}@{}", relay.trim())), String::new(), true));
        }
    }
    match typed(a) {
        Typed::Id { address, .. } => Some((address, String::new(), true)),
        Typed::Ssh { host, port } => Some((host, port, false)),
        _ => None,
    }
}

/// An entry's address as the list shows it: an ID by its digits in threes, with the relay it
/// names; an SSH address as it is.
#[cfg(feature = "remote")]
fn book_shown(address: &str, by_id: bool) -> String {
    if !by_id {
        return address.trim().to_string();
    }
    let (id, relay) = address.split_once('@').map_or((address, ""), |(i, r)| (i, r.trim()));
    let id = t!("ID {}", crate::computers::spaced(&id.chars().filter(|c| !c.is_whitespace()).collect::<String>()));
    if relay.is_empty() { id } else { format!("{id}  \u{00b7}  {relay}") }
}

/// What asking to come in does, where it is offered beside a saved password.
const ASK_TIP: &str = n!("No password is given, saved or not: the person at that computer is asked to let you in, and both screens show a code to compare. Reconnecting and opening more from it ask again.");

fn how(m: PaneMode) -> How {
    match m {
        PaneMode::Terminal => How::Terminal,
        PaneMode::Screen => How::Screen,
        PaneMode::Files => How::Files,
    }
}

/// Whether the relays see the computers kept by ID: looked up every 30 s in the background, at
/// most 50 of them (the relay answers 600 a minute from one address).
#[cfg(feature = "remote")]
static ONLINE: std::sync::Mutex<Option<std::collections::HashMap<String, bool>>> = std::sync::Mutex::new(None);

/// What is known of `address` (a computer by ID) now; the lookups start with the first ask.
#[cfg(feature = "remote")]
fn online_now(ctx: &egui::Context, address: &str) -> Option<bool> {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let ctx = ctx.clone();
    STARTED.call_once(move || {
        std::thread::spawn(move || {
            loop {
                let ids: Vec<(String, crate::net::Address)> =
                    crate::computers::all().into_iter().filter_map(|c| Some((c.address.clone(), crate::net::Address::parse(&c.address)?))).take(50).collect();
                let mut seen = std::collections::HashMap::new();
                for (address, a) in ids {
                    if let Ok(on) = crate::relaylink::online(&a.id, &a.relay) {
                        seen.insert(address, on);
                    }
                }
                let changed = {
                    let mut o = ONLINE.lock().unwrap_or_else(|e| e.into_inner());
                    let changed = o.as_ref() != Some(&seen);
                    *o = Some(seen);
                    changed
                };
                if changed {
                    ctx.request_repaint();
                }
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
        });
    });
    ONLINE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|o| o.get(address).copied())
}

#[cfg(test)]
mod tests {
    use super::{Typed, typed};

    #[test]
    fn the_address_field_tells_ssh_from_ids_and_words() {
        let ssh = |h: &str, p: &str| Typed::Ssh { host: h.into(), port: p.into() };
        assert_eq!(typed(""), Typed::Empty);
        assert_eq!(typed("web1"), ssh("web1", ""));
        assert_eq!(typed(" dev@10.0.0.5:2222 "), ssh("dev@10.0.0.5", "2222"));
        assert_eq!(typed("dev@[fe80::1]:22"), ssh("dev@fe80::1", "22"));
        assert_eq!(typed("2001:db8::7"), ssh("2001:db8::7", ""));
        assert!(matches!(typed("123 456 789"), Typed::Id { ref id, .. } if id == "123456789"));
        assert!(matches!(typed("sshremote://123456789@relay.example"), Typed::Id { ref address, .. } if address == "sshremote://123456789@relay.example"));
        assert_eq!(typed("my office pc"), Typed::Words);
        assert_eq!(typed("-oProxyCommand=x"), Typed::Words);
    }

    #[cfg(feature = "remote")]
    #[test]
    fn a_shared_book_entry_opens_as_its_address_typed() {
        let id = super::book_target("123 456 789").unwrap();
        assert!(id.0.starts_with("sshremote://123456789@") && id.1.is_empty() && id.2, "{id:?}");
        assert_eq!(super::book_target(" 123456789@relay.example.com:21116 "), Some(("sshremote://123456789@relay.example.com:21116".to_string(), String::new(), true)));
        assert_eq!(super::book_target("ops@gpu1.lab:2222"), Some(("ops@gpu1.lab".to_string(), "2222".to_string(), false)));
        assert_eq!(super::book_target("web1"), Some(("web1".to_string(), String::new(), false)));
        assert_eq!(super::book_target("-oProxyCommand=x"), None);
    }
}
