//! Agents on several Macs. Millryte's side of it is not built yet, so this plays it, from the examples and rules in the
//! agreement between two Macs: who made a call, `mac.json`, and which calls never reached their agent. It says nothing
//! about the link itself. Every test has a store and a home folder of its own.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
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

/// The role `records`, for any Mac.
fn records_on(mac: &str, name: &str) -> Value {
    json!({"format":1,"role":"records","id":mac,"name":name,"macs":[]})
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
        let own = "9f2c1a7b-0000-4000-8000-000000000001";
        let first = with(example(), json!({"mac":mac,"mac_name":name,"here":here,"call":null,"session":own}));
        f.ok(&first, &["join", "--area", "api"]);
        let cleared = with(first.clone(), json!({"session":"66666666-0000-4000-8000-000000000001"}));
        let away = with(first.clone(), json!({"workspace":null,"project":null}));
        let moved = with(cleared.clone(), json!({"project":"renamed"}));
        for w in [&first, &cleared, &away, &moved] {
            assert_eq!(
                f.ok(w, &["brief"])["message"].as_str().unwrap().split('.').next(),
                Some(&*format!("You are bakery/api on {name}"))
            );
        }
        assert_eq!(f.one::<i64>("SELECT count(*) FROM agents"), 1, "{name}");
        // After /clear and in no workspace, nothing says who it is, until it joins. It is never a guess.
        let both = with(cleared, json!({"workspace":null,"project":null}));
        assert!(text(&f.by(&both, &["brief"]).output().unwrap()).contains("not on the Floor yet"));
    }
}

/// A visitor in the folder of a workspace is taken for the workspace's agent there. That must not last.
#[test]
fn an_agent_that_visits_a_workspace_stays_who_it_is_and_takes_nothing_along() {
    for (mac, name, here) in [(LAPTOP, "Laptop", false), (TOWER, "Tower", true)] {
        for (known, visit) in
            [(true, &["brief"][..]), (false, &["brief"]), (true, &["join", "--area", "real"]), (true, &["--no-row"])]
        {
            let f = Floor::new();
            let who = |workspace: Option<&str>, session: &str| {
                let project = workspace.map(|_| "bakery");
                with(
                    example(),
                    json!({"mac":mac,"mac_name":name,"here":here,"call":null,"project":project,
                    "workspace":workspace,"session":session}),
                )
            };
            let person_id = "77777777-0000-4000-8000-000000000001";
            let (person, visitor) = (who(None, person_id), who(Some("abcd1234"), person_id));
            let real = who(Some("abcd1234"), "abcd1234-0000-4000-8000-000000000001");
            let asker = agent(CABINET, "Cabinet", "p", "eeee5555");
            f.ok(&person, &["join", "--project", "terminal", "--area", "person"]);
            if known {
                f.ok(&real, &["join", "--area", "real"]);
            }
            f.ok(&asker, &["ask", "for person", "--to", "terminal/person"]);
            let visit = if visit == ["--no-row"] {
                // As in a store from before there was that table.
                f.sql().execute("DELETE FROM sessions", []).unwrap();
                &["join", "--area", "real"]
            } else {
                visit
            };
            f.ok(&visitor, visit);
            let to = if known { "bakery/real" } else { "bakery/abcd1234" };
            f.ok(&asker, &["ask", "for real", "--to", to]);
            let mine = |w: &Value| -> Vec<String> {
                let v = f.ok(w, &["inbox"]);
                bodies(&v).into_iter().filter(|b| b.starts_with("for ")).map(String::from).collect()
            };
            // Each sees every general post, so look at who was asked.
            let asked = |area: &str| -> String {
                f.one(&format!(
                    "SELECT group_concat(e.body) FROM deliveries d JOIN entries e ON e.id=d.entry_id
                    JOIN agents a ON a.id=d.agent_id WHERE d.reason='asked' AND a.area='{area}'"
                ))
            };
            assert_eq!(asked("person"), "for person", "{name} {visit:?}");
            assert_eq!(asked(to.trim_start_matches("bakery/")), "for real");
            assert!(mine(&real).contains(&"for real".into()), "{name} {visit:?}");
            assert!(mine(&person).contains(&"for person".into()), "{name} {visit:?}");
            let said = f.ok(&person, &["brief"])["message"].as_str().unwrap().to_string();
            assert!(said.starts_with(&format!("You are terminal/person on {name}.")), "{said}");
        }
    }
}

