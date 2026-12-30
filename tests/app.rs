//! Plays the Millryte app: hands over two listeners and a pipe, moves its journal, and looks at what the Floor
//! does. Every test has a store, a folder and a port of its own.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const MS: Duration = Duration::from_millis(1);
const VERSION: i64 = 7;

fn floor(dir: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_floor"));
    c.current_dir(dir).env("HOME", dir).env("FLOOR_DB", dir.join("f.db")).env("FLOOR_AGENT", "me").args(args);
    for v in [
        "CLAUDE_CODE_SESSION_ID",
        "MILLRYTE_LOCK_FD",
        "MILLRYTE_SWAPS",
        "MILLRYTE_SAFE_MODE",
        "MILLRYTE_HOME",
        "MILLRYTE_CALLER",
    ] {
        c.env_remove(v);
    }
    c
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&[&o.stdout[..], &o.stderr[..]].concat()).into_owned()
}

fn ok(mut c: Command) -> String {
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    text(&o)
}

/// A store with one thread in it.
fn dir() -> TempDir {
    let d = tempfile::tempdir().unwrap();
    ok(floor(d.path(), &["join", "--project", "p", "--area", "me"]));
    ok(floor(d.path(), &["say", "soup"]));
    d
}

fn soon(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !f() {
        if start.elapsed() > limit {
            return false;
        }
        std::thread::sleep(20 * MS);
    }
    true
}

/// Lets the program inherit these files under these numbers. Once for each program, with all of them: a second
/// call could put a file on a number that the first still reads from.
fn hand_over(c: &mut Command, files: Vec<(i32, i32)>) {
    unsafe {
        c.pre_exec(move || {
            // Copies first, well out of the way, so that none lands on another's number.
            let high: Vec<i32> = files.iter().map(|(from, _)| libc::fcntl(*from, libc::F_DUPFD, 100)).collect();
            for (from, (_, to)) in high.into_iter().zip(&files) {
                if from < 0 || libc::dup2(from, *to) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::close(from);
            }
            Ok(())
        });
    }
}

struct App {
    port: u16,
    name: String,
    listeners: [TcpListener; 2],
    tool: Child,
}

impl App {
    fn hold() -> [TcpListener; 2] {
        loop {
            let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
            if let Ok(v6) = TcpListener::bind(("::1", v4.local_addr().unwrap().port())) {
                return [v4, v6];
            }
        }
    }
    fn line(port: u16) -> Value {
        json!({ "agreement": 1, "ports": [3, 4], "address": format!("http://floor.localhost:{port}"),
            "hostname": "app.floor.test", "changes": true, "end_sign_ins": false, "new_field": 1 })
    }
    fn spawn(listeners: &[TcpListener; 2], c: Command, line: &str) -> Child {
        Self::spawn_with(listeners, c, line, &[])
    }
    fn spawn_with(listeners: &[TcpListener; 2], mut c: Command, line: &str, more: &[(i32, i32)]) -> Child {
        hand_over(&mut c, [&[(listeners[0].as_raw_fd(), 3), (listeners[1].as_raw_fd(), 4)], more].concat());
        let mut tool = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let _ = tool.stdin.as_mut().unwrap().write_all(line.as_bytes());
        tool
    }
    fn start_with(c: Command) -> Self {
        Self::start_as(c, "floor", false)
    }
    fn start_as(c: Command, name: &str, copy: bool) -> Self {
        Self::start_holding(c, name, copy, &[])
    }
    fn start_holding(c: Command, name: &str, copy: bool, more: &[(i32, i32)]) -> Self {
        let listeners = Self::hold();
        let port = listeners[0].local_addr().unwrap().port();
        // The app answers here itself while the tool is stopped, and may leave this mode behind.
        listeners.iter().for_each(|l| l.set_nonblocking(true).unwrap());
        let mut line = Self::line(port);
        line["address"] = json!(format!("http://{name}.localhost:{port}"));
        if copy {
            line["hostname"] = Value::Null;
            line["changes"] = json!(false);
        }
        let tool = Self::spawn_with(&listeners, c, &format!("{line}\n"), more);
        Self { port, name: name.into(), listeners, tool }
    }
    /// In safe mode, at this name.
    fn copy(d: &TempDir, name: &str) -> Self {
        let mut c = floor(d.path(), &["serve", "--from-app"]);
        c.env("MILLRYTE_SAFE_MODE", "1");
        Self::start_as(c, name, true)
    }
    fn start(d: &TempDir) -> Self {
        Self::start_with(floor(d.path(), &["serve", "--from-app"]))
    }
    fn own(&self) -> String {
        format!("{}.localhost:{}", self.name, self.port)
    }
    fn tell(&mut self, line: &str) {
        writeln!(self.tool.stdin.as_mut().unwrap(), "{line}").unwrap();
    }
    fn at(&self) -> [SocketAddr; 2] {
        [0, 1].map(|i| self.listeners[i].local_addr().unwrap())
    }
    fn send(&self, to: SocketAddr, first: &str, host: &str, more: &str, body: &str) -> String {
        let mut s = TcpStream::connect(to).unwrap();
        // The test holds the ports, so a Floor that has ended would leave this waiting for ever.
        s.set_read_timeout(Some(10_000 * MS)).unwrap();
        let n = body.len();
        write!(s, "{first} HTTP/1.1\r\nHost: {host}\r\n{more}Content-Length: {n}\r\n\r\n{body}").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }
    fn post(&self, path: &str, body: &str) -> String {
        let more = format!("Origin: http://{}\r\nContent-Type: application/json\r\n", self.own());
        self.send(self.at()[0], &format!("POST {path}"), &self.own(), &more, body)
    }
    fn health(&self) -> (String, Value) {
        let r = self.send(self.at()[1], "GET /health", &self.own(), "", "");
        let (head, body) = r.split_once("\r\n\r\n").unwrap();
        (head.lines().next().unwrap().to_string(), serde_json::from_str(body).unwrap())
    }
    /// Closes the pipe, and gives everything it wrote.
    fn end(mut self) -> (Option<i32>, String) {
        drop(self.tool.stdin.take());
        let o = self.tool.wait_with_output().unwrap();
        (o.status.code(), text(&o))
    }
}

