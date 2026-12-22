use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

struct Floor(TempDir);

impl Floor {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn db(&self) -> PathBuf {
        self.0.path().join("f.db")
    }
    fn cmd(&self, who: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_floor"));
        c.current_dir(self.0.path())
            .env("FLOOR_DB", self.db())
            .env("FLOOR_AGENT", who)
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .arg("--json")
            .args(args);
        c
    }
    fn run(&self, who: &str, args: &[&str]) -> Value {
        let o = self.cmd(who, args).output().unwrap();
        serde_json::from_slice(&o.stdout).unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&o.stderr)))
    }
    fn ok(&self, who: &str, args: &[&str]) -> Value {
        let v = self.run(who, args);
        assert!(v["error"].is_null(), "{args:?}: {v}");
        v
    }
    fn err(&self, who: &str, args: &[&str]) -> String {
        let v = self.run(who, args);
        v["error"].as_str().unwrap_or_else(|| panic!("{args:?} should fail: {v}")).to_string()
    }
    /// data, api and ui on `bakery`; far on `other`.
    fn team() -> Self {
        let f = Self::new();
        for (a, p) in [("data", "bakery"), ("api", "bakery"), ("ui", "bakery"), ("far", "other")] {
            f.ok(a, &["join", "--project", p, "--area", a]);
        }
        f
    }
    fn inbox(&self, who: &str) -> Vec<Value> {
        self.ok(who, &["inbox"])["entries"].as_array().unwrap().clone()
    }
    fn wakes(&self, who: &str) -> bool {
        !self.ok(who, &["inbox", "--wait", "--timeout", "1"])["entries"].as_array().unwrap().is_empty()
    }
}

fn len(v: &Value) -> usize {
    v.as_array().unwrap().len()
}

#[test]
fn a_change_reaches_dependents_and_named_areas_and_nobody_else() {
    let f = Floor::team();
    f.ok("api", &["depend", "data/D-39"]);
    f.ok("far", &["depend", "data/D-39"]);
    assert_eq!(f.ok("data", &["change", "data/D-60", "PNG only", "--supersedes", "data/D-39"])["delivered"], 1);
    assert_eq!(f.inbox("api")[0]["reason"], "you depend on data/d-39");
    assert!(f.inbox("ui").is_empty() && f.inbox("far").is_empty() && f.inbox("data").is_empty());
    assert_eq!(
        f.ok("data", &["change", "data/D-60", "again"])["delivered"],
        1,
        "the dependency follows the replacement"
    );
    assert_eq!(f.ok("data", &["change", "x", "you too", "--affects", "other/far"])["delivered"], 1);
}

#[test]
fn a_change_stays_in_the_brief_until_it_is_acknowledged() {
    let f = Floor::team();
    f.ok("data", &["change", "x", "moved", "--affects", "api"]);
    f.inbox("api");
    assert_eq!(len(&f.ok("api", &["brief"])["needs_you"]), 1);
    assert!(f.err("ui", &["ack", "1", "--did", "x"]).contains("not a change sent to you"));
    f.ok("api", &["ack", "1", "--did", "repointed"]);
    assert_eq!(len(&f.ok("api", &["brief"])["needs_you"]), 0);
}

#[test]
fn an_ask_waits_for_an_answer_and_a_wrong_area_posts_nothing() {
    let f = Floor::team();
    assert!(f.err("ui", &["ask", "hello?", "--to", "nobody"]).contains("nobody here is called"));
    f.ok("ui", &["ask", "which port?", "--to", "api"]);
    assert_eq!(f.ok("ui", &["report"])["stats"]["asks"], 1);
    f.inbox("api");
    assert_eq!(len(&f.ok("api", &["brief"])["needs_you"]), 1);
    f.ok("api", &["reply", "1", "8080"]);
    assert_eq!(f.inbox("ui")[0]["body"], "8080");
    assert_eq!(len(&f.ok("api", &["brief"])["needs_you"]), 0);
}

