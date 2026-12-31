//! The ways from this machine into the obelisk fleet, each with the identity that opens it.
//!
//!   front()     this node's own foreman, on loopback: its models and its
//!               card's queue. Opened by the local token its config names.
//!   health()    foreman's view of every node. Asked through the node agent's
//!               door, a socket here that carries the node's mesh identity; on
//!               a machine without one, or while it is down, through the gateway.
//!   foreman()   what else foreman tells, through the gateway, which admits
//!               this machine by its tailnet address.
//!   dispatch()  the shift, the workspaces and what waits. No node identity may
//!               call dispatch, so this signs in with Tailscale.
//!
//! Signing in needs no password and no browser. The gateway sends the caller
//! to the tailnet's identity provider (tsidp), which knows this machine by its
//! address and sends it back as the machine's owner; what remains is a cookie.
//! It is kept in memory only, and got again when it is no longer taken.
//!
//! That session may do at dispatch whatever its owner may. Nothing here sends
//! anything but a GET.

use std::fmt;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::Agent;
use url::Url;

fn local_value(text: &str, key: &str) -> Option<String> {
    text.lines().filter_map(|line| line.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v.to_owned())
}

fn setting(text: &str, key: &str) -> Option<String> {
    std::env::var(key).ok().or_else(|| local_value(text, key)).filter(|v| !v.is_empty())
}

const SIGNED_IN: &str = "/warden"; // what is behind the sign-in; the address outlived the warden
const HOPS: usize = 10; // the most redirects a sign-in may take

/// The name of the fleet's host in the tailnet.
fn host_name(host: &str) -> &str {
    host.split('.').next().unwrap_or_default()
}

/// Why a source did not answer, short enough to show.
#[derive(Clone, Debug, PartialEq)]
pub enum Unreachable {
    Refused(u16),
    Because(String),
}

impl fmt::Display for Unreachable {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Unreachable::Refused(code) => write!(f, "refused, HTTP {code}"),
            Unreachable::Because(reason) => f.write_str(reason),
        }
    }
}

fn because(reason: impl fmt::Display) -> Unreachable {
    Unreachable::Because(reason.to_string())
}

type Answer = Result<Value, Unreachable>;

/// No redirect is followed by itself: sign_in() looks at each first.
fn agent() -> Agent {
    ureq::AgentBuilder::new().redirects(0).build()
}

fn get(agent: &Agent, url: &str, timeout: u64, token: Option<&str>) -> Result<ureq::Response, Unreachable> {
    let mut request = agent.get(url).timeout(Duration::from_secs(timeout));
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    request.call().map_err(|error| match error {
        ureq::Error::Status(code, _) => Unreachable::Refused(code),
        ureq::Error::Transport(transport) => because(transport.message().unwrap_or("no connection")),
    })
}

fn json(reply: ureq::Response) -> Answer {
    if reply.status() != 200 {
        return Err(Unreachable::Refused(reply.status()));
    }
    reply.into_json().map_err(|_| because("answered with something else than JSON"))
}

/// Where a sign-in is sent next, if that is inside the tailnet.
fn within(domain: &str, from: &Url, location: &str) -> Result<Url, Unreachable> {
    let to = from.join(location).map_err(because)?;
    let host = to.host_str().unwrap_or("");
    if to.scheme() == "https" && host.strip_suffix(domain).is_some_and(|name| name.ends_with('.')) {
        Ok(to)
    } else {
        Err(because(format!("sent out of the tailnet, to {host}")))
    }
}

/// The fleet's host once it is located, and the session there.
#[derive(Clone)]
struct Site {
    web: String,    // https://<host>
    domain: String, // the tailnet's
    session: Agent,
}

/// The fleet, as this machine can reach it. Every call answers with JSON or says why not.
pub struct Obelisk {
    plain: Agent,
    host: Option<String>,
    config: Option<String>,
    door_path: Option<String>,
    site: Mutex<Option<Site>>,
    /// How often this signed in, and whom as. Held while signing in, so that of several threads one does it.
    signed_in: Mutex<(u64, String)>,
}

impl Obelisk {
    pub fn new() -> Self {
        let root = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from).unwrap_or_else(|| crate::telemetry::home().join(".config"));
        let text = std::fs::read_to_string(root.join("neo-mittens/local.env")).unwrap_or_default();
        Obelisk {
            host: setting(&text, "OBELISK_HOST"),
            config: setting(&text, "FOREMAN_CONFIG"),
            door_path: setting(&text, "FOREMAN_DOOR"),
            plain: agent(), site: Mutex::default(), signed_in: Mutex::default(),
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.host.as_deref().map(host_name)
    }