// ---------------------------------------------------------------- the start line, the ports and the names

#[test]
fn every_name_gets_its_answer_on_both_addresses() {
    let d = dir();
    let app = App::start(&d);
    let (own, p) = (app.own(), app.port);
    for to in app.at() {
        let get = |host: &str| app.send(to, "GET /wall?a=b", host, "", "");
        assert!(app.send(to, "GET /wall", &own, "", "").starts_with("HTTP/1.1 200"), "{to}");
        assert!(app.send(to, "GET /wall", "app.floor.test", "", "").starts_with("HTTP/1.1 200"), "{to}");
        for near in ["127.0.0.1", "localhost", "[::1]"] {
            let near = format!("{near}:{p}");
            let r = get(&near);
            assert!(r.starts_with("HTTP/1.1 307") && r.contains("Cache-Control: no-store"), "{r}");
            assert!(r.contains(&format!("\r\nLocation: http://{own}/wall?a=b\r\n")), "{r}");
            let from = format!("Origin: http://{near}\r\nContent-Type: application/json\r\n");
            for path in ["/close", "/sign-in", "/use"] {
                let r = app.send(to, &format!("POST {path}"), &near, &from, "{\"unsent\":true}");
                assert!(r.starts_with("HTTP/1.1 403"), "{r}");
            }
        }
        for other in ["evil.test", "floor.localhost", "x.app.floor.test", &format!("floor.localhost.evil.test:{p}"), ""]
        {
            assert!(get(other).starts_with("HTTP/1.1 403"), "{other}");
        }
    }
    assert_eq!(app.end().0, Some(0));
}