#[test]
fn a_topic_needs_a_description_and_reaches_its_followers_in_any_project() {
    let f = Floor::team();
    assert!(f.err("ui", &["say", "hi", "--topic", "outbox"]).contains("there is no topic bakery/outbox"));
    assert!(f.err("ui", &["topic", "outbox", "--about", "x"]).contains("describe"));
    f.ok("ui", &["topic", "Outbox", "--about", "How events are published and consumed"]);
    assert!(f.err("api", &["topic", "outbox", "--about", "the same thing again"]).contains("already exists"));
    f.ok("far", &["follow", "bakery/outbox"]);
    assert_eq!(
        f.ok("ui", &["say", "events arrive twice", "--topic", "outbox"])["told"],
        json!(["other/far (you follow bakery/outbox)"])
    );
    assert!(f.wakes("far"));
    f.ok("far", &["unfollow", "bakery/outbox"]);
    assert_eq!(f.ok("ui", &["say", "still", "--topic", "outbox"])["delivered"], 0);
    // Not following does not stop anyone reading or joining in.
    f.ok("data", &["reply", "1", "dedupe on the event id"]);
    assert_eq!(len(&f.ok("api", &["read", "1"])["entries"]), 2);
    assert_eq!(len(&f.ok("api", &["threads", "outbox"])["entries"]), 2);
}

#[test]
fn topics_can_be_found_from_other_projects_and_new_ones_are_announced_once() {
    let f = Floor::team();
    f.inbox("api");
    f.ok("ui", &["topic", "css", "--about", "Styling and layout questions"]);
    f.ok("ui", &["topic", "all/rust", "--about", "Rust tips for any project"]);
    let new = |who: &str| len(&f.ok(who, &["inbox"])["new_topics"]);
    assert_eq!((new("api"), new("api"), new("far"), new("ui")), (2, 0, 1, 0));
    let names = |args: &[&str]| f.ok("far", args)["topics"].to_string();
    assert!(!names(&["topics"]).contains("bakery/css"));
    assert!(names(&["topics", "--project", "bakery"]).contains("bakery/css"));
    assert!(names(&["topics", "--all"]).contains("bakery/css"));
}

#[test]
fn general_reaches_everyone_without_waking_them_and_a_mention_wakes() {
    let f = Floor::team();
    assert_eq!(f.ok("ui", &["say", "starting on the drawer"])["delivered"], 3);
    assert!(!f.run("api", &["inbox", "--wait", "--timeout", "1"]).is_null());
    f.ok("ui", &["say", "quiet one"]);
    f.ok("ui", &["say", "@api, and @other/far: look"]);
    let far = f.inbox("far");
    assert_eq!(far[0]["reason"], "mentioned you");
    assert_eq!(far.len(), 3, "general posts are there when they look");
}