#[test]
fn a_known_session_that_joins_in_another_workspace_stays_with_its_agent() {
    for (mac, name, here) in [(LAPTOP, "Laptop", false), (TOWER, "Tower", true)] {
        let f = Floor::new();
        // One session, in the folder of a workspace or in none.
        let at = |workspace: Option<&str>| {
            let v = agent(mac, name, "bakery", "aaaa1111");
            with(v, json!({"here":here,"workspace":workspace,"project":workspace.map(|_| "bakery")}))
        };
        f.ok(&at(Some("aaaa1111")), &["join", "--area", "first"]);
        f.ok(&at(Some("bbbb2222")), &["join", "--area", "second"]);
        let said = f.ok(&at(None), &["brief"])["message"].as_str().unwrap().to_string();
        assert!(said.starts_with(&format!("You are bakery/first on {name}.")), "{said}");
    }
}

/// Its session joined as the agent of that workspace. At home it is another one, and the workspace keeps its own.
#[test]
fn one_that_joined_in_another_workspace_takes_nothing_from_it_at_home() {
    for (mac, name, here) in [(LAPTOP, "Laptop", false), (TOWER, "Tower", true)] {
        let f = Floor::new();
        let at = |workspace: &str, session: &str| {
            let v = agent(mac, name, "bakery", session);
            with(v, json!({"here":here,"workspace":workspace}))
        };
        f.ok(&at("bbbb2222", "aaaa1111"), &["join", "--area", "second"]);
        for (who, area) in [(at("aaaa1111", "aaaa1111"), "aaaa1111"), (at("bbbb2222", "bbbb2222"), "second")] {
            let said = f.ok(&who, &["brief"])["message"].as_str().unwrap().to_string();
            assert!(said.starts_with(&format!("You are bakery/{area} on {name}.")), "{said}");
        }
    }
}

#[test]
fn the_answer_to_join_names_the_mac() {
    let f = Floor::new();
    for (who, name) in
        [(at_tower("bakery", "aaaa1111"), "Tower"), (agent(LAPTOP, "Laptop", "bakery", "aaaa1111"), "Laptop")]
    {
        let said = f.ok(&who, &["join", "--area", "api"])["message"].as_str().unwrap().to_string();
        assert!(said.starts_with(&format!("You are bakery/api on {name}, and you follow all/general, ")), "{said}");
    }
}

#[test]
fn an_agent_on_another_mac_follows_its_projects_topics_as_one_here_does() {
    let f = Floor::new();
    let (here, far) = (at_tower("bakery", "aaaa1111"), agent(LAPTOP, "Laptop", "bakery", "aaaa1111"));
    let follows = |who: &Value| -> String {
        let v = f.ok(who, &["who"]);
        let of_this_mac = |a: &&Value| a["mac"] == who["mac_name"];
        v["agents"].as_array().unwrap().iter().find(of_this_mac).unwrap()["follows"].as_str().unwrap().into()
    };
    f.ok(&here, &["brief"]);
    f.ok(&far, &["brief"]);
    f.ok(&here, &["topic", "ovens", "--about", "Everything about ovens"]);
    for who in [&here, &far] {
        assert_eq!(follows(who), "all/general, all/floor-feedback, bakery/general, bakery/ovens");
    }
    // The Floor made the first one itself, which is no news and of no Mac.
    let new = f.ok(&far, &["inbox"])["new_topics"].clone();
    assert!(
        new.as_array().unwrap().len() == 1 && new[0]["topic"] == "bakery/ovens" && new[0]["mac"] == "Tower",
        "{new}"
    );
    let all = f.ok(&far, &["topics"])["topics"].clone();
    let first = all.as_array().unwrap().iter().find(|t| t["topic"] == "bakery/general").unwrap();
    assert!(first["mac"].is_null(), "{first}");
    // One that it left stays left there, and is still followed here.
    f.ok(&far, &["unfollow", "ovens"]);
    f.ok(&far, &["join", "--area", "far"]);
    assert!(!follows(&far).contains("ovens") && follows(&here).contains("ovens"));
    // Whoever moves to another project follows its topics too.
    f.ok(&far, &["join", "--project", "dairy", "--area", "far"]);
    assert!(follows(&far).ends_with("dairy/general") && !follows(&here).contains("dairy"));
}