#[test]
fn a_wrong_start_line_or_listener_ends_with_64_and_no_start_line_with_0() {
    let d = dir();
    let l = App::hold();
    let port = l[0].local_addr().unwrap().port();
    let run = |line: String, l: &[TcpListener; 2]| {
        let mut t = App::spawn(l, floor(d.path(), &["serve", "--from-app"]), &line);
        // One that is wrong ends by itself. The pipe is still open here.
        if line.ends_with('\n') {
            assert!(soon(5000 * MS, || t.try_wait().unwrap().is_some()), "{line}");
        }
        drop(t.stdin.take());
        let o = t.wait_with_output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let with = |k: &str, v: Value| {
        let mut l = App::line(port);
        l[k] = v;
        format!("{l}\n")
    };
    assert_eq!(run(String::new(), &l).0, Some(0));
    assert_eq!(run("{\"agreement\":1,".into(), &l).0, Some(0), "it went while writing");
    for bad in [
        "hello\n".to_string(),
        with("agreement", json!(2)),
        with("changes", Value::Null),
        with("hostname", json!("localhost")),
        with("ports", json!([3])),
        with("ports", json!([3, 3])),
        with("ports", json!([3, 77])),
        with("ports", json!([0, 1])),
        with("address", json!("http://floor.localhost:1")),
        with("address", json!(format!("https://floor.localhost:{port}"))),
        with("address", json!(format!("http://floor.localhost:{port}/"))),
        with("address", json!(format!("http://evil.test:{port}"))),
        with("address", json!(format!("http://127.0.0.1:{port}"))),
    ] {
        let (code, said) = run(bad.clone(), &l);
        assert_eq!(code, Some(64), "{bad}{said}");
        assert!(said.lines().last().unwrap().contains("the start line is wrong"), "{said}");
    }
    // Listeners that are not on this Mac only, or not at one port.
    let wide = TcpListener::bind("0.0.0.0:0").unwrap();
    let wide_port = wide.local_addr().unwrap().port();
    assert_eq!(run(format!("{}\n", App::line(wide_port)), &[wide.try_clone().unwrap(), wide]).0, Some(64));
    let other = [l[0].try_clone().unwrap(), App::hold().into_iter().nth(1).unwrap()];
    assert_eq!(run(with("changes", json!(true)), &other).0, Some(64));
}

/// Every cell of "Which address a tool accepts". The listeners work, so only the address can be wrong.
#[test]
fn it_starts_only_at_an_address_that_is_its_to_use() {
    let d = dir();
    let l = App::hold();
    let port = l[0].local_addr().unwrap().port();
    let starts = |safe: bool, change: &dyn Fn(&mut Value)| {
        let mut line = App::line(port);
        line["hostname"] = Value::Null;
        change(&mut line);
        let mut c = floor(d.path(), &["serve", "--from-app"]);
        c.env("MILLRYTE_SAFE_MODE", if safe { "1" } else { "0" });
        let mut t = App::spawn(&l, c, &format!("{line}\n"));
        let mut s = TcpStream::connect(l[0].local_addr().unwrap()).unwrap();
        let host = line["address"].as_str().unwrap().replace("http://", "");
        write!(s, "GET /health HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        s.set_read_timeout(Some(20 * MS)).unwrap();
        let mut up = false;
        let known = soon(8000 * MS, || {
            up = s.read(&mut [0; 9]).is_ok_and(|n| n > 0);
            up || t.try_wait().unwrap().is_some()
        });
        assert!(known, "{line}");
        drop(t.stdin.take());
        let code = t.wait().unwrap().code();
        // The next one must not find this connection waiting.
        if !up {
            assert_eq!(code, Some(64), "{line}");
            l[0].set_nonblocking(true).unwrap();
            while l[0].accept().is_ok() {}
        }
        up
    };
    let long = "a".repeat(63);
    let too_long = "a".repeat(64);
    // The name, and whether it starts: without safe mode, in it with changes off, and with changes on.
    for (name, plain, safe_off, safe_on) in [
        ("floor", true, true, false),
        ("drafting-desk", false, false, false),
        ("review-desk", false, false, false),
        ("rulebook", false, false, false),
        ("dd-1642", false, true, true),
        (&long, false, true, true),
        (&too_long, false, false, false),
        ("a.b", false, false, false),
        ("x.floor", false, false, false),
        ("-a", false, false, false),
        ("a-", false, false, false),
        ("A", false, false, false),
        ("Floor", false, false, false),
        ("a_b", false, false, false),
        ("", false, false, false),
    ] {
        let at = |changes: bool| {
            move |v: &mut Value| {
                v["address"] = json!(format!("http://{name}.localhost:{port}"));
                v["changes"] = json!(changes);
            }
        };
        assert_eq!(starts(false, &at(true)), plain, "{name}");
        assert_eq!(starts(false, &at(false)), plain, "{name}, changes off");
        assert_eq!(starts(true, &at(false)), safe_off, "{name}, safe mode, changes off");
        assert_eq!(starts(true, &at(true)), safe_on, "{name}, safe mode, changes on");
    }
    for safe in [false, true] {
        assert!(!starts(safe, &|v| {
            v["address"] = json!("http://floor.localhost:1");
            v["changes"] = json!(false);
        }));
    }
    for name in ["app.floor.test", "my-copy.localhost"] {
        assert!(!starts(true, &|v| {
            v["address"] = json!(format!("http://my-copy.localhost:{port}"));
            v["hostname"] = json!(name);
        }));
    }
}

#[test]
fn a_trial_stays_without_changes_and_a_copy_does_as_it_is_told() {
    let d = dir();
    for (name, obeys) in [("floor", false), ("my-copy", true)] {
        let mut app = App::copy(&d, name);
        app.tell("{\"changes\":true}");
        // Only answered after the line before it was read.
        app.tell("{\"open\":\"T1\"}");
        assert_eq!(soon(1500 * MS, || app.health().1["changes"] == true), obeys, "{name}");
        app.end();
    }
}

#[test]
fn by_hand_a_copy_takes_only_a_name_of_its_own() {
    let d = dir();
    for name in ["floor.localhost", "review-desk.localhost", "app.floor.local", "a.b.localhost", "my-copy"] {
        let mut c = floor(d.path(), &["serve", "--port", "0", "--hostname", name]);
        let t = c.env("MILLRYTE_SAFE_MODE", "1").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let (code, said) = done(t);
        assert!(code == Some(1) && said.starts_with("floor: safe mode: --hostname"), "{name} {said}");
    }
    for (name, safe) in [("my-copy.localhost", "1"), ("app.floor.local", "0")] {
        let mut c = floor(d.path(), &["serve", "--port", "0", "--hostname", name]);
        let mut t = c.env("MILLRYTE_SAFE_MODE", safe).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(t.stdout.take().unwrap()).read_line(&mut line).unwrap();
        t.kill().unwrap();
        t.wait().unwrap();
        assert!(line.starts_with("The Floor is at"), "{name}: {line}");
    }
}

#[test]
fn nothing_it_was_handed_would_reach_a_program_it_started() {
    let d = dir();
    let home = Home::new();
    let mut c = floor(d.path(), &["serve", "--from-app"]);
    // The lock as well, which the app itself does not hand on.
    let lock = home.lock(&mut c, 0);
    let app = App::start_holding(c, "floor", true, &[(lock.as_raw_fd(), 9)]);
    drop(lock);
    app.health();
    let pid = app.tool.id().to_string();
    let out = Command::new("/usr/sbin/lsof").args(["-nP", "+fg", "-a", "-d", "3,4,9", "-p", &pid]).output().unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    let rows: Vec<&str> = out.lines().skip(1).collect();
    assert_eq!(rows.len(), 3, "{out}");
    // CX is lsof's word for close-on-exec.
    assert!(rows.iter().all(|r| r.contains(";CX ") || r.contains(",CX ")), "{out}");
    app.end();
}

#[test]
fn a_slow_or_silent_program_holds_nobody_up() {
    let d = dir();
    long_posts(&d);
    let app = App::start(&d);
    app.health();
    let hold = |say: &str| {
        let mut s = TcpStream::connect(app.at()[0]).unwrap();
        s.write_all(say.as_bytes()).unwrap();
        s
    };
    // Someone who asks for a lot and never reads it. Making the answer takes a while, so wait until it comes.
    let unread = hold(&format!("GET /wall HTTP/1.1\r\nHost: {}\r\n\r\n", app.own()));
    unread.set_read_timeout(Some(20_000 * MS)).unwrap();
    assert_eq!(unread.peek(&mut [0]).unwrap(), 1);
    let quick = |what: &str| {
        // Each address has its own thread that accepts, so the one that is held has to be asked too.
        for to in app.at() {
            let start = Instant::now();
            let answer = app.send(to, "GET /health", &app.own(), "", "");
            assert!(answer.starts_with("HTTP/1.1 200"), "{what}: {answer}");
            // Each of these would be waited for for 2 seconds if it was in the way.
            assert!(start.elapsed() < 1500 * MS, "{what}, {to}: {:?}", start.elapsed());
        }
    };
    quick("an answer that is not read");
    let _half: Vec<TcpStream> = (0..3).map(|_| hold("GET / HTTP/1.1\r\n")).collect();
    let _silent: Vec<TcpStream> = (0..3).map(|_| hold("")).collect();
    std::thread::sleep(100 * MS);
    quick("half a request, and nothing at all");
}

#[test]
fn a_mode_the_app_leaves_on_the_ports_does_not_cut_requests_short() {
    let d = dir();
    let app = App::start(&d);
    app.health();
    app.listeners.iter().for_each(|l| l.set_nonblocking(true).unwrap());
    for to in app.at() {
        let mut s = TcpStream::connect(to).unwrap();
        write!(s, "GET /wall HTTP/1.1\r\n").unwrap();
        std::thread::sleep(300 * MS);
        write!(s, "Host: {}\r\n\r\n", app.own()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        // This one was accepted in whatever mode the first left.
        assert_eq!(app.health().1["status"], "ok");
    }
}

// ---------------------------------------------------------------- stopping

/// Starts a request and sends only half of it, stops the Floor in the given way, and sends the rest.
fn stop_in_the_middle(how: impl FnOnce(&mut App)) {
    let d = dir();
    let mut app = App::start(&d);
    app.health();
    let mut s = TcpStream::connect(app.at()[1]).unwrap();
    write!(s, "GET /wall HTTP/1.1\r\n").unwrap();
    std::thread::sleep(300 * MS);
    how(&mut app);
    std::thread::sleep(500 * MS);
    assert!(app.tool.try_wait().unwrap().is_none(), "it finishes the answer first");
    write!(s, "Host: {}\r\n\r\n", app.own()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let body = out.split_once("\r\n\r\n").unwrap().1;
    assert_eq!(serde_json::from_str::<Value>(body).unwrap()["entries"][0]["body"], "soup");
    assert!(soon(1000 * MS, || app.tool.try_wait().unwrap().is_some()));
    assert_eq!(app.tool.wait().unwrap().code(), Some(0));
    assert!(!d.path().join("f.db-wal").exists(), "the store was closed");
}

fn term(app: &App) {
    assert_eq!(unsafe { libc::kill(app.tool.id() as i32, libc::SIGTERM) }, 0);
}

#[test]
fn it_ends_with_its_input_after_the_answer_it_is_giving() {
    stop_in_the_middle(|app| drop(app.tool.stdin.take()));
}

#[test]
fn sigterm_means_the_same_and_a_second_one_changes_nothing() {
    stop_in_the_middle(|app| {
        term(app);
        std::thread::sleep(100 * MS);
        term(app);
    });
}

/// Makes the wall far too long for a socket to hold.
fn long_posts(d: &TempDir) {
    let c = rusqlite::Connection::open(d.path().join("f.db")).unwrap();
    c.execute_batch("BEGIN").unwrap();
    for _ in 0..300 {
        c.execute(
            "INSERT INTO entries (agent_id,project,area,kind,body) VALUES (1,'p','me','say',?1)",
            ["x".repeat(20_000)],
        )
        .unwrap();
    }
    c.execute_batch("COMMIT").unwrap();
}

#[test]
fn an_answer_that_takes_too_long_does_not_keep_it() {
    let d = dir();
    long_posts(&d);
    let mut app = App::start(&d);
    app.health();
    let mut s = TcpStream::connect(app.at()[0]).unwrap();
    write!(s, "GET /wall HTTP/1.1\r\nHost: {}\r\n\r\n", app.own()).unwrap();
    // Reads, but so slowly that it would take a minute.
    std::thread::spawn(move || {
        let mut buf = vec![0; 100_000];
        while s.read(&mut buf).is_ok_and(|n| n > 0) {
            std::thread::sleep(500 * MS);
        }
    });
    std::thread::sleep(500 * MS);
    let start = Instant::now();
    drop(app.tool.stdin.take());
    assert!(soon(5000 * MS, || app.tool.try_wait().unwrap().is_some()));
    assert!((2500 * MS..4000 * MS).contains(&start.elapsed()), "{:?}", start.elapsed());
    assert_eq!(app.tool.wait().unwrap().code(), Some(0));
}

#[test]
fn by_hand_it_does_not_end_with_its_input_and_gives_a_file_no_link() {
    let d = dir();
    let mut t = floor(d.path(), &["serve", "--port", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Longer than the app's tools have for their last answer.
    std::thread::sleep(3500 * MS);
    assert!(t.try_wait().unwrap().is_none(), "it stays up");
    t.kill().unwrap();
    let said = text(&t.wait_with_output().unwrap());
    assert!(said.starts_with("The Floor is at http://127.0.0.1:") && said.contains("read-only"), "{said}");
    assert!(!said.contains("sign-in="), "{said}");
}

// ---------------------------------------------------------------- health, use, changes and the link

#[test]
fn health_comes_from_the_store_and_from_the_page() {
    let d = dir();
    let app = App::start(&d);
    let (code, h) = app.health();
    assert_eq!(code, "HTTP/1.1 200 OK");
    let db = d.path().join("f.db");
    let want = json!({ "agreement": 1, "tool": "floor", "version": env!("CARGO_PKG_VERSION"), "status": "ok",
        "pid": app.tool.id(), "safe_mode": false, "changes": true, "last_use": null, "unsent": false,
        "store": { "path": db, "version": VERSION, "counts": { "agents": 1, "topics": 3, "entries": 1 } } });
    assert_eq!(h, want);

    // Reading is not use. Typing is, and it needs no sign-in, but the right origin and JSON.
    app.send(app.at()[0], "GET /wall", &app.own(), "", "");
    assert_eq!(app.health().1["last_use"], Value::Null);
    let r = app.post("/use", "{\"unsent\":true}");
    assert!(r.starts_with("HTTP/1.1 204") && r.ends_with("\r\n\r\n"), "{r}");
    let h = app.health().1;
    let when = h["last_use"].as_str().unwrap();
    assert!(when.len() == 20 && when.contains('T') && when.ends_with('Z') && h["unsent"] == true, "{h}");
    assert!(app.post("/use", "{}").starts_with("HTTP/1.1 400"));
    let bare = format!("Origin: http://{}\r\n", app.own());
    let r = app.send(app.at()[0], "POST /use", &app.own(), &bare, "{\"unsent\":false}");
    assert!(r.starts_with("HTTP/1.1 415"), "{r}");
    let r = app.send(app.at()[0], "POST /use", &app.own(), "Content-Type: application/json\r\n", "{\"unsent\":false}");
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    assert_eq!(app.health().1["unsent"], true);

    let c = rusqlite::Connection::open(&db).unwrap();
    c.execute_batch("PRAGMA user_version=77").unwrap();
    ok_say_direct(&c);
    let h = app.health().1;
    assert_eq!((&h["store"]["version"], &h["store"]["counts"]["entries"]), (&json!(77), &json!(2)));
    assert!(!h.to_string().contains("soup"), "nothing an agent wrote");
}

fn ok_say_direct(c: &rusqlite::Connection) {
    c.execute("INSERT INTO entries (agent_id,project,area,kind,body) VALUES (1,'p','me','say','x')", []).unwrap();
}

#[test]
fn a_store_that_cannot_be_read_is_failing() {
    let d = dir();
    let app = App::start(&d);
    let db = d.path().join("f.db");
    let failing = || {
        let (code, h) = app.health();
        assert!(code.starts_with("HTTP/1.1 503") && h["status"] == "failing", "{code} {h}");
        assert!(h["error"].as_str().unwrap().starts_with("The store cannot be read"), "{h}");
    };
    assert_eq!(app.health().1["status"], "ok");
    let mode = |m| std::fs::set_permissions(&db, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    failing();
    mode(0o600);
    assert_eq!(app.health().1["status"], "ok");
    std::fs::rename(&db, d.path().join("away")).unwrap();
    failing();
    std::fs::copy(d.path().join("away"), &db).unwrap();
    failing();
}

#[test]
fn changes_are_refused_without_the_sign_in_and_while_updating() {
    let d = dir();
    let mut app = App::start(&d);
    let close = "{\"id\":1,\"why\":\"x\"}";
    let r = app.post("/close", close);
    assert!(r.starts_with("HTTP/1.1 403") && r.contains("read-only"), "{r}");
    app.tell("not json");
    app.tell("{\"changes\":false}");
    assert!(soon(2000 * MS, || app.health().1["changes"] == false));
    let r = app.post("/close", close);
    assert!(r.starts_with("HTTP/1.1 503") && r.contains("\r\nRetry-After: 5\r\n"), "{r}");
    assert!(r.ends_with("updating, try again in a moment"), "{r}");
    app.tell("{\"changes\":true}");
    assert!(soon(2000 * MS, || app.health().1["changes"] == true));
    assert!(app.post("/close", close).starts_with("HTTP/1.1 403"));
    assert_eq!(app.end().0, Some(0));
    // The commands need no sign-in.
    assert!(ok(floor(d.path(), &["close", "1", "--why", "x"])).contains("Closed thread #1"));
    assert!(ok(floor(d.path(), &["reopen", "1"])).contains("Reopened"));
}

/// The app is not here, so nobody may get the link. `src/link.rs` tests the app that is.
#[test]
fn a_link_nobody_took_shows_nowhere() {
    let d = dir();
    let mut app = App::start(&d);
    app.tell("{\"open\":\"T1\"}");
    let start = Instant::now();
    let mut seen = String::new();
    while start.elapsed() < 6000 * MS {
        for path in ["/health", "/wall", "/"] {
            seen += &app.send(app.at()[0], &format!("GET {path}"), &app.own(), "", "");
        }
        std::thread::sleep(500 * MS);
    }
    for args in [&["brief"][..], &["report"], &["who"], &["guide"]] {
        seen += &ok(floor(d.path(), args));
    }
    let (code, said) = app.end();
    assert_eq!(code, Some(0));
    assert_eq!(said.matches("the sign-in link was not sent").count(), 1, "{said}");
    let secret = |s: &str| s.split(|c: char| !c.is_ascii_hexdigit()).any(|w| w.len() >= 32);
    assert!(!secret(&said) && !secret(&seen), "{said}");
}

// ---------------------------------------------------------------- safe mode

#[test]
fn safe_mode_refuses_the_default_store_however_it_is_named() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().join("home");
    let real = home.join(".floor/floor.db");
    let safe = |db: Option<&Path>, args: &[&str]| {
        let mut c = floor(d.path(), args);
        c.env("HOME", &home).env("MILLRYTE_SAFE_MODE", "1").stdin(Stdio::null());
        match db {
            Some(p) => c.env("FLOOR_DB", p),
            None => c.env_remove("FLOOR_DB"),
        };
        c.output().unwrap()
    };
    let refused = |db: Option<&Path>| {
        for args in [&["who"][..], &["close", "1", "--why", "x"], &["serve", "--port", "0"], &["mcp"]] {
            let o = safe(db, args);
            assert_eq!(o.status.code(), Some(1), "{db:?} {args:?}");
            assert!(text(&o).contains("safe mode: "), "{db:?} {}", text(&o));
        }
    };
    let (link, folder) = (d.path().join("link.db"), d.path().join("folder"));
    // An empty home, where the check has no file and no folder to go by, and nothing may be made.
    std::fs::create_dir_all(&home).unwrap();
    std::os::unix::fs::symlink(&home, d.path().join("home-link")).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let ways: Vec<PathBuf> = [
        "home/.floor/floor.db",
        "home/.FLOOR/Floor.DB",
        "HOME/.floor/floor.db",
        "home/./x/../.floor/floor.db",
        "home/.floor/y/../floor.db",
        "nowhere/../home/.floor/floor.db",
        "home-link/.floor/floor.db",
        "home-link/../home/.floor/floor.db",
        "home/.\u{fb02}oor/\u{fb02}oor.db",
        "home/.f\u{fb02}/../.floor/floor.db",
    ]
    .iter()
    .flat_map(|w| [PathBuf::from(w), d.path().join(w)])
    .collect();
    for way in ways.iter().chain([&real, &link]) {
        refused(Some(way));
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0, "{way:?} made something");
        assert!(!d.path().join("nowhere").exists());
    }
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    ways.iter().for_each(|w| refused(Some(w)));
    std::os::unix::fs::symlink(real.parent().unwrap(), &folder).unwrap();
    let address = PathBuf::from(format!("file:{}", real.display()));
    let reading = PathBuf::from(format!("file:{}?mode=ro", real.display()));
    let inside = folder.join("floor.db");
    let all = [None, Some(&*real), Some(&*link), Some(&*inside), Some(&*address), Some(&*reading), Some(Path::new(""))];
    // Before there is a store, and after.
    all.into_iter().for_each(refused);
    assert!(!real.exists());
    ok({
        let mut c = floor(d.path(), &["who"]);
        c.env("HOME", &home).env_remove("FLOOR_DB");
        c
    });
    let before = std::fs::read(&real).unwrap();
    all.into_iter().for_each(refused);
    ways.iter().filter(|w| w.exists()).for_each(|w| refused(Some(w)));
    let hard = d.path().join("hard.db");
    std::fs::hard_link(&real, &hard).unwrap();
    refused(Some(&hard));
    assert_eq!(std::fs::read(&real).unwrap(), before);

    // It cannot be told where these lead.
    std::os::unix::fs::symlink("round.db", d.path().join("round.db")).unwrap();
    for way in ["round.db", "gone/../copy.db", "hard.db/copy.db"] {
        refused(Some(&d.path().join(way)));
        assert!(text(&safe(Some(&d.path().join(way)), &["who"])).contains("it is not clear where FLOOR_DB leads"));
    }
    assert!(!d.path().join("gone").exists() && !d.path().join("copy.db").exists());

    // Nor is anything else in its folder used.
    for way in ["home/.floor", "home/.floor/other.db", "home/.FLOOR/new/other.db", "folder/other.db"] {
        refused(Some(&d.path().join(way)));
    }
    assert!(!home.join(".floor/other.db").exists() && !home.join(".floor/new").exists());

    std::os::unix::fs::symlink("linked.db", d.path().join("to-copy.db")).unwrap();
    for copy in ["copy.db", "new/folder/copy.db", "folder/../beside.db", "to-copy.db", "home/.floor-2/copy.db"] {
        let o = safe(Some(&d.path().join(copy)), &["who"]);
        assert!(o.status.success(), "a copy is fine: {copy}: {}", text(&o));
    }
    for off in ["", "0"] {
        let mut c = floor(d.path(), &["who"]);
        ok({
            c.env("HOME", &home).env("FLOOR_DB", &real).env("MILLRYTE_SAFE_MODE", off);
            c
        });
    }
    // From another folder, the default store would be somewhere else.
    for home in [None, Some(""), Some("home")] {
        let mut c = floor(&folder, &["who"]);
        c.env_remove("HOME").env("FLOOR_DB", d.path().join("other.db")).env("MILLRYTE_SAFE_MODE", "1");
        home.map(|h| c.env("HOME", h));
        let o = c.output().unwrap();
        assert!(!o.status.success() && text(&o).contains("safe mode: HOME"), "{home:?}: {}", text(&o));
    }
    assert!(!d.path().join("other.db").exists());

    let mut c = floor(d.path(), &["serve", "--from-app"]);
    c.env("HOME", &home).env("FLOOR_DB", &link).env("MILLRYTE_SAFE_MODE", "1");
    let (code, said) = App::start_as(c, "floor", true).ended_by_itself();
    assert!(
        code == Some(78) && said.lines().last().unwrap().contains("safe mode: this is the default store"),
        "{said}"
    );
}

impl App {
    fn ended_by_itself(mut self) -> (Option<i32>, String) {
        assert!(soon(5000 * MS, || self.tool.try_wait().unwrap().is_some()));
        let o = self.tool.wait_with_output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stderr).into_owned())
    }
}

#[test]
fn a_copy_says_it_is_one_and_sends_no_link() {
    let d = dir();
    let mut app = App::copy(&d, "floor");
    app.tell("{\"open\":\"T1\"}");
    assert_eq!(app.health().1["safe_mode"], true);
    let (code, said) = app.end();
    assert!(code == Some(0) && said.contains("safe mode: no sign-in link is sent"), "{said}");
}

// ---------------------------------------------------------------- store versions

fn files(db: &Path) -> Vec<Option<Vec<u8>>> {
    ["", "-wal", "-journal"].iter().map(|e| std::fs::read(format!("{}{e}", db.display())).ok()).collect()
}

/// Leaves things as they are after a crash, by copying the files while they are open.
fn crashed(db: &Path, to: &Path, side: &str) {
    for e in ["", side] {
        std::fs::copy(format!("{}{e}", db.display()), format!("{}{e}", to.display())).unwrap();
    }
}

fn every_way_in_refuses(d: &Path, db: &Path) {
    let before = files(db);
    let want = format!(
        "this store is version {}, and the Floor {} reads up to {VERSION}. Nothing was changed. Update the Floor.",
        VERSION + 1,
        env!("CARGO_PKG_VERSION")
    );
    for args in [&["brief"][..], &["say", "x"], &["inbox", "--wait"], &["serve", "--port", "0"], &["mcp"]] {
        let o = floor(d, args).env("FLOOR_DB", db).stdin(Stdio::null()).output().unwrap();
        assert_eq!((o.status.code(), text(&o).trim()), (Some(1), &*format!("floor: {want}")), "{args:?}");
    }
    let mut c = floor(d, &["serve", "--from-app"]);
    c.env("FLOOR_DB", db);
    assert_eq!(App::start_with(c).ended_by_itself(), (Some(78), format!("floor: {want}\n")));
    // Reading a store in WAL mode makes an empty -wal beside it if there is none.
    let some = |f: Vec<Option<Vec<u8>>>| f.into_iter().map(Option::unwrap_or_default).collect::<Vec<_>>();
    assert!(some(files(db)) == some(before), "the store or what was left beside it changed");
}

#[test]
fn a_newer_store_is_refused_and_left_as_it_was() {
    let d = dir();
    let db = d.path().join("f.db");
    let newer = format!("PRAGMA user_version={}", VERSION + 1);

    // With a -wal left by a program that was killed: the number is only in there.
    let c = rusqlite::Connection::open(&db).unwrap();
    c.execute_batch(&newer).unwrap();
    let left = d.path().join("left.db");
    crashed(&db, &left, "-wal");
    drop(c);
    assert!(std::fs::metadata(d.path().join("left.db-wal")).unwrap().len() > 0);
    every_way_in_refuses(d.path(), &left);

    // Closed, and then not in WAL mode, which it used to be moved to before the number was checked.
    every_way_in_refuses(d.path(), &db);
    rusqlite::Connection::open(&db).unwrap().query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).unwrap();
    every_way_in_refuses(d.path(), &db);
    assert!(files(&db)[1..].iter().all(Option::is_none));
}

#[test]
fn a_write_that_was_cut_off_is_undone_before_the_version_counts() {
    let d = dir();
    let db = d.path().join("f.db");
    let cut_off = |name: &str| {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).unwrap();
        // A small cache makes it write before it commits.
        c.execute_batch("PRAGMA cache_size=1; PRAGMA cache_spill=1; BEGIN IMMEDIATE;").unwrap();
        for _ in 0..500 {
            c.execute(
                "INSERT INTO entries (agent_id,project,area,kind,body) VALUES (1,'p','me','say',?1)",
                ["half".repeat(500)],
            )
            .unwrap();
        }
        let to = d.path().join(name);
        crashed(&db, &to, "-journal");
        c.execute_batch("ROLLBACK").unwrap();
        assert!(std::fs::metadata(&to).unwrap().len() > 500_000, "it was half written");
        to
    };
    let left = cut_off("left.db");
    let mut c = floor(d.path(), &["report"]);
    c.env("FLOOR_DB", &left);
    let said = ok(c);
    assert!(said.contains("soup") && !said.contains("half"), "{said}");

    rusqlite::Connection::open(&db).unwrap().execute_batch(&format!("PRAGMA user_version={}", VERSION + 1)).unwrap();
    let left = cut_off("newer.db");
    let o = floor(d.path(), &["report"]).env("FLOOR_DB", &left).output().unwrap();
    assert!(text(&o).contains("Nothing was changed"), "{}", text(&o));
    assert!(files(&left)[0] == files(&db)[0], "only the cut-off write was undone");
    every_way_in_refuses(d.path(), &left);
}

#[test]
fn a_store_at_this_version_is_not_written_to_when_it_is_opened() {
    let d = dir();
    let db = d.path().join("f.db");
    rusqlite::Connection::open(&db).unwrap().query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).unwrap();
    let before = files(&db);
    ok(floor(d.path(), &["read", "1"]));
    assert!(files(&db) == before);
}

