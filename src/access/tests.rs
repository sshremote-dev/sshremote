/// Each other relay gets a token of its own for the ID, never the first relay's, the same
/// every time for that relay.
#[test]
fn other_relays_hold_the_id_by_tokens_of_their_own() {
    let t = "0123456789abcdef0123456789abcdef";
    let (a, b) = (relay_token(t, "relay.example.com:7071"), relay_token(t, "relay.example.org"));
    assert!(a != b && a != t && b != t);
    assert_eq!(a, relay_token(t, "relay.example.com:7071"));
    assert!((16..=128).contains(&a.len()), "as long as a relay takes");
}

/// What the service tells everyone at this computer is read back as it was told, and nothing in
/// it opens the computer.
#[test]
fn what_the_service_tells_is_read_back() {
    let v = serde_json::json!({
        "enabled": true, "id": "123456789", "relay": "relay.example.com", "ask": true, "punch": false, "lan": true, "direct": false, "requests": true,
        "state": "in use by 2", "viewers": [{ "n": 7, "since": 1700000000u64, "straight": null }],
    });
    let t = Told::from_json(&v).expect("a state");
    assert_eq!((t.enabled, t.id.as_str(), t.relay.as_str()), (true, "123456789", "relay.example.com"));
    assert_eq!((t.state, t.settings), (State::InUse(2), [true, false, true, false, true]));
    assert_eq!(t.viewers, [Viewer { n: 7, since: 1_700_000_000, straight: None }]);
    let state = |s: &str| Told::from_json(&serde_json::json!({ "id": "123456789", "state": s })).expect("a state").state;
    assert_eq!([state("off"), state("connecting"), state("online")], [State::Off, State::Connecting, State::Online]);
    assert_eq!(state("the relay said no"), State::Failed("the relay said no".into()));
    assert_eq!(Told::from_json(&serde_json::json!({ "state": "online" })), None, "nothing without an ID");
    let public = public_state().to_string();
    for secret in ["\"password\"", "\"one_time\"", "\"token\"", "\"totp\""] {
        assert!(!public.contains(secret), "{secret} is told to everyone");
    }
}

#[test]
fn the_viewers_stream_is_followed_message_by_message() {
    use crate::proto::ToAgent;
    let msg = |m: ToAgent| {
        let (k, p) = m.encode();
        let mut b = Vec::new();
        crate::proto::write_msg(&mut b, k, &p).unwrap();
        b
    };
    let (ack, ping, key) = (msg(ToAgent::Ack(7)), msg(ToAgent::Ping(0)), msg(ToAgent::Key { keysym: 0x61, mods: 0 }));
    let mut f = Frames::default();
    assert!(!f.feed(&[ack.clone(), ping.clone()].concat()), "the app's own messages are no input");
    assert!(f.between());
    // A key cut in three, across reads: the acknowledgement's last two bytes come with the
    // key's five-byte head.
    let all = [ack, key, ping].concat();
    let (a, rest) = all.split_at(7);
    let (b, c) = rest.split_at(7);
    assert!(!f.feed(a) && !f.between());
    assert!(f.feed(b), "the key's head is whole here");
    assert!(!f.between());
    assert!(!f.feed(c));
    assert!(f.between());
    assert!(!f.trust_me);
    f.feed(&msg(ToAgent::TrustMe { proves: false }));
    assert!(!f.trust_me, "not by a viewer that would give its token itself");
    f.feed(&msg(ToAgent::TrustMe { proves: true }));
    assert!(f.trust_me, "asking to be trusted is seen");
    // Files moved or changed are kept for the record, a byte at a time too; their data not.
    let up = msg(ToAgent::FileStart { id: 1, size: 2048, dir: "/srv/share/".into(), name: "a b.txt".into() });
    let data = msg(ToAgent::FileData { id: 1, data: vec![7; 2048] });
    let down = msg(ToAgent::Fetch { tag: 3, path: "C:\\Users\\ana\\report.pdf".into() });
    let gone = msg(ToAgent::FileOp { op: crate::proto::FileOp::Delete, path: "/tmp/x".into(), arg: String::new() });
    for b in [up, data, down, gone].concat() {
        f.feed(&[b]);
    }
    assert!(f.between());
    let words: Vec<String> = std::mem::take(&mut f.files).iter().filter_map(file_words).collect();
    assert_eq!(words, ["Uploaded /srv/share/a b.txt (2.0 KB)", "Downloaded C:\\Users\\ana\\report.pdf", "Deleted /tmp/x"]);
    // Going on with a transfer is recorded too; one padded past what is kept, all the same.
    let on = msg(ToAgent::FetchFrom { tag: 1, path: "/etc/hosts".into(), name: "hosts".into(), from: 0, tail: [0; 32] });
    let (k, mut p) = ToAgent::FileOp { op: crate::proto::FileOp::Mkdir, path: "/srv/new".into(), arg: String::new() }.encode();
    p.extend(std::iter::repeat_n(0u8, 100_000));
    let mut padded = Vec::new();
    crate::proto::write_msg(&mut padded, k, &p).unwrap();
    f.feed(&[on, padded].concat());
    let words: Vec<String> = std::mem::take(&mut f.files).iter().filter_map(file_words).collect();
    assert_eq!(words, ["Downloaded /etc/hosts", "Made the folder /srv/new"]);
}

