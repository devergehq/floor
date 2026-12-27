//! Agents on several Macs. Millryte's side of it is not built yet, so this plays it, from the examples and rules in the
//! agreement between two Macs: who made a call, `mac.json`, and which calls never reached their agent. It says nothing
//! about the link itself. Every test has a store and a home folder of its own.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const TOWER: &str = "c01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01d";
const LAPTOP: &str = "3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a";
const CABINET: &str = "aaaa3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6abbbb";
const SESSION: &str = "5f0e1d2c-0000-4000-8000-000000000001";

/// The object of part 2, as the agreement shows it.
fn example() -> Value {
    json!({"format":1,"mac":LAPTOP,"mac_name":"Laptop","here":false,"project":"bakery","workspace":"9f2c1a7b",
        "session":SESSION,"agent":{"floor":null,"rulebook":null},"sign_off":false,
        "call":"7f3a9c0e5b1d4e2f8a6b0c9d1e2f3a4b","lost":[]})
}

fn with(mut v: Value, more: Value) -> Value {
    for (k, x) in more.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

/// An agent in Allele, on one Mac.
fn agent(mac: &str, name: &str, project: &str, workspace: &str) -> Value {
    let session = format!("{workspace}-0000-4000-8000-000000000001");
    with(
        example(),
        json!({"mac":mac,"mac_name":name,"project":project,"workspace":workspace,"session":session,"call":null}),
    )
}

/// The same on the Mac with the records.
fn at_tower(project: &str, workspace: &str) -> Value {
    with(agent(TOWER, "Tower", project, workspace), json!({"here":true,"sign_off":true}))
}

struct Floor(TempDir);

impl Floor {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn db(&self) -> PathBuf {
        self.0.path().join("f.db")
    }
    fn plain(&self, bin: &str, args: &[&str]) -> Command {
        let mut c = Command::new(bin);
        c.current_dir(self.0.path()).env("HOME", self.0.path()).env("FLOOR_DB", self.db()).args(args);
        for v in ["CLAUDE_CODE_SESSION_ID", "ALLELE_SESSION_ID", "FLOOR_AGENT", "MILLRYTE_CALLER", "MILLRYTE_SAFE_MODE"]
        {
            c.env_remove(v);
        }
        c
    }
    fn cmd(&self, args: &[&str]) -> Command {
        self.plain(env!("CARGO_BIN_EXE_floor"), args)
    }
    fn by(&self, who: &Value, args: &[&str]) -> Command {
        let mut c = self.cmd(&[&["--json"], args].concat());
        c.env("MILLRYTE_CALLER", who.to_string());
        c
    }
    fn ok(&self, who: &Value, args: &[&str]) -> Value {
        answer(self.by(who, args))
    }
    /// The folder of a session in Allele, as on a Mac that is alone.
    fn folder(&self, project: &str, workspace: &str) -> PathBuf {
        let d = self.0.path().join(".allele/sessions").join(project).join(workspace);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn sql(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.db()).unwrap()
    }
    fn one<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        self.sql().query_row(sql, [], |r| r.get(0)).unwrap()
    }
    fn mac_json(&self, v: &Value) {
        std::fs::create_dir_all(self.0.path().join(".millryte")).unwrap();
        std::fs::write(self.0.path().join(".millryte/mac.json"), v.to_string()).unwrap();
    }
}

fn joined() -> Value {
    json!({"format":1,"role":"joined","id":LAPTOP,"name":"Laptop","records":{"id":TOWER,"name":"Tower"},"macs":[]})
}

fn records() -> Value {
    json!({"format":1,"role":"records","id":TOWER,"name":"Tower","macs":[{"id":LAPTOP,"name":"Laptop","sign_off":false}]})
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&[&o.stdout[..], &o.stderr[..]].concat()).into_owned()
}

fn answer(mut c: Command) -> Value {
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    serde_json::from_slice(&o.stdout).unwrap()
}

fn bodies(v: &Value) -> Vec<&str> {
    v["entries"].as_array().unwrap().iter().map(|e| e["body"].as_str().unwrap()).collect()
}

fn soon(mut f: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !f() {
        if start.elapsed() > Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Everything in every table, in order. Not the times.
fn rows(db: &Path, tables: &[&str]) -> Vec<String> {
    let c = rusqlite::Connection::open(db).unwrap();
    let mut all = Vec::new();
    for t in tables {
        let mut q = c.prepare(&format!("SELECT * FROM {t} ORDER BY rowid")).unwrap();
        let names: Vec<String> = q.column_names().iter().map(|n| n.to_string()).collect();
        let mut r = q.query([]).unwrap();
        while let Some(r) = r.next().unwrap() {
            let mut line = format!("{t}:");
            for (i, n) in names.iter().enumerate() {
                let v: rusqlite::types::Value = r.get(i).unwrap();
                let time = n == "at" || n.ends_with("_at");
                let set = v != rusqlite::types::Value::Null;
                line += &if time { format!(" {n}={set}") } else { format!(" {n}={v:?}") };
            }
            all.push(line);
        }
    }
    all
}

const OLD_TABLES: [&str; 16] = [
    "agents",
    "entries",
    "deliveries",
    "depends",
    "useful",
    "sessions",
    "frozen",
    "topics",
    "follows",
    "waiters",
    "closed",
    "lessons",
    "thread_follows",
    "notified",
    "notices_off",
    "notices",
];

/// A command that waits. It ends with the test, also with one that fails.
struct Waiting(Child);

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Waiting {
    fn start(c: &mut Command) -> Self {
        Self(c.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap())
    }
    fn ended(&mut self) -> bool {
        self.0.try_wait().unwrap().is_some()
    }
    /// How it ended, and what it said.
    fn end(mut self) -> (Option<i32>, String) {
        assert!(soon(|| self.ended()), "it still waits");
        let mut said = String::new();
        self.0.stdout.take().unwrap().read_to_string(&mut said).unwrap();
        (self.0.wait().unwrap().code(), said)
    }
}

/// `floor mcp`, one process for the whole test, as an old connection of an agent is.
struct Mcp(Child, ChildStdin, BufReader<ChildStdout>);

impl Mcp {
    fn start(mut c: Command) -> Self {
        let mut p = c.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (i, o) = (p.stdin.take().unwrap(), BufReader::new(p.stdout.take().unwrap()));
        Self(p, i, o)
    }
    fn ask(&mut self, method: &str, params: Value) -> Value {
        writeln!(self.1, "{}", json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})).unwrap();
        let mut l = String::new();
        self.2.read_line(&mut l).unwrap();
        serde_json::from_str::<Value>(&l).unwrap()["result"].clone()
    }
    fn call(&mut self, name: &str, args: Value) -> (String, bool) {
        let r = self.ask("tools/call", json!({"name":name,"arguments":args}));
        (r["content"][0]["text"].as_str().unwrap().into(), r["isError"] == true)
    }
    fn end(mut self) {
        drop(self.1);
        assert!(self.0.wait().unwrap().success());
    }
}