// ---------------------------------------------------------------- waiting commands

/// The app's folder: the lock and the journal.
struct Home(TempDir);

impl Home {
    fn new() -> Self {
        let h = Self(tempfile::tempdir().unwrap());
        h.open();
        h
    }
    fn open(&self) -> std::fs::File {
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true).create(true).truncate(false).mode(0o600).open(self.0.path().join("lock")).unwrap()
    }
    fn journal(&self, state: &str, swaps: i64) {
        let stores = json!([{ "tool": "floor", "from": 4, "to": 5 }]);
        let j = json!({ "format": 1, "state": state, "owner": "app", "swaps": swaps, "stores": stores });
        std::fs::write(self.0.path().join("new"), j.to_string()).unwrap();
        std::fs::rename(self.0.path().join("new"), self.0.path().join("journal.json")).unwrap();
    }
    /// What the launcher does just before it becomes the tool. The file goes on as number 9. Drop it once the program has started, or
    /// the lock is never let go.
    fn lock(&self, c: &mut Command, swaps: i64) -> std::fs::File {
        let f = self.open();
        assert_eq!(unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) }, 0);
        c.env("MILLRYTE_HOME", self.0.path())
            .env("MILLRYTE_SAFE_MODE", "1")
            .env("MILLRYTE_LOCK_FD", "9")
            .env("MILLRYTE_SWAPS", swaps.to_string());
        f
    }
    fn wait(&self, d: &Path, args: &[&str], swaps: i64) -> Child {
        let mut c = floor(d, args);
        let lock = self.lock(&mut c, swaps);
        hand_over(&mut c, vec![(lock.as_raw_fd(), 9)]);
        c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    }
    /// The updater: takes the lock alone.
    fn alone(&self) -> std::fs::File {
        let f = self.open();
        assert!(soon(5000 * MS, || unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0));
        f
    }
}