    /// The host's address, once located.
    pub fn web(&self) -> Option<String> {
        self.site.lock().unwrap().as_ref().map(|site| site.web.clone())
    }

    fn site(&self) -> Result<Site, Unreachable> {
        self.site.lock().unwrap().clone().ok_or_else(|| because("not located"))
    }

    /// Finds the fleet's host in this machine's tailnet. False where there is no such host, or no Tailscale.
    pub fn locate(&self) -> Result<bool, Unreachable> {
        let Some(target) = self.host.as_deref() else { return Ok(false) };
        let said = crate::telemetry::run(&["tailscale", "status", "--json"]).unwrap_or_default();
        let Ok(tailnet) = serde_json::from_str::<Value>(&said) else { return Ok(false) };
        if tailnet["BackendState"] != "Running" {
            return Err(because("Tailscale is not connected here"));
        }
        let peers = tailnet["Peer"].as_object().into_iter().flat_map(|peers| peers.values());
        let found = std::iter::once(&tailnet["Self"])
            .chain(peers)
            .filter_map(|machine| machine["DNSName"].as_str()?.trim_end_matches('.').split_once('.'))
            .find(|(host, domain)| *host == target || format!("{host}.{domain}") == target);
        let Some((host, domain)) = found else { return Ok(false) };
        let web = format!("https://{host}.{domain}");
        let mut site = self.site.lock().unwrap();
        if site.as_ref().is_none_or(|site| site.web != web) {
            *site = Some(Site { web, domain: domain.to_string(), session: agent() });
        }
        Ok(true)
    }

    /// Asks this node's own foreman. None on a machine that has none.
    pub fn front(&self, path: &str) -> Result<Option<Value>, Unreachable> {
        let Some(file) = &self.config else { return Ok(None) };
        let Ok(text) = std::fs::read_to_string(file) else { return Ok(None) };
        let config: toml::Table = text.parse().map_err(|_| because(format!("{file} cannot be read")))?;
        let setting = |key: &str| config.get(key).and_then(|value| value.as_str()).ok_or_else(|| because(format!("{file}: no {key}")));
        let listen: SocketAddr = setting("listen")?.parse().map_err(|_| because(format!("{file}: listen is no address")))?;
        if !listen.ip().is_loopback() {
            return Err(because(format!("{listen} is not loopback: the token stays here")));
        }
        let file = setting("token_file")?;
        let file = file.strip_prefix("~/").map_or_else(|| file.into(), |rest| crate::telemetry::home().join(rest));
        let token = std::fs::read_to_string(file).map_err(|error| because(format!("the local token: {error}")))?;
        json(get(&self.plain, &format!("http://{listen}{path}"), 3, Some(token.trim()))?).map(Some)
    }

    pub fn health(&self) -> Answer {
        self.door("/healthz").or_else(|_| self.foreman("/healthz"))
    }

    /// Asks foreman as this node. The door passes /healthz and the node agent's own calls, nothing else.
    pub fn door(&self, path: &str) -> Answer {
        let door = self.door_path.as_ref().ok_or_else(|| because("no local door"))?;
        let reply = (|| -> std::io::Result<Vec<u8>> {
            let mut line = UnixStream::connect(door)?;
            line.set_read_timeout(Some(Duration::from_secs(5)))?;
            line.set_write_timeout(Some(Duration::from_secs(5)))?;
            // HTTP/1.0: the answer is sent in one piece and ends with the connection
            write!(line, "GET {path} HTTP/1.0\r\nHost: foreman\r\n\r\n")?;
            let mut reply = Vec::new();
            line.read_to_end(&mut reply)?;
            Ok(reply)
        })()
        .map_err(|error| because(format!("the node's door: {error}")))?;
        let reply = String::from_utf8_lossy(&reply);
        let (head, body) = reply.split_once("\r\n\r\n").ok_or_else(|| because("the node's door: no answer"))?;
        match head.split_whitespace().nth(1).and_then(|code| code.parse().ok()) {
            Some(200) => serde_json::from_str(body).map_err(|_| because("the node's door: answered with something else than JSON")),
            Some(code) => Err(Unreachable::Refused(code)),
            None => Err(because("the node's door: no answer")),
        }
    }

