//! Keys, the pointer and pasted text, sent to the remote host.

use super::*;

/// Ctrl as the command key and the command key as Ctrl.
fn swapped(keysym: u32) -> u32 {
    match keysym {
        CONTROL_L => SUPER_L,
        xk::CONTROL_R => xk::SUPER_R,
        SUPER_L => CONTROL_L,
        xk::SUPER_R => xk::CONTROL_R,
        k => k,
    }
}

// Combine adjacent motion only, so a click or key sees the pointer where it was at that instant.
fn pending_motion(delta: &mut Vec2, next: Option<&Event>) -> Option<ToAgent> {
    if matches!(next, Some(Event::MouseMoved(_) | Event::PointerMoved(_))) {
        return None;
    }
    let (dx, dy) = (delta.x as i16, delta.y as i16);
    if dx == 0 && dy == 0 {
        return None;
    }
    *delta -= Vec2::new(dx as f32, dy as f32);
    Some(ToAgent::PointerBy { dx, dy })
}

impl Remote {
    /// Moves a picture larger than the window when the pointer rests near an edge.
    pub(in crate::gui) fn edge_pan(&mut self, ctx: &egui::Context, area: Rect) {
        if !matches!(self.fit, Fit::Fixed(_)) {
            return;
        }
        let Some(p) = ctx.pointer_hover_pos().filter(|p| area.contains(*p)) else { return };
        const EDGE: f32 = 28.0;
        let dt = ctx.input(|i| i.stable_dt).min(0.05);
        let mut d = Vec2::ZERO;
        if p.x < area.min.x + EDGE {
            d.x = -1.0;
        } else if p.x > area.max.x - EDGE {
            d.x = 1.0;
        }
        if p.y < area.min.y + EDGE {
            d.y = -1.0;
        } else if p.y > area.max.y - EDGE {
            d.y = 1.0;
        }
        if d != Vec2::ZERO {
            self.pan += d * 900.0 * dt;
            ctx.request_repaint();
        }
    }

    pub(in crate::gui) fn remote_point(&self, rect: Rect, pos: Pos2) -> Option<(u16, u16)> {
        if !rect.contains(pos) || self.fb.w == 0 {
            return None;
        }
        let x = ((pos.x - rect.min.x) / rect.width() * self.fb.w as f32) as usize;
        let y = ((pos.y - rect.min.y) / rect.height() * self.fb.h as f32) as usize;
        Some((x.min(self.fb.w - 1) as u16, y.min(self.fb.h - 1) as u16))
    }

    pub(in crate::gui) fn key(&mut self, keysym: u32, down: bool) -> Result<(), String> {
        let keysym = if self.swap_cmd { swapped(keysym) } else { keysym };
        if down {
            self.held.insert(keysym);
        } else if !self.held.remove(&keysym) {
            return Ok(());
        }
        self.send(ToAgent::KeyState { keysym, down })
    }

    /// Taps a key, for the Copy/Cut/Paste shortcuts the window system turns into events.
    pub(in crate::gui) fn tap(&mut self, keysym: u32) -> Result<(), String> {
        self.key(keysym, true)?;
        self.key(keysym, false)
    }

    pub(in crate::gui) fn sync_mods(&mut self, m: Modifiers) -> Result<(), String> {
        // (⌘ on a Mac here; the Win key elsewhere comes as a key of its own.)
        let pairs = [
            (self.mods.shift, m.shift, SHIFT_L),
            (self.mods.ctrl, m.ctrl, CONTROL_L),
            (self.mods.alt, m.alt, ALT_L),
            (self.mods.mac_cmd, m.mac_cmd, SUPER_L),
        ];
        for (was, now, sym) in pairs {
            if was != now {
                self.key(sym, now)?;
            }
        }
        self.mods = m;
        Ok(())
    }