/// How many waits have started here.
fn turn(d: &Path) -> i64 {
    let c = rusqlite::Connection::open(d.join("f.db")).unwrap();
    c.query_row("SELECT COALESCE(max(turn),0) FROM waiters", [], |r| r.get(0)).unwrap()
}

fn has_open(pid: u32, db: &Path) -> bool {
    let out = Command::new("/usr/sbin/lsof").args(["-nP", "-Fn", "-p", &pid.to_string()]).output().unwrap().stdout;
    let name = db.file_name().unwrap().to_str().unwrap();
    String::from_utf8_lossy(&out).lines().any(|l| l.starts_with('n') && l.contains(name))
}

fn done(mut c: Child) -> (Option<i32>, String) {
    // One that never ends is a failure, not a test that hangs.
    if !soon(15_000 * MS, || c.try_wait().unwrap().is_some()) {
        c.kill().unwrap();
    }
    let o = c.wait_with_output().unwrap();
    (o.status.code(), text(&o))
}

const WAIT: [&str; 2] = ["inbox", "--wait"];
const REPORT: [&str; 5] = ["report", "--in", "2s", "--after", "1"];

#[test]
fn a_waiting_command_has_the_store_closed_while_an_update_runs_and_then_ends() {
    for args in [&WAIT[..], &REPORT[..]] {
        let (d, home) = (dir(), Home::new());
        home.journal("none", 7);
        let mut w = home.wait(d.path(), args, 7);
        std::thread::sleep(500 * MS);
        home.journal("holding", 7);
        // The lock is only to be had while it is not looking, and then the store must be closed.
        let updater = home.alone();
        assert!(!has_open(w.id(), &d.path().join("f.db")), "{args:?}");
        // Free to share, but the journal says wait. Longer than either would go without looking.
        drop(updater);
        std::thread::sleep(3000 * MS);
        assert!(w.try_wait().unwrap().is_none(), "{args:?} waits for the update");
        assert!(!has_open(w.id(), &d.path().join("f.db")), "{args:?}");
        home.journal("done", 8);
        let (code, said) = done(w);
        assert!(code == Some(0) && said.starts_with("updated, start me again"), "{args:?} {said}");
    }
}