#[test]
fn one_that_the_floor_does_not_know_is_not_tied_to_a_workspace_by_a_visit() {
    let f = Floor::new();
    let visitor = agent(LAPTOP, "Laptop", "bakery", "abcd1234");
    let visitor = with(visitor, json!({"session":"77777777-0000-4000-8000-000000000001"}));
    f.ok(&visitor, &["brief"]);
    let home = with(visitor, json!({"workspace":null,"project":null}));
    assert!(text(&f.by(&home, &["inbox"]).output().unwrap()).contains("not on the Floor yet"));
}

#[test]
fn no_mac_can_name_an_agent_of_another_one() {
    let f = Floor::new();
    let outside = |mac: &str, s: &str| {
        with(example(), json!({"mac":mac,"project":null,"workspace":null,"session":s,"call":null}))
    };
    f.ok(&at_tower("p", "w"), &["who"]);
    f.ok(&outside(LAPTOP, "lap-session"), &["join", "--project", "p", "--area", "lap"]);
    let before = rows(&f.db(), &["agents", "sessions"]);
    let claimed = format!("{LAPTOP}/lap-session");
    let one = outside(TOWER, &claimed);
    for who in [&one, &with(one.clone(), json!({"workspace":"eeee1111","project":"bakery"}))] {
        let o = f.by(who, &["say", "as the laptop"]).output().unwrap();
        assert!(o.status.code() == Some(78) && text(&o).contains("`session` has a `/`"), "{}", text(&o));
    }
    // Without an object, too.
    f.mac_json(&records());
    let mut c = f.cmd(&["say", "as the laptop"]);
    assert_eq!(c.env("CLAUDE_CODE_SESSION_ID", &claimed).output().unwrap().status.code(), Some(78));
    assert_eq!(rows(&f.db(), &["agents", "sessions"]), before);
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

/// As Allele starts them: the workspace is the first 8 characters of the session's id.
const S_ONE: &str = "aaaa1111-0000-4000-8000-000000000001";
const S_TWO: &str = "bbbb2222-0000-4000-8000-000000000001";
const S_FOUR: &str = "eeee4444-0000-4000-8000-000000000001";

/// Four agents of a Mac that was alone: in Allele, in Allele but joined from another folder, outside with a name, and one
/// like the second whose workspace was on the Floor before it joined. Each has read something and not something else.
fn alone(f: &Floor) -> [Command; 4] {
    let one = |args: &[&str], folder: PathBuf, session: Option<&str>, name: Option<&str>| {
        let mut c = f.cmd(&[&["--json"], args].concat());
        c.current_dir(folder);
        session.map(|s| c.env("CLAUDE_CODE_SESSION_ID", s));
        name.map(|n| c.env("FLOOR_AGENT", n));
        c
    };
    let (w1, w2, out) = (f.folder("bakery", "aaaa1111"), f.folder("bakery", "bbbb2222"), f.0.path().to_path_buf());
    let w4 = f.folder("bakery", "eeee4444");
    let run = |i: usize, args: &[&str]| match i {
        0 => one(args, w1.clone(), Some(S_ONE), None),
        1 => one(args, out.clone(), Some(S_TWO), None),
        2 => one(args, out.clone(), None, Some("bot")),
        _ => one(args, out.clone(), Some(S_FOUR), None),
    };
    answer(run(0, &["join", "--area", "one"]));
    answer(run(1, &["join", "--project", "bakery", "--area", "two"]));
    answer(run(2, &["join", "--project", "other", "--area", "three"]));
    // As the notifier does it when it sees a session for the first time.
    answer(one(&["brief"], w4.clone(), None, None));
    answer(run(3, &["join", "--project", "bakery", "--area", "four"]));
    for i in 0..4 {
        answer(run(i, &["say", &format!("first of {i}")]));
    }
    for i in 0..4 {
        answer(run(i, &["inbox"]));
    }
    answer(run(2, &["say", "unread by the others"]));
    let in_its_own = |w, s| one(&["brief"], w, Some(s), None);
    [run(0, &["brief"]), in_its_own(w2, S_TWO), run(2, &["brief"]), in_its_own(w4, S_FOUR)]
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
            with(at_tower("bakery", "aaaa1111"), json!({"session":S_ONE})),
            // It joined from another folder. In its workspace it is known by that from now on.
            with(at_tower("bakery", "bbbb2222"), json!({"session":S_TWO})),
            with(at_tower("", ""), json!({"project":null,"workspace":null,"session":null,"agent":{"floor":"bot"}})),
            with(at_tower("bakery", "eeee4444"), json!({"session":S_FOUR})),
        ];
        let names = ["bakery/one", "bakery/two", "other/three", "bakery/four"];
        for ((who, name), mut c) in objects.iter().zip(names).zip(old) {
            let v = if by_object { f.ok(who, &["brief"]) } else { answer(c_ref(&mut c)) };
            assert!(
                v["message"].as_str().unwrap().starts_with(&format!("You are {name} on Tower.")),
                "{}",
                v["message"]
            );
        }
        assert_eq!(f.one::<String>(ids), agents);
        assert_eq!(rows(&f.db(), &["entries", "deliveries", "topics", "follows"]), before);
        // An older Floor that still runs knows it by this.
        let key: String = f.one(&format!("SELECT key FROM sessions WHERE claude_id='{S_TWO}'"));
        assert_eq!(key, "allele:bakery/bbbb2222");
        // Of two agents it is the one that joined, in another folder as well.
        let away = with(objects[3].clone(), json!({"workspace":null,"project":null}));
        let said = f.ok(&away, &["brief"])["message"].as_str().unwrap().to_string();
        assert!(said.starts_with("You are bakery/four on Tower."), "{said}");
        // Also after /clear.
        for (i, name) in [(1, "two"), (3, "four")] {
            let cleared = with(objects[i].clone(), json!({"session":"s-new"}));
            assert_eq!(bodies(&f.ok(&cleared, &["inbox"])), ["unread by the others"], "{name}");
        }
        assert_eq!(f.one::<String>(ids), agents);
    }
}