    /// Releases everything held, as when the window loses focus mid-shortcut.
    pub(in crate::gui) fn release_all(&mut self) -> Result<(), String> {
        for k in std::mem::take(&mut self.held) {
            self.send(ToAgent::KeyState { keysym: k, down: false })?;
        }
        self.let_go_buttons()?;
        self.mods = Modifiers::NONE;
        Ok(())
    }

    /// Lets go there of the mouse buttons pressed there (their going up may not come here).
    fn let_go_buttons(&mut self) -> Result<(), String> {
        for button in 0..16 {
            if self.buttons & 1 << button != 0 {
                self.send(ToAgent::Button { button, pressed: false })?;
            }
        }
        Ok(())
    }

    /// While its keys go to the host, the picture holds egui's keyboard focus with Tab, the
    /// arrows and Esc locked to it: with nothing focused egui gives Tab to the toolbar's first
    /// button, and every key after it would stay here. A click on the picture takes the focus
    /// back from a field that had it.
    pub(in crate::gui) fn hold_keys(&mut self, ui: &egui::Ui, area: Rect, keys: bool) {
        let id = self.keys_id;
        let ctx = ui.ctx();
        // A dialog over the window (a modal) or a menu keeps the focus for its own fields.
        let keys = keys && !ctx.any_popup_open() && ctx.memory(|m| m.allows_interaction(ui.layer_id()));
        if !keys {
            ctx.memory_mut(|m| m.surrender_focus(id));
            return;
        }
        ui.interact(area, id, egui::Sense::focusable_noninteractive());
        let pressed_here = ctx.input(|i| i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten()).is_some_and(|p| {
            area.contains(p) && ctx.layer_id_at(p).is_none_or(|l| l.order == egui::Order::Background)
        });
        let lock = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ctx.memory_mut(|m| {
            if m.focused().is_none() || pressed_here {
                m.request_focus(id);
            }
            m.set_focus_lock_filter(id, lock);
        });
    }

    /// A widget of this window other than the picture has the keyboard (a field being typed in).
    pub(in crate::gui) fn keys_elsewhere(&self, ctx: &egui::Context) -> bool {
        ctx.memory(|m| m.focused().is_some_and(|f| f != self.keys_id))
    }

