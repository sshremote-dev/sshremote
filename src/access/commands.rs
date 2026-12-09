//! `sshremote remote-access ...` on the command line.

use super::*;

/// `sshremote remote-access [status | on | off | run | id [NUMBER] | also RELAY...|none | clipboard|files both|out|in | wallpaper on|off | auto-update on|off | headless on|off (Linux) | password [NEW] | relay HOST | install | uninstall]`
pub fn cli(args: &[String]) -> Result<(), String> {
    // Settings that cannot be read are never written over with new ones (a new ID and password,
    // out of the team, its trusted devices gone): what cannot be read is said instead.
    let (was, damaged) = match stored() {
        Ok(c) => (c, None),
        Err(e) => (None, Some(e)),
    };
    // (Each command's change goes onto the settings as kept then, even ones made meanwhile.)
    let base = was.unwrap_or_else(fresh);
    let mut c = base.clone();
    let save = |c: &Config| match &damaged {
        Some(e) => Err(e.clone()),
        None => save_changes(Some(&base), c),
    };
    let show = |c: &Config| {
        // As kept: what others wrote meanwhile (a new one-time password) is said as it is now.
        let kept = stored().ok().flatten().filter(|_| damaged.is_none());
        let c = kept.as_ref().unwrap_or(c);
        println!("ID:       {}", crate::computers::spaced(&c.id));
        if c.passwords.lasting() {
            println!("password: {}", c.password);
        }
        if c.passwords.one_time() {
            println!("one-time: {} (a minute after a connection with it ends, a new one)", c.one_time);
        }
        println!("relay:    {}", c.relay);
        if !c.relays.is_empty() {
            // As this process's lines are, or as each relay sees the ID (a service runs them).
            let here = also_states();
            for r in &c.relays {
                let how = match here.iter().find(|(x, _)| x == r).map(|(_, s)| s) {
                    Some(State::Online) => "reachable".to_string(),
                    Some(State::Failed(why)) => why.clone(),
                    Some(_) => "connecting".to_string(),
                    None => match online(&c.id, r) {
                        Ok(true) => "reachable".into(),
                        Ok(false) => "not reachable yet".into(),
                        Err(e) => e,
                    },
                };
                println!("also at:  {r} ({how})");
            }
        }
        println!("on:       {}", if c.enabled { "yes" } else { "no" });
        if c.requests {
            println!("requests: anyone with the ID may ask without a password; you decide, comparing the code you both see");
        }
        if !c.from.is_empty() {
            println!("from:     only {}", c.from);
        }
        if !c.ids.is_empty() {
            println!("ids:      only {}", c.ids);
            for (id, key, at) in &c.id_keys {
                println!("          {} from its device {}.. since {}", crate::computers::spaced(id), &key[..key.len().min(12)], crate::hosts::ago(*at));
            }
        }
        println!("asks:     {}", if c.ask { "yes, the person at this computer lets each viewer in" } else { "no, the password is enough" });
        println!("viewers:  may use {}", crate::grant::words(c.allow));
        println!("nearby:   {}", match (c.lan, c.direct) {
            (true, true) => "found by computers on this network, which may come straight in",
            (true, false) => "found by computers on this network",
            (false, true) => "not found, but computers on this network may come straight in",
            (false, false) => "not found by computers on this network",
        });
        let trusted = c.trusted_now().count();
        println!("two-step: {}", match (c.totp.is_empty(), trusted) {
            (true, _) => "off, the password is enough".to_string(),
            (false, 0) => "on, viewers give the code of the authenticator app with the password".to_string(),
            (false, n) => format!("on, viewers give the code with the password, but for {n} trusted {} (remote-access trusted)", if n == 1 { "device" } else { "devices" }),
        });
        match crate::proxy::current() {
            Ok(Some(p)) => println!("proxy:    the relay is reached through {}", p.shown()),
            Ok(None) => {}
            Err(e) => println!("proxy:    {e}: the relay is not reached"),
        }
        if c.record {
            println!("record:   sessions by ID are recorded in {}", recordings_dir().map(|d| d.display().to_string()).unwrap_or_default());
            if let Some(d) = login_recordings_dir() {
                println!("          and those at the login screen in {}", d.display());
            }
        }
        let way = |w: u8| ["both ways", "from this computer only", "to this computer only"][w.min(2) as usize];
        if c.plain_wallpaper {
            println!("desktop:  its picture is taken away during sessions by ID");
        }
        if c.clip_way != 0 || c.files_way != 0 {
            println!("one way:  clipboard {}, files {}", way(c.clip_way), way(c.files_way));
        }
        println!("idle:     {}", if c.idle == 0 { "a session goes on however long the viewer does nothing".to_string() } else { format!("a session ends after {} minutes without input from its viewer", c.idle) });
        println!("straight: {}", if c.punch { "yes, viewers by ID move to a straight path through the routers when one is found" } else { "no, always through the relay" });
        println!("service:  {}", if service_installed() { "installed (starts it with the computer)" } else { "not installed (on while sshremote's window is open)" });
        println!("connect with: sshremote --gui {}", address(&c.id, &c.relay));
    };
    match args.first().map(String::as_str) {
        // For a window that runs remote access through this program (the Terminal edition).
        Some("json") => {
            let c = stored()?.ok_or("not set up yet")?;
            println!("{}", serde_json::json!({ "id": c.id, "password": c.password, "relay": c.relay, "enabled": c.enabled, "service": service_installed() }));
            Ok(())
        }
        None | Some("status") => {
            if stored()?.is_none() {
                c = create(&c)?;
            }
            show(&c);
            Ok(())
        }
        Some("on") | Some("off") => {
            c.enabled = args[0] == "on";
            save(&c)?;
            show(&c);
            Ok(())
        }
        Some("password") => {
            c.password = args.get(1).cloned().unwrap_or_else(new_password);
            // A viewer giving it would be taken to give a one-time password.
            if crate::net::looks_one_time(&c.password) {
                return Err("that looks like a one-time password (four, a dash, four): choose another".into());
            }
            save(&c)?;
            println!("password: {}", c.password);
            Ok(())
        }
        // Which passwords viewers may give, and a new one-time password.
        Some("passwords") => {
            c.passwords = args.get(1).and_then(|w| Passwords::from_word(w)).ok_or("usage: sshremote remote-access passwords lasting|one-time|both")?;
            save(&c)?;
            show(&c);
            Ok(())
        }
        // The proxy the relay is reached through, for remote access and this person's viewers.
        Some("proxy") => {
            let url = match args.get(1).map(String::as_str) {
                Some("off" | "none") => String::new(),
                Some(u) => crate::proxy::Proxy::parse(u).map(|p| p.url())?,
                None => return Err("usage: sshremote remote-access proxy socks5://HOST:PORT | http://[NAME:PASSWORD@]HOST:PORT | off".into()),
            };
            c.proxy = url.clone();
            save(&c)?;
            crate::hosts::set_setting("proxy", &url);
            show(&c);
            Ok(())
        }
        // Minutes without input from a viewer after which its session ends.
        Some("idle") => {
            c.idle = match args.get(1).map(String::as_str) {
                Some("off" | "0") => 0,
                Some(n) => n.parse().ok().filter(|&m| m > 0).ok_or("usage: sshremote remote-access idle MINUTES|off")?,
                None => return Err("usage: sshremote remote-access idle MINUTES|off".into()),
            };
            save(&c)?;
            show(&c);
            Ok(())
        }
        // Which way the clipboard and files go for viewers by ID.
        Some(what @ ("clipboard" | "files")) => {
            let way = match args.get(1).map(String::as_str) {
                Some("both") => 0,
                Some("out") => 1,
                Some("in") => 2,
                _ => return Err(format!("usage: sshremote remote-access {what} both|out|in   (out: from this computer only, in: to it only)")),
            };
            if what == "clipboard" {
                c.clip_way = way;
            } else {
                c.files_way = way;
            }
            save(&c)?;
            show(&c);
            Ok(())
        }
        // Devices let in without the two-step code, and forgetting them.
        Some("trusted") => {
            if args.get(1).map(String::as_str) == Some("forget") {
                // (All of them as kept now, those trusted since this read them too.)
                if let Some(e) = &damaged {
                    return Err(e.clone());
                }
                if stored()?.is_some() {
                    update(|c| c.trusted.clear())?;
                }
                println!("no device is trusted now: each gives the code again");
                return Ok(());
            }
            let now: Vec<&Trusted> = c.trusted_now().collect();
            if now.is_empty() {
                println!("no trusted devices: every viewer gives the two-step code");
            }
            for t in now {
                let last = if t.used == 0 { "not back by it yet".to_string() } else { format!("last in {}", crate::sys::local_time(t.used)) };
                println!("from {} since {}, {last} (until {})", if t.from.is_empty() { "?" } else { &t.from }, crate::sys::local_time(t.at), crate::sys::local_time(t.at + TRUST_DAYS * 86_400));
            }
            Ok(())
        }
        // Who came in by the ID and who was turned away, newest first.
        Some("log") => {
            let all = visits(args.get(1).and_then(|n| n.parse().ok()).unwrap_or(30));
            if all.is_empty() {
                println!("nobody has come by the ID here yet");
            }
            for v in all {
                println!("{}", v.describe());
            }
            Ok(())
        }
        Some("one-time") => {
            // (Root on a person's settings makes none: theirs to make.)
            if crate::hosts::serving_person() {
                return Err("as root on another person's settings, a new one-time password is theirs to make".into());
            }
            c.one_time = crate::net::new_one_time();
            (c.one_time_spent, c.one_time_ended) = (false, 0);
            save(&c)?;
            println!("one-time: {}", c.one_time);
            Ok(())
        }
        Some("id") => {
            if c.team.is_object() {
                return Err("this computer is in a team, which knows it by its ID: leave the team first (sshremote team leave)".into());
            }
            // One of one's own choosing, or a new one at random.
            (c.id, c.own_id) = match args.get(1) {
                Some(id) => {
                    let id: String = id.chars().filter(|c| !c.is_whitespace()).collect();
                    if !own_id_ok(&id) {
                        return Err("usage: sshremote remote-access id [6 to 12 digits, not starting with 0]".into());
                    }
                    (id, true)
                }
                None => (new_id(), false),
            };
            save(&c)?;
            println!("ID: {}", crate::computers::spaced(&c.id));
            Ok(())
        }
        // Switches, each `on` or `off`.
        Some(what @ ("straight" | "lan" | "direct" | "requests" | "cameras" | "record" | "wallpaper" | "auto-update" | "headless")) => {
            let on = match args.get(1).map(String::as_str) {
                Some("on") => true,
                Some("off") => false,
                _ => return Err(format!("usage: sshremote remote-access {what} on|off")),
            };
            match what {
                "straight" => c.punch = on,
                "lan" => c.lan = on,
                "requests" => c.requests = on,
                "cameras" => c.cameras = on,
                "record" => c.record = on,
                "wallpaper" => c.plain_wallpaper = !on,
                "auto-update" => c.auto_update = on,
                "headless" => c.headless = on,
                _ => c.direct = on,
            }
            save(&c)?;
            show(&c);
            Ok(())
        }
        // Where viewers may come from.
        Some("from") => {
            let list = args[1..].join(" ");
            if list.trim().is_empty() {
                return Err("usage: sshremote remote-access from ADDRESS|RANGE ... | anywhere   (e.g. from 203.0.113.7 192.168.1.0/24)".into());
            }
            c.from = if list.trim() == "anywhere" { String::new() } else { tidy_ranges(&list) };
            let bad = bad_ranges(&c.from);
            if !bad.is_empty() {
                return Err(format!("not an address or a range: {} (like 203.0.113.7, 192.168.1.0/24 or 2001:db8::/32)", bad.join(", ")));
            }
            save(&c)?;
            println!("{}", if c.from.is_empty() { "viewers may come from anywhere".to_string() } else { format!("viewers come in only from {}", c.from) });
            Ok(())
        }
        Some("ids") => {
            let list = args[1..].join(" ");
            if list.trim().is_empty() {
                return Err("usage: sshremote remote-access ids ID ... | anyone   (e.g. ids 123456789, 98765*)".into());
            }
            c.ids = if list.trim() == "anyone" { String::new() } else { tidy_ids(&list) };
            let bad = bad_ids(&c.ids);
            if !bad.is_empty() {
                return Err(format!("not an ID: {} (6 to 12 digits, a star standing for any)", bad.join(", ")));
            }
            // (Devices of IDs taken off it go as it is kept.)
            save(&c)?;
            println!("{}", if c.ids.is_empty() { "viewers may come from any ID".to_string() } else { format!("viewers come in only as {}, each from the device it first came from", c.ids) });
            Ok(())
        }
        // Who is connected through the service now, and ending one of them.
        Some("viewers") => {
            let list = service_viewers();
            if list.is_empty() {
                println!("nobody is connected");
            }
            for v in list {
                println!("{}  {}", v.n, v.describe());
            }
            Ok(())
        }
        Some("end") => {
            let n = args.get(1).and_then(|n| n.parse::<u64>().ok()).ok_or("usage: sshremote remote-access end N (N from: sshremote remote-access viewers)")?;
            ask_to_end(n)?;
            println!("asked: viewer {n}'s connection ends within a second or two");
            Ok(())
        }
        Some("service") => match args.get(1).map(String::as_str) {
            Some("start") => service_control(true),
            Some("stop") => service_control(false),
            _ => Err("usage: sshremote remote-access service start|stop".into()),
        },
        Some("ask") => {
            c.ask = match args.get(1).map(String::as_str) {
                Some("on") => true,
                Some("off") => false,
                _ => return Err("usage: sshremote remote-access ask on|off".into()),
            };
            save(&c)?;
            show(&c);
            Ok(())
        }
        // The rights by their short names, or "all" or "none".
        Some("allow") => {
            let names: Vec<&str> = crate::grant::RIGHTS.iter().map(|(.., w)| w.split_whitespace().next().unwrap_or("")).collect();
            let mut bits = 0;
            for a in args[1..].iter().flat_map(|a| a.split(',')).map(str::trim).filter(|a| !a.is_empty()) {
                bits |= match a {
                    "all" => crate::grant::ALL,
                    "none" => 0,
                    _ => match names.iter().position(|n| *n == a) {
                        Some(i) => crate::grant::RIGHTS[i].0,
                        None => return Err(format!("usage: sshremote remote-access allow [all | none | {}]...", names.join(" | "))),
                    },
                };
            }
            c.allow = bits;
            save(&c)?;
            show(&c);
            Ok(())
        }
        Some("relay") => {
            c.relay = args.get(1).map(|r| crate::computers::relay_name(r)).unwrap_or_else(default_relay);
            save(&c)?;
            println!("relay: {}", stored()?.map_or(c.relay, |k| k.relay));
            Ok(())
        }
        // Other relays it is reachable at too, each a line of its own under the same ID.
        Some("also") => {
            let given: Vec<String> = args[1..].iter().flat_map(|a| a.split(',')).map(str::trim).filter(|r| !r.is_empty()).map(String::from).collect();
            if given.is_empty() {
                return Err("usage: sshremote remote-access also RELAY... | none".into());
            }
            c.relays = if given == ["none"] { Vec::new() } else { given.iter().map(|r| crate::computers::relay_name(r)).filter(|r| *r != c.relay).take(8).collect() };
            c.relays.dedup();
            save(&c)?;
            let relays = stored()?.map_or(c.relays, |k| k.relays);
            println!("also at: {}", if relays.is_empty() { "no other relay".into() } else { relays.join(", ") });
            Ok(())
        }
        Some("install") => {
            c.enabled = true;
            save(&c)?;
            install_service()?;
            println!("remote access starts with the computer");
            Ok(())
        }
        Some("uninstall") => uninstall_service(),
        // SSH Remote's printer: what is printed to it prints on the computer viewing this one.
        Some("printer") => match args.get(1).map(String::as_str) {
            Some(w @ ("on" | "off")) => crate::print::set_up(w == "on").map(|t| println!("{t}")),
            None => {
                println!("printer:  {}", if crate::print::installed() { format!("\"{}\" prints on the computer viewing this one", crate::print::NAME) } else { "none (remote-access printer on, as an administrator)".into() });
                Ok(())
            }
            _ => Err("usage: sshremote remote-access printer [on|off]".into()),
        },
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        Some("login-window") => match args.get(1).map(String::as_str) {
            #[cfg(target_os = "macos")]
            Some(w @ ("on" | "off")) => login_window(w == "on").map(|()| println!("at the login window: {w}")),
            #[cfg(target_os = "linux")]
            Some(w @ ("on" | "off")) => crate::loginscreen::set(w == "on").map(|()| println!("at the login screen and on a locked screen: {w}")),
            _ => Err("usage: sshremote remote-access login-window on|off".into()),
        },
        // `--service`: run by the service or unit itself; otherwise it leaves remote access to a
        // service that runs it. `--parent PID`: ends with that process (a window that started it).
        Some("run") => {
            if stored()?.is_none() {
                c = create(&c)?;
            }
            // Older units lack `--service`: systemd names the process it started itself (248+).
            let unit_started = std::env::var("SYSTEMD_EXEC_PID").is_ok_and(|p| p == std::process::id().to_string());
            let service = args.iter().any(|a| a == "--service") || unit_started;
            // At a Mac's login window just after start-up: launchd starts it again, by then inside.
            #[cfg(target_os = "macos")]
            if service && crate::capture::outside_the_login_window() {
                return Err("the login window's screen is not up yet".into());
            }
            let parent: Option<u32> = args.iter().position(|a| a == "--parent").and_then(|i| args.get(i + 1)).and_then(|p| p.parse().ok());
            // The person's own agent (not root's at the login window) keeps itself up to date.
            // SAFETY: getuid cannot fail.
            #[cfg(target_os = "macos")]
            if service && unsafe { libc::getuid() } != 0 {
                thread::spawn(|| crate::update::unattended(|| viewers_here() == 0));
            }
            // Root's at the login window runs from its own copy (one set up before ran the
            // person's app as root: moved over now, for the next time) and follows the person's
            // program to newer releases.
            // SAFETY: getuid cannot fail.
            #[cfg(target_os = "macos")]
            if service && unsafe { libc::getuid() } == 0 {
                if crate::sys::exe().is_ok_and(|e| !e.starts_with(LOGIN_WINDOW_DIR))
                    && std::path::Path::new(LOGIN_WINDOW_PLIST).exists()
                    && let Err(e) = login_window(true)
                {
                    eprintln!("remote access at the login window: {e}");
                }
                if let Some(owner) = std::env::var_os(OWNER_EXE_VAR).map(PathBuf::from) {
                    thread::spawn(move || {
                        loop {
                            if crate::update::follow_owner(&owner) {
                                std::process::exit(0);
                            }
                            thread::sleep(Duration::from_secs(6 * 3600));
                        }
                    });
                }
            }
            #[cfg(target_os = "linux")]
            {
                // SAFETY: getuid cannot fail.
                let uid = unsafe { libc::getuid() };
                let r = if args.iter().any(|a| a == "--login-screen") {
                    let owner: u32 = std::env::var(crate::loginscreen::OWNER_VAR).ok().and_then(|u| u.parse().ok()).ok_or("--login-screen: whose desktop it serves around was not said")?;
                    // Root's copy follows the person's program to newer releases.
                    thread::spawn(|| {
                        loop {
                            crate::loginscreen::follow();
                            thread::sleep(Duration::from_secs(6 * 3600));
                        }
                    });
                    Role::LoginScreen(owner)
                } else if service && uid != 0 {
                    thread::spawn(|| crate::update::unattended(|| viewers_here() == 0));
                    Role::Owner(uid)
                } else {
                    Role::Plain
                };
                let _ = ROLE.set(r);
                if service {
                    thread::spawn(|| crate::update::renewed(|| viewers_here() == 0));
                }
            }
            eprintln!("remote access as {} through {}", crate::computers::spaced(&c.id), c.relay);
            // Run by hand: the line to the relay as it changes, so a refusal (the relay full, the
            // ID taken) is not left unsaid while the computer cannot be reached.
            if !service {
                thread::spawn(|| {
                    let mut said: Option<State> = None;
                    loop {
                        let now = STATE.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if now != said {
                            match &now {
                                Some(State::Online) => eprintln!("remote access: online"),
                                Some(State::Failed(why)) => eprintln!("remote access: not reachable: {why}"),
                                _ => {}
                            }
                            said = now;
                        }
                        thread::sleep(Duration::from_secs(1));
                    }
                });
            }
            // The service says how it stands, for the icon in the notification area (root's at the
            // login screen leaves that to the person's own).
            if service && !at_login_screen() {
                thread::spawn(|| {
                    let mut said = String::new();
                    loop {
                        take_end_requests();
                        publish_state(&mut said);
                        thread::sleep(Duration::from_secs(1));
                    }
                });
            }
            let keep = move || {
                if parent.is_some_and(|p| !crate::sys::alive(p)) {
                    std::process::exit(0);
                }
                recent().filter(|c| c.enabled && (service || !service_runs_cached()))
            };
            // Until the parent goes, it waits for remote access to be turned on again.
            loop {
                run(keep);
                if parent.is_none() {
                    return Ok(());
                }
                thread::sleep(Duration::from_secs(2));
                let _ = keep();
            }
        }
        _ => Err("usage: sshremote remote-access [status | log | idle MINUTES|off | trusted [forget] | proxy URL|off | record on|off | on | off | run | id | password [NEW] | relay HOST | ask on|off | allow RIGHTS | straight|lan|direct|requests on|off | viewers | end N | passwords lasting|one-time|both | one-time | install | uninstall | printer [on|off] | login-window on|off (macOS, Linux) | service start|stop]".into()),
    }
}