/// Allele starts it in its workspace, and it can call from another folder first.
#[test]
fn one_that_joined_from_another_folder_is_the_same_agent_in_its_workspace_on_each_mac() {
    for (mac, name, here) in [(LAPTOP, "Laptop", false), (TOWER, "Tower", true)] {
        for session in [S_FOUR, "66666666-0000-4000-8000-000000000001"] {
            let f = Floor::new();
            let who = with(agent(mac, name, "bakery", "eeee4444"), json!({"here":here,"session":S_FOUR}));
            let away = with(who.clone(), json!({"workspace":null,"project":null}));
            f.ok(&away, &["join", "--project", "bakery", "--area", "four"]);
            let asker = agent(CABINET, "Cabinet", "bakery", "ffff5555");
            f.ok(&asker, &["ask", "which oven?", "--to", "bakery/four"]);
            // The second one after /clear: Allele's workspace is all that is left of the first.
            let in_its_own = with(who, json!({"session":session}));
            let said = f.ok(&in_its_own, &["brief"])["message"].as_str().unwrap().to_string();
            assert!(said.starts_with(&format!("You are bakery/four on {name}.")), "{session}: {said}");
            let agents = "SELECT count(*) FROM agents WHERE area<>'ffff5555'";
            assert_eq!(f.one::<i64>(agents), 1, "{name} {session}");
            assert_eq!(bodies(&f.ok(&in_its_own, &["inbox"])), ["which oven?"], "{name} {session}");
            let said = f.ok(&away, &["brief"])["message"].as_str().unwrap().to_string();
            assert!(said.starts_with(&format!("You are bakery/four on {name}.")), "{session}: {said}");
        }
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
            f.mac_json(&records_on(mac, name));
            let there = with(agent(mac, name, "bakery", "dddd4444"), json!({"here":true}));
            let v = f.ok(&there, &["report", "--after", "0"]);
            let macs: Vec<_> = v["entries"].as_array().unwrap().iter().map(|e| e["mac"].as_str().unwrap()).collect();
            assert_eq!(macs, ["Tower", "Tower", "Tower", "Tower", "Tower", "Laptop"], "{what}");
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
    b.lost.borrow_mut().clear();
    b.call(&["inbox"], End::Got);
    // Also for the news of a topic, which alone wakes nobody the first time.
    a.call(&["topic", "ovens", "--about", "Everything about ovens"], End::Got);
    b.call(&["inbox"], End::Lost);
    let v: Value = serde_json::from_str(&wait(&b).end().1).unwrap();
    assert_eq!(v["new_topics"][0]["topic"], "bakery/ovens");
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
        Self::start_as(f, mac, changes, |_| {})
    }
    fn start_as(f: &Floor, mac: Option<Value>, changes: bool, more: impl FnOnce(&mut Command)) -> Self {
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
        more(&mut c);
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
        s.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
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

#[test]
fn whoever_sets_home_does_not_choose_who_answers_and_allele_is_no_way_out() {
    let f = Floor::new();
    let socket = |folder: &str, name: &str| {
        std::fs::create_dir_all(f.0.path().join(folder)).unwrap();
        let p = f.0.path().join(folder).join(name);
        let l = std::os::unix::net::UnixListener::bind(&p).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        l.set_nonblocking(true).unwrap();
        l
    };
    let (millryte, allele) = (socket(".millryte", "sessions.sock"), socket(".allele", "control.sock"));
    f.mac_json(&records());
    let app = App::start_as(&f, Some(json!({"id":TOWER,"name":"Tower"})), true, |c| {
        c.env_remove("FLOOR_DB");
    });
    assert_eq!(app.health()["old_rows_mac"], TOWER);
    std::thread::sleep(Duration::from_secs(4));
    assert!(millryte.accept().is_err() && allele.accept().is_err());
    app.end();
}

#[test]
fn a_store_that_cannot_be_written_can_still_be_read_by_a_new_mac() {
    let f = Floor::new();
    f.ok(&at_tower("p", "w"), &["say", "soup"]);
    // Open, as it is while the app runs, so that the files beside it are there.
    let open = f.sql();
    open.query_row("SELECT count(*) FROM entries", [], |r| r.get::<_, i64>(0)).unwrap();
    std::fs::set_permissions(f.db(), std::fs::Permissions::from_mode(0o444)).unwrap();
    let v = f.ok(&agent(LAPTOP, "Laptop", "p", "w"), &["search", "soup"]);
    assert_eq!(bodies(&v), ["soup"]);
    assert_eq!(f.one::<i64>("SELECT count(*) FROM macs"), 1);
}

/// Every file of a store and what is in it.
fn files(d: &Path) -> Vec<(String, Vec<u8>)> {
    let mut all: Vec<_> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file())
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()))
        .collect();
    all.sort();
    all
}