#[test]
fn a_journal_nobody_understands_means_wait_and_a_timeout_then_ends_with_75() {
    let (d, home) = (dir(), Home::new());
    std::fs::write(home.0.path().join("journal.json"), "{half").unwrap();
    let start = Instant::now();
    let (code, said) = done(home.wait(d.path(), &["inbox", "--wait", "--timeout", "2"], 0));
    assert_eq!((code, said.trim()), (Some(75), "floor: an update is running, try again in a minute"));
    assert!((1900 * MS..4000 * MS).contains(&start.elapsed()));
}

#[test]
fn a_waiting_command_keeps_its_place_and_wakes_as_before() {
    let (d, home) = (dir(), Home::new());
    ok({
        let mut c = floor(d.path(), &["join", "--project", "p", "--area", "you"]);
        c.env("FLOOR_AGENT", "you");
        c
    });
    let mut w = home.wait(d.path(), &WAIT, 0);
    std::thread::sleep(3500 * MS);
    assert!(w.try_wait().unwrap().is_none(), "opening the store again does not end its turn");
    ok({
        let mut c = floor(d.path(), &["reply", "1", "more salt"]);
        c.env("FLOOR_AGENT", "you");
        c
    });
    let (code, said) = done(w);
    assert!(code == Some(0) && said.contains("more salt"), "{said}");
    let old = home.wait(d.path(), &WAIT, 0);
    assert!(soon(5000 * MS, || turn(d.path()) == 2));
    let new = home.wait(d.path(), &WAIT, 0);
    assert!(done(old).1.contains("took over"));
    home.journal("none", 1);
    let v = done(new);
    assert!(v.1.starts_with("updated"), "{v:?}");
    let (code, said) = done(home.wait(d.path(), &["inbox", "--wait", "--timeout", "2"], 1));
    assert!(code == Some(0) && !said.contains("updat"), "a plain timeout is as before: {said}");
}

