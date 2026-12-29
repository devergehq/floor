//! The page for people: read everything, close and reopen threads.
//!
//! Reading is open to this machine. Every change needs the sign-in: a link that works once is traded for a
//! cookie that scripts and other sites cannot use. The link goes to a terminal or to the Millryte app, never
//! to an agent's shell. That stops an agent closing threads by accident or with one command. It does not stop
//! a program that sets out to control the user's screen or browser.
use crate::caller::{self, Caller, Mac};
use crate::{app, link, notify, store::Refused, store::Store, update, Exit, Res};
use serde_json::{json, Value};
use std::io::{IsTerminal, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const COOKIE: &str = "floor_sign_in";

/// How long a link in a terminal works, and one the app asked for.
const BY_HAND: Duration = Duration::from_secs(30 * 60);
const FOR_THE_APP: Duration = Duration::from_secs(60);

/// A clock that goes on while the Mac sleeps. `Instant` stands still then, so a link would outlive its time.
fn clock() -> Duration {
    #[cfg(target_os = "macos")]
    let id = libc::CLOCK_MONOTONIC_RAW;
    #[cfg(not(target_os = "macos"))]
    let id = libc::CLOCK_BOOTTIME;
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // It cannot fail for a clock the system has.
    assert_eq!(unsafe { libc::clock_gettime(id, &mut t) }, 0);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Everything that happens to the server goes through one channel, so it does one thing at a time.
pub enum Event {
    /// The head and the body, and where the answer goes.
    Request(String, String, Sender<Answer>),
    /// A line from the app.
    Line(Value),
    /// A link the app did not take.
    Lost(String),
    /// Time to see whether it is over.
    End,
}

/// What the connections and the loop both need to know when it ends.
#[derive(Clone, Default)]
struct Ending {
    begun: Arc<AtomicBool>,
    /// Requests that have started to arrive and are not answered yet.
    open: Arc<AtomicUsize>,
}

/// Started by hand.
pub fn run(store: Store, port: u16, name: Option<&str>) -> Res<()> {
    let l = TcpListener::bind(("127.0.0.1", port))?;
    let port = l.local_addr()?.port();
    let mut site = Site::new(store, port, name.map(str::to_string));
    println!("The Floor is at http://127.0.0.1:{port}");
    if let Some(n) = name {
        println!("and, through the local proxy, https://{n}");
    }
    if std::io::stdout().is_terminal() {
        let token = site.new_link(BY_HAND)?;
        println!("Sign in to close and reopen threads. It works once, in the next 30 minutes:");
        println!("http://127.0.0.1:{port}/#sign-in={token}");
        if let Some(n) = name {
            println!("or, through the local proxy, https://{n}/#sign-in={token}");
        }
    } else {
        // Probably an agent's shell, or a file.
        println!("read-only: to close and reopen threads, run `floor serve` in your own terminal");
    }
    std::io::stdout().flush()?;
    let (tx, rx) = channel();
    accept(l, &tx, &Ending::default());
    for e in rx {
        site.handle(e, &tx);
    }
    Ok(())
}

/// Started by the app.
pub fn run_from_app() -> Res<()> {
    app::catch_term();
    let Some(start) = app::start()? else { return Ok(()) };
    caller::still(start.mac.as_ref(), caller::records()?.as_ref())?;
    let store =
        Store::open_for_the_app().map_err(|e| if e.is::<Refused>() { Exit(78, e.to_string()).into() } else { e })?;
    let port = start.listeners[0].local_addr()?.port();
    let mut site = Site::new(store, port, start.hostname);
    site.trial = app::is_trial(&start.address);
    site.address = Some(start.address);
    site.changes = start.changes;
    site.mac = start.mac;
    // First, so that no session of this Mac is taken for one from afar.
    site.had = Some(site.look_at_the_role()?.is_some());
    notify::set(&site.notices, start.changes && !site.trial);
    notify::start(&site.notices, site.mac.as_ref());
    let (tx, rx) = channel();
    let ending = Ending::default();
    app::listen_to_the_app(&tx, &ending.begun)?;
    for l in start.listeners {
        accept(l, &tx, &ending);
    }
    for e in rx {
        site.handle(e, &tx);
        if ending.begun.load(SeqCst) {
            notify::set(&site.notices, false);
        }
        if ending.begun.load(SeqCst) && ending.open.load(SeqCst) == 0 {
            break;
        }
    }
    Ok(())
}

fn accept(l: TcpListener, tx: &Sender<Event>, ending: &Ending) {
    accept_by(l, tx, ending, TcpListener::accept);
}

type Accept = fn(&TcpListener) -> std::io::Result<(TcpStream, SocketAddr)>;

fn accept_by(l: TcpListener, tx: &Sender<Event>, ending: &Ending, accept: Accept) {
    let (tx, ending) = (tx.clone(), ending.clone());
    std::thread::spawn(move || loop {
        // On a Mac, std's accept may panic instead of giving an error. That is one failed connection, and must not
        // end the only thread that listens here.
        let Ok(Ok((c, _))) = std::panic::catch_unwind(AssertUnwindSafe(|| accept(&l))) else {
            // Or out of files, or someone who shares the socket changed its mode. Neither may spin.
            let _ = l.set_nonblocking(false);
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let (tx, ending) = (tx.clone(), ending.clone());
        std::thread::spawn(move || talk(c, &tx, &ending));
    });
}

/// One connection, on a thread of its own, so one that is slow or says nothing holds up nobody else. Only the
/// answer itself is made in the loop.
fn talk(mut c: TcpStream, tx: &Sender<Event>, ending: &Ending) {
    // On macOS an accepted connection copies the listener's mode, and the timeouts need this one.
    let _ = c.set_nonblocking(false);
    let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = c.set_write_timeout(Some(Duration::from_secs(2)));
    if !c.peek(&mut [0]).is_ok_and(|n| n > 0) {
        return;
    }
    // Counted before asking whether it is over, so the loop cannot miss one that got in.
    ending.open.fetch_add(1, SeqCst);
    if !ending.begun.load(SeqCst) {
        let answer = match request(&mut c) {
            Some((head, body)) => {
                let (to, from) = channel();
                let _ = tx.send(Event::Request(head, body, to));
                from.recv().ok()
            }
            None => Some(Answer::text("400 Bad Request", "that was not a whole request")),
        };
        if let Some(a) = answer {
            a.send(&mut c);
        }
    }
    ending.open.fetch_sub(1, SeqCst);
    if ending.begun.load(SeqCst) {
        let _ = tx.send(Event::End);
    }
}

/// In safe mode only a copy's own name, because the real tools may have any other.
pub fn allow(name: &str) -> Res<()> {
    if update::safe_mode() && !name.strip_suffix(".localhost").is_some_and(app::copy_name) {
        return Err("safe mode: --hostname takes only a copy's own name, such as my-copy.localhost".into());
    }
    Ok(())
}

/// One exact name to answer to as well as the address. Not a URL, a port or a wildcard, and not `localhost`
/// or an IP address: those are this server itself, which does not speak https.
pub fn hostname(raw: &str) -> Result<String, String> {
    let label = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let name = raw.to_ascii_lowercase();
    // No real name ends in a number, so this refuses 127.0.0.1 and short forms like 127.1.
    let number = |l: &str| l.chars().all(|c| c.is_ascii_digit()) || l.starts_with("0x");
    let is_address = name.rsplit('.').next().is_some_and(number);
    if name.len() <= 253 && name != "localhost" && !is_address && name.split('.').all(label) {
        Ok(name)
    } else {
        Err("give one plain name, such as app.example.local".into())
    }
}

/// 32 random bytes from the operating system.
fn secret() -> std::io::Result<String> {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compares two secrets without stopping at the first byte that differs.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// The head and the body, if all of it arrived in time.
fn request(c: &mut TcpStream) -> Option<(String, String)> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut all = Vec::new();
    let mut buf = [0u8; 4096];
    while all.len() < 64 * 1024 {
        if let Some(at) = all.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&all[..at]).into_owned();
            let want = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            if let Some(body) = all[at + 4..].get(..want) {
                return Some((head, String::from_utf8_lossy(body).into_owned()));
            }
        }
        let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        c.set_read_timeout(Some(left)).ok()?;
        match c.read(&mut buf) {
            Ok(n) if n > 0 => all.extend_from_slice(&buf[..n]),
            _ => return None,
        }
    }
    None
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()))
}

