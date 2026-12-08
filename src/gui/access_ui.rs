//! Remote access by ID as the home window shows it: the settings read once, and the relay and the
//! service asked about in the background; the drawing is the home's (`home/this_computer.rs`).

use eframe::egui::{self, CornerRadius};

use super::{App, bad, good};

/// What remote access keeps between frames.
#[derive(Default)]
pub(super) struct AccessUi {
    #[cfg(feature = "remote")]
    pub(super) cfg: Option<crate::access::Config>,
    pub(super) show_password: bool,
    pub(super) new_password: String,
    /// An ID of one's own choosing, being typed.
    pub(super) own_id: String,
    pub(super) relay: String,
    /// The other relays being typed (`Config::relays`), comma separated.
    pub(super) also: String,
    /// Whether each of the other relays sees this ID now (for which ID), looked up with the first.
    #[cfg(feature = "remote")]
    pub(super) also_online: Shared<Option<(String, Vec<(String, Result<bool, String>)>)>>,
    /// Two-step sign-in being set up: the new secret, and the code typed to show the app has it.
    #[cfg(feature = "remote")]
    pub(super) totp_new: Option<String>,
    #[cfg(feature = "remote")]
    pub(super) totp_code: String,
    /// The address list being typed (`Config::from`), kept when Use is pressed.
    #[cfg(feature = "remote")]
    pub(super) from: String,
    /// The ID list being typed (`Config::ids`), kept when Use is pressed.
    #[cfg(feature = "remote")]
    pub(super) ids: String,
    /// Whether the relay sees this ID now (for which ID and relay), looked up in the background
    /// every few seconds, one lookup at a time.
    pub(super) online: Shared<Option<Online>>,
    pub(super) looked: Option<std::time::Instant>,
    /// The service: installed, running, and running this program file; looked up in the background.
    pub(super) service: Shared<Option<Service>>,
    /// The settings read again in the background (remote access writes some of them itself).
    #[cfg(feature = "remote")]
    pub(super) fresh: Shared<Option<Option<crate::access::Config>>>,
    pub(super) service_looked: Option<std::time::Instant>,
    /// What the service tells anyone here, for a window without the rights to read the settings,
    /// and until when it stands.
    #[cfg(feature = "remote")]
    pub(super) told: Option<(std::time::Instant, Option<crate::access::Told>)>,
    /// Why the stored settings could not be read or kept, shown instead of an ID.
    #[cfg(feature = "remote")]
    pub(super) problem: Option<String>,
}

type Shared<T> = std::sync::Arc<std::sync::Mutex<T>>;

/// The relay's answer: for which ID and relay, and whether it sees the ID there.
type Online = (String, String, Result<bool, String>);

#[derive(Clone, Copy, Default)]
pub(super) struct Service {
    /// It has been looked up (until then the rest is not known).
    pub(super) known: bool,
    pub(super) installed: bool,
    /// It runs now (and so serves the viewers, not this window).
    pub(super) runs: bool,
    /// It runs this program file (not an older copy).
    pub(super) this: bool,
}