#[test]
fn visits_pair_each_coming_with_its_going() {
    let text = [
        r#"{"at":100,"from":"203.0.113.7","refused":"a wrong password"}"#,
        r#"{"at":200,"from":"203.0.113.7","how":"with the lasting password","in":1,"path":"through the relay"}"#,
        // The program started again: session 1 once more, another start.
        r#"{"at":300,"from":"198.51.100.2","how":"with a one-time password","in":1,"path":"on this network"}"#,
        r#"{"at":200,"out":1,"path":"straight from 203.0.113.7","secs":240}"#,
        "not json",
    ]
    .join("\n");
    let mut v = Vec::new();
    read_visits(&text, &mut v);
    assert_eq!(v.len(), 3);
    assert!(!v[0].let_in && v[0].how == "a wrong password" && v[0].from.as_deref() == Some("203.0.113.7"));
    assert_eq!((v[1].secs, v[1].path.as_str()), (Some(240), "straight from 203.0.113.7"));
    assert_eq!((v[2].secs, v[2].path.as_str()), (None, "on this network"));
    assert!(v[1].describe().ends_with("let in with the lasting password, straight from 203.0.113.7, for 4 min"), "{}", v[1].describe());
    assert!(v[2].describe().contains("still here or cut off"));
}

/// The record is cut at a line, never inside a character: a team member's name in Korean
/// once put the middle of the file inside one, and every visit after panicked there.
#[test]
fn the_record_is_cut_at_a_line() {
    let line = format!("{}\n", serde_json::json!({"in": 1, "how": "팀 티켓으로, 한글 님"}));
    for pad in 0..3 {
        let text = format!("{}{}", "x".repeat(pad), line.repeat(50));
        let rest = newer_half(&text);
        assert!(rest.len() < text.len() && text.ends_with(rest), "{pad}");
        assert!(rest.is_empty() || rest.starts_with('{'), "{pad}: {rest:.20}");
    }
    assert_eq!(newer_half(""), "");
}

/// A record grown past what is read keeps its newest visits when cut, also cut inside a character.
#[test]
fn a_long_record_keeps_its_newest_visits() {
    let f = std::env::temp_dir().join(format!("sshremote-visits-{}", std::process::id()));
    let lines: String = (0..40_000).map(|i| format!("{{\"n\": {i}, \"how\": \"\u{d300} \u{d2f0}\u{cf13}\"}}\n")).collect();
    let mut inside = false;
    for pad in 0..40 {
        let last = format!("{{\"pad\": \"{}\"}}\n", "x".repeat(pad));
        let text = format!("{lines}{last}");
        std::fs::write(&f, &text).unwrap();
        let len = text.len() as u64;
        assert!(len > 4 * VISITS_MOST);
        inside |= !text.is_char_boundary((len - 4 * VISITS_MOST) as usize);
        let rest = newest_part(&mut std::fs::File::open(&f).unwrap(), len).unwrap();
        let kept = newer_half(&rest);
        assert!(text.ends_with(kept) && kept.starts_with('{') && kept.ends_with(&last) && kept.contains("\"n\": 39999,"), "{pad}");
        assert!((kept.len() as u64) < 4 * VISITS_MOST);
    }
    let _ = std::fs::remove_file(&f);
    assert!(inside, "one cut fell inside a character");
}

#[test]
fn id_lists_take_spaced_ids_and_stars() {
    assert_eq!(tidy_ids("123 456 789, 98765*"), "123456789, 98765*");
    assert_eq!(tidy_ids("123456789 987654321"), "123456789, 987654321", "two IDs a space apart");
    assert_eq!(tidy_ids("123456789\n111 222 333;"), "123456789, 111222333");
    assert!(bad_ids("123456789, 98765*").is_empty());
    assert_eq!(bad_ids("12345, abc, 1234567890123, *"), vec!["12345", "abc", "1234567890123", "*"]);
    let list = "123456789, 98765*, 4*9";
    assert!(id_listed(list, "123456789") && id_listed(list, "987650000") && id_listed(list, "409") && id_listed(list, "4123459"));
    assert!(!id_listed(list, "123456780") && !id_listed(list, "98764") && !id_listed(list, "4123450") && !id_listed("", "123456789"));
    let mut c = fresh();
    c.ids = "123456789".into();
    c.id_keys = vec![("123456789".into(), "aa".into(), 1), ("555555555".into(), "bb".into(), 2)];
    keep_listed_devices(&mut c);
    assert_eq!(c.id_keys.len(), 1, "a device goes with its ID off the list");
    let back = Config::from_json(&c.to_json()).unwrap();
    assert_eq!((back.ids, back.id_keys), (c.ids, c.id_keys), "kept as they were");
}