/// The Mac and session a page request came from, if Millryte passed it on. Without the header it was made on this Mac.
fn asked_by(head: &str) -> Result<Option<Caller>, String> {
    let mut said = head
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.trim().eq_ignore_ascii_case(caller::HEADER))
        .map(|(_, v)| v.trim());
    match (said.next(), said.next()) {
        (None, _) => Ok(None),
        (Some(v), None) => Caller::read(v).map(Some),
        _ => Err("it is there twice".into()),
    }
}

pub struct Answer {
    code: &'static str,
    kind: &'static str,
    body: String,
    header: Option<(&'static str, String)>,
}

impl Answer {
    fn text(code: &'static str, body: impl Into<String>) -> Self {
        Self { code, kind: "text/plain; charset=utf-8", body: body.into(), header: None }
    }
    fn json(code: &'static str, v: &Value) -> Self {
        Self { code, kind: "application/json", body: v.to_string(), header: None }
    }
    fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.header = Some((name, value.into()));
        self
    }
    fn send(&self, c: &mut TcpStream) {
        let mut head = format!("HTTP/1.1 {}\r\n", self.code);
        // An answer with no content must not give its length.
        if !self.code.starts_with("204") {
            head += &format!("Content-Type: {}\r\nContent-Length: {}\r\n", self.kind, self.body.len());
        }
        if let Some((k, v)) = &self.header {
            head += &format!("{k}: {v}\r\n");
        }
        head += "Cache-Control: no-store\r\nX-Frame-Options: DENY\r\nConnection: close\r\n\r\n";
        let _ = c.write_all((head + &self.body).as_bytes());
    }
}