// ---------------------------------------------------------------- who calls

#[test]
fn an_object_that_cannot_be_read_is_refused_everywhere_and_never_taken_for_a_call_from_here() {
    let f = Floor::new();
    let mut bad = vec!["".to_string(), "{".into(), "null".into()];
    for (k, v) in [("format", json!(2)), ("mac", Value::Null), ("here", Value::Null)] {
        bad.push(with(example(), json!({ k: v })).to_string());
    }
    for b in &bad {
        for args in [&["who"][..], &["say", "x"], &["guide"], &["inbox", "--wait"], &["serve", "--port", "0"]] {
            let mut c = f.cmd(args);
            let o = c.env("MILLRYTE_CALLER", b).env("FLOOR_AGENT", "me").output().unwrap();
            assert_eq!(o.status.code(), Some(78), "{b} {args:?} {}", text(&o));
            assert!(text(&o).contains("MILLRYTE_CALLER"));
        }
        let mut c = f.cmd(&["mcp"]);
        c.env("MILLRYTE_CALLER", b).env("FLOOR_AGENT", "me");
        let mut m = Mcp::start(c);
        assert_eq!(m.ask("initialize", json!({}))["serverInfo"]["name"], "floor");
        let (said, bad) = m.call("floor_who", json!({}));
        assert!(bad && said.contains("Nothing was done"), "{said}");
        m.end();
    }
    assert!(!f.db().exists(), "no store was made");
}

#[test]
fn everything_comes_from_the_object_and_nothing_from_the_folder_or_the_environment() {
    let f = Floor::new();
    let folder = f.folder("elsewhere", "11111111");
    let here = |who: &Value, args: &[&str]| {
        let mut c = f.by(who, args);
        c.current_dir(&folder).env("CLAUDE_CODE_SESSION_ID", "of-the-link").env("FLOOR_AGENT", "of-the-link");
        c
    };
    let v = answer(here(&example(), &["say", "from afar"]));
    assert_eq!(v["id"], 1);
    let e = &f.ok(&example(), &["read", "1"])["entries"][0];
    assert_eq!((&e["project"], &e["area"], &e["mac"]), (&json!("bakery"), &json!("9f2c1a7b"), &json!("Laptop")));
    // Null is an honest answer, and what needs a name says what is missing.
    let nobody = with(example(), json!({"project":null,"workspace":null,"session":null}));
    let o = here(&nobody, &["say", "x"]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("no workspace, no session and no FLOOR_AGENT"), "{}", text(&o));
    assert!(here(&nobody, &["search", "afar"]).output().unwrap().status.success(), "this needs no name");
    assert_eq!(f.one::<i64>("SELECT count(*) FROM agents"), 1);
    // Outside Allele there is no project to guess either.
    let outside = with(example(), json!({"project":null,"workspace":null,"session":"never-seen"}));
    let o = here(&outside, &["brief"]).output().unwrap();
    assert!(!o.status.success() && text(&o).contains("floor join --project"), "{}", text(&o));
}

#[test]
fn the_same_folder_on_two_macs_is_two_agents_with_their_own_names_and_read_marks() {
    let f = Floor::new();
    let (a, b) = (agent(LAPTOP, "Laptop", "bakery", "9f2c1a7b"), agent(CABINET, "Cabinet", "bakery", "9f2c1a7b"));
    let c = at_tower("bakery", "9f2c1a7b");
    for w in [&c, &a, &b] {
        f.ok(w, &["join", "--area", "api"]);
    }
    f.ok(&a, &["say", "mine"]);
    for (w, name) in [(&b, "Cabinet"), (&c, "Tower")] {
        assert_eq!(bodies(&f.ok(w, &["inbox"])), ["mine"], "{name}");
        assert!(bodies(&f.ok(w, &["inbox"])).is_empty());
    }
    assert!(bodies(&f.ok(&a, &["inbox"])).is_empty(), "nobody is told of their own post");
    // A topic that one of them starts is news to the others, although all three have the same name.
    f.ok(&a, &["topic", "ovens", "--about", "Everything about ovens"]);
    assert_eq!(f.ok(&b, &["inbox"])["new_topics"][0]["mac"], "Laptop");
    assert_eq!(f.ok(&a, &["inbox"])["new_topics"], json!([]));
    let who = f.ok(&a, &["who"])["agents"].clone();
    let mut macs: Vec<_> = who.as_array().unwrap().iter().map(|a| a["mac"].as_str().unwrap()).collect();
    macs.sort();
    assert_eq!(macs, ["Cabinet", "Laptop", "Tower"]);
    // In words too.
    let mut c = f.cmd(&["read", "1"]);
    let o = c.env("MILLRYTE_CALLER", a.to_string()).output().unwrap();
    assert!(text(&o).contains("bakery/api on Laptop · "), "{}", text(&o));
    // A Mac that got a new name has it everywhere, on old posts as well.
    let renamed = with(a.clone(), json!({"mac_name":"Travel"}));
    assert_eq!(f.ok(&renamed, &["read", "1"])["entries"][0]["mac"], "Travel");
}