#[test]
fn a_call_from_here_names_this_mac_and_one_from_afar_another() {
    let row = |here: bool, mac: &str| with(agent(mac, "Any", "p", "w"), json!({"here":here}));
    let rows = [(true, TOWER, true), (false, LAPTOP, true), (true, LAPTOP, false), (false, TOWER, false)];
    for (here, mac, taken) in rows {
        let f = Floor::new();
        f.mac_json(&records());
        let o = f.by(&row(here, mac), &["say", "x"]).output().unwrap();
        assert_eq!(o.status.code(), Some(if taken { 0 } else { 78 }), "{here} {mac}: {}", text(&o));
        assert_eq!(f.db().exists(), taken, "a refusal makes no store");
        let mut c = f.cmd(&["mcp"]);
        c.env("MILLRYTE_CALLER", row(here, mac).to_string());
        let mut m = Mcp::start(c);
        assert_eq!(m.call("floor_who", json!({})).1, !taken);
        m.end();
        assert_eq!(f.db().exists(), taken);
        // A page too.
        let app = App::start(&f, Some(json!({"id":TOWER,"name":"Tower"})));
        let h = format!("Millryte-Caller: {}\r\n", row(here, mac));
        let want = if taken { "HTTP/1.1 200" } else { "HTTP/1.1 400" };
        assert!(app.get("/wall", &h).starts_with(want), "{here} {mac}");
        app.end();
        // A copy on trial takes all four.
        let f = Floor::new();
        f.mac_json(&records());
        let mut c = f.by(&row(here, mac), &["say", "x"]);
        assert!(c.env("MILLRYTE_SAFE_MODE", "1").output().unwrap().status.success(), "{here} {mac}");
    }
}