struct Site {
    store: Store,
    port: u16,
    /// The one address of the page when the app runs it. By hand it is at 127.0.0.1 and localhost.
    address: Option<String>,
    hostname: Option<String>,
    changes: bool,
    /// Whether sessions may be told what is new.
    notices: notify::Gate,
    trial: bool,
    /// This Mac, if it keeps the records for others too.
    mac: Option<Mac>,
    /// Whether the store has it.
    noted: bool,
    /// Whether it had the records at the start. Only when the app runs the page: the app starts it again.
    had: Option<bool>,
    /// Asked for each request: this Mac, if it does, and an error if it may have no store open.
    role: fn() -> Res<Option<Mac>>,
    /// Links that still work, in memory only, and when each stops.
    links: Vec<(String, Duration)>,
    clock: Box<dyn Fn() -> Duration>,
    cookies: Vec<String>,
    last_use: Option<String>,
    unsent: bool,
}

impl Site {
    fn new(store: Store, port: u16, hostname: Option<String>) -> Self {
        Self {
            store,
            port,
            address: None,
            hostname,
            changes: true,
            notices: notify::Gate::default(),
            trial: false,
            mac: None,
            noted: false,
            had: None,
            role: caller::records,
            links: vec![],
            clock: Box::new(clock),
            cookies: vec![],
            last_use: None,
            unsent: false,
        }
    }

    fn new_link(&mut self, lasts: Duration) -> Res<String> {
        let token = secret()?;
        self.links.push((token.clone(), (self.clock)() + lasts));
        Ok(token)
    }

    fn handle(&mut self, e: Event, tx: &Sender<Event>) {
        match e {
            Event::Request(head, body, to) => {
                let _ = to.send(self.answer(&head, &body));
            }
            Event::Line(v) => {
                if let Some(on) = v["changes"].as_bool() {
                    self.changes = on && !self.trial;
                    // If this Mac has another role or id by now, the next request says so.
                    let _ = self.look_at_the_role();
                    notify::set(&self.notices, self.changes);
                }
                if let Some(ticket) = v["open"].as_str() {
                    self.open(ticket, tx);
                }
            }
            Event::Lost(token) => self.links.retain(|l| l.0 != token),
            Event::End => {}
        }
    }

    /// Offers the app a new link. A copy's link is not the user's way in, so in safe mode there is none.
    fn open(&mut self, ticket: &str, tx: &Sender<Event>) {
        if update::safe_mode() {
            return app::note("safe mode: no sign-in link is sent");
        }
        let base = match (&self.hostname, &self.address) {
            (Some(n), _) => format!("https://{n}"),
            (None, Some(a)) => a.clone(),
            (None, None) => return,
        };
        let token = match self.new_link(FOR_THE_APP) {
            Ok(t) => t,
            Err(e) => return app::note(&format!("no sign-in link: {e}")),
        };
        let tx = tx.clone();
        link::offer(ticket, format!("{base}/#sign-in={token}"), move |why| {
            app::note(&format!("the sign-in link was not sent: {why}"));
            let _ = tx.send(Event::Lost(token.clone()));
        });
    }