#[test]
fn an_agent_stays_the_same_after_clear_in_another_folder_and_whatever_its_project_is_called() {
    for (mac, name, here) in [(LAPTOP, "Laptop", false), (TOWER, "Tower", true)] {
        let f = Floor::new();
        let first = with(example(), json!({"mac":mac,"mac_name":name,"here":here,"call":null}));
        f.ok(&first, &["join", "--area", "api"]);
        let cleared = with(first.clone(), json!({"session":"66666666-0000-4000-8000-000000000001"}));
        let away = with(cleared.clone(), json!({"workspace":null,"project":null}));
        let moved = with(cleared.clone(), json!({"project":"renamed"}));
        for w in [&first, &cleared, &away, &moved] {
            assert_eq!(
                f.ok(w, &["brief"])["message"].as_str().unwrap().split('.').next(),
                Some(&*format!("You are bakery/api on {name}"))
            );
        }
        assert_eq!(f.one::<i64>("SELECT count(*) FROM agents"), 1, "{name}");
    }
}

#[test]
fn outside_allele_an_agent_is_its_mac_and_session() {
    let f = Floor::new();
    let outside = |mac: &str, s: &str| {
        with(example(), json!({"mac":mac,"project":null,"workspace":null,"session":s,"call":null}))
    };
    let all = [outside(LAPTOP, SESSION), outside(CABINET, SESSION), outside(LAPTOP, "another")];
    for (w, area) in all.iter().zip(["a", "b", "c"]) {
        f.ok(w, &["join", "--project", "p", "--area", area]);
    }
    f.ok(&all[0], &["say", "hello"]);
    assert_eq!(bodies(&f.ok(&all[1], &["inbox"])), ["hello"]);
    assert_eq!(bodies(&f.ok(&all[2], &["inbox"])), ["hello"]);
    assert!(bodies(&f.ok(&all[0], &["inbox"])).is_empty());
    // A session named in an argument is on the caller's Mac.
    assert_eq!(f.ok(&all[1], &["session", SESSION])["area"], "b");
    assert_eq!(f.ok(&all[2], &["session", SESSION])["area"], "a");
    let named = |mac: &str| with(outside(mac, ""), json!({"session":null,"agent":{"floor":"bot","rulebook":"other"}}));
    f.ok(&named(LAPTOP), &["join", "--project", "p", "--area", "d"]);
    let o = f.by(&named(CABINET), &["brief"]).output().unwrap();
    assert!(text(&o).contains("not on the Floor yet"), "{}", text(&o));
}

// ---------------------------------------------------------------- what was there before

/// Three agents of a Mac that was alone: in Allele, in Allele but joined from another folder, and outside with a name.
/// Each has read something and not something else.
fn alone(f: &Floor) -> [Command; 3] {
    let one = |args: &[&str], folder: PathBuf, session: Option<&str>, name: Option<&str>| {
        let mut c = f.cmd(&[&["--json"], args].concat());
        c.current_dir(folder);
        session.map(|s| c.env("CLAUDE_CODE_SESSION_ID", s));
        name.map(|n| c.env("FLOOR_AGENT", n));
        c
    };
    let (w1, w2, out) = (f.folder("bakery", "aaaa1111"), f.folder("bakery", "bbbb2222"), f.0.path().to_path_buf());
    let run = |i: usize, args: &[&str]| match i {
        0 => one(args, w1.clone(), Some("s-one"), None),
        1 => one(args, out.clone(), Some("s-two"), None),
        _ => one(args, out.clone(), None, Some("bot")),
    };
    answer(run(0, &["join", "--area", "one"]));
    answer(run(1, &["join", "--project", "bakery", "--area", "two"]));
    answer(run(2, &["join", "--project", "other", "--area", "three"]));
    for i in 0..3 {
        answer(run(i, &["say", &format!("first of {i}")]));
    }
    for i in 0..3 {
        answer(run(i, &["inbox"]));
    }
    answer(run(2, &["say", "unread by one and two"]));
    [run(0, &["brief"]), one(&["brief"], w2, Some("s-two"), None), run(2, &["brief"])]
}

#[test]
fn agents_from_before_keep_their_name_posts_and_read_marks_when_the_mac_gets_others() {
    for by_object in [true, false] {
        let f = Floor::new();
        let old = alone(&f);
        let before = rows(&f.db(), &["entries", "deliveries", "topics", "follows"]);
        let ids = "SELECT group_concat(id||project||area) FROM agents";
        let agents: String = f.one(ids);
        if !by_object {
            f.mac_json(&records());
        }
        let objects = [
            with(at_tower("bakery", "aaaa1111"), json!({"session":"s-one"})),
            // It joined from another folder. In its workspace it is known by that from now on.
            with(at_tower("bakery", "bbbb2222"), json!({"session":"s-two"})),
            with(at_tower("", ""), json!({"project":null,"workspace":null,"session":null,"agent":{"floor":"bot"}})),
        ];
        for ((who, name), mut c) in objects.iter().zip(["bakery/one", "bakery/two", "other/three"]).zip(old) {
            let v = if by_object { f.ok(who, &["brief"]) } else { answer(c_ref(&mut c)) };
            assert!(
                v["message"].as_str().unwrap().starts_with(&format!("You are {name} on Tower.")),
                "{}",
                v["message"]
            );
        }
        assert_eq!(f.one::<String>(ids), agents);
        assert_eq!(rows(&f.db(), &["entries", "deliveries", "topics", "follows"]), before);
        // Also after /clear.
        let cleared = with(objects[1].clone(), json!({"session":"s-new"}));
        assert_eq!(bodies(&f.ok(&cleared, &["inbox"])), ["unread by one and two"]);
        assert_eq!(f.one::<String>(ids), agents);
    }
}

/// `Command` cannot be cloned, and `answer` takes one.
fn c_ref(c: &mut Command) -> Command {
    let mut n = Command::new(c.get_program());
    n.args(c.get_args()).current_dir(c.get_current_dir().unwrap());
    for (k, v) in c.get_envs() {
        match v {
            Some(v) => n.env(k, v),
            None => n.env_remove(k),
        };
    }
    n
}