#[test]
fn viewers_come_only_from_the_addresses_listed() {
    let ip = |a: &str| Some(a.parse::<std::net::IpAddr>().unwrap());
    assert!(comes_from("", None) && comes_from("  ", ip("8.8.8.8")), "no list: anywhere, known or not");
    let list = "203.0.113.7, 192.168.1.0/24 2001:db8::/32";
    assert!(comes_from(list, ip("203.0.113.7")) && !comes_from(list, ip("203.0.113.8")));
    assert!(comes_from(list, ip("192.168.1.250")) && !comes_from(list, ip("192.168.2.1")));
    assert!(comes_from(list, ip("2001:db8:1::5")) && !comes_from(list, ip("2001:db9::5")));
    assert!(comes_from(list, ip("::ffff:192.168.1.9")), "an IPv4 address written as IPv6");
    assert!(!comes_from(list, None), "where it is not known: not past a list");
    assert!(comes_from("0.0.0.0/0", ip("1.2.3.4")) && !comes_from("0.0.0.0/0", ip("::1")));
    assert_eq!(bad_ranges("10.0.0.0/8 10.0.0.0/33 host.example 1.2.3"), ["10.0.0.0/33", "host.example", "1.2.3"]);
    assert_eq!(tidy_ranges(" 10.0.0.1,,  10.0.0.2 ;"), "10.0.0.1 10.0.0.2");
}
use super::*;

/// The line to a relay of one's own is sealed and its key kept; a relay showing another key
/// later is refused, and so is one that no longer seals once it did; an older relay gets
/// the plain line the first time.
#[test]
fn the_line_to_the_relay_is_sealed_with_the_key_it_is_known_by() {
    use std::net::TcpListener;
    // A relay of 1.3 with `lasting` (None: one before, which drops a line it does not know).
    let relay = |lasting: Option<([u8; 32], [u8; 32])>| -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        thread::spawn(move || {
            for s in l.incoming().take(2) {
                let mut s = s.unwrap();
                let first = line(&mut s).unwrap();
                let Some(lasting) = lasting else {
                    if let Some(rest) = first.strip_prefix("listen ") {
                        let _ = rest;
                        writeln!(s, "ok").unwrap();
                    }
                    continue;
                };
                let e = crate::relaylink::key_from_hex(first.strip_prefix("secure ").unwrap()).unwrap();
                let (answer, seal) = crate::relaylink::answer(&e, &lasting, [4; 32]).unwrap();
                writeln!(s, "{answer}").unwrap();
                let crate::relaylink::Sealed { mut out, mut inn } = seal;
                let mut raw = Vec::new();
                let mut b = [0u8; 512];
                // As the relay reads it: frames until a line is whole, three words.
                let mut words = Vec::new();
                while !words.ends_with(b"\n") {
                    if let Some(w) = inn.open(&mut raw).unwrap() {
                        words.extend(w);
                        continue;
                    }
                    let n = s.read(&mut b).unwrap();
                    raw.extend_from_slice(&b[..n]);
                }
                let text = String::from_utf8(words).unwrap();
                assert_eq!(text.split_whitespace().count(), 3, "{text:?}");
                assert!(text.starts_with("listen "));
                s.write_all(&out.seal(b"ok\n")).unwrap();
            }
        });
        addr
    };
    let mut cfg = fresh();
    cfg.relay = relay(Some(crate::relaylink::keypair([1; 32])));
    let mut link = sealed_line(&mut cfg, false).unwrap();
    writeln!(link, "listen {} {}", cfg.id, cfg.token).unwrap();
    assert_eq!(line(&mut link).unwrap(), "ok");
    assert!(cfg.relay_key.starts_with(&format!("{} ", cfg.relay)), "kept: {}", cfg.relay_key);
    // The same address with another key: refused.
    let other = relay(Some(crate::relaylink::keypair([2; 32])));
    cfg.relay_key = cfg.relay_key.replace(&cfg.relay, &other);
    cfg.relay = other;
    assert!(sealed_line(&mut cfg, false).err().unwrap().contains("another key"));
    // One before 1.3: the plain line, the first time only.
    let mut fresh_cfg = fresh();
    fresh_cfg.relay = relay(None);
    let mut plain = sealed_line(&mut fresh_cfg, false).unwrap();
    writeln!(plain, "listen {} {}", fresh_cfg.id, fresh_cfg.token).unwrap();
    assert_eq!(line(&mut plain).unwrap(), "ok");
    assert!(fresh_cfg.relay_key.is_empty());
    let old = relay(None);
    cfg.relay_key = format!("{old} {}", "ab".repeat(32));
    cfg.relay = old;
    assert!(sealed_line(&mut cfg, false).err().unwrap().contains("as it always has"));
    // The public relay is known by the key shipped.
    cfg.relay = crate::computers::OLD_RELAY.into();
    assert_eq!(known_key(&cfg), crate::relaylink::key_from_hex(crate::relaylink::PUBLIC_RELAY_KEY));
}

