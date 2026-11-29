//! The team's computers in a browser: the web page (`crate::web`) served under the team server's
//! own address (`/web/`), where a person signed in to the console opens the computers the rules
//! let them reach. The server gives the ticket as it gives one to the app (the same rules, the
//! same audit line), bound to this process's own device key, and connects as the app would: the
//! computer checks the ticket as any other.

use super::*;

pub(super) struct Gate(pub(super) Arc<Team>);

/// What the team server said, in its words.
fn words(a: Answer) -> String {
    serde_json::from_slice::<Value>(&a.body).ok().and_then(|v| v["error"].as_str().map(String::from)).unwrap_or_else(|| format!("the team server answered {}", a.status))
}

impl Gate {
    /// The request the person's browser would make of the API with its session.
    fn as_person(session: &str, method: &str, path: &str, body: Value, who: IpAddr) -> Result<Req, String> {
        // A script's token is for the API alone, not for a browser's page.
        if session.is_empty() || session.starts_with(API_PREFIX) {
            return Err("sign in first".into());
        }
        Ok(Req {
            method: method.into(),
            target: path.into(),
            path: path.into(),
            query: HashMap::new(),
            headers: HashMap::from([("authorization".to_string(), format!("Bearer {session}"))]),
            body: if body.is_null() { Vec::new() } else { body.to_string().into_bytes() },
            who,
        })
    }
}

impl crate::web::TeamGate for Gate {
    fn devices(&self, session: &str, who: IpAddr) -> Result<Value, String> {
        let a = self.0.devices(&Self::as_person(session, "GET", "/api/devices", Value::Null, who)?).map_err(words)?;
        let v: Value = serde_json::from_slice(&a.body).map_err(|e| e.to_string())?;
        let name = self.0.store().name.clone();
        Ok(json!({"team": name, "devices": v["devices"]}))
    }

    fn ticket(&self, session: &str, device: &str, who: IpAddr) -> Result<(String, String), String> {
        let (_, key) = crate::relaylink::keypair(crate::access::device_key());
        let req = Self::as_person(session, "POST", "/api/ticket", json!({"device": device, "key": crate::sys::hex(&key)}), who)?;
        let a = self.0.ticket(&req).map_err(words)?;
        let v: Value = serde_json::from_slice(&a.body).map_err(|e| e.to_string())?;
        let (ticket, tag) = (v["ticket"].as_str().unwrap_or(""), v["tag"].as_str().unwrap_or(""));
        if ticket.is_empty() || tag.is_empty() {
            return Err("the team server gave no ticket".into());
        }
        let mark = crate::net::TEAM_MARK;
        // Through the team's relay, as its computers are told to use.
        let relay = { self.0.store().relay.clone() };
        let relay = if relay.trim().is_empty() { crate::access::DEFAULT_RELAY.to_string() } else { relay };
        Ok((format!("{mark}{ticket}{mark}{tag}"), relay))
    }
}