#[test]
fn rows_from_before_belong_to_the_first_mac_whichever_kind_of_call_came_first_and_for_good() {
    type First = fn(&Floor);
    let kinds: [(&str, First); 5] = [
        ("one that needs no name", |f| drop(f.ok(&at_tower("p", "w"), &["who"]))),
        ("an agent's tool", |f| {
            let mut c = f.cmd(&["mcp"]);
            c.env("MILLRYTE_CALLER", at_tower("p", "w").to_string());
            let mut m = Mcp::start(c);
            assert!(!m.call("floor_who", json!({})).1);
            m.end();
        }),
        ("the start of a page server that nobody uses", |f| {
            let a = App::start(f, Some(json!({"id":TOWER,"name":"Tower"})));
            assert!(soon(|| f.one::<i64>("SELECT count(*) FROM first_mac") == 1), "before anyone asks");
            assert_eq!(a.health()["old_rows_mac"], TOWER);
            a.end();
        }),
        ("a page server that is not told, on the Mac with the records", |f| {
            f.mac_json(&records());
            let a = App::start(f, None);
            assert_eq!(a.health()["old_rows_mac"], TOWER);
            a.end();
        }),
        ("a command of an agent that is older than the link", |f| {
            f.mac_json(&records());
            answer(f.cmd(&["--json", "who"]));
        }),
    ];
    for (what, first) in kinds {
        let f = Floor::new();
        alone(&f);
        // A call from another Mac says nothing about the rows from before.
        f.ok(&agent(LAPTOP, "Laptop", "bakery", "cccc3333"), &["say", "from the laptop"]);
        assert_eq!(f.one::<i64>("SELECT count(*) FROM first_mac"), 0);
        first(&f);
        // The records move to one Mac, and then to a third.
        for (mac, name) in [(LAPTOP, "Laptop"), (CABINET, "Cabinet")] {
            let there = with(agent(mac, name, "bakery", "dddd4444"), json!({"here":true}));
            let v = f.ok(&there, &["report", "--after", "0"]);
            let macs: Vec<_> = v["entries"].as_array().unwrap().iter().map(|e| e["mac"].as_str().unwrap()).collect();
            assert_eq!(macs, ["Tower", "Tower", "Tower", "Tower", "Laptop"], "{what}");
        }
        // The one from before is still itself, now from afar.
        let far = with(at_tower("bakery", "aaaa1111"), json!({"here":false}));
        assert!(
            f.ok(&far, &["brief"])["message"].as_str().unwrap().starts_with("You are bakery/one on Tower."),
            "{what}"
        );
    }
}

// ---------------------------------------------------------------- a Mac that is joined to another one

#[test]
fn a_joined_mac_opens_no_store_and_neither_does_one_whose_role_is_not_known() {
    let bad = [json!("half"), json!({"format":2,"role":"records"}), json!({"format":1,"role":"joined"})];
    for role in [&[joined()][..], &bad].concat() {
        for named in [true, false] {
            let f = Floor::new();
            f.mac_json(&role);
            for args in [&["who"][..], &["say", "x"], &["inbox", "--wait"], &["serve", "--port", "0"], &["report"]] {
                for object in [true, false] {
                    let mut c = f.cmd(args);
                    c.env("FLOOR_AGENT", "me");
                    if object {
                        c.env("MILLRYTE_CALLER", example().to_string());
                    }
                    if !named {
                        c.env_remove("FLOOR_DB");
                    }
                    let o = c.output().unwrap();
                    assert_eq!(o.status.code(), Some(78), "{role} {args:?} {}", text(&o));
                    assert!(text(&o).contains("Nothing was done"));
                }
            }
            let mut m = Mcp::start(f.cmd(&["mcp"]));
            assert!(m.call("floor_say", json!({"body":"x"})).1);
            assert!(m.ask("tools/list", json!({}))["tools"].as_array().unwrap().len() > 10);
            m.end();
            assert!(!f.db().exists() && !f.0.path().join(".floor").exists());
            // These open no store.
            assert!(f.cmd(&["guide"]).output().unwrap().status.success());
            assert!(f.cmd(&["--help"]).output().unwrap().status.success());
            // A copy on trial may run on any Mac.
            let mut c = f.cmd(&["who"]);
            assert!(c.env("MILLRYTE_SAFE_MODE", "1").output().unwrap().status.success());
        }
    }
}

#[test]
fn programs_that_were_running_when_the_mac_was_joined_stop_using_the_store() {
    let f = Floor::new();
    let mut c = f.cmd(&["mcp"]);
    c.env("FLOOR_AGENT", "me");
    let mut m = Mcp::start(c);
    assert!(!m.call("floor_join", json!({"project":"p","area":"me"})).1);
    let mut wait = f.cmd(&["inbox", "--wait"]);
    let wait = Waiting::start(wait.env("FLOOR_AGENT", "me"));
    // One that Millryte started, whose object was right when it began.
    let mut c = f.cmd(&["mcp"]);
    c.env("MILLRYTE_CALLER", at_tower("p", "w").to_string());
    let mut named = Mcp::start(c);
    assert!(!named.call("floor_brief", json!({})).1);
    let app = App::start(&f, None);
    assert!(app.get("/wall", "").starts_with("HTTP/1.1 200"));
    assert!(soon(|| f.one::<i64>("SELECT count(*) FROM waiters") == 1));
    let before = rows(&f.db(), &OLD_TABLES);
    f.mac_json(&joined());
    let (said, bad) = m.call("floor_say", json!({"body":"into the old store"}));
    assert!(bad && said.contains("joined to Tower"), "{said}");
    let out = Command::new("/usr/sbin/lsof").args(["-nP", "-Fn", "-p", &m.0.id().to_string()]).output().unwrap().stdout;
    assert!(!String::from_utf8_lossy(&out).contains("f.db"), "the store is closed");
    let (said, bad) = named.call("floor_say", json!({"body":"into the old store"}));
    assert!(bad && said.contains("joined to Tower"), "{said}");
    named.end();
    assert!(app.get("/wall", "").starts_with("HTTP/1.1 503"));
    assert_eq!(wait.end().0, Some(78));
    assert_eq!(rows(&f.db(), &OLD_TABLES), before);
    // It left again, and the same process goes on.
    std::fs::remove_file(f.0.path().join(".millryte/mac.json")).unwrap();
    assert!(!m.call("floor_say", json!({"body":"back"})).1);
    m.end();
    app.end();
}