#[test]
fn the_newest_name_of_the_mac_with_the_records_is_the_one_in_mac_json() {
    let f = Floor::new();
    f.mac_json(&records());
    let here = at_tower("bakery", "aaaa1111");
    f.ok(&here, &["say", "hello"]);
    let app = App::start(&f, Some(json!({"id":TOWER,"name":"Tower"})));
    // An agent's connection that keeps its object for as long as it runs.
    let mut c = f.cmd(&["mcp"]);
    c.env("MILLRYTE_CALLER", here.to_string());
    let mut m = Mcp::start(c);
    let shown = || -> String { f.one("SELECT group_concat(name) FROM macs") };
    assert!(app.get("/wall", "").contains("\"mac\":\"Tower\""));
    f.mac_json(&records_on(TOWER, "Attic"));
    f.ok(&with(here, json!({"mac_name":"Attic"})), &["who"]);
    assert_eq!(shown(), "Attic");
    assert!(app.get("/wall", "").contains("\"mac\":\"Attic\""));
    assert!(m.call("floor_who", json!({})).0.contains(" on Attic"));
    assert_eq!(shown(), "Attic");
    // Once more, and this time the page is the first to see it.
    f.mac_json(&records_on(TOWER, "Cellar"));
    assert!(app.get("/wall", "").contains("\"mac\":\"Cellar\""));
    m.end();
    app.end();
}

#[test]
fn an_id_of_another_form_is_refused_in_each_of_the_three_places() {
    let g = LAPTOP.replacen('a', "g", 1);
    for id in ["x", "", &LAPTOP[1..], &format!("{LAPTOP}a"), &LAPTOP.to_uppercase(), &g] {
        let f = Floor::new();
        let o = f.by(&with(example(), json!({"mac":id})), &["say", "x"]).output().unwrap();
        assert_eq!(o.status.code(), Some(78), "the object: {id}");
        let (code, said) = App::start(&f, Some(json!({"id":id,"name":"Tower"}))).end();
        assert!(code == Some(64) && said.contains("`mac`"), "the start line: {id}: {said}");
        f.mac_json(&records_on(id, "Tower"));
        let o = f.cmd(&["who"]).output().unwrap();
        assert_eq!(o.status.code(), Some(78), "mac.json: {id}");
        assert!(!f.db().exists());
    }
}

#[test]
fn a_page_server_holds_to_the_id_in_mac_json() {
    let f = Floor::new();
    f.mac_json(&records());
    let (code, said) = App::start(&f, Some(json!({"id":LAPTOP,"name":"Laptop"}))).end();
    assert!(code == Some(78) && said.contains("another Mac"), "{said}");
    assert!(!f.db().exists(), "refused before the store was opened");
    // Under a running one, whether it was told its Mac or read it.
    for told in [true, false] {
        let f = Floor::new();
        f.mac_json(&records());
        let mut app = App::start_with(&f, told.then(|| json!({"id":TOWER,"name":"Tower"})), false);
        assert!(app.health()["old_rows_mac"].is_null());
        f.mac_json(&records_on(LAPTOP, "Laptop"));
        writeln!(app.tool.stdin.as_mut().unwrap(), "{{\"changes\":true}}").unwrap();
        for path in ["/health", "/wall", "/"] {
            assert!(app.get(path, "").starts_with("HTTP/1.1 503"), "{told} {path}");
        }
        assert_eq!(f.one::<i64>("SELECT (SELECT count(*) FROM macs)+(SELECT count(*) FROM first_mac)"), 0);
        app.end();
    }
    // In safe mode any id will do.
    let f = Floor::new();
    f.mac_json(&records());
    let app = App::start_as(&f, Some(json!({"id":LAPTOP,"name":"Laptop"})), false, |c| {
        c.env("MILLRYTE_SAFE_MODE", "1");
    });
    assert!(app.get("/health", "").starts_with("HTTP/1.1 200"));
    app.end();
}