    pub fn foreman(&self, path: &str) -> Answer {
        json(get(&self.plain, &format!("{}/foreman{path}", self.site()?.web), 5, None)?)
    }

    pub fn dispatch(&self, path: &str, timeout: u64) -> Answer {
        let site = self.site()?;
        let url = format!("{}{SIGNED_IN}/api{path}", site.web);
        let before = self.signed_in.lock().unwrap().0;
        match get(&site.session, &url, timeout, None).and_then(json) {
            Err(Unreachable::Refused(401)) => {}
            answer => return answer,
        }
        let mut signed_in = self.signed_in.lock().unwrap();
        if signed_in.0 == before {
            // else another thread has just done it
            let who = Self::sign_in(&site).map_err(|error| because(format!("Tailscale sign-in: {error}")))?;
            *signed_in = (before + 1, who);
        }
        drop(signed_in);
        get(&site.session, &url, timeout, None).and_then(json)
    }

    /// Goes through the sign-in, which ends at a page that says who signed in.
    fn sign_in(site: &Site) -> Result<String, Unreachable> {
        let start = format!("{}{SIGNED_IN}/oauth2/start", site.web);
        let mut url = Url::parse_with_params(&start, [("rd", format!("{SIGNED_IN}/oauth2/userinfo"))]).map_err(because)?;
        for _ in 0..HOPS {
            let reply = get(&site.session, url.as_str(), 10, None)?;
            match reply.header("Location") {
                Some(location) if (300..400).contains(&reply.status()) => url = within(&site.domain, &url, location)?,
                _ => return Ok(json(reply)?["email"].as_str().unwrap_or("?").to_string()),
            }
        }
        Err(because("sent round in circles"))
    }
}

/// Says how each way answers. For `delos-board sources`.
pub fn report() -> i32 {
    let fleet = Arc::new(Obelisk::new());
    match fleet.locate() {
        Ok(true) => {}
        Ok(false) => {
            let Some(name) = fleet.name() else { return 0 };
            eprintln!("no machine called {name} in this tailnet");
            return 1;
        }
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    }
    type Way<'a> = (&'a str, &'a str, &'a dyn Fn(&str) -> Result<Option<Value>, Unreachable>);
    let dispatch = |path: &str| fleet.dispatch(path, 30).map(Some);
    let ways: [Way; 6] = [
        ("front", "/node", &|path| fleet.front(path)),
        ("door", "/healthz", &|path| fleet.door(path).map(Some)),
        ("gateway", "/sched", &|path| fleet.foreman(path).map(Some)),
        ("dispatch", "/shift/live", &dispatch),
        ("dispatch", "/shift/needs", &dispatch),
        ("dispatch", "/control/graph?exceptions_only=1", &dispatch),
    ];
    let mut failed = 0;
    for (name, path, way) in ways {
        let start = Instant::now();
        let said = match way(path) {
            Ok(Some(_)) => "ok".to_string(),
            Ok(None) => "none on this machine".to_string(),
            Err(error) => {
                failed = 1;
                error.to_string()
            }
        };
        println!("{name:9} {path:33} {:5} ms  {said}", start.elapsed().as_millis());
    }
    let (times, who) = fleet.signed_in.lock().unwrap().clone();
    println!("{}", if times > 0 { format!("signed in as {who}") } else { "not signed in".into() });
    failed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_values_are_literal() {
        let text = "# TEST=ignored\nTEST=$(false)=literal\nTEST=second";
        assert_eq!(local_value(text, "TEST").as_deref(), Some("$(false)=literal"));
        assert_eq!(local_value(text, "OTHER"), None);
    }

    #[test]
    fn a_sign_in_stays_in_the_tailnet() {
        let from = Url::parse("https://obelisk.example.com/warden/oauth2/start").unwrap();
        let to = |location: &str| within("example.com", &from, location).map(|url| url.to_string());
        assert_eq!(to("https://idp.example.com/authorize?x=1").unwrap(), "https://idp.example.com/authorize?x=1");
        assert_eq!(to("/warden/oauth2/userinfo").unwrap(), "https://obelisk.example.com/warden/oauth2/userinfo");
        for out in ["https://evil.example/", "http://idp.example.com/", "https://evilexample.com/", "//evil.example/x"] {
            assert!(to(out).is_err(), "{out}");
        }
    }
}