// ---------------------------------------------------------------- answers that never arrive

/// Plays the two Millrytes for one agent, by "What was read and never arrived": which of its calls are lost, and until when.
struct Link<'a> {
    f: &'a Floor,
    who: Value,
    n: std::cell::Cell<u32>,
    lost: std::cell::RefCell<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq)]
enum End {
    Got,
    /// The answer was lost, and that is known by the next call.
    Lost,
    /// It was lost, and the two minutes are not over.
    LostLater,
}

impl<'a> Link<'a> {
    fn new(f: &'a Floor, who: Value) -> Self {
        Self { f, who, n: Default::default(), lost: Default::default() }
    }
    /// The object for a new call, and its number.
    fn object(&self, args: &[&str]) -> (Value, String) {
        self.n.set(self.n.get() + 1);
        let mac = self.who["mac"].as_str().unwrap();
        let ws = self.who["workspace"].as_str().or(self.who["session"].as_str()).unwrap();
        let number = format!("{:08x}{}{:0>12}", self.n.get(), &mac[..4], &ws[ws.len() - 8..]);
        // Only a call that asks for an inbox carries them.
        let lost = if args[0] == "inbox" { self.lost.borrow().clone() } else { vec![] };
        (with(self.who.clone(), json!({"call":number,"lost":lost})), number)
    }
    fn call(&self, args: &[&str], end: End) -> Value {
        let (who, number) = self.object(args);
        let v = self.f.ok(&who, args);
        self.over(args[0], number, &who["lost"], end);
        v
    }
    fn over(&self, what: &str, number: String, carried: &Value, end: End) {
        let marks = ["inbox", "read"].contains(&what);
        match end {
            // A number leaves only when a call that carried it was itself got.
            End::Got => self.lost.borrow_mut().retain(|l| !carried.as_array().unwrap().contains(&json!(l))),
            End::Lost if marks => self.lost.borrow_mut().push(number),
            _ => {}
        }
    }
}

fn two(f: &Floor) -> (Link<'_>, Link<'_>) {
    let a = Link::new(f, agent(LAPTOP, "Laptop", "bakery", "aaaa1111"));
    let b = Link::new(f, agent(LAPTOP, "Laptop", "bakery", "bbbb2222"));
    a.call(&["brief"], End::Got);
    b.call(&["brief"], End::Got);
    (a, b)
}

#[test]
fn a_lost_answer_is_given_out_again_until_it_arrives_and_then_never_again() {
    let f = Floor::new();
    let (a, b) = two(&f);
    a.call(&["say", "one"], End::Got);
    assert_eq!(bodies(&b.call(&["inbox"], End::Lost)), ["one"]);
    // Another call in between takes nothing back.
    b.call(&["say", "busy"], End::Got);
    a.call(&["say", "two"], End::Got);
    assert_eq!(bodies(&b.call(&["inbox"], End::Lost)), ["one", "two"]);
    let v = b.call(&["inbox"], End::Got);
    assert_eq!(bodies(&v), ["one", "two"], "that one was lost too");
    assert_eq!(v["entries"][0]["id"], 1, "with the same number");
    assert!(bodies(&b.call(&["inbox"], End::Got)).is_empty());
    // The same number once more, as when the `got` for the last one did not arrive in time.
    b.lost.borrow_mut().push("00000001".into());
    assert!(bodies(&b.call(&["inbox"], End::Got)).is_empty(), "a number that is not known changes nothing");
}

#[test]
fn what_another_answer_brought_is_not_given_again() {
    let f = Floor::new();
    let (a, b) = two(&f);
    a.call(&["say", "one"], End::Got);
    a.call(&["say", "two"], End::Got);
    b.call(&["inbox"], End::Lost);
    // It read the thread of the first one after that, and that answer arrived.
    b.call(&["read", "1"], End::Got);
    assert_eq!(bodies(&b.call(&["inbox"], End::Got)), ["two"]);
    // Lost in the other order, and the second one is only known to be lost later.
    a.call(&["say", "three"], End::Got);
    b.call(&["read", "3"], End::Lost);
    let (_, late) = b.object(&["read"]);
    let late = with(b.who.clone(), json!({"call":late}));
    f.ok(&late, &["read", "3"]);
    assert!(bodies(&b.call(&["inbox"], End::LostLater)).is_empty(), "it may still arrive");
    b.lost.borrow_mut().push(late["call"].as_str().unwrap().into());
    assert_eq!(bodies(&b.call(&["inbox"], End::Got)), ["three"]);
}

#[test]
fn a_change_that_was_acknowledged_has_arrived() {
    let f = Floor::new();
    let (a, b) = two(&f);
    a.call(&["change", "x", "newer", "--affects", "bbbb2222"], End::Got);
    b.call(&["inbox"], End::Lost);
    b.call(&["ack", "1", "--did", "looked"], End::Got);
    assert!(bodies(&b.call(&["inbox"], End::Got)).is_empty());
}

#[test]
fn the_news_of_a_topic_is_given_again_too_and_only_that() {
    let f = Floor::new();
    let (a, b) = two(&f);
    let topics = |v: Value| -> Vec<String> {
        v["new_topics"].as_array().unwrap().iter().map(|t| t["topic"].as_str().unwrap().into()).collect()
    };
    a.call(&["topic", "ovens", "--about", "Everything about ovens"], End::Got);
    assert_eq!(topics(b.call(&["inbox"], End::Lost)), ["bakery/ovens"]);
    a.call(&["topic", "bread", "--about", "Everything about bread"], End::Got);
    assert_eq!(topics(b.call(&["inbox"], End::Lost)), ["bakery/ovens", "bakery/bread"]);
    assert_eq!(topics(b.call(&["inbox"], End::Got)), ["bakery/ovens", "bakery/bread"]);
    assert!(topics(b.call(&["inbox"], End::Got)).is_empty());
}