#[test]
fn a_store_that_was_put_back_or_moved_on_ends_the_wait_and_is_not_touched() {
    for version in [VERSION - 1, VERSION + 1] {
        let (d, home) = (dir(), Home::new());
        let db = d.path().join("f.db");
        let w = home.wait(d.path(), &["--json", "inbox", "--wait"], 0);
        std::thread::sleep(300 * MS);
        let updater = home.alone();
        rusqlite::Connection::open(&db).unwrap().execute_batch(&format!("PRAGMA user_version={version}")).unwrap();
        let before = files(&db);
        drop(updater);
        let (code, said) = done(w);
        let v: Value = serde_json::from_str(&said).unwrap();
        assert_eq!((code, v), (Some(0), json!({ "message": "updated, start me again", "updated": true })));
        assert!(files(&db)[0] == before[0], "version {version} was changed");
    }
}

#[test]
fn without_the_real_lock_file_a_wait_is_as_it_was() {
    let (d, home) = (dir(), Home::new());
    // The variable names an open file, but not the lock. So this journal is not read.
    home.journal("holding", 99);
    let other = std::fs::File::create(d.path().join("other")).unwrap();
    let mut c = floor(d.path(), &["inbox", "--wait", "--timeout", "8"]);
    hand_over(&mut c, vec![(other.as_raw_fd(), 9)]);
    c.env("MILLRYTE_HOME", home.0.path()).env("MILLRYTE_SAFE_MODE", "1").env("MILLRYTE_LOCK_FD", "9");
    let w = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // Past its first look, and then open whenever it is asked.
    assert!(soon(6000 * MS, || turn(d.path()) == 1));
    std::thread::sleep(300 * MS);
    for _ in 0..3 {
        assert!(has_open(w.id(), &d.path().join("f.db")));
    }
    assert_eq!(done(w).0, Some(0));
}