    pub(in crate::gui) fn input(&mut self, ctx: &egui::Context, shown: Option<Rect>, ui_rects: &[Rect]) -> Result<(), String> {
        let (events, focused) = ctx.input(|i| (i.events.clone(), i.focused));
        if !focused {
            self.games.held = false;
            return self.release_all();
        }
        // Pointer events over any of this window's own controls (toolbar, menus, panels) stay here.
        let over_toolbar = |p: Pos2| {
            ui_rects.iter().any(|t| t.contains(p))
                || ctx.layer_id_at(p).is_some_and(|l| l.order != egui::Order::Background)
        };
        // Keys go to the remote unless a toolbar widget (a slider, a menu) or the terminal panel has them.
        let term_keys = self.term.split && self.term.focus && self.term.window.is_some() && !self.term.detached;
        let local = self.keys_elsewhere(ctx) || ctx.any_popup_open() || term_keys;
        if let Some(rect) = shown.filter(|_| !local) {
            // Composed text (Korean, Japanese, Chinese input methods) arrives as IME commits.
            ctx.output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Terminal,
                    rect,
                    cursor_rect: Rect::from_min_size(rect.min, Vec2::new(1.0, 16.0)),
                    should_interrupt_composition: false,
                })
            });
        }
        for e in events {
            if self.games.grab_set && let Some(m) = pending_motion(&mut self.games.moved_by, Some(&e)) {
                self.send(m)?;
            }
            if self.picking.by_click && matches!(e, Event::Key { key: Key::Escape, .. }) {
                if matches!(e, Event::Key { pressed: true, .. }) {
                    self.picking.by_click = false;
                    self.notify(t!("Choosing a window cancelled"));
                }
                continue;
            }
            // The mouse for games: its movement goes as it is, never where the pointer is here;
            // Ctrl+Alt lets it go, and a click on the picture holds it again.
            if self.games.on && !local {
                if matches!(e, Event::Key { pressed: true, .. } | Event::PointerButton { pressed: true, .. } | Event::MouseWheel { .. }) {
                    self.games.let_go_armed = false;
                }
                match &e {
                    Event::MouseMoved(d) if self.games.grab_set => {
                        self.games.moved_by += *d;
                        continue;
                    }
                    Event::PointerMoved(_) if self.games.grab_set => continue,
                    // Ctrl+Alt pressed and let go with nothing between lets go of the mouse; with a
                    // key between (Ctrl+Alt+Delete, a game's own) the keys are the host's.
                    Event::ModifiersChanged(m) if self.games.held => {
                        if m.ctrl && m.alt {
                            self.games.let_go_armed = true;
                        } else if std::mem::take(&mut self.games.let_go_armed) {
                            self.games.held = false;
                            self.notify(t!("The mouse is yours again: click the picture to hold it for the game"));
                        }
                    }
                    Event::PointerButton { pos, button, pressed: true, .. } if !self.games.held && shown.is_some_and(|r| r.contains(*pos)) && !over_toolbar(*pos) => {
                        self.games.held = true;
                        self.games.hold_click = Some(*button);
                        self.notify(t!("The mouse is held for the game: Ctrl+Alt lets it go"));
                        continue;
                    }
                    Event::PointerButton { button, pressed: false, .. } if self.games.hold_click == Some(*button) => {
                        self.games.hold_click = None;
                        continue;
                    }
                    Event::PointerButton { pos: _, button, pressed, modifiers } if self.games.grab_set => {
                        self.sync_mods(*modifiers)?;
                        self.send(ToAgent::Button { button: self.host_button(*button), pressed: *pressed })?;
                        continue;
                    }
                    _ => {}
                }
            }
            match e {
                // Full screen here, and the host's screen by its number: the host does not see these.
                Event::Key { key: Key::Enter, modifiers, .. } if modifiers.ctrl && modifiers.alt => {}
                Event::Key { key, physical_key, modifiers, .. } if super::screen_key(physical_key.unwrap_or(key), modifiers).is_some() => {}
                // Files alone on the clipboard make no paste event, only the V let go after it.
                Event::Key { key: Key::V, pressed: false, modifiers, .. } if !local && modifiers.command && !std::mem::take(&mut self.paste_seen) => {
                    let files = if self.share_clipboard { crate::clip::files_here() } else { Vec::new() };
                    // A picture alone (a screenshot): onto the host's clipboard, then pasted there;
                    // not one that was here before something was copied there (that is newer).
                    let picture = if self.share_clipboard && files.is_empty() && !self.view_only { crate::clip::image_png() } else { None };
                    let stale = *self.stale_picture.lock().unwrap_or_else(|e| e.into_inner());
                    let picture = picture.filter(|(mark, _)| Some(*mark) != stale);
                    if let Some((mark, png)) = picture {
                        if png.len() > crate::clip::IMAGE_MAX {
                            // Too large to go as a picture: as a file, as files are pasted.
                            if let Some(path) = crate::clip::image_here() {
                                self.paste_files(vec![path])?;
                            }
                        } else {
                            self.send(ToAgent::ClipImage(png))?;
                            self.tap('v' as u32)?;
                        }
                        // Sent: that clipboard holds it now.
                        *self.stale_picture.lock().unwrap_or_else(|e| e.into_inner()) = Some(mark);
                    } else if files.is_empty() {
                        self.key('v' as u32, false)?;
                    } else {
                        self.paste_files(files)?;
                    }
                }
                Event::Key { key, physical_key, pressed, modifiers, .. } if !local => {
                    // A computer gets the keys where they are (its own layout makes the
                    // characters); a web page, or a computer typed to as this keyboard labels
                    // its keys, gets the characters this keyboard makes, as text, and with Ctrl,
                    // Alt or the command key a key as it is labelled here.
                    let command = modifiers.ctrl || modifiers.alt || modifiers.command || modifiers.mac_cmd;
                    // A character typed as text there takes Shift only if it needs it there.
                    let text = self.labelled && !command && keysym(key).is_some_and(|s| (0x20..0x7f).contains(&s));
                    self.sync_mods(if text { Modifiers { shift: false, ..modifiers } } else { modifiers })?;
                    let key = if self.web || self.labelled {
                        if !command && keysym(key).is_some_and(|s| (0x20..0x7f).contains(&s)) {
                            continue;
                        }
                        key
                    } else {
                        physical_key.unwrap_or(key)
                    };
                    let Some(sym) = keysym(key) else { continue };
                    if pressed && std::mem::take(&mut self.win_next) {
                        // (Cmd+Space on a Mac is Spotlight's.)
                        let (sym, mods) = if sym == ' ' as u32 && self.sess.backend != "mac" { (SUPER_L, 0) } else { (sym, MOD_SUPER) };
                        self.send(ToAgent::Key { keysym: sym, mods })?;
                        continue;
                    }
                    self.key(sym, pressed)?;
                }
                Event::ModifiersChanged(m) if !local => self.sync_mods(m)?,
                // Shift+Insert's paste is over with the key (no V to let go of).
                Event::Key { key: Key::Insert, pressed: false, .. } => self.paste_seen = false,
                // Clipboard keys reach here as copy, cut and paste: the host gets the keys pressed,
                // Ctrl+C, X and V, or Ctrl+Insert, Shift+Delete and Shift+Insert (with the
                // modifiers already held there), never a bare letter.
                Event::Copy if !local => self.tap(if crate::sys::insert_held() { xk::INSERT } else { 'c' as u32 })?,
                Event::Cut if !local => self.tap(if self.mods.shift && !self.mods.ctrl { xk::DELETE } else { 'x' as u32 })?,
                Event::Paste(text) if !local => {
                    self.paste_seen = true;
                    // Files copied in a file manager here are sent over and pasted there as files.
                    let files = if self.share_clipboard { crate::clip::files_here() } else { Vec::new() };
                    if !files.is_empty() {
                        self.paste_files(files)?;
                        continue;
                    }
                    // What was copied here a moment ago may not have gone over yet (the clipboard
                    // is looked at twice a second): it goes first, then the keys that paste it.
                    if self.share_clipboard && !text.is_empty() {
                        self.send(ToAgent::Clipboard(text))?;
                    }
                    self.tap(if self.mods.shift && !self.mods.ctrl { xk::INSERT } else { 'v' as u32 })?
                }
                Event::Text(text) if !local && (self.web || self.labelled) => {
                    for c in text.chars() {
                        let keysym = if self.web { xk::unicode(c as u32) } else { xk::of_char(c) };
                        self.send(ToAgent::Key { keysym, mods: 0 })?;
                    }
                }
                Event::Ime(egui::ImeEvent::Commit(text)) if !local => {
                    for c in text.chars() {
                        let sym = xk::of_char(c);
                        self.send(ToAgent::Key { keysym: sym, mods: 0 })?;
                    }
                }
                Event::PointerMoved(pos) if !over_toolbar(pos) => {
                    if let Some(p) = shown.and_then(|r| self.remote_point(r, pos))
                        && p != self.pointer
                    {
                        self.pointer = p;
                        // The host does not echo a move back: its pointer is where it was sent.
                        self.host_pointer = Some((p.0 as i16, p.1 as i16));
                        self.send(ToAgent::Pointer { x: p.0, y: p.1 })?;
                    }
                }
                Event::PointerButton { pos, button, pressed, modifiers } => {
                    if pressed && (over_toolbar(pos) || local || super::chrome::on_edge(ctx, pos)) {
                        continue;
                    }
                    // Shift+click, Ctrl+click: the modifiers held here are held there for the click.
                    if !local {
                        self.sync_mods(modifiers)?;
                    }
                    let p = shown.and_then(|r| self.remote_point(r, pos));
                    let b = self.host_button(button);
                    // Let go of off the picture (beside it, over the toolbar or a panel): there too.
                    if p.is_none() && (pressed || b >= 16 || self.buttons & 1 << b == 0) {
                        continue;
                    }
                    if let Some(p) = p
                        && p != self.pointer
                    {
                        self.pointer = p;
                        self.host_pointer = Some((p.0 as i16, p.1 as i16));
                        self.send(ToAgent::Pointer { x: p.0, y: p.1 })?;
                    }
                    self.send(ToAgent::Button { button: b, pressed })?;
                    if self.picking.by_click && b == 1 && pressed {
                        self.picking.pressed = true;
                    }
                    if self.picking.by_click && self.picking.pressed && b == 1 && !pressed {
                        self.picking.pressed = false;
                        // Once the window has come to the front, it becomes what is shared.
                        self.picking.by_click = false;
                        self.picking.at = Some(Instant::now() + Duration::from_millis(400));
                    }
                }
                Event::MouseWheel { unit, delta, modifiers, .. } => {
                    let Some(pos) = ctx.pointer_hover_pos() else { continue };
                    if over_toolbar(pos) || !shown.is_some_and(|r| r.contains(pos)) {
                        continue;
                    }
                    // Ctrl+wheel zooms there, Shift+wheel scrolls sideways there.
                    if !local {
                        self.sync_mods(modifiers)?;
                    }
                    let lines = match unit {
                        egui::MouseWheelUnit::Point => delta / 40.0,
                        egui::MouseWheelUnit::Line => delta,
                        egui::MouseWheelUnit::Page => delta * 10.0,
                    };
                    // Whole steps go now, the rest adds up with what comes next (the other way
                    // round when the wheel is set to turn the other way there).
                    self.wheel -= if self.reverse_wheel { -lines } else { lines };
                    let (sy, sx) = (self.wheel.y.trunc() as i32, self.wheel.x.trunc() as i32);
                    self.wheel -= Vec2::new(sx as f32, sy as f32);
                    if sy != 0 {
                        self.send(ToAgent::Scroll { steps: sy.clamp(-10, 10) as i8 })?;
                    }
                    if sx != 0 {
                        self.send(ToAgent::HScroll { steps: sx.clamp(-10, 10) as i8 })?;
                    }
                }
                _ => {}
            }
        }
        if let Some(m) = pending_motion(&mut self.games.moved_by, None) {
            self.send(m)?;
        }
        Ok(())
    }

    /// Whether the pointer is held for the game this frame (`shown`: the picture, when its keys
    /// go to the host): hidden, where only its movement counts, and put back in the middle where
    /// the window cannot lock it in place. Not while a menu, or a field of this window, is in use.
    /// The window itself holds it (`pointer_grab`), for the pane in front only, so a pane that
    /// goes (its connection lost, closed, another tab shown) lets it go with it.
    pub(in crate::gui) fn hold_pointer(&mut self, ctx: &egui::Context, shown: Option<Rect>) -> Result<(), String> {
        let hold = self.games.on && self.games.held && shown.is_some() && !ctx.any_popup_open() && !self.keys_elsewhere(ctx);
        if !hold {
            self.games.held &= self.games.on;
            self.games.moved_by = Vec2::ZERO;
        }
        self.games.grab_set = hold;
        if let Some(r) = shown.filter(|_| hold) {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            // Kept from the window's edges, where it would stop.
            if !pointer_locks() && ctx.input(|i| i.pointer.latest_pos()).is_none_or(|p| (p - r.center()).length() > r.size().min_elem() / 4.0) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CursorPosition(r.center()));
            }
        }
        Ok(())
    }

    /// The pointer is held for the game.
    pub(in crate::gui) fn holds_pointer(&self) -> bool {
        self.games.grab_set
    }

    /// The mouse for games on and holding, as a click on the picture would leave it.
    #[cfg(test)]
    pub(in crate::gui) fn hold_for_game(&mut self) {
        (self.games.on, self.games.held) = (true, true);
    }

    /// Text pasted into the host from an extension or the command palette: a screen gets it on
    /// its clipboard and then Ctrl+V; a terminal types it.
    pub(in crate::gui) fn paste_text(&mut self, ctx: &egui::Context, text: String) -> Result<(), String> {
        use super::workspace::PaneMode;
        match self.mode() {
            PaneMode::Screen if !self.view_only => {
                self.send(ToAgent::Clipboard(text))?;
                self.release_all()?;
                self.send(ToAgent::Key { keysym: 'v' as u32, mods: crate::proto::MOD_CTRL })
            }
            PaneMode::Screen => {
                self.notify(t!("View only: nothing was pasted"));
                Ok(())
            }
            // The terminal takes it as a paste from the keyboard would.
            PaneMode::Terminal => {
                ctx.input_mut(|i| i.events.push(egui::Event::Paste(text)));
                Ok(())
            }
            PaneMode::Files => {
                self.notify(t!("Nothing to paste into here"));
                Ok(())
            }
        }
    }
}