#[test]
fn a_lost_answer_touches_only_its_own_agent_also_after_clear() {
    let f = Floor::new();
    let outside = |s: &str| with(example(), json!({"project":null,"workspace":null,"session":s}));
    let (a, b) = (Link::new(&f, outside("session-a")), Link::new(&f, outside("session-b")));
    for (l, area) in [(&a, "a"), (&b, "b")] {
        l.call(&["join", "--project", "p", "--area", area], End::Got);
    }
    let writer = Link::new(&f, agent(CABINET, "Cabinet", "p", "eeee5555"));
    writer.call(&["say", "for both"], End::Got);
    a.call(&["inbox"], End::Lost);
    b.call(&["inbox"], End::Got);
    // Even if somebody named the wrong number.
    b.lost.borrow_mut().extend(a.lost.borrow().clone());
    assert!(bodies(&b.call(&["inbox"], End::Got)).is_empty());
    assert_eq!(bodies(&a.call(&["inbox"], End::Got)), ["for both"]);
    // In Allele the session's id changes after /clear.
    let mut c = Link::new(&f, agent(LAPTOP, "Laptop", "p", "ffff6666"));
    c.call(&["brief"], End::Got);
    writer.call(&["say", "again"], End::Got);
    c.call(&["inbox"], End::Lost);
    c.who["session"] = json!("66666666-0000-4000-8000-000000000001");
    assert_eq!(bodies(&c.call(&["inbox"], End::Got)), ["again"]);
}

#[test]
fn a_wait_wakes_at_once_for_what_was_lost_and_ends_when_it_is_told_to() {
    let f = Floor::new();
    let (a, b) = two(&f);
    let wait = |l: &Link| {
        let (who, _) = l.object(&["inbox"]);
        Waiting::start(&mut f.by(&who, &["inbox", "--wait"]))
    };
    // Nobody listens any more: SIGTERM, before anything came. Nothing was marked.
    let mut c = wait(&b);
    assert!(soon(|| f.one::<i64>("SELECT count(*) FROM waiters") == 1));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!c.ended());
    let start = Instant::now();
    unsafe { libc::kill(c.0.id() as i32, libc::SIGTERM) };
    c.end();
    assert!(start.elapsed() < Duration::from_secs(5));
    a.call(&["say", "one"], End::Got);
    b.call(&["inbox"], End::Lost);
    let v: Value = serde_json::from_str(&wait(&b).end().1).unwrap();
    assert_eq!(bodies(&v), ["one"]);
}

#[test]
fn an_agents_tool_gives_a_lost_answer_again_too() {
    let f = Floor::new();
    let (a, b) = two(&f);
    a.call(&["say", "one"], End::Got);
    let tool = |name: &str, args: Value, end: End| {
        let what = name.trim_start_matches("floor_");
        let (who, number) = b.object(&[what]);
        let mut c = f.cmd(&["mcp"]);
        c.env("MILLRYTE_CALLER", who.to_string());
        let mut m = Mcp::start(c);
        let (said, bad) = m.call(name, args);
        assert!(!bad, "{said}");
        m.end();
        b.over(what, number, &who["lost"], end);
        said
    };
    assert!(tool("floor_inbox", json!({}), End::Lost).contains("one"));
    assert!(tool("floor_read", json!({"id":1}), End::Lost).contains("one"));
    assert!(tool("floor_inbox", json!({}), End::Got).contains("one"));
    assert!(tool("floor_inbox", json!({}), End::Got).starts_with("Nothing new."));
}

// ---------------------------------------------------------------- the page

struct App {
    port: u16,
    _ports: [TcpListener; 2],
    tool: Child,
}

impl App {
    fn start(f: &Floor, mac: Option<Value>) -> Self {
        Self::start_with(f, mac, true)
    }
    fn start_with(f: &Floor, mac: Option<Value>, changes: bool) -> Self {
        let l = loop {
            let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
            if let Ok(v6) = TcpListener::bind(("::1", v4.local_addr().unwrap().port())) {
                break [v4, v6];
            }
        };
        let port = l[0].local_addr().unwrap().port();
        let mut line = json!({"agreement":1,"ports":[3,4],"address":format!("http://floor.localhost:{port}"),
            "hostname":null,"changes":changes,"end_sign_ins":false});
        if let Some(m) = mac {
            line["mac"] = m;
        }
        let mut c = f.cmd(&["serve", "--from-app"]);
        let fds = [l[0].as_raw_fd(), l[1].as_raw_fd()];
        unsafe {
            c.pre_exec(move || {
                let high = fds.map(|fd| libc::fcntl(fd, libc::F_DUPFD, 100));
                for (from, to) in high.into_iter().zip([3, 4]) {
                    if from < 0 || libc::dup2(from, to) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(from);
                }
                Ok(())
            });
        }
        let mut tool = c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        writeln!(tool.stdin.as_mut().unwrap(), "{line}").unwrap();
        Self { port, _ports: l, tool }
    }
    fn send(&self, first: &str, more: &str, body: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let own = format!("floor.localhost:{}", self.port);
        let n = body.len();
        write!(s, "{first} HTTP/1.1\r\nHost: {own}\r\nOrigin: http://{own}\r\nContent-Type: application/json\r\n{more}Content-Length: {n}\r\n\r\n{body}").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }
    fn get(&self, path: &str, more: &str) -> String {
        self.send(&format!("GET {path}"), more, "")
    }
    fn health(&self) -> Value {
        serde_json::from_str(self.get("/health", "").split_once("\r\n\r\n").unwrap().1).unwrap()
    }
    fn end(mut self) -> (Option<i32>, String) {
        drop(self.tool.stdin.take());
        let o = self.tool.wait_with_output().unwrap();
        (o.status.code(), text(&o))
    }
}