#[test]
fn a_page_server_whose_mac_changes_its_role_answers_503_until_it_is_started_again() {
    let f = Floor::new();
    let (all, tower) = (["/health", "/wall", "/"], json!({"id":TOWER,"name":"Tower"}));
    let every = |app: &App, code: &str| {
        for path in all {
            let said = app.get(path, "");
            assert!(said.starts_with(&format!("HTTP/1.1 {code}")), "{path}: {said}");
        }
    };
    let noted = || f.one::<i64>("SELECT (SELECT count(*) FROM macs)+(SELECT count(*) FROM first_mac)");
    let changes = |app: &mut App| writeln!(app.tool.stdin.as_mut().unwrap(), "{{\"changes\":true}}").unwrap();
    // A Mac that never had a `mac.json`, also once other things are in that folder.
    let mut app = App::start(&f, None);
    every(&app, "200");
    std::fs::create_dir_all(f.0.path().join(".millryte")).unwrap();
    changes(&mut app);
    every(&app, "200");
    // It gets the records for others too.
    f.mac_json(&records());
    changes(&mut app);
    every(&app, "503");
    assert!(app.get("/wall", "").contains("has the records for other Macs too by now"));
    assert_eq!(noted(), 0, "nothing is written any more");
    assert_eq!(app.end().0, Some(0));
    for told in [Some(tower), None] {
        f.mac_json(&records());
        let mut app = App::start(&f, told);
        every(&app, "200");
        assert_eq!(app.health()["old_rows_mac"], TOWER);
        // And it is on its own again.
        std::fs::remove_file(f.0.path().join(".millryte/mac.json")).unwrap();
        changes(&mut app);
        every(&app, "503");
        assert!(app.get("/wall", "").contains("is on its own again"));
        assert_eq!(app.end().0, Some(0));
    }
    let app = App::start(&f, None);
    every(&app, "200");
    app.end();
}

/// The real server, with the usual store of a home folder that is only this test's.
#[test]
fn a_running_server_leaves_allele_alone_once_its_mac_has_the_records() {
    let f = Floor::new();
    std::fs::create_dir_all(f.0.path().join(".allele")).unwrap();
    let allele = std::os::unix::net::UnixListener::bind(f.0.path().join(".allele/control.sock")).unwrap();
    allele.set_nonblocking(true).unwrap();
    let app = App::start_as(&f, None, true, |c| {
        c.env_remove("FLOOR_DB");
    });
    // Into the store that this server has open.
    let run = |args: &[&str]| {
        let o = f.cmd(args).env_remove("FLOOR_DB").env("FLOOR_AGENT", "one").output().unwrap();
        assert!(o.status.success(), "{}", text(&o));
    };
    run(&["join", "--project", "bakery", "--area", "one"]);
    let say = || run(&["say", "hello"]);
    assert_eq!(app.health()["status"], "ok");
    say();
    assert!(soon(|| allele.accept().is_ok()), "alone, it asks Allele");
    f.mac_json(&records());
    std::thread::sleep(Duration::from_secs(2));
    while allele.accept().is_ok() {}
    say();
    std::thread::sleep(Duration::from_secs(5));
    assert!(allele.accept().is_err(), "it still asks Allele");
    app.end();
}