impl Remote {
    /// Types `text` there, as its keyboard would (a password at its sign-in or lock screen), then
    /// Enter when `enter`.
    pub(in crate::gui) fn type_text(&mut self, text: &str, enter: bool) -> Result<(), String> {
        self.release_all()?;
        for c in text.chars() {
            self.send(ToAgent::Key { keysym: xk::of_char(c), mods: 0 })?;
        }
        if enter {
            self.send(ToAgent::Key { keysym: xk::RETURN, mods: 0 })?;
        }
        Ok(())
    }

    /// The host's number for a button pressed here: left and right traded when set so (a
    /// left-handed mouse here, or one set so there).
    fn host_button(&self, b: egui::PointerButton) -> u8 {
        match button_number(b) {
            1 if self.swap_buttons => 3,
            3 if self.swap_buttons => 1,
            n => n,
        }
    }
}

/// The host's number for a mouse button.
fn button_number(b: egui::PointerButton) -> u8 {
    match b {
        egui::PointerButton::Primary => 1,
        egui::PointerButton::Middle => 2,
        egui::PointerButton::Secondary => 3,
        egui::PointerButton::Extra1 => 8,
        egui::PointerButton::Extra2 => 9,
    }
}

/// Whether the window can lock the pointer in place (Wayland); elsewhere it is kept inside it.
fn pointer_locks() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var("WINIT_UNIX_BACKEND").ok().is_none_or(|b| b != "x11")
}

/// The window's hold on the pointer for a game, or none.
pub(in crate::gui) fn pointer_grab(ctx: &egui::Context, hold: bool) {
    let grab = match (hold, pointer_locks()) {
        (false, _) => egui::CursorGrab::None,
        (true, true) => egui::CursorGrab::Locked,
        (true, false) => egui::CursorGrab::Confined,
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(grab));
    ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(!hold));
}

#[test]
fn relative_motion_precedes_button_edges() {
    let mut delta = Vec2::new(4.5, -2.25);
    let button = |pressed| Event::PointerButton {
        pos: Pos2::ZERO,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    assert!(pending_motion(&mut delta, Some(&Event::MouseMoved(Vec2::ZERO))).is_none());
    assert!(matches!(pending_motion(&mut delta, Some(&button(true))), Some(ToAgent::PointerBy { dx: 4, dy: -2 })));
    delta += Vec2::new(2.5, -0.75);
    assert!(matches!(pending_motion(&mut delta, Some(&button(false))), Some(ToAgent::PointerBy { dx: 3, dy: -1 })));
    assert!(pending_motion(&mut delta, None).is_none());
}