#[test]
fn a_page_request_that_says_who_asks_must_say_it_right_and_gets_no_right_from_it() {
    let f = Floor::new();
    f.ok(&example(), &["say", "soup"]);
    let app = App::start(&f, Some(json!({"id":TOWER,"name":"Tower"})));
    let header = |v: &Value, name: &str| format!("{name}: {v}\r\n");
    let good = header(&example(), "Millryte-Caller");
    assert!(app.get("/wall", &good).starts_with("HTTP/1.1 200"));
    assert!(app.get("/wall", "").starts_with("HTTP/1.1 200"), "made on this Mac");
    assert!(app.get("/wall", "").contains("\"mac\":\"Laptop\""));
    let bad = header(&with(example(), json!({"format":9})), "millryte-caller");
    for h in [&bad, "Millryte-Caller: x\r\n", "Millryte-Caller:\r\n", &format!("{good}{good}")] {
        for path in ["GET /wall", "GET /", "GET /health", "POST /close", "POST /use"] {
            assert!(
                app.send(path, h, "{\"id\":1,\"why\":\"x\",\"unsent\":false}").starts_with("HTTP/1.1 400"),
                "{path} {h}"
            );
        }
    }
    // The right to sign off is no sign-in.
    let may = header(&with(at_tower("p", "w"), json!({"sign_off":true})), "Millryte-Caller");
    assert!(app.send("POST /close", &may, "{\"id\":1,\"why\":\"x\"}").starts_with("HTTP/1.1 403"));
    assert_eq!(f.one::<i64>("SELECT count(*) FROM closed"), 0);
    assert_eq!(app.end().0, Some(0));
    let wrong = App::start(&f, Some(json!({"id":"x","name":"Tower"})));
    let (code, said) = wrong.end();
    assert!(code == Some(64) && said.contains("`mac`"), "{said}");
}

#[test]
fn health_shows_the_mac_of_old_rows_only_where_there_can_be_several() {
    let f = Floor::new();
    let app = App::start(&f, None);
    let h = app.health();
    assert!(h.get("old_rows_mac").is_none() && h["store"].get("old_rows_mac").is_none(), "{h}");
    app.end();
    assert_eq!(f.one::<i64>("SELECT count(*) FROM macs"), 0);
}

#[test]
fn with_changes_off_the_store_stays_as_it_is_and_the_mac_is_noted_once_they_are_on() {
    for told in [true, false] {
        let f = Floor::new();
        alone(&f);
        f.sql().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        // Told by the start line, or only by `mac.json`.
        let mac = told.then(|| json!({"id":TOWER,"name":"Tower"}));
        f.mac_json(&records());
        let files = || {
            let wal = std::fs::read(f.0.path().join("f.db-wal")).unwrap_or_default();
            (std::fs::read(f.db()).unwrap(), wal)
        };
        let before = files();
        let mut app = App::start_with(&f, mac, false);
        for _ in 0..2 {
            let h = app.health();
            assert!(h.get("old_rows_mac").is_some_and(Value::is_null), "told {told}: {h}");
        }
        assert!(app.get("/wall", "").starts_with("HTTP/1.1 200"));
        assert!(files() == before, "told {told}: the store was written to");
        // Without any use, so the store is asked and not the page.
        writeln!(app.tool.stdin.as_mut().unwrap(), "{{\"changes\":true}}").unwrap();
        if told {
            assert!(soon(|| f.one::<i64>("SELECT count(*) FROM first_mac") == 1));
        }
        assert!(soon(|| app.health()["old_rows_mac"] == TOWER), "told {told}");
        app.end();
    }
}

// ---------------------------------------------------------------- the store, there and back

#[test]
fn version_7_changes_no_row_and_going_back_to_6_keeps_everything_but_the_macs() {
    let f = Floor::new();
    alone(&f);
    // One left a topic, and one was not told of everything yet.
    let undone = "DELETE FROM follows WHERE agent_id=1; DELETE FROM notified; INSERT INTO notified VALUES (1,1,1)";
    f.sql().execute_batch(undone).unwrap();
    f.sql().execute_batch(include_str!("back-to-6.sql")).unwrap();
    let before = rows(&f.db(), &OLD_TABLES);
    assert!(before.len() > 20);
    assert_eq!(f.one::<i64>("PRAGMA user_version"), 6);
    assert!(f.cmd(&["search", "first"]).output().unwrap().status.success());
    assert_eq!(f.one::<i64>("PRAGMA user_version"), 7);
    assert_eq!(rows(&f.db(), &OLD_TABLES), before);
    // With two Macs in it, then back, and up again: the same agents.
    let l = agent(LAPTOP, "Laptop", "bakery", "cccc3333");
    f.ok(&l, &["say", "from afar"]);
    f.ok(&at_tower("bakery", "aaaa1111"), &["inbox"]);
    let before = rows(&f.db(), &OLD_TABLES);
    f.sql().execute_batch(include_str!("back-to-6.sql")).unwrap();
    assert_eq!(rows(&f.db(), &OLD_TABLES), before);
    let agents = f.one::<i64>("SELECT count(*) FROM agents");
    f.ok(&l, &["brief"]);
    f.ok(&at_tower("bakery", "aaaa1111"), &["brief"]);
    assert_eq!(f.one::<i64>("SELECT count(*) FROM agents"), agents);
}

/// The Floor as it was released before this one. The tests that need it are run by
///     FLOOR_BEFORE=/path/to/floor-0.7.0 cargo test --test macs -- --ignored
fn floor_before() -> String {
    let bin = std::env::var("FLOOR_BEFORE").expect("FLOOR_BEFORE names a Floor 0.7.0");
    let o = Command::new(&bin).arg("--version").output().unwrap();
    assert!(text(&o).starts_with("floor 0.7.0"), "{}", text(&o));
    bin
}