/// The public relay seals the line with the key shipped: cargo test -- --ignored public_relay_seals
#[test]
#[ignore]
fn public_relay_seals() {
    let mut cfg = fresh();
    cfg.relay = crate::computers::RELAY.into();
    let mut link = sealed_line(&mut cfg, false).unwrap();
    writeln!(link, "listen {} {}", cfg.id, cfg.token).unwrap();
    assert_eq!(line(&mut link).unwrap(), "ok");
}

/// The service never takes a link (a junction elsewhere) for its folder, and never makes its
/// folder over something already there.
#[cfg(windows)]
#[test]
fn a_link_is_never_taken_for_the_shared_folder() {
    let base = std::env::temp_dir().join(format!("sshr-acl-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let dir = base.join("real");
    win_create(&dir, true, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)").unwrap();
    assert!(win_create(&dir, true, "D:P(A;;FA;;;SY)").is_err());
    assert!(win_create(&dir.join("end.txt"), false, "D:P(A;;FA;;;SY)(A;;FA;;;OW)").is_ok());
    assert!(win_create(&dir.join("end.txt"), false, "D:P(A;;FA;;;SY)").is_err());
    let link = base.join("link");
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&dir).output().unwrap();
    assert!(made.status.success() && link.join("end.txt").is_file());
    assert!(!win_folder_is_safe(&link));
    assert!(!win_folder_is_safe(&dir.join("end.txt")));
    std::fs::remove_dir(&link).unwrap();
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn wrong_passwords_lock_out_where_they_come_from_never_the_owner() {
    let g = Arc::new(Guard::default());
    let (owner, guesser, other) = ("192.0.2.1", "198.51.100.7", "2001:db8:1:2::/64");
    g.passed(owner);
    for _ in 0..LOCK_AFTER - 1 {
        g.failed(guesser);
    }
    assert!(!g.locked(guesser), "not yet");
    assert!(g.delay(guesser) >= Duration::from_secs(30) && g.delay(owner) == Duration::ZERO, "a wait for guessers, none for the owner");
    g.failed(guesser);
    assert!(g.locked(guesser) && !g.locked(other) && !g.locked(owner), "{LOCK_AFTER} in a row lock out only their place");
    assert!(g.take_call(guesser).is_none() && g.take_call(owner).is_some());
    assert_eq!(g.calls.load(Ordering::Acquire), 0, "the slot given back as it went");
    // Guesses from places by the hundred: all places not let in lately are locked, not the owner's.
    for i in 0..LOCK_ALL_AFTER {
        g.failed(&format!("203.0.{}.{}", i / 200, i % 200));
    }
    assert!(g.locked(other) && locked() && !g.locked(owner), "{LOCK_ALL_AFTER} from many places");
    // The owner keeps calls of its own while a flood takes all the others.
    g.calls.store(MOST_CALLS, Ordering::Release);
    assert!(g.take_call("203.0.9.9").is_none() && g.take_call(owner).is_some());
    g.calls.store(0, Ordering::Release);
    // The owner's own mistakes count against the owner's place alone.
    let before = g.strikes.lock().unwrap().0;
    for _ in 0..LOCK_AFTER {
        g.failed(owner);
    }
    assert!(g.locked(owner) && g.strikes.lock().unwrap().0 == before, "its own place only");
    // A day later, or a new password, opens it all again.
    if let Some(day) = std::time::Instant::now().checked_sub(LOCK_FOR + Duration::from_secs(1)) {
        g.strikes.lock().unwrap().1 = Some(day);
        g.places.lock().unwrap().values_mut().for_each(|p| p.1 = day);
        assert!(!g.locked(guesser) && !g.locked(other), "a day on");
    }
    for _ in 0..LOCK_ALL_AFTER {
        g.failed(guesser);
    }
    g.reset();
    assert!(!g.locked(guesser) && !g.locked(other) && !locked(), "a new password");
}

#[test]
fn guesses_count_by_address_or_ipv6_network() {
    let p = |s: &str| place(Some(s.parse().unwrap()));
    assert_eq!(p("198.51.100.7"), "198.51.100.7");
    assert_eq!(p("::ffff:198.51.100.7"), "198.51.100.7");
    assert_eq!(p("2001:db8:1:2:aaaa::1"), p("2001:db8:1:2:bbbb::9"));
    assert_ne!(p("2001:db8:1:2::1"), p("2001:db8:1:3::1"));
    assert_eq!(place(None), "?");
}

#[test]
fn ids_passwords_and_addresses() {
    let id = new_id();
    assert!(valid_id(&id) && id.len() == 9 && !id.starts_with('0'));
    assert_eq!(crate::computers::spaced("123456789"), "123 456 789");
    assert_eq!(new_password().len(), 8);
    assert_eq!(crate::relaylink::relay_addr("r.example"), ("r.example".into(), crate::net::RELAY_PORT));
    assert_eq!(crate::relaylink::relay_addr("r.example:9000"), ("r.example".into(), 9000));
    assert_eq!(address("123 456 789", "r.example"), "sshremote://123456789@r.example");
    assert!(!valid_id("12a456789") && !valid_id("123"));
}

#[test]
fn settings_are_kept() {
    let d = std::env::temp_dir().join(format!("sshremote-access-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    TEST_DIR.with(|t| *t.borrow_mut() = Some(d.clone()));
    let mut c = load();
    assert!(!c.ask && c.allow == crate::grant::ALL, "the password is enough, for everything, until set otherwise");
    c.enabled = true;
    (c.ask, c.allow) = (true, crate::grant::CONTROL | crate::grant::FILES);
    save(&c).unwrap();
    let kept = load();
    assert_eq!(kept.saved, c.saved + 1, "each saving counted");
    c.saved = kept.saved;
    assert_eq!(kept, c);
    assert_eq!(c.grant(), crate::grant::ASK | crate::grant::CONTROL | crate::grant::FILES);
    c.password = "abc".into();
    assert!(save(&c).is_err(), "too short");
    TEST_DIR.with(|t| *t.borrow_mut() = None);
}

/// A used one-time password is replaced a minute after, and after a restart too.
#[test]
fn a_used_one_time_password_is_replaced_after_a_restart_too() {
    let d = std::env::temp_dir().join(format!("sshremote-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    TEST_DIR.with(|t| *t.borrow_mut() = Some(d.clone()));
    let c = load();
    save(&c).unwrap();
    one_time_spent(&c.one_time);
    assert!(load().one_time_spent, "noted as one comes in with it");
    one_time_count(&c.one_time, 1);
    // A session in by this password keeps no other used one open.
    let mut other = load();
    (other.one_time, other.one_time_ended) = ("zzzz-zzzz".into(), 1);
    assert!(one_time_open(&load()) && !one_time_open(&other));
    one_time_used(&c.one_time);
    let kept = load();
    assert!(kept.one_time == c.one_time && kept.one_time_spent, "for a minute it still lets the viewer back in");
    assert!(one_time_open(&kept) && !one_time_due(&kept), "its viewer comes back within the minute, here or at the other copy");
    // Kept closed here even where the settings did not take it (root's notes not written).
    let mut unkept = kept.clone();
    (unkept.one_time_spent, unkept.one_time_ended) = (false, 0);
    SPENT_HERE.lock().unwrap().iter_mut().for_each(|(_, at)| *at -= 61);
    assert!(!one_time_open(&unkept), "used here, its minute over");
    // From here on as another process sees it: by the settings alone.
    SPENT_HERE.lock().unwrap().clear();
    // Its minute over (when it ended is kept with it): closed, and due to be replaced.
    let mut later = kept.clone();
    later.one_time_ended -= 61;
    assert!(!one_time_open(&later) && one_time_due(&later));
    let mut ended_elsewhere = kept.clone();
    ended_elsewhere.one_time_ended = 0;
    assert!(!one_time_open(&ended_elsewhere), "used at the other copy, which is in no more: closed at once");
    // A clock set back a little: still in use; far: closed and replaced (not left closed for days).
    let mut ahead = kept.clone();
    ahead.one_time_ended += 30;
    assert!(one_time_open(&ahead) && !one_time_due(&ahead));
    ahead.one_time_ended += 3600;
    assert!(!one_time_open(&ahead) && one_time_due(&ahead));
    // Not replaced while due as kept now only (its viewer came back meanwhile); then, its minute over, it is.
    one_time_over(&kept.one_time);
    assert_eq!(load().one_time, c.one_time);
    update(|k| k.one_time_ended -= 61).unwrap();
    one_time_over(&kept.one_time);
    let new = load();
    assert!(new.one_time != c.one_time && crate::net::looks_one_time(&new.one_time));
    assert!(!new.one_time_spent);
    one_time_spent(&c.one_time);
    assert!(!load().one_time_spent, "not for a password gone already");
    TEST_DIR.with(|t| *t.borrow_mut() = None);
    let _ = std::fs::remove_dir_all(&d);
}

/// A bound token's proof is taken for the exchange it was made for alone, and not past a new
/// secret; the token itself never is.
#[test]
fn a_bound_token_is_proved_for_each_exchange() {
    let d = std::env::temp_dir().join(format!("sshremote-bound-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    TEST_DIR.with(|t| *t.borrow_mut() = Some(d.clone()));
    let mut c = load();
    c.totp = crate::totp::new_secret();
    save(&c).unwrap();
    let token = format!("{}{}", crate::net::BOUND_TOKEN, "3c".repeat(32));
    trust_device(&token, "", &c.totp);
    let c = load();
    let key = crate::net::trust_key(&token);
    let (one, other) = ([1u8; 32], [2u8; 32]);
    let proof = crate::net::token_proof(&key, &one);
    assert_eq!(c.device(&proof, &one), Some(Device::Key(key)));
    assert_eq!(c.device(&proof, &other), None, "not in another exchange");
    assert_eq!(c.device(&crate::net::token_proof(&[9u8; 32], &one), &one), None, "nor with another key");
    assert!(!c.trusted[0].key.contains(&crate::sys::hex(&key)), "kept masked");
    assert_eq!(c.device(&token, &one), None, "the token itself");
    assert_eq!(c.device(&format!(" {token}\n"), &one), None, "nor with blanks about it");
    assert!(c.still_trusts(&Device::Key(key)));
    trusted_came(&Device::Key(key));
    assert!(load().trusted[0].used > 0);
    let mut anew = c.clone();
    anew.totp = crate::totp::new_secret();
    assert_eq!(anew.device(&crate::net::token_proof(&key, &one), &one), None, "a new secret");
    assert!(!anew.still_trusts(&Device::Key(key)));
    let _ = std::fs::remove_dir_all(&d);
    TEST_DIR.with(|t| *t.borrow_mut() = None);
}

/// A device trusted with the two-step code comes in by its token until its days are up, or
/// until two-step sign-in is set up anew; the list is kept with the settings.
#[test]
fn trusted_devices_come_in_until_their_time_or_a_new_secret() {
    let d = std::env::temp_dir().join(format!("sshremote-trust-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    TEST_DIR.with(|t| *t.borrow_mut() = Some(d.clone()));
    let mut c = load();
    c.totp = crate::totp::new_secret();
    save(&c).unwrap();
    trust_device("abc123", "203.0.113.7", &c.totp);
    // Asked for with a code of an older secret, set anew meanwhile: not trusted.
    trust_device("abc999", "", &crate::totp::new_secret());
    let c = load();
    assert!(!c.trusts("abc999") && c.trusted.len() == 1, "not past a new secret");
    assert!(c.trusts("abc123") && !c.trusts("abc124") && !c.trusts(""));
    assert_eq!(c.trusted_now().map(|t| t.from.as_str()).collect::<Vec<_>>(), ["203.0.113.7"]);
    assert!(!c.trusted[0].hash.contains("abc123"), "only its checksum is kept");
    // Past its days.
    let mut old = c.clone();
    old.trusted[0].at -= TRUST_DAYS * 86_400;
    assert!(!old.trusts("abc123"));
    // Set up anew, or off.
    let mut anew = c.clone();
    anew.totp = crate::totp::new_secret();
    assert!(!anew.trusts("abc123"));
    anew.totp.clear();
    assert!(!anew.trusts("abc123"));
    // One that never came back by its token is let go after a day.
    let mut gone = c.clone();
    gone.trusted[0].at -= TRUST_PENDING;
    assert!(!gone.trusts("abc123"));
    trusted_came(&Device::Token("abc123".into()));
    let mut back = load();
    assert!(back.trusted[0].used > 0);
    back.trusted[0].at -= TRUST_PENDING;
    assert!(back.trusts("abc123"), "one that came back stays");
    // Never more than so many: those that never came back go first.
    for n in 0..TRUST_MOST + 3 {
        trust_device(&format!("t{n}"), "", &c.totp);
    }
    let c = load();
    assert_eq!(c.trusted.len(), TRUST_MOST);
    assert!(c.trusts(&format!("t{}", TRUST_MOST + 2)) && c.trusts("abc123") && !c.trusts("t0"));
    let _ = std::fs::remove_dir_all(&d);
    TEST_DIR.with(|t| *t.borrow_mut() = None);
}

/// A window keeps only what it changed: what others wrote since it read the settings stays.
#[test]
fn a_windows_changes_go_onto_the_settings_as_kept_now() {
    let d = std::env::temp_dir().join(format!("sshremote-changes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    TEST_DIR.with(|t| *t.borrow_mut() = Some(d.clone()));
    let was = create(&fresh()).unwrap();
    // Meanwhile remote access itself: the one-time password used, a relay key pinned.
    update(|c| {
        c.one_time_spent = true;
        c.relay_keys = "relay.example 00ff".into();
    })
    .unwrap();
    let mut now = was.clone();
    now.ask = true;
    now.ids = "123456789".into();
    save_changes(Some(&was), &now).unwrap();
    let kept = load();
    assert!(kept.ask, "the window's change is kept");
    assert!(kept.one_time_spent && kept.relay_keys == "relay.example 00ff", "and so is what was written meanwhile");
    // A device pinned meanwhile for a listed ID stays; one of an ID taken off the list goes.
    update(|c| {
        c.ids = "123456789, 987654321".into();
        c.id_keys = vec![("123456789".into(), "aa".into(), 1), ("987654321".into(), "bb".into(), 1)];
    })
    .unwrap();
    let was = load();
    let mut now = was.clone();
    now.ids = "123456789, 555555555".into();
    update(|c| {
        c.ids = "123456789, 555555555".into();
        c.id_keys.push(("555555555".into(), "cc".into(), 2));
    })
    .unwrap();
    save_changes(Some(&was), &now).unwrap();
    let ids: Vec<String> = load().id_keys.into_iter().map(|k| k.0).collect();
    assert_eq!(ids, ["123456789", "555555555"]);
    // Devices all forgotten in the window are all gone, those trusted meanwhile too.
    update(|c| c.trusted = vec![Trusted { hash: "01".into(), at: crate::sys::now_secs(), used: 0, from: String::new(), key: String::new() }]).unwrap();
    let was = load();
    update(|c| c.trusted.push(Trusted { hash: "02".into(), at: crate::sys::now_secs(), used: 0, from: String::new(), key: String::new() })).unwrap();
    let mut now = was.clone();
    now.trusted.clear();
    save_changes(Some(&was), &now).unwrap();
    assert!(load().trusted.is_empty());
    // A device forgotten in the window goes, not another its ID came from meanwhile.
    update(|c| {
        c.ids = "111111111".into();
        c.id_keys = vec![("111111111".into(), "k1".into(), 1)];
    })
    .unwrap();
    let was = load();
    update(|c| c.id_keys = vec![("111111111".into(), "k2".into(), 2)]).unwrap();
    let mut now = was.clone();
    now.id_keys.clear();
    save_changes(Some(&was), &now).unwrap();
    assert_eq!(load().id_keys, [("111111111".to_string(), "k2".to_string(), 2)], "and emptied, the others stay");
    update(|c| {
        c.ids = "123456789, 555555555".into();
        c.id_keys = vec![("123456789".into(), "aa".into(), 1), ("555555555".into(), "cc".into(), 2)];
    })
    .unwrap();
    // A device forgotten in the window goes; one pinned meanwhile stays.
    let was = load();
    update(|c| {
        c.ids = "123456789, 555555555, 123456780".into();
        c.id_keys.push(("123456780".into(), "dd".into(), 3));
    })
    .unwrap();
    let mut now = was.clone();
    now.ids = load().ids;
    now.id_keys.retain(|k| k.0 != "123456789");
    save_changes(Some(&was), &now).unwrap();
    let ids: Vec<String> = load().id_keys.into_iter().map(|k| k.0).collect();
    assert_eq!(ids, ["555555555", "123456780"]);
    // The relay made the main one is not also one of the others, which another process added meanwhile.
    let was = load();
    update(|c| c.relays = vec!["relay2.example".into()]).unwrap();
    let mut now = was.clone();
    now.relay = "relay2.example".into();
    save_changes(Some(&was), &now).unwrap();
    assert_eq!((load().relay, load().relays), ("relay2.example".to_string(), Vec::<String>::new()));
    // Devices forgotten in one window bring back no two-step secret another changed meanwhile.
    update(|c| c.trusted = vec![Trusted { hash: "00".into(), at: crate::sys::now_secs(), used: 0, from: String::new(), key: String::new() }]).unwrap();
    let was = load();
    update(|c| c.totp = "JBSWY3DPEHPK3PXP".into()).unwrap();
    let mut now = was.clone();
    now.trusted.clear();
    save_changes(Some(&was), &now).unwrap();
    assert_eq!(load().totp, "JBSWY3DPEHPK3PXP");
    // Settings another process made after this one found none: only what this one changed goes on them.
    let base = fresh();
    let made = load();
    let mut now = base.clone();
    now.enabled = !base.enabled;
    save_changes(Some(&base), &now).unwrap();
    assert_eq!((load().id, load().password, load().enabled), (made.id.clone(), made.password.clone(), now.enabled));
    // A new one-time password from the window comes unused, though the old one was used meanwhile.
    update(|c| c.one_time_spent = false).unwrap();
    let was = load();
    update(|c| c.one_time_spent = true).unwrap();
    let mut now = was.clone();
    now.one_time = crate::net::new_one_time();
    save_changes(Some(&was), &now).unwrap();
    assert_eq!((load().one_time, load().one_time_spent), (now.one_time.clone(), false), "taken together");
    // While one process changes them, another waits: the folder is locked.
    // (Root makes no folder: not tested as root.)
    #[cfg(unix)]
    if unsafe { libc::geteuid() } != 0 {
        use std::os::unix::io::AsRawFd;
        // Locked before the first settings are made too: the folder is made for it.
        let _ = std::fs::remove_dir_all(&d);
        let held = writing();
        let other = std::fs::File::open(d.join(LOCK)).unwrap();
        // SAFETY: a descriptor this owns.
        assert_ne!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0, "held by the one writing");
        drop(held);
        // SAFETY: as above.
        assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0, "let go after");
    }
    TEST_DIR.with(|t| *t.borrow_mut() = None);
    let _ = std::fs::remove_dir_all(&d);
}

/// What root changes on a person's settings at the login screen is noted apart and read with theirs
/// until the person saves theirs; root makes no one-time password, and the team's key is not noted.
#[test]
fn root_notes_its_changes_apart_and_the_persons_own_win() {
    let mut person = fresh();
    person.team = serde_json::json!({"url": "https://team.example", "id": "1", "key": "aa".repeat(32), "policy": {}, "policy_at": 1});
    let mut root = person.clone();
    root.one_time_spent = true;
    root.trusted = vec![Trusted { hash: "t1".into(), at: 5, used: 0, from: String::new(), key: String::new() }];
    root.id = "999999999".into();
    root.team["policy_at"] = serde_json::json!(9);
    // (Root's own new one-time password is not kept: the one it replaced counts as used.)
    let mut rotated = person.clone();
    rotated.one_time = crate::net::new_one_time();
    assert!(with_login_changes(&person, "v1", &login_changes(&person, "v1", &rotated)).one_time_spent);
    let noted = login_changes(&person, "v1", &root);
    assert!(!noted.to_string().contains(&"aa".repeat(32)), "{noted}");
    let seen = with_login_changes(&person, "v1", &noted);
    assert!(seen.one_time_spent && seen.trusted.len() == 1 && seen.id == root.id, "a new ID for a taken one too: {seen:?}");
    assert_eq!((seen.team["policy_at"].as_u64(), seen.team["key"].as_str()), (Some(9), Some("aa".repeat(32).as_str())));
    // The person forgets the device root trusted, which leaves theirs as it was but for one more
    // saving: it stays gone.
    let mut saved = person.clone();
    saved.saved += 1;
    assert!(with_login_changes(&saved, "v2", &noted).trusted.is_empty());
    // The person forgot every device, and made a new one-time password: root's notes stand no more.
    let mut later = person.clone();
    later.trusted.clear();
    later.trusted.push(Trusted { hash: "t2".into(), at: 6, used: 0, from: String::new(), key: String::new() });
    later.one_time = crate::net::new_one_time();
    let seen = with_login_changes(&later, "v3", &noted);
    assert!(!seen.one_time_spent && seen.trusted.iter().all(|t| t.hash == "t2"), "{seen:?}");
}

/// Root's changes put again on settings the person saved meanwhile: theirs stay, its own are added,
/// and its one-time notes go with the password they were about.
#[test]
fn roots_changes_go_onto_what_the_person_saved_meanwhile() {
    let device = |h: &str| Trusted { hash: h.into(), at: 5, used: 0, from: String::new(), key: String::new() };
    let person = fresh();
    let mut root = person.clone();
    root.trusted = vec![device("t1")];
    root.one_time_spent = true;
    let mut theirs = person.clone();
    theirs.trusted = vec![device("t2")];
    let redone = rebased(&theirs, &person.to_json(), &root.to_json()).unwrap();
    let hashes: Vec<&str> = redone.trusted.iter().map(|t| t.hash.as_str()).collect();
    assert_eq!((hashes, redone.one_time_spent), (vec!["t2", "t1"], true));
    theirs.one_time = crate::net::new_one_time();
    assert!(!rebased(&theirs, &person.to_json(), &root.to_json()).unwrap().one_time_spent, "a new password of theirs is not the used one");
}