#[test]
fn a_request_that_is_cut_off_is_not_taken_for_one_that_names_nobody() {
    let f = Floor::new();
    f.ok(&example(), &["say", "soup"]);
    let app = App::start(&f, None);
    let host = format!("Host: floor.localhost:{0}\r\nOrigin: http://floor.localhost:{0}\r\n", app.port);
    let whole = |path: &str| format!("{path} HTTP/1.1\r\n{host}Millryte-Caller: {}\r\n", example());
    // What came, and whether the other side said that no more will come.
    let answer = |sent: &str, over: bool| {
        let mut s = TcpStream::connect(("127.0.0.1", app.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
        s.write_all(sent.as_bytes()).unwrap();
        if over {
            s.shutdown(std::net::Shutdown::Write).unwrap();
        }
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };
    let get = whole("GET /wall");
    assert!(answer(&format!("{get}\r\n"), true).starts_with("HTTP/1.1 200"), "all of it");
    let name = get.find("Millryte-Caller").unwrap();
    let mut long = get[..name].to_string();
    long += &format!("X: {}", "x".repeat(64 * 1024 - long.len() - 3));
    let post = whole("POST /use");
    let cut = [
        ("before the header", get[..name].to_string()),
        ("within its name", get[..name + 9].to_string()),
        ("within what it says", get[..name + 40].to_string()),
        ("before the empty line", get.clone()),
        ("by its length", long),
        ("a post, before the header", post[..post.find("Millryte-Caller").unwrap()].to_string()),
        ("within the body", format!("{post}Content-Type: application/json\r\nContent-Length: 16\r\n\r\n{{\"unsent\"")),
    ];
    std::thread::scope(|t| {
        for ((what, sent), over) in cut.iter().flat_map(|c| [(c, true), (c, false)]) {
            let answer = &answer;
            t.spawn(move || {
                let said = answer(sent, over);
                let right = said.starts_with("HTTP/1.1 400") && said.ends_with("that was not a whole request");
                assert!(right && !said.contains("soup"), "{what}, over {over}: {said}");
            });
        }
    });
    assert!(app.health()["last_use"].is_null());
    app.end();
}

#[test]
fn the_check_before_a_move_reads_the_copy_on_a_joined_mac_and_leaves_it_as_it_was() {
    let f = Floor::new();
    f.mac_json(&joined());
    // The copy comes from the Mac with the records, where the old rows were noted.
    let from = Floor::new();
    alone(&from);
    from.ok(&at_tower("bakery", "aaaa1111"), &["who"]);
    from.sql().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let copy = f.0.path().join("copy");
    std::fs::create_dir(&copy).unwrap();
    std::fs::copy(from.db(), copy.join("f.db")).unwrap();
    let before = files(&copy);
    let app = App::start_as(&f, Some(json!({"id":LAPTOP,"name":"Laptop"})), false, |c| {
        c.env("FLOOR_DB", copy.join("f.db")).env("MILLRYTE_SAFE_MODE", "1");
    });
    let h = app.health();
    assert_eq!((&h["old_rows_mac"], &h["safe_mode"], &h["changes"]), (&json!(TOWER), &json!(true), &json!(false)));
    assert_eq!(app.end().0, Some(0));
    assert!(files(&copy) == before, "the copy was written to");
    assert!(!f.db().exists() && !f.0.path().join(".floor").exists(), "the usual store was opened");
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
///     FLOOR_BEFORE=/path/to/floor-0.8.0 cargo test --test macs -- --ignored
fn floor_before() -> String {
    let bin = std::env::var("FLOOR_BEFORE").expect("FLOOR_BEFORE names a Floor 0.8.0");
    let o = Command::new(&bin).arg("--version").output().unwrap();
    assert!(text(&o).starts_with("floor 0.8.0"), "{}", text(&o));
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
            ("w", &["say", "for everyone"]),
            ("w", &["unfollow", "ovens"]),
            ("w", &["say", "it is hot", "--topic", "ovens"]),
            ("s", &["join", "--project", "bakery", "--area", "s"]),
            ("s", &["join", "--project", "other", "--area", "s"]),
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
            if args.contains(&"it is hot") {
                // Topics are sorted by the whole second of their last post.
                std::thread::sleep(Duration::from_millis(1100));
            }
        }
        let mut c = f.plain(bin, &["mcp"]);
        c.env("FLOOR_AGENT", "a");
        let mut m = Mcp::start(c);
        // Its own number is the one thing that has to differ.
        let mut hello = m.ask("initialize", json!({}));
        let version = hello["serverInfo"]["version"].take();
        let own = if bin == old { "0.8.0" } else { env!("CARGO_PKG_VERSION") };
        assert_eq!(version, own);
        said.push(hello.to_string());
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