#[test]
fn mcp_says_that_its_tools_can_change() {
    let d = dir();
    let mut c = floor(d.path(), &["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    writeln!(c.stdin.as_mut().unwrap(), "{}", json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" })).unwrap();
    let mut line = String::new();
    BufReader::new(c.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["result"]["capabilities"]["tools"]["listChanged"], true);
    drop(c.stdin.take());
    assert!(c.wait().unwrap().success());
}

/// A home of its own, with a socket where Allele's would be. Counts who comes, and answers nobody.
fn home_with_allele() -> (TempDir, std::os::unix::net::UnixListener) {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join(".allele")).unwrap();
    let l = std::os::unix::net::UnixListener::bind(d.path().join(".allele/control.sock")).unwrap();
    l.set_nonblocking(true).unwrap();
    (d, l)
}

#[test]
fn only_the_real_store_run_by_the_app_with_changes_on_contacts_allele() {
    let from_app = |d: &TempDir| {
        let mut c = floor(d.path(), &["serve", "--from-app"]);
        c.env("HOME", d.path()).env_remove("FLOOR_DB");
        c
    };
    let (real, real_l) = home_with_allele();
    let real_app = App::start_with(from_app(&real));
    // The same, but updating. `changes` comes later.
    let (off, off_l) = home_with_allele();
    let mut off_app = App::start_as(from_app(&off), "floor", true);
    // Another store than the default one: a test's or a copy.
    let (other, other_l) = home_with_allele();
    let mut c = from_app(&other);
    c.env("FLOOR_DB", other.path().join("copy.db"));
    let other_app = App::start_with(c);
    // In safe mode, on a copy.
    let (safe, safe_l) = home_with_allele();
    let mut c = from_app(&safe);
    c.env("FLOOR_DB", safe.path().join("copy.db")).env("MILLRYTE_SAFE_MODE", "1");
    let safe_app = App::start_as(c, "my-copy", true);
    // Started by hand on the default store.
    let (hand, hand_l) = home_with_allele();
    let mut c = floor(hand.path(), &["serve", "--port", "0"]);
    c.env("HOME", hand.path()).env_remove("FLOOR_DB").stdout(Stdio::null()).stderr(Stdio::null());
    let mut by_hand = c.spawn().unwrap();

    assert!(soon(10_000 * MS, || real_l.accept().is_ok()), "the real one asks Allele");
    std::thread::sleep(3_000 * MS);
    for (name, l) in
        [("while updating", &off_l), ("another store", &other_l), ("safe mode", &safe_l), ("by hand", &hand_l)]
    {
        assert!(l.accept().is_err(), "{name}");
    }
    off_app.tell("{\"changes\":true}");
    assert!(soon(10_000 * MS, || off_l.accept().is_ok()), "once the update is over");
    by_hand.kill().unwrap();
    by_hand.wait().unwrap();
    // Allele that never answers must not hold up the end.
    for app in [real_app, off_app, other_app, safe_app] {
        let start = Instant::now();
        assert_eq!(app.end().0, Some(0));
        assert!(start.elapsed() < 3_000 * MS);
    }
}