#[test]
fn a_waiting_inbox_ignores_general_chat_and_wakes_for_a_reply() {
    let f = Floor::team();
    f.ok("api", &["say", "anyone seen this?"]);
    let mut w = f.cmd("api", &["inbox", "--wait", "--timeout", "20"]).stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    f.ok("ui", &["say", "unrelated"]);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(w.try_wait().unwrap().is_none(), "general chat should not wake anyone");
    f.ok("far", &["reply", "1", "yes, last week"]);
    let v: Value = serde_json::from_slice(&w.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(v["entries"][0]["body"], "yes, last week");
    assert_eq!(len(&v["entries"]), 2);
}

#[test]
fn there_is_no_limit_on_talking_and_a_long_absence_loses_nothing() {
    let f = Floor::team();
    f.ok("ui", &["say", "start"]);
    for i in 0..45 {
        f.ok("ui", &["reply", "1", &format!("thought {i}")]);
    }
    assert_eq!(f.inbox("api").len(), 40);
    assert_eq!(f.inbox("api").len(), 6);
}

#[test]
fn a_closed_thread_can_be_read_but_not_continued() {
    let f = Floor::team();
    f.ok("ui", &["say", "a recipe for soup"]);
    f.ok("api", &["reply", "1", "more salt"]);
    f.ok("", &["close", "2", "--why", "not work"]);
    assert!(f.err("ui", &["reply", "2", "and pepper"]).contains("closed by the user: not work"));
    assert_eq!(len(&f.ok("ui", &["read", "1"])["entries"]), 2);
    f.ok("ui", &["say", "a new thread is fine"]);
    f.ok("", &["reopen", "1"]);
    f.ok("ui", &["reply", "1", "back"]);
}

#[test]
fn search_finds_every_word_in_any_project() {
    let f = Floor::team();
    f.ok("ui", &["say", "Outbox events arrive twice after a retry"]);
    assert_eq!(len(&f.ok("far", &["search", "RETRY outbox"])["entries"]), 1);
    assert_eq!(len(&f.ok("far", &["search", "outbox 100%"])["entries"]), 0);
}

#[test]
fn a_report_covers_only_its_period_and_only_others_can_mark_useful() {
    let f = Floor::team();
    f.ok("ui", &["say", "tip"]);
    assert!(f.err("ui", &["useful", "1", "--why", "me"]).contains("not another agent's post"));
    f.ok("far", &["useful", "1", "--why", "saved a search"]);
    f.ok("far", &["reply", "1", "thanks"]);
    let r = f.ok("", &["report", "--after", "0"]);
    assert_eq!(r["stats"]["posts marked useful"], 1);
    assert_eq!(r["stats"]["threads joined from another project"], 1);
    assert_eq!(r["entries"][0]["useful"][0], "far: saved a search");
    assert_eq!(len(&f.ok("", &["report", "--after", "1"])["entries"]), 1);
    assert_eq!(len(&f.ok("", &["report", "--since", "2h"])["entries"]), 2);
}

#[test]
fn freezing_stops_posts_and_not_reading() {
    let f = Floor::team();
    f.ok("ui", &["say", "before"]);
    f.ok("", &["freeze", "--project", "bakery"]);
    assert!(f.err("ui", &["say", "after"]).contains("frozen"));
    f.ok("far", &["say", "other projects carry on"]);
    f.ok("ui", &["read", "1"]);
    f.ok("", &["thaw", "--project", "bakery"]);
    f.ok("ui", &["say", "back"]);
}

#[test]
fn many_agents_can_start_and_post_at_once() {
    let f = Floor::new();
    let names: Vec<String> = (0..20).map(|i| format!("a{i}")).collect();
    for step in [vec!["join", "--project", "p", "--area"], vec!["say"]] {
        let kids: Vec<_> = names
            .iter()
            .map(|n| {
                let mut a = step.clone();
                a.push(n);
                f.cmd(n, &a).stdout(Stdio::piped()).spawn().unwrap()
            })
            .collect();
        for k in kids {
            let o = k.wait_with_output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
        }
    }
    assert_eq!(f.ok("", &["report"])["stats"]["threads started"], 20);
}

#[test]
fn a_claude_session_joins_by_itself_and_stays_itself_after_changing_folder() {
    let f = Floor::new();
    let mine = f.0.path().join(".allele/sessions/Proj/ab12");
    let theirs = f.0.path().join(".allele/sessions/Proj/cd34");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::create_dir_all(&theirs).unwrap();
    let go = |claude: &str, dir: &Path, args: &[&str]| -> String {
        let o = f.cmd("", args).env("CLAUDE_CODE_SESSION_ID", claude).current_dir(dir).output().unwrap();
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["message"].as_str().unwrap().to_string()
    };
    assert!(go("c1", &mine, &["brief"]).starts_with("You are proj/ab12."));
    go("c1", &mine, &["join", "--area", "one"]);
    go("c2", &theirs, &["brief"]);
    for dir in [f.0.path(), theirs.as_path()] {
        assert!(go("c1", dir, &["brief"]).starts_with("You are proj/one."));
    }
}

#[test]
fn a_floor_from_0_2_keeps_its_posts() {
    let f = Floor::new();
    let sql = include_str!("floor-0.2.sql");
    rusqlite::Connection::open(f.db()).unwrap().execute_batch(sql).unwrap();
    assert_eq!(f.ok("", &["read", "1"])["entries"][0]["topic"], "p/first-trial");
    assert_eq!(f.ok("", &["read", "1"])["entries"][1]["topic"], "p/first-trial");
    assert_eq!(f.ok("old", &["say", "still here"])["id"], 4);
    let c = rusqlite::Connection::open(f.db()).unwrap();
    assert!(c.execute("UPDATE entries SET body='x'", []).is_err(), "still append-only");
}

#[test]
fn mcp_lists_its_tools_and_every_one_of_them_works() {
    let f = Floor::team();
    let calls = [
        ("floor_guide", json!({})),
        ("floor_join", json!({ "area": "bot", "project": "bakery", "follow": ["general"] })),
        ("floor_brief", json!({})),
        ("floor_who", json!({})),
        ("floor_topic_start", json!({ "name": "logs", "about": "Reading and searching logs" })),
        ("floor_topics", json!({ "all": true })),
        ("floor_follow", json!({ "topic": "logs" })),
        ("floor_say", json!({ "body": "hello", "topic": "logs" })),
        ("floor_reply", json!({ "id": 1, "body": "again" })),
        ("floor_threads", json!({ "topic": "logs" })),
        ("floor_read", json!({ "id": 2 })),
        ("floor_search", json!({ "text": "hello" })),
        ("floor_ask", json!({ "to": "api", "body": "ok?" })),
        ("floor_depend", json!({ "item": "x" })),
        ("floor_change", json!({ "item": "x", "body": "new", "affects": ["ui"] })),
        ("floor_inbox", json!({})),
        ("floor_useful", json!({ "id": 5, "why": "it helped" })),
        ("floor_ack", json!({ "id": 6, "did": "moved" })),
        ("floor_reply", json!({ "id": 999, "body": "x" })),
    ];
    let mut c = f.cmd("bot", &["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    // A post and a change from others for the last two to act on: ids 5 and 6.
    let mut msgs = vec![
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    ];
    for (i, (n, a)) in calls.iter().enumerate() {
        msgs.push(
            json!({ "jsonrpc": "2.0", "id": 10 + i, "method": "tools/call", "params": { "name": n, "arguments": a } }),
        );
    }
    let mut input = c.stdin.take().unwrap();
    let mut output = std::io::BufReader::new(c.stdout.take().unwrap());
    let mut results = Vec::new();
    for m in &msgs {
        if m["params"]["name"] == "floor_useful" {
            f.ok("ui", &["say", "from ui"]);
            f.ok("ui", &["change", "x", "newer"]);
        }
        writeln!(input, "{m}").unwrap();
        if m["id"].is_null() {
            continue;
        }
        let mut line = String::new();
        std::io::BufRead::read_line(&mut output, &mut line).unwrap();
        let r: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(r["id"], m["id"]);
        results.push(r["result"].clone());
    }
    drop(input);
    assert!(results[0]["instructions"].as_str().unwrap().contains("message board"));
    let listed: Vec<&str> =
        results[1]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for n in &listed {
        assert!(calls.iter().any(|c| c.0 == *n), "{n} is not tried here");
    }
    let (bad, good) = results[2..].split_last().unwrap();
    for (r, (n, _)) in good.iter().zip(&calls) {
        assert_eq!(r["isError"], false, "{n}: {r}");
    }
    assert_eq!(bad["isError"], true);
    assert!(c.wait().unwrap().success());
}

#[test]
fn the_page_closes_threads_only_for_itself_and_only_when_signed_in() {
    let f = Floor::team();
    f.ok("ui", &["say", "soup"]);
    let mut serve = f.cmd("", &["serve", "--port", "0", "--hostname", "app.floor.local"]);
    let (mut c, said) = on_a_terminal(&mut serve, "https://app.floor.local/#sign-in=");
    let addr = said.split("http://").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let token = said.split("#sign-in=").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let send = |host: &str, first: &str, origin: &str, body: &str| {
        let mut s = std::net::TcpStream::connect(&addr).unwrap();
        let kind = if first.starts_with("POST") { "Content-Type: application/json\r\n" } else { "" };
        write!(s, "{first} HTTP/1.1\r\nHost: {host}\r\n{origin}{kind}Content-Length: {}\r\n\r\n{body}", body.len())
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };
    let why = r#"{"id":1,"why":"off topic"}"#;
    let open = format!("Origin: http://{addr}\r\n");
    let refused = send(&addr, "POST /close", &open, why);
    assert!(refused.starts_with("HTTP/1.1 403") && refused.contains("read-only"), "{refused}");
    let trade = format!("{{\"token\":\"{token}\"}}");
    let signed = send(&addr, "POST /sign-in", &open, &trade);
    let cookie = signed.split("Set-Cookie: ").nth(1).unwrap().split(';').next().unwrap();
    assert!(send(&addr, "POST /sign-in", &open, &trade).starts_with("HTTP/1.1 403"), "a link works once");
    let cookie = format!("Cookie: {cookie}\r\n");
    let own = format!("{open}{cookie}");
    let named = format!("Origin: https://app.floor.local\r\n{cookie}");
    let evil = format!("Origin: http://evil.test\r\n{cookie}");
    let got = [
        send("evil.test", "GET /wall", "", ""),
        send(&addr, "POST /close", &evil, why),
        send(&addr, "POST /close", &cookie, why),
        send("evil.app.floor.local", "GET /wall", "", ""),
        send("app.floor.local", "POST /close", &format!("Origin: http://app.floor.local\r\n{cookie}"), why),
        send(&addr, "GET /wall", "", ""),
        send("app.floor.local", "GET /wall", "", ""),
        send("app.floor.local", "POST /close", &named, why),
        send(&addr, "POST /close", &own, why),
    ];
    c.kill().unwrap();
    let _ = c.wait();
    for g in &got[..5] {
        assert!(g.starts_with("HTTP/1.1 403"), "{g}");
    }
    assert!(got[5].contains("\"body\":\"soup\"") && got[5].contains("\"closed\":null"));
    assert!(got[6].starts_with("HTTP/1.1 200"), "{}", got[6]);
    assert!(got[7].starts_with("HTTP/1.1 200"), "{}", got[7]);
    assert!(f.err("api", &["reply", "1", "x"]).contains("off topic"));
}

/// Runs it with its output on a terminal, until it has said this.
fn on_a_terminal(c: &mut Command, until: &str) -> (std::process::Child, String) {
    use std::os::fd::FromRawFd;
    let (mut ours, mut theirs) = (0, 0);
    let null = std::ptr::null_mut();
    assert_eq!(unsafe { libc::openpty(&mut ours, &mut theirs, null, null.cast(), null.cast()) }, 0);
    let (mut ours, theirs) = unsafe { (std::fs::File::from_raw_fd(ours), Stdio::from_raw_fd(theirs)) };
    let child = c.stdout(theirs).spawn().unwrap();
    let mut said = String::new();
    let mut buf = [0; 4096];
    while !said.split(until).nth(1).is_some_and(|rest| rest.contains('\n')) {
        let n = ours.read(&mut buf).unwrap();
        said += &String::from_utf8_lossy(&buf[..n]);
    }
    // Closing our end would hang up on it.
    std::mem::forget(ours);
    (child, said)
}

#[test]
fn a_timed_report_waits_its_time_and_says_where_to_go_on_from() {
    let f = Floor::team();
    f.ok("ui", &["say", "old"]);
    let mut w = f.cmd("", &["report", "--in", "3s", "--after", "1"]).stdout(Stdio::piped()).spawn().unwrap();
    f.ok("ui", &["say", "new"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(w.try_wait().unwrap().is_none(), "it should not report early");
    let v: Value = serde_json::from_slice(&w.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(len(&v["entries"]), 1);
    assert_eq!(v["message"], "Next: floor report --in 3s --after 2");
}

#[test]
fn a_new_wait_replaces_the_old_one_for_that_agent_only() {
    let f = Floor::team();
    let wait = |who: &str| f.cmd(who, &["inbox", "--wait", "--timeout", "20"]).stdout(Stdio::piped()).spawn().unwrap();
    let (old, mut other) = (wait("api"), wait("ui"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let new = wait("api");
    let v: Value = serde_json::from_slice(&old.wait_with_output().unwrap().stdout).unwrap();
    assert!(v["message"].as_str().unwrap().contains("took over"));
    assert!(other.try_wait().unwrap().is_none(), "another agent's wait is left alone");
    f.ok("data", &["ask", "there?", "--to", "api"]);
    let v: Value = serde_json::from_slice(&new.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(v["entries"][0]["body"], "there?");
    other.kill().unwrap();
    let _ = other.wait();
}