    fn signed_in(&self, head: &str) -> bool {
        head.lines()
            .filter_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("cookie")))
            .flat_map(|(_, v)| v.split(';'))
            .filter_map(|p| p.trim().split_once('='))
            .any(|(k, v)| k == COOKIE && self.cookies.iter().any(|c| same(c, v)))
    }

    /// This Mac as `mac.json` has it now. The start line's name is as old as this program, so it counts only without.
    fn look_at_the_role(&mut self) -> Res<Option<Mac>> {
        let own = (self.role)()?;
        caller::still(self.mac.as_ref(), own.as_ref())?;
        if let Some(had) = self.had {
            caller::same_role(had, own.as_ref())?;
        }
        if own.is_some() && own != self.mac {
            (self.mac, self.noted) = (own.clone(), false);
        }
        self.note_mac();
        Ok(own)
    }

    /// Tells the store that this Mac has the records, so that rows from before get the right one after a move. Not
    /// while changes are off: the store may still be put back. If it fails, the next request tries again.
    fn note_mac(&mut self) {
        let Some(mac) = self.mac.as_ref().filter(|_| self.changes && !self.noted) else { return };
        match self.store.note(mac, true) {
            Ok(()) => self.noted = true,
            Err(e) => app::note(&format!("this Mac could not be noted in the store: {e}. Trying again")),
        }
    }

    fn answer(&mut self, head: &str, body: &str) -> Answer {
        // Who asks changes nothing here, because no change on this page is a sign-off. One that says it and cannot be
        // understood is refused all the same, and never taken for this Mac.
        let bad = |e| {
            let why = format!("the header {} does not say who is asking: {e}. Nothing was done", caller::HEADER);
            Answer::text("400 Bad Request", why)
        };
        let by = match asked_by(head) {
            Ok(by) => by,
            Err(e) => return bad(e),
        };
        let own = match self.look_at_the_role() {
            Ok(own) => own,
            Err(e) => return Answer::text("503 Service Unavailable", e.to_string()),
        };
        if let Some(Err(e)) = by.map(|c| c.held_to(own.as_ref())) {
            return bad(e);
        }
        let mut first = head.lines().next().unwrap_or("").split(' ');
        let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
        let host = header(head, "host").unwrap_or("");
        let near = ["127.0.0.1", "localhost", "[::1]"].map(|n| format!("{n}:{}", self.port));

        let named = !host.is_empty() && self.hostname.as_deref() == Some(host);
        let by_name = self.hostname.iter().map(|n| format!("https://{n}"));

        // Another site's name pointed at this machine must not read the Floor, and another site must not
        // post to it. These are the origins a change may come from at this host.
        let own: Vec<String> = match &self.address {
            None if named || near[..2].iter().any(|n| n == host) => {
                near[..2].iter().map(|n| format!("http://{n}")).chain(by_name).collect()
            }
            Some(_) if named => by_name.collect(),
            Some(a) if a.strip_prefix("http://") == Some(host) => vec![a.clone()],
            // Every development server here shares these names, and would be sent the sign-in.
            Some(a) if near.iter().any(|n| n == host) => {
                return if method != "GET" {
                    Answer::text("403 Forbidden", format!("use the page at {a}"))
                } else if !target.starts_with('/') || target.contains(char::is_control) {
                    Answer::text("400 Bad Request", "that is not a path")
                } else {
                    // Not 301: a browser would remember it, also for a Floor that runs without the app.
                    Answer::text("307 Temporary Redirect", "").with("Location", format!("{a}{target}"))
                };
            }
            Some(a) => return Answer::text("403 Forbidden", format!("open this at {a}")),
            None => {
                return Answer::text(
                    "403 Forbidden",
                    "open this at 127.0.0.1, or at the name given to serve --hostname",
                )
            }
        };
        match (method, target) {
            ("GET", "/") => {
                Answer { kind: "text/html; charset=utf-8", ..Answer::text("200 OK", include_str!("page.html")) }
            }
            ("GET", "/health") => self.health(),
            ("GET", "/wall") => match self.store.wall() {
                Ok(mut v) => {
                    v["signed_in"] = json!(self.signed_in(head));
                    v["changes"] = json!(self.changes);
                    v["from_app"] = json!(self.address.is_some());
                    Answer::json("200 OK", &v)
                }
                Err(e) => Answer::text("400 Bad Request", e.to_string()),
            },
            ("GET" | "HEAD", _) => Answer::text("404 Not Found", "not here"),
            _ => self.post(method, target, head, body, &own),
        }
    }

    fn post(&mut self, method: &str, target: &str, head: &str, body: &str, own: &[String]) -> Answer {
        if !header(head, "origin").is_some_and(|o| own.iter().any(|m| m == o)) {
            return Answer::text("403 Forbidden", "use the page");
        }
        let kind = header(head, "content-type").unwrap_or("").split(';').next().unwrap_or("").trim();
        if !kind.eq_ignore_ascii_case("application/json") {
            return Answer::text("415 Unsupported Media Type", "send JSON");
        }
        let data: Value = serde_json::from_str(body).unwrap_or_default();
        // These two change no record.
        match (method, target) {
            ("POST", "/sign-in") => return self.sign_in(data["token"].as_str().unwrap_or("")),
            ("POST", "/use") => {
                let Some(unsent) = data["unsent"].as_bool() else {
                    return Answer::text("400 Bad Request", "`unsent` must be true or false");
                };
                self.unsent = unsent;
                self.last_use = self.store.now().ok();
                return Answer::text("204 No Content", "");
            }
            _ => {}
        }
        if !self.changes {
            return Answer::text("503 Service Unavailable", "updating, try again in a moment").with("Retry-After", "5");
        }
        if !self.signed_in(head) {
            return Answer::text("403 Forbidden", format!("this page is read-only here: {}", self.way_in()));
        }
        let id = data["id"].as_i64().unwrap_or(0);
        let done = match (method, target) {
            ("POST", "/close") => self.store.close(id, "the user", data["why"].as_str().unwrap_or("")),
            ("POST", "/reopen") => self.store.reopen(id),
            _ => return Answer::text("404 Not Found", "not here"),
        };
        match done {
            Ok(v) => Answer::json("200 OK", &v),
            Err(e) => Answer::text("400 Bad Request", e.to_string()),
        }
    }

    fn way_in(&self) -> &'static str {
        match self.address {
            Some(_) => "open the Floor from the Millryte menu to sign in",
            None => "run `floor serve` in your own terminal and open the sign-in link it prints",
        }
    }

    fn sign_in(&mut self, token: &str) -> Answer {
        let now = (self.clock)();
        self.links.retain(|l| l.1 > now);
        let Some(at) = self.links.iter().position(|l| same(&l.0, token)) else {
            return Answer::text("403 Forbidden", "that sign-in link was used already or is too old");
        };
        self.links.remove(at);
        match secret() {
            Ok(cookie) => {
                // Not `Secure`: the page is plain http on this machine. It ends with the browser or the server.
                let set = format!("{COOKIE}={cookie}; HttpOnly; SameSite=Strict; Path=/");
                self.cookies.push(cookie);
                Answer::json("200 OK", &json!({ "signed_in": true })).with("Set-Cookie", set)
            }
            Err(e) => Answer::text("500 Internal Server Error", e.to_string()),
        }
    }

    fn health(&self) -> Answer {
        let mut v = json!({ "agreement": 1, "tool": "floor", "version": env!("CARGO_PKG_VERSION"), "status": "ok",
            "pid": std::process::id(), "safe_mode": update::safe_mode(), "changes": self.changes,
            "last_use": self.last_use, "unsent": self.unsent });
        match self.store.health() {
            Ok(mut s) => {
                if self.mac.is_some() {
                    v["old_rows_mac"] = s["old_rows_mac"].take();
                }
                s.as_object_mut().expect("an object").remove("old_rows_mac");
                v["store"] = s;
                Answer::json("200 OK", &v)
            }
            Err(e) => {
                v["status"] = json!("failing");
                v["error"] = json!(format!("The store cannot be read: {e}"));
                v["store"] = json!({ "path": self.store.path() });
                Answer::json("503 Service Unavailable", &v)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewEntry;

    fn site(address: Option<&str>) -> (Site, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Site::new(Store::at(dir.path().join("f.db")).unwrap(), 4777, Some("app.floor.test".into()));
        s.address = address.map(str::to_string);
        s.role = || Ok(None);
        (s, dir)
    }

    fn post(s: &mut Site, path: &str, host: &str, origin: &str, more: &str, body: &str) -> Answer {
        let head =
            format!("POST {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: application/json{more}");
        s.answer(&head, body)
    }

    /// Signs in, and gives the header that proves it.
    fn cookie(s: &mut Site, host: &str, origin: &str) -> String {
        let token = s.new_link(FOR_THE_APP).unwrap();
        let a = post(s, "/sign-in", host, origin, "", &json!({ "token": token }).to_string());
        assert_eq!(a.code, "200 OK", "{}", a.body);
        let (k, v) = a.header.unwrap();
        assert!(k == "Set-Cookie" && v.contains("; HttpOnly; SameSite=Strict; Path=/"), "{v}");
        format!("\r\nCookie: theme=dark; {}", v.split(';').next().unwrap())
    }

    #[test]
    fn a_failed_accept_does_not_end_the_listening() {
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        fn fails_first(l: &TcpListener) -> std::io::Result<(TcpStream, SocketAddr)> {
            let got = l.accept();
            assert!(SEEN.fetch_add(1, SeqCst) > 0, "this test makes the first one fail");
            got
        }
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let (tx, rx) = channel();
        accept_by(l, &tx, &Ending::default(), fails_first);
        let ask = move || {
            let mut c = TcpStream::connect(at)?;
            c.set_read_timeout(Some(Duration::from_secs(5)))?;
            write!(c, "GET /health HTTP/1.1\r\nHost: 127.0.0.1:4777\r\n\r\n")?;
            let mut answer = String::new();
            c.read_to_string(&mut answer).map(|_| answer)
        };
        let visits = std::thread::spawn(move || [ask(), ask()]);
        let (mut s, _d) = site(None);
        while !visits.is_finished() {
            if let Ok(e) = rx.recv_timeout(Duration::from_millis(20)) {
                s.handle(e, &tx);
            }
        }
        let [failed, next] = visits.join().unwrap();
        assert!(!failed.is_ok_and(|a| a.contains("200 OK")));
        assert!(next.expect("somebody still listens").starts_with("HTTP/1.1 200 OK"));
    }

    #[test]
    fn a_link_works_once_and_for_its_time_only() {
        let (mut s, _d) = site(None);
        let (host, origin) = ("127.0.0.1:4777", "http://127.0.0.1:4777");
        let trade = |t: &str, s: &mut Site| {
            post(s, "/sign-in", host, origin, "", &json!({ "token": t }).to_string()).code.to_string()
        };
        let token = s.new_link(FOR_THE_APP).unwrap();
        assert_eq!(trade("", &mut s), "403 Forbidden");
        assert_eq!(trade(&"0".repeat(64), &mut s), "403 Forbidden");
        assert_eq!(trade(&token, &mut s), "200 OK", "a wrong guess does not spend it");
        assert_eq!(trade(&token, &mut s), "403 Forbidden");
        for (lasts, seconds) in [(BY_HAND, 1800), (FOR_THE_APP, 60)] {
            for (after, code) in [(seconds - 1, "200 OK"), (seconds, "403 Forbidden")] {
                s.clock = Box::new(|| Duration::from_secs(1000));
                let token = s.new_link(lasts).unwrap();
                s.clock = Box::new(move || Duration::from_secs(1000 + after));
                assert_eq!(trade(&token, &mut s), code, "{seconds} seconds, after {after}");
            }
        }
        s.clock = Box::new(clock);
        let lost = s.new_link(BY_HAND).unwrap();
        s.handle(Event::Lost(lost.clone()), &channel().0);
        assert_eq!(trade(&lost, &mut s), "403 Forbidden", "the app did not take it");
        let token = s.new_link(BY_HAND).unwrap();
        let more = format!("\r\nCookie: {COOKIE}={token}");
        assert_eq!(post(&mut s, "/close", host, origin, &more, "{}").code, "403 Forbidden", "a token is not a cookie");
    }

    #[test]
    fn with_the_app_a_change_needs_the_sign_in_at_the_pages_own_address() {
        let (mut s, _d) = site(Some("http://floor.localhost:4777"));
        let own = ("floor.localhost:4777", "http://floor.localhost:4777");
        let name = ("app.floor.test", "https://app.floor.test");
        for (host, origin) in [own, name] {
            let c = cookie(&mut s, host, origin);
            let mut code =
                |host: &str, origin: &str, c: &str| post(&mut s, "/reopen", host, origin, c, "{\"id\":1}").code;
            assert_eq!(code(host, origin, &c), "200 OK");
            assert_eq!(code(host, origin, ""), "403 Forbidden", "not signed in");
            assert_eq!(code(host, "http://127.0.0.1:4777", &c), "403 Forbidden");
            for near in ["127.0.0.1:4777", "localhost:4777", "[::1]:4777"] {
                assert_eq!(code(near, &format!("http://{near}"), &c), "403 Forbidden", "{near}");
            }
        }
        let c = cookie(&mut s, own.0, own.1);
        assert_eq!(post(&mut s, "/reopen", own.0, name.1, &c, "{\"id\":1}").code, "403 Forbidden", "mixed");
        assert_eq!(post(&mut s, "/elsewhere", own.0, own.1, &c, "{}").code, "404 Not Found");
        s.handle(Event::Line(json!({ "changes": false })), &channel().0);
        let a = post(&mut s, "/reopen", own.0, own.1, &c, "{\"id\":1}");
        assert_eq!((a.code, a.header), ("503 Service Unavailable", Some(("Retry-After", "5".into()))));
        s.handle(Event::Line(json!({ "changes": true, "unknown": 1 })), &channel().0);
        assert_eq!(post(&mut s, "/reopen", own.0, own.1, &c, "{\"id\":1}").code, "200 OK");
    }

    /// Every request that is not a GET or a HEAD, as `METHOD /path`, read from the arms that answer them above.
    fn changes() -> Vec<String> {
        let code = include_str!("serve.rs");
        let from = code.find("\n    fn answer(").expect("where the requests are answered");
        let code = &code[from..from + code[from..].find("\n    fn way_in(").expect("where that ends")];
        let words = |s: &str| s.split('"').skip(1).step_by(2).map(str::to_string).collect::<Vec<_>>();
        // Only words in quotation marks. A name in their place could be any path.
        let plain = |s: &str| {
            s.split(" | ").all(|w| w.len() > 2 && w.matches('"').count() == 2 && w.starts_with('"') && w.ends_with('"'))
        };
        let (mut all, mut paths) = (vec![], 0);
        for line in code.lines() {
            let Some(arm) = line.trim().strip_prefix('(').filter(|l| l.contains(" => ")) else { continue };
            let arm = arm.split_once(") =>").or(arm.split_once(") if ")).and_then(|(arm, _)| arm.split_once(", "));
            let (method, path) = arm.unwrap_or_else(|| panic!("this does not read {line}"));
            let changes: Vec<_> = words(method).into_iter().filter(|m| m != "GET" && m != "HEAD").collect();
            assert!(plain(method) && (plain(path) || path == "_" && changes.is_empty()), "this does not read {line}");
            for path in words(path) {
                paths += 1;
                all.extend(changes.iter().map(|m| format!("{m} {path}")));
            }
        }
        assert_eq!(paths, code.matches("\"/").count(), "a path is answered in a way that this does not read");
        all.sort();
        all
    }

    #[test]
    fn the_list_of_the_pages_changes_is_the_one_in_the_code() {
        // Millryte compares this file with its own list of what a joined Mac may send.
        assert_eq!(include_str!("../docs/page-changes.txt"), changes().join("\n") + "\n", "bring the file up to date");
    }

    /// Everything in every table.
    fn rows(s: &Site) -> Vec<String> {
        let c = rusqlite::Connection::open(s.store.path()).unwrap();
        let mut q = c.prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name").unwrap();
        let tables: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        let mut all = vec![];
        for t in tables {
            let mut q = c.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
            let n = q.column_count();
            let line = |r: &rusqlite::Row| (0..n).map(|i| r.get::<_, rusqlite::types::Value>(i)).collect();
            let found =
                q.query_map([], line).unwrap().map(|r: rusqlite::Result<Vec<_>>| format!("{t}: {:?}", r.unwrap()));
            all.extend(found);
        }
        all
    }

    /// Millryte tells a page on another Mac that nothing was done when it knows only that the answer was one of these.
    /// The Floor gives no 401 and no 413.
    #[test]
    fn a_403_and_a_415_never_come_after_a_write() {
        let (mut s, _d) = site(Some("http://floor.localhost:4777"));
        s.role = || Ok(Some(Mac { id: caller::tests::TOWER.into(), name: "Tower".into() }));
        let me = s.store.join("test", Some("bakery"), "oven", &[]).and_then(|_| s.store.me("test")).unwrap();
        for body in ["open", "closed"] {
            s.store.post(&me, NewEntry { kind: "say", body: body.into(), ..Default::default() }).unwrap();
        }
        s.store.close(2, "the user", "done").unwrap();
        let (host, origin) = ("floor.localhost:4777", "http://floor.localhost:4777");
        let from = json!({ "format": 1, "mac": caller::tests::LAPTOP, "mac_name": "Laptop", "here": false });
        let from = format!("\r\n{}: {from}", caller::HEADER);
        // The first request of all notes which Mac has the records. That is no change that somebody asked for.
        let signed_in = cookie(&mut s, host, origin) + &from;
        for line in include_str!("../docs/page-changes.txt").lines() {
            let (method, path) = line.split_once(' ').unwrap();
            let id = if path == "/close" { 1 } else { 2 };
            let link = s.new_link(BY_HAND).unwrap();
            let body = json!({ "id": id, "why": "done", "token": link, "unsent": true }).to_string();
            let mut ask = |host: &str, origin: &str, kind: &str, more: &str, body: &str| {
                let head = format!(
                    "{method} {path} HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: {kind}{more}"
                );
                let before = (rows(&s), s.links.len(), s.cookies.len(), s.unsent);
                let code = s.answer(&head, body).code;
                (code, before == (rows(&s), s.links.len(), s.cookies.len(), s.unsent))
            };
            let refused = ("403 Forbidden", true);
            assert_eq!(ask(host, "http://elsewhere.test", "application/json", &signed_in, &body), refused, "{line}");
            assert_eq!(ask("elsewhere.test", origin, "application/json", &signed_in, &body), refused, "{line}");
            assert_eq!(ask("127.0.0.1:4777", origin, "application/json", &signed_in, &body), refused, "{line}");
            let kind = ask(host, origin, "text/plain", &signed_in, &body);
            assert_eq!(kind, ("415 Unsupported Media Type", true), "{line}");
            match path {
                "/sign-in" => assert_eq!(ask(host, origin, "application/json", &from, "{}"), refused, "{line}"),
                // It needs no sign-in.
                "/use" => {}
                _ => assert_eq!(ask(host, origin, "application/json", &from, &body), refused, "{line}"),
            }
            // An error of the store can come after a write, so it is neither of the two.
            if path == "/close" {
                let none = body.replace("\"id\":1", "\"id\":99");
                assert_eq!(ask(host, origin, "application/json", &signed_in, &none).0, "400 Bad Request", "{line}");
            }
            // The same request does change something once nothing is wrong with it. So this test would see it.
            let (code, unchanged) = ask(host, origin, "application/json", &signed_in, &body);
            assert!(code.starts_with("20") && !unchanged, "{line}: {code}");
        }
    }

    #[test]
    fn a_redirect_cannot_carry_a_header() {
        let (mut s, _d) = site(Some("http://floor.localhost:4777"));
        let a = s.answer("GET /a\rSet-Cookie:x HTTP/1.1\r\nHost: localhost:4777", "");
        assert_eq!(a.code, "400 Bad Request");
    }

    #[test]
    fn the_pages_other_name_is_one_plain_name() {
        for bad in ["", "localhost", "127.0.0.1", "127.1", "a..b", "-a.b", "https://a.b", "a.b:80", "*.b", "0x7f.0x1"] {
            assert!(hostname(bad).is_err(), "{bad}");
        }
        assert_eq!(hostname("App.Floor.Local").unwrap(), "app.floor.local");
    }
}