#[test]
#[ignore = "needs FLOOR_BEFORE"]
fn alone_every_output_exit_code_and_row_is_the_same_as_in_the_last_release() {
    let old = floor_before();
    let run = |bin: &str| {
        let f = Floor::new();
        let w = f.folder("bakery", "aaaa1111");
        let mut said = Vec::new();
        for (who, args) in [
            ("w", &["brief"][..]),
            ("a", &["brief"]),
            ("a", &["join", "--project", "bakery", "--area", "a"]),
            ("s", &["join", "--project", "other", "--area", "s"]),
            ("a", &["topic", "ovens", "--about", "Everything about ovens"]),
            ("w", &["say", "hello @a", "--lesson"]),
            ("a", &["inbox"]),
            ("a", &["reply", "1", "hi"]),
            ("w", &["inbox"]),
            ("s", &["ask", "which?", "--to", "bakery/a"]),
            ("a", &["read", "3"]),
            ("a", &["depend", "x"]),
            ("w", &["change", "x", "new"]),
            ("a", &["ack", "4", "--did", "it"]),
            ("a", &["useful", "1", "--why", "it helped"]),
            ("a", &["who"]),
            ("a", &["topics", "--all"]),
            ("a", &["threads", "general"]),
            ("a", &["search", "hello"]),
            ("a", &["session", "s-1"]),
            ("a", &["session", "nobody"]),
            ("a", &["close", "1", "--why", "done"]),
            ("a", &["reply", "1", "late"]),
            ("a", &["report", "--after", "0"]),
            ("a", &["inbox", "--wait", "--timeout", "1"]),
            ("nobody", &["brief"]),
            ("a", &["guide"]),
            ("a", &["--help"]),
        ] {
            for json in [true, false] {
                if args[0] == "who" {
                    // Sorted by whole seconds, so a run that crosses one would differ.
                    f.sql().execute_batch("UPDATE agents SET seen_at=datetime('now',(id-100)||' minutes')").unwrap();
                }
                let mut c = f.plain(bin, &if json { [&["--json"], args].concat() } else { args.to_vec() });
                match who {
                    "w" => c.current_dir(&w),
                    "s" => c.env("CLAUDE_CODE_SESSION_ID", "s-1"),
                    "a" => c.env("FLOOR_AGENT", "a"),
                    _ => &mut c,
                };
                let o = c.output().unwrap();
                said.push(format!("{args:?} {:?} {}", o.status.code(), no_times(&text(&o))));
            }
        }
        let mut c = f.plain(bin, &["mcp"]);
        c.env("FLOOR_AGENT", "a");
        let mut m = Mcp::start(c);
        said.push(m.ask("initialize", json!({})).to_string());
        said.push(m.ask("tools/list", json!({})).to_string());
        said.push(no_times(&format!("{:?}", m.call("floor_brief", json!({})))));
        m.end();
        let mut files: Vec<_> = walk(f.0.path());
        files.sort();
        (said, rows(&f.db(), &OLD_TABLES), files)
    };
    let (before, now) = (run(&old), run(env!("CARGO_BIN_EXE_floor")));
    for (b, n) in before.0.iter().zip(&now.0) {
        assert_eq!(b, n);
    }
    assert_eq!((before.0.len(), before.1, before.2), (now.0.len(), now.1, now.2));
}

fn walk(d: &Path) -> Vec<String> {
    std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .flat_map(|p| if p.is_dir() { walk(&p) } else { vec![p.file_name().unwrap().to_string_lossy().into_owned()] })
        .collect()
}

/// `2026-12-28 01:02:03` becomes `T`.
fn no_times(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let shape: Vec<char> = "dddd-dd-dd dd:dd:dd".chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        let hit = c.len() - i >= shape.len()
            && shape.iter().zip(&c[i..]).all(|(s, c)| if *s == 'd' { c.is_ascii_digit() } else { s == c });
        out.push(if hit { 'T' } else { c[i] });
        i += if hit { shape.len() } else { 1 };
    }
    out
}

#[test]
#[ignore = "needs FLOOR_BEFORE"]
fn the_last_release_and_this_one_on_one_store_do_no_harm_in_either_direction() {
    let old = floor_before();
    let f = Floor::new();
    let w = f.folder("bakery", "aaaa1111");
    let old_cmd = |args: &[&str]| {
        let mut c = f.plain(&old, args);
        c.current_dir(&w);
        c
    };
    answer(old_cmd(&["--json", "join", "--area", "api"]));
    answer(old_cmd(&["--json", "say", "from the old one"]));
    // One of the old ones is still running, with the store open, when the new one comes.
    let mut running = Mcp::start(old_cmd(&["mcp"]));
    assert!(!running.call("floor_who", json!({})).1);
    let before = rows(&f.db(), &OLD_TABLES);
    assert!(f.cmd(&["who"]).output().unwrap().status.success());
    assert_eq!(f.one::<i64>("PRAGMA user_version"), 7);
    assert_eq!(rows(&f.db(), &OLD_TABLES), before);

    // It goes on, as the same agent, and neither loses anything of the other.
    let here = at_tower("bakery", "aaaa1111");
    let far = agent(LAPTOP, "Laptop", "bakery", "aaaa1111");
    f.ok(&far, &["say", "from afar"]);
    let (said, bad) = running.call("floor_inbox", json!({}));
    assert!(!bad && said.contains("from afar"), "{said}");
    let (said, bad) = running.call("floor_say", json!({"body":"still here"}));
    assert!(!bad, "{said}");
    assert_eq!(bodies(&f.ok(&far, &["inbox"])), ["still here"]);
    assert!(f.ok(&here, &["brief"])["message"].as_str().unwrap().starts_with("You are bakery/api on Tower."));
    assert_eq!(f.one::<i64>("SELECT count(*) FROM agents"), 2);
    running.end();

    // A new start of the old one refuses, and changes nothing.
    f.sql().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let bytes = std::fs::read(f.db()).unwrap();
    for args in [&["who"][..], &["say", "x"], &["inbox"], &["serve", "--port", "0"], &["mcp"]] {
        let o = old_cmd(args).stdin(Stdio::null()).output().unwrap();
        assert!(!o.status.success() && text(&o).contains("this store is version 7"), "{args:?} {}", text(&o));
    }
    assert_eq!(std::fs::read(f.db()).unwrap(), bytes);

    // The way back, with the real old one.
    let before = rows(&f.db(), &OLD_TABLES);
    f.sql().execute_batch(include_str!("back-to-6.sql")).unwrap();
    let v = answer(old_cmd(&["--json", "report", "--after", "0"]));
    assert_eq!(bodies(&v), ["from the old one", "from afar", "still here"]);
    assert_eq!(rows(&f.db(), &OLD_TABLES), before);
    assert!(answer(old_cmd(&["--json", "brief"]))["message"].as_str().unwrap().starts_with("You are bakery/api."));
    // And it is the store that the old one makes itself.
    let fresh = Floor::new();
    assert!(fresh.plain(&old, &["who"]).output().unwrap().status.success());
    let schema =
        "SELECT group_concat(sql,';') FROM (SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name)";
    assert_eq!(f.one::<String>(schema), fresh.one::<String>(schema));
}