/// Runs `look` on a thread of its own unless one still runs for `slot`, then repaints.
fn in_background<T: Send + 'static>(slot: &Shared<Option<T>>, busy: &'static std::sync::atomic::AtomicBool, ctx: &egui::Context, look: impl FnOnce() -> T + Send + 'static) {
    use std::sync::atomic::Ordering;
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let (slot, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        // Free again even if the lookup panics.
        struct Free(&'static std::sync::atomic::AtomicBool);
        impl Drop for Free {
            fn drop(&mut self) {
                self.0.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        let _free = Free(busy);
        let v = look();
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        ctx.request_repaint();
    });
}

#[cfg(feature = "remote")]
static ONLINE_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "remote")]
static ALSO_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "remote")]
static SERVICE_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "remote")]
static FRESH_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl App {
    /// The settings kept, read once (a fresh ID kept at once, so the ID shown is the one others
    /// will use), and the service and the relay asked about in the background now and then.
    /// `None` when they cannot be read or kept (see `problem`).
    #[cfg(feature = "remote")]
    pub(super) fn access_status(&mut self, ctx: &egui::Context) -> Option<(crate::access::Config, Service)> {
        use crate::access;
        let a = &mut self.access;
        if a.cfg.is_none() && a.problem.is_none() {
            // Kept at once, so the ID shown is the one others will use; settings that cannot be
            // read or kept are said so, never shown as made-up ones.
            match access::stored() {
                Ok(Some(c)) => a.cfg = Some(c),
                Ok(None) => {
                    let c = access::fresh();
                    match access::save(&c) {
                        Ok(()) => a.cfg = Some(c),
                        Err(e) => a.problem = Some(e),
                    }
                }
                Err(e) => a.problem = Some(e),
            }
        }
        if a.service_looked.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(10)) {
            a.service_looked = Some(std::time::Instant::now());
            // Read again now and then: remote access writes some of them itself.
            if a.cfg.is_some() {
                in_background(&a.fresh, &FRESH_BUSY, ctx, || access::stored().ok().flatten());
            }
            in_background(&a.service, &SERVICE_BUSY, ctx, || Service { known: true, installed: access::service_installed(), runs: access::service_runs(), this: access::service_is_this() });
        }
        if let Some(Some(c)) = a.fresh.lock().unwrap_or_else(|e| e.into_inner()).take()
            && a.cfg.is_some()
        {
            a.cfg = Some(c);
        }
        let cfg = a.cfg.clone()?;
        // The relay's view of this ID, asked again every 5 s while it is shown.
        if cfg.enabled && a.looked.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(5)) {
            a.looked = Some(std::time::Instant::now());
            let (id, relay) = (cfg.id.clone(), cfg.relay.clone());
            in_background(&a.online, &ONLINE_BUSY, ctx, move || {
                let r = crate::relaylink::online(&id, &relay);
                (id, relay, r)
            });
            if !cfg.relays.is_empty() {
                let (id, relays) = (cfg.id.clone(), cfg.relays.clone());
                in_background(&a.also_online, &ALSO_BUSY, ctx, move || {
                    // All at once: one that does not answer holds up none of the others.
                    let asked: Vec<_> = relays.into_iter().map(|r| {
                        let id = id.clone();
                        std::thread::spawn(move || {
                            let on = crate::relaylink::online(&id, &r);
                            (r, on)
                        })
                    }).collect();
                    (id, asked.into_iter().filter_map(|h| h.join().ok()).collect())
                });
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_secs(5));
        let svc = a.service.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or_default();
        Some((cfg, svc))
    }

    /// Remote access as the service tells it, where the settings cannot be read: on Windows they
    /// hold the password and open to administrators only, and a window started without the
    /// rights (from the icon in the notification area, say) still shows the ID and who is in.
    #[cfg(feature = "remote")]
    pub(super) fn access_told(&mut self, ctx: &egui::Context) -> Option<crate::access::Told> {
        use std::time::{Duration, Instant};
        let a = &mut self.access;
        let runs = a.service.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|s| s.runs);
        if a.cfg.is_some() || a.problem.is_none() || !cfg!(windows) || crate::admin::elevated() || !runs {
            return None;
        }
        if a.told.as_ref().is_none_or(|(until, _)| Instant::now() >= *until) {
            a.told = Some((Instant::now() + Duration::from_secs(1), crate::access::told()));
        }
        ctx.request_repaint_after(Duration::from_secs(2));
        a.told.as_ref().and_then(|t| t.1.clone())
    }

    /// Whether viewers can reach this computer now, as a colour and a line.
    #[cfg(feature = "remote")]
    pub(super) fn access_state(&self, cfg: &crate::access::Config, svc: Service, weak: egui::Color32) -> (egui::Color32, String) {
        use crate::access;
        // Only an answer about this ID at this relay counts.
        let online = self.access.online.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|(id, relay, _)| *id == cfg.id && *relay == cfg.relay).map(|(_, _, r)| r);
        // When the service runs remote access, this window's own loop is off: the relay says.
        let local = if svc.runs { access::State::Off } else { access::state() };
        if !cfg.enabled {
            return (weak, t!("Off: nobody can connect by ID").into());
        }
        if !svc.runs && access::locked() {
            return (bad(), t!("Too many wrong passwords in a row from many places: for a day, or until you set a new one, only places you came in from lately are let in").into());
        }
        match (&local, online) {
            (access::State::InUse(n), _) => (good(), t!("A viewer is connected ({})", n)),
            (access::State::Failed(e), _) => (bad(), crate::lang::tr_msg(e).into_owned()),
            (_, Some(Ok(true))) => (good(), t!("Ready: waiting at {}", cfg.relay)),
            (_, Some(Ok(false))) => (bad(), if svc.runs { t!("Not at the relay yet: the service connects in a moment").into() } else { t!("Connecting to the relay\u{2026}").into() }),
            (_, Some(Err(e))) => (bad(), t!("The relay could not be reached: {}", crate::lang::tr_msg(&e))),
            (_, None) => (weak, t!("Connecting\u{2026}").into()),
        }
    }

    /// Keeps changed remote access settings; the relay is asked again about the new ones.
    #[cfg(feature = "remote")]
    pub(super) fn save_access(&mut self, mut cfg: crate::access::Config) {
        // What remote access itself wrote since this window read them (devices trusted, a new
        // one-time password, a new ID for a taken one, devices and relay keys pinned) stays,
        // unless changed here.
        if let (Some(was), Ok(Some(now))) = (self.access.cfg.as_ref(), crate::access::stored()) {
            if cfg.trusted == was.trusted {
                cfg.trusted = now.trusted;
            }
            if cfg.one_time == was.one_time {
                cfg.one_time = now.one_time;
                cfg.one_time_spent = now.one_time_spent;
            }
            if cfg.id == was.id {
                cfg.id = now.id;
            }
            if cfg.id_keys == was.id_keys {
                cfg.id_keys = now.id_keys;
            }
            if cfg.relay_key == was.relay_key {
                cfg.relay_key = now.relay_key;
            }
            if cfg.relay_keys == was.relay_keys {
                cfg.relay_keys = now.relay_keys;
            }
        }
        match crate::access::save(&cfg) {
            Ok(()) => {
                self.access.cfg = Some(cfg);
                self.access.looked = None;
                *self.access.online.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            Err(e) => {
                self.error = Some(e);
                self.access.cfg = None;
            }
        }
    }

    /// Installs, updates or removes the service that runs remote access with the computer; it is
    /// looked up again after.
    #[cfg(feature = "remote")]
    pub(super) fn service_change(&mut self, install: bool) {
        let r = if install { crate::access::install_service() } else { crate::access::uninstall_service() };
        self.error = r.err().map(|e| t!("Service: {}", crate::lang::tr_msg(&e)));
        self.access.service_looked = None;
        *self.access.service.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.service = None;
    }

}

/// An on/off switch.
pub(super) fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = egui::vec2(38.0, 20.0);
    let (rect, mut r) = ui.allocate_exact_size(size, egui::Sense::click());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(r.id, *on);
    let fill = if *on { super::brand() } else { ui.visuals().widgets.inactive.bg_fill };
    ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
    let x = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, t);
    ui.painter().circle_filled(egui::pos2(x, rect.center().y), 7.0, egui::Color32::WHITE);
    r
}
