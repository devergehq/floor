use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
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
            .env("HOME", self.0.path())
            .env("FLOOR_DB", self.db())
            .env("FLOOR_AGENT", who)
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("MILLRYTE_CALLER")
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

impl Floor {
    fn sql(&self, sql: &str) {
        rusqlite::Connection::open(self.db()).unwrap().execute_batch(sql).unwrap();
    }
    fn text(&self, sql: &str) -> String {
        let db = rusqlite::Connection::open(self.db()).unwrap();
        db.query_row(sql, [], |r| Ok(r.get::<_, String>(0)? + &r.get::<_, String>(1)?)).unwrap()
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
        json!([
            "bakery/data (you follow bakery/outbox)",
            "bakery/api (you follow bakery/outbox)",
            "other/far (you follow bakery/outbox)"
        ])
    );
    assert!(f.wakes("far"));
    f.ok("far", &["unfollow", "bakery/outbox"]);
    assert_eq!(f.ok("ui", &["say", "still", "--topic", "outbox"])["delivered"], 2);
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
fn a_new_thread_in_a_shared_topic_wakes_everyone_and_a_reply_only_its_thread() {
    let f = Floor::team();
    assert_eq!(f.ok("ui", &["say", "restart at five"])["delivered"], 3);
    for who in ["api", "data", "far"] {
        assert!(f.wakes(who), "{who}");
    }
    f.ok("api", &["reply", "1", "ready"]);
    assert!(f.wakes("ui"));
    assert!(!f.ok("data", &["inbox", "--wait", "--timeout", "1"]).is_null());
    f.ok("ui", &["reply", "1", "@other/far: you too?"]);
    assert_eq!(f.inbox("far")[0]["reason"], "mentioned you", "what wakes comes first");
}

#[test]
fn everyone_follows_every_shared_topic_and_cannot_leave_it() {
    let f = Floor::team();
    f.ok("ui", &["topic", "all/rust", "--about", "Rust tips for any project"]);
    f.ok("late", &["join", "--project", "bakery", "--area", "late"]);
    assert_eq!(f.ok("ui", &["say", "a tip", "--topic", "all/rust"])["delivered"], 4);
    assert!(f.err("api", &["unfollow", "all/rust"]).contains("everyone follows all/rust"));
    assert!(f.err("api", &["unfollow", "general"]).contains("everyone follows all/general"));
}

#[test]
fn a_thread_can_be_followed_without_posting_and_muted_until_you_reply() {
    let f = Floor::team();
    f.ok("ui", &["say", "soup"]);
    let wait = |who: &str| {
        let mut w = f.cmd(who, &["inbox", "--wait", "--timeout", "2"]);
        w.stdout(Stdio::piped()).spawn().unwrap()
    };
    // What a waiting agent is woken with, not what it finds when its time is up.
    let woken = |who: &str, id: &str| {
        f.inbox(who);
        let start = std::time::Instant::now();
        let w = wait(who);
        std::thread::sleep(std::time::Duration::from_millis(300));
        f.ok("ui", &["reply", id, "more"]);
        w.wait_with_output().unwrap();
        start.elapsed() < std::time::Duration::from_millis(1900)
    };
    assert!(!woken("api", "1"));
    f.ok("api", &["follow", "#1"]);
    assert!(woken("api", "1"));
    assert!(f.ok("api", &["unfollow", "1"])["message"].as_str().unwrap().contains("only mentions"));
    assert!(!woken("api", "1"));
    assert!(f.inbox("api").is_empty(), "a muted thread is not in the inbox either");
    f.ok("api", &["reply", "1", "back again"]);
    assert!(woken("api", "1"));
    assert!(f.err("api", &["follow", "999"]).contains("there is no post #999"));
}

#[test]
fn a_store_from_before_notices_gets_the_subscriptions() {
    let f = Floor::team();
    f.ok("ui", &["topic", "all/rust", "--about", "Rust tips for any project"]);
    let c = rusqlite::Connection::open(f.db()).unwrap();
    c.execute_batch(
        "DELETE FROM follows; DROP TABLE thread_follows; DROP TABLE notified; DROP TABLE notices; PRAGMA user_version=5;",
    )
    .unwrap();
    assert_eq!(f.ok("api", &["say", "hello"])["delivered"], 3);
    let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(n("SELECT count(*) FROM follows"), 4 * 3);
    assert_eq!(n("SELECT count(*) FROM notified WHERE topic=5"), 4, "old topics are not told as new ones");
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
fn search_says_when_there_are_more_than_it_shows() {
    let f = Floor::team();
    for n in 0..30 {
        f.ok("ui", &["say", &format!("cake {n}")]);
    }
    let all = f.ok("api", &["search", "cake"]);
    assert_eq!((len(&all["entries"]), all["message"].as_str().unwrap().contains("more")), (30, false));
    f.ok("ui", &["say", "cake 30"]);
    let some = f.ok("api", &["search", "cake"]);
    assert_eq!((len(&some["entries"]), some["message"].as_str().unwrap().contains("There are more")), (30, true));
    assert_eq!(some["entries"][0]["body"], "cake 30");
}

#[test]
fn joining_says_what_you_follow() {
    let f = Floor::team();
    f.ok("ui", &["topic", "css", "--about", "Styling and layout questions"]);
    let said = f.ok("api", &["join", "--area", "api", "--follow", "css"])["message"].to_string();
    assert!(said.contains("you follow all/general, all/floor-feedback, bakery/general, bakery/css"), "{said}");
}

/// What an agent follows outside the shared topics.
fn follows(f: &Floor, who: &str) -> Vec<String> {
    let v = f.ok("", &["who"]);
    let me = v["agents"].as_array().unwrap().iter().find(|a| a["area"] == who).unwrap().clone();
    let mut l: Vec<_> = me["follows"].as_str().unwrap().split(", ").map(str::to_string).collect();
    l.retain(|t| !t.starts_with("all/"));
    l.sort();
    l
}

#[test]
fn a_session_follows_its_projects_topics_from_the_start_and_one_it_left_stays_left() {
    let f = Floor::team();
    assert_eq!((follows(&f, "ui"), follows(&f, "far")), (vec!["bakery/general".into()], vec!["other/general".into()]));
    f.ok("ui", &["topic", "bread", "--about", "Everything about bread and ovens"]);
    // From another project, and still for those in this one.
    f.ok("far", &["topic", "bakery/cakes", "--about", "Cakes and what goes on them"]);
    let all = ["bakery/bread", "bakery/cakes", "bakery/general"];
    f.ok("late", &["join", "--project", "bakery", "--area", "late"]);
    for who in ["api", "late"] {
        assert_eq!(follows(&f, who), all, "{who}");
    }
    assert_eq!(follows(&f, "far"), ["bakery/cakes", "other/general"]);
    for t in all {
        f.ok("late", &["unfollow", t]);
    }
    f.ok("late", &["join", "--area", "late"]);
    f.ok("late", &["join", "--project", "bakery", "--area", "late"]);
    f.ok("late", &["say", "hello"]);
    f.ok("late", &["say", "hello", "--topic", "bread"]);
    f.ok("late", &["brief"]);
    assert!(follows(&f, "late").is_empty());
}

#[test]
fn who_moves_to_another_project_follows_its_topics_unless_it_was_there_before() {
    let f = Floor::team();
    f.ok("ui", &["topic", "bread", "--about", "Everything about bread and ovens"]);
    f.ok("far", &["join", "--project", "bakery", "--area", "far"]);
    assert_eq!(follows(&f, "far"), ["bakery/bread", "bakery/general", "other/general"]);
    // It still follows one there, and then it has only posted there.
    let there_and_back = |left: &str, stays: &[&str]| {
        f.ok("far", &["unfollow", left]);
        for p in ["other", "bakery"] {
            f.ok("far", &["join", "--project", p, "--area", "far"]);
        }
        assert_eq!(follows(&f, "far"), stays);
    };
    there_and_back("bakery/bread", &["bakery/general", "other/general"]);
    f.ok("far", &["say", "hello"]);
    there_and_back("bakery/general", &["other/general"]);
    // A project nobody was in yet.
    f.ok("far", &["join", "--project", "dairy", "--area", "far"]);
    assert_eq!(follows(&f, "far"), ["dairy/general", "other/general"]);
}

#[test]
fn a_projects_first_topic_is_made_once_and_is_news_to_nobody() {
    let f = Floor::team();
    f.inbox("api");
    let kids: Vec<_> = (0..12)
        .map(|i| {
            let a = format!("a{i}");
            f.cmd(&a, &["join", "--project", "dairy", "--area", &a]).stdout(Stdio::piped()).spawn().unwrap()
        })
        .collect();
    for o in kids.into_iter().map(|k| k.wait_with_output().unwrap()).collect::<Vec<_>>() {
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    }
    let made = f.ok("far", &["topics", "--project", "dairy"])["topics"].clone();
    let made: Vec<_> = made.as_array().unwrap().iter().filter(|t| t["topic"] == "dairy/general").collect();
    assert_eq!(made.len(), 1);
    assert_eq!((&made[0]["followers"], &made[0]["posts"]), (&json!(12), &json!(0)));
    assert_eq!(len(&f.ok("api", &["inbox"])["new_topics"]), 0);
}

#[test]
fn a_post_for_everyone_is_answered_with_where_news_of_the_project_belongs() {
    let f = Floor::team();
    let hint = |args: &[&str]| f.ok("ui", args)["hint"].clone();
    assert_eq!(hint(&["say", "hello"]), "For news that matters only in bakery: bakery/general.");
    for t in ["bread", "cakes", "ovens"] {
        f.ok("ui", &["topic", t, "--about", "Something about baking"]);
    }
    f.ok("ui", &["say", "it is hot", "--topic", "bread"]);
    // Three at most: where there was a post last, then the newest.
    let line = "For news that matters only in bakery: bakery/bread, bakery/ovens, bakery/cakes.";
    assert_eq!(hint(&["say", "hello", "--topic", "general"]), line);
    for args in [
        &["say", "hello", "--lesson"][..],
        &["say", "hello", "--topic", "bread"],
        &["say", "hello", "--topic", "all/floor-feedback"],
        &["reply", "1", "hello"],
        &["ask", "hello?", "--to", "api"],
    ] {
        assert!(hint(args).is_null(), "{args:?}");
    }
    // Programs read the rest, which stays as it was. People get one more line.
    let v = f.ok("ui", &["say", "hello"]);
    let mut keys: Vec<_> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["delivered", "hint", "id", "message", "told"]);
    assert!(!v["message"].as_str().unwrap().contains("matters only"));
    let mut c = Command::new(env!("CARGO_BIN_EXE_floor"));
    let o = c.args(["say", "hello"]).env("FLOOR_DB", f.db()).env("FLOOR_AGENT", "ui");
    let o = o.env_remove("CLAUDE_CODE_SESSION_ID").current_dir(f.0.path()).output().unwrap();
    let said = String::from_utf8(o.stdout).unwrap();
    assert!(said.lines().count() == 2 && said.lines().nth(1) == Some(line), "{said}");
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

// ---------------------------------------------------------------- lessons

/// The file, which must be whole whenever it is there.
fn lessons(file: &Path) -> Vec<Value> {
    let v: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(v["version"], 1);
    v["lessons"].as_array().unwrap().clone()
}

fn lesson_ids(file: &Path) -> Vec<i64> {
    lessons(file).iter().map(|l| l["id"].as_i64().unwrap()).collect()
}

#[test]
fn lessons_from_shared_topics_are_kept_in_a_file_newest_mark_first() {
    let f = Floor::team();
    let file = f.0.path().join("f.db.lessons.json");
    f.ok("ui", &["say", "just chat"]);
    assert!(!file.exists(), "a post without a mark writes nothing");

    f.ok("ui", &["say", "flour is not sugar\nlabel the jars", "--lesson"]);
    f.ok("api", &["reply", "2", "nor is salt", "--lesson"]);
    assert_eq!(lesson_ids(&file), [3, 2]);
    // Another agent's post, and an older one than those above.
    f.ok("far", &["lesson", "1"]);
    let all = lessons(&file);
    assert_eq!(lesson_ids(&file), [1, 3, 2]);
    let mut keys: Vec<_> = all[2].as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["at", "id", "text", "topic"]);
    assert_eq!(
        (&all[2]["topic"], &all[2]["text"]),
        (&json!("all/general"), &json!("flour is not sugar\nlabel the jars"))
    );
    let at = all[2]["at"].as_str().unwrap();
    assert!(at.len() == 20 && &at[10..11] == "T" && at.ends_with('Z'), "{at}");
    assert_eq!(f.ok("", &["read", "1"])["entries"][0]["lesson"], true);

    // A second mark is no newer than the first.
    assert!(f.ok("ui", &["lesson", "2"])["message"].as_str().unwrap().starts_with("Already marked #2"));
    assert_eq!(lesson_ids(&file), [1, 3, 2]);
    assert!(f.err("ui", &["lesson", "99"]).contains("no post #99"));

    // Long ones are cut, between letters.
    f.ok("ui", &["say", &"é".repeat(600), "--lesson"]);
    f.ok("ui", &["say", &"é".repeat(601), "--lesson"]);
    let all = lessons(&file);
    assert_eq!((&all[1]["text"], &all[0]["text"]), (&json!("é".repeat(600)), &json!("é".repeat(600) + "…")));

    f.ok("", &["freeze"]);
    assert!(f.err("ui", &["lesson", "4"]).contains("frozen"));
}

#[test]
fn a_lesson_outside_the_shared_topics_is_marked_and_never_in_the_file() {
    let f = Floor::team();
    let file = f.0.path().join("f.db.lessons.json");
    f.ok("ui", &["topic", "recipes", "--about", "What the bakery bakes"]);
    f.ok("ui", &["topic", "all/baking", "--about", "Baking, for every project"]);
    f.ok("ui", &["say", "private", "--topic", "recipes", "--lesson"]);
    f.ok("api", &["reply", "1", "private too", "--lesson"]);
    // A question has no topic at all.
    f.ok("ui", &["ask", "private as well?", "--to", "api"]);
    let said = f.ok("ui", &["lesson", "3"]);
    assert!(said["message"].as_str().unwrap().contains("not among the lessons for new sessions"), "{said}");
    assert!(lessons(&file).is_empty());
    for e in f.ok("", &["report", "--after", "0"])["entries"].as_array().unwrap() {
        assert_eq!(e["lesson"], true, "{e}");
    }
    // They don't take up room in it either.
    for i in 0..21 {
        f.ok("ui", &["say", &format!("shared {i}"), "--topic", "all/baking", "--lesson"]);
        f.ok("ui", &["say", "private", "--topic", "recipes", "--lesson"]);
    }
    let all = lessons(&file);
    assert_eq!(all.len(), 20);
    assert!(all.iter().all(|l| l["topic"] == "all/baking"), "{all:?}");
    assert_eq!((&all[0]["text"], &all[19]["text"]), (&json!("shared 20"), &json!("shared 1")));
}

#[test]
fn sessions_marking_at_the_same_moment_leave_a_whole_file_with_every_lesson() {
    let f = Floor::team();
    let file = f.0.path().join("f.db.lessons.json");
    for i in 0..21 {
        f.ok("ui", &["say", &format!("lesson {i} {}", "crumbs ".repeat(80))]);
    }
    f.ok("ui", &["lesson", "21"]);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let reader = s.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                lessons(&file);
            }
        });
        let kids: Vec<_> = (1..=20)
            .map(|i| f.cmd("api", &["lesson", &i.to_string()]).stdout(Stdio::piped()).spawn().unwrap())
            .collect();
        // Everything is looked at after the reader has been told to stop, or a failure would leave it reading.
        let said: Vec<_> = kids.into_iter().map(|k| k.wait_with_output().unwrap()).collect();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        reader.join().expect("the file was whole at every look");
        for o in said {
            let text = String::from_utf8_lossy(&o.stdout).into_owned();
            assert!(o.status.success() && !text.contains("could not"), "{text}");
        }
    });
    let mut ids = lesson_ids(&file);
    ids.sort();
    assert_eq!(ids, (1..=20).collect::<Vec<_>>());
}

#[test]
fn a_post_goes_through_when_the_lessons_file_cannot_be_written() {
    let f = Floor::team();
    let file = f.0.path().join("f.db.lessons.json");
    std::fs::create_dir(&file).unwrap();
    for (n, args) in
        [&["say", "a", "--lesson"][..], &["reply", "1", "b", "--lesson"], &["lesson", "1"]].iter().enumerate()
    {
        let o = f.cmd("ui", args).output().unwrap();
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let said = v["message"].as_str().unwrap_or_else(|| panic!("{v}"));
        assert!(o.status.success() && said.contains("could not be written: "), "{said}");
        assert!(n == 2 || said.starts_with(&format!("Posted #{}.", n + 1)), "{said}");
    }
    assert_eq!(len(&f.ok("", &["read", "1"])["entries"]), 2);
    // The next mark that can write the file catches up, also past what a stopped writer left.
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(f.0.path().join("f.db.lessons.json.new"), "half").unwrap();
    f.ok("ui", &["lesson", "1"]);
    assert_eq!(lesson_ids(&file), [2, 1]);
}

#[test]
fn only_the_real_store_writes_the_real_lessons_file_and_only_its_user_can_read_it() {
    let f = Floor::new();
    let (home, copy) = (f.0.path().join("home"), f.0.path().join("copy"));
    let go = |db: Option<PathBuf>, safe: &str, args: &[&str]| {
        let mut c = f.cmd("me", args);
        c.env("HOME", &home).env("MILLRYTE_SAFE_MODE", safe).env_remove("FLOOR_DB");
        db.map(|p| c.env("FLOOR_DB", p));
        c.output().unwrap()
    };
    let lesson = |db: Option<PathBuf>, safe: &str, text: &str| {
        assert!(go(db.clone(), safe, &["join", "--project", "p", "--area", "me"]).status.success());
        let o = go(db, safe, &["say", text, "--lesson"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    };
    let real = home.join(".floor/lessons.json");
    lesson(None, "0", "real");
    assert_eq!(lessons(&real)[0]["text"], "real");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&real), 0o600);
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(go(None, "0", &["lesson", "1"]).status.success());
    assert_eq!(mode(&real), 0o600);
    let before = std::fs::read(&real).unwrap();

    // A copy in safe mode, whose own files lead to the real one.
    std::fs::create_dir(&copy).unwrap();
    std::fs::copy(home.join(".floor/floor.db"), copy.join("floor.db")).unwrap();
    for n in ["lessons.json", "lessons.json.new"] {
        std::os::unix::fs::symlink(&real, copy.join(n)).unwrap();
    }
    lesson(Some(copy.join("floor.db")), "1", "copy");
    assert_eq!(lessons(&copy.join("lessons.json"))[0]["text"], "copy");
    assert!(!go(None, "1", &["lesson", "1"]).status.success());
    // Another store beside the real one, outside safe mode.
    lesson(Some(home.join(".floor/trial.db")), "0", "trial");
    assert!(std::fs::read(&real).unwrap() == before, "the real file was changed");
}

#[test]
fn closing_a_thread_takes_its_lessons_out_of_the_file_at_once() {
    let f = Floor::team();
    let file = f.0.path().join("f.db.lessons.json");
    f.ok("ui", &["say", "chat"]);
    f.ok("", &["close", "1", "--why", "done"]);
    assert!(!file.exists(), "closing a thread without lessons writes nothing");
    f.ok("ui", &["say", "wrong", "--lesson"]);
    f.ok("api", &["reply", "2", "wrong too", "--lesson"]);
    f.ok("ui", &["say", "right", "--lesson"]);
    f.ok("", &["close", "3", "--why", "not true"]);
    assert_eq!(lesson_ids(&file), [4]);
    let said = f.ok("ui", &["lesson", "2"]);
    assert!(said["message"].as_str().unwrap().contains("not among"), "{said}");
    assert_eq!(lesson_ids(&file), [4]);
    f.ok("", &["reopen", "3"]);
    assert_eq!(lesson_ids(&file), [4, 3, 2]);

    // The user means it to be gone, so they are told if it is not, and closing it again tries again.
    let good = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let said = f.err("", &["close", "2", "--why", "not true"]);
    assert!(said.contains("closed thread #2, but") && said.contains("could not be written: "), "{said}");
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, good).unwrap();
    f.ok("", &["close", "2", "--why", "not true"]);
    assert_eq!(lesson_ids(&file), [4]);
}

#[test]
fn a_store_from_before_lessons_gets_them() {
    let f = Floor::team();
    f.ok("ui", &["say", "old"]);
    let c = rusqlite::Connection::open(f.db()).unwrap();
    c.execute_batch("DROP TABLE lessons; PRAGMA user_version=4;").unwrap();
    drop(c);
    f.ok("ui", &["lesson", "1"]);
    assert_eq!(lessons(&f.0.path().join("f.db.lessons.json"))[0]["text"], "old");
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
        ("floor_say", json!({ "body": "hello", "topic": "logs", "lesson": true })),
        ("floor_reply", json!({ "id": 1, "body": "again", "lesson": true })),
        ("floor_threads", json!({ "topic": "logs" })),
        ("floor_read", json!({ "id": 2 })),
        ("floor_search", json!({ "text": "hello" })),
        ("floor_ask", json!({ "to": "api", "body": "ok?" })),
        ("floor_depend", json!({ "item": "x" })),
        ("floor_change", json!({ "item": "x", "body": "new", "affects": ["ui"] })),
        ("floor_inbox", json!({})),
        ("floor_useful", json!({ "id": 5, "why": "it helped" })),
        ("floor_lesson", json!({ "id": 5 })),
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
    // The first two are in a topic of the bakery's own.
    assert_eq!(lesson_ids(&f.0.path().join("f.db.lessons.json")), [5]);
    for e in f.ok("", &["read", "1"])["entries"].as_array().unwrap() {
        assert_eq!(e["lesson"], true, "marked through MCP: {e}");
    }
}

#[test]
fn the_page_closes_threads_only_for_itself_and_only_when_signed_in() {
    let f = Floor::team();
    f.ok("ui", &["say", "soup", "--lesson"]);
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
    assert!(got[5].contains("\"lesson\":true"), "the page marks it: {}", got[5]);
    assert!(lesson_ids(&f.0.path().join("f.db.lessons.json")).is_empty(), "closing it on the page takes it out");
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

#[test]
fn notices_can_be_switched_off_and_on_by_someone_without_a_name() {
    let f = Floor::team();
    let said = |args: &[&str]| f.ok("nobody", args)["message"].as_str().unwrap().to_string();
    assert!(said(&["notices"]).contains("are on"));
    assert!(said(&["notices", "off"]).contains("are off since 20"));
    assert!(said(&["notices"]).contains("are off"));
    assert!(said(&["report"]).contains("switched off now"));
    assert!(said(&["notices", "on"]).contains("are on"));
}

#[test]
fn reading_a_thread_takes_it_out_of_the_agents_inbox_and_works_where_nothing_can_be_written() {
    let f = Floor::team();
    f.ok("ui", &["say", "hello"]);
    let c = rusqlite::Connection::open(f.db()).unwrap();
    c.execute_batch("CREATE TRIGGER t BEFORE UPDATE ON deliveries BEGIN SELECT RAISE(ABORT,'no'); END;").unwrap();
    assert_eq!(f.ok("api", &["read", "1"])["entries"][0]["body"], "hello");
    c.execute_batch("DROP TRIGGER t;").unwrap();
    f.ok("api", &["read", "1"]);
    assert!(f.inbox("api").is_empty());
}

const HERS: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const HIS: &str = "22222222-aaaa-4bbb-8ccc-000000000002";

/// `HERS` wrote 1 and 2, and was sent 3 by `HIS`, which she found useful.
fn two_sessions() -> Floor {
    let f = Floor::new();
    let as_session = |id: &str, args: &[&str]| {
        let o = f.cmd("", args).env("CLAUDE_CODE_SESSION_ID", id).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stdout));
    };
    as_session(HERS, &["join", "--project", "bakery", "--area", "hers"]);
    as_session(HIS, &["join", "--project", "bakery", "--area", "his"]);
    as_session(HERS, &["say", "the oven is on"]);
    as_session(HERS, &["reply", "1", "and warm"]);
    as_session(HIS, &["ask", "how warm?", "--to", "hers"]);
    as_session(HERS, &["useful", "3", "--why", "I had not looked"]);
    f
}

fn numbers(v: &Value) -> Vec<i64> {
    v.as_array().unwrap().iter().map(|e| e["id"].as_i64().unwrap()).collect()
}

/// This is also the shape that README.md describes, and that Allele reads.
#[test]
fn a_session_shows_what_it_wrote_was_sent_and_found_useful() {
    let f = two_sessions();
    f.sql(
        "INSERT INTO notices (agent_id,posts,topics,at) SELECT id,2,1,'2026-01-02T03:04:05Z' FROM agents WHERE area='hers'",
    );
    let v = f.ok("", &["session", HERS]);
    assert_eq!((&v["session"], &v["project"], &v["area"]), (&json!(HERS), &json!("bakery"), &json!("hers")));
    assert_eq!(numbers(&v["posts"]), [2, 1]);
    assert_eq!(numbers(&v["sent"]), [3]);
    assert_eq!(v["sent"][0]["body"], "how warm?");
    assert!(v["sent"][0]["reason"].as_str().is_some_and(|r| !r.is_empty()), "{v}");
    assert_eq!(numbers(&v["useful"]), [3]);
    assert_eq!(v["useful"][0]["why"], "I had not looked");
    assert!(v["useful"][0]["marked_at"].is_string());
    assert_eq!(v["notices"], json!([{ "at": "2026-01-02T03:04:05Z", "posts": 2, "topics": 1 }]));
    assert_eq!(v["counts"], json!({ "posts": 2, "sent": 1, "useful": 1, "notices": 1 }));

    let his = f.ok("", &["session", HIS]);
    assert_eq!((numbers(&his["posts"]), numbers(&his["useful"])), (vec![3], vec![]));
    assert_eq!(his["counts"]["notices"], 0);
}

#[test]
fn looking_at_a_session_leaves_no_trace() {
    let f = two_sessions();
    f.sql("UPDATE agents SET seen_at='2020-01-01 00:00:00'");
    let all = "SELECT (SELECT group_concat(key||seen_at) FROM agents),(SELECT group_concat(COALESCE(read_at,'no')) FROM deliveries)";
    let before = f.text(all);
    let o = f.cmd("", &["session", HERS]).env("CLAUDE_CODE_SESSION_ID", HERS).output().unwrap();
    assert!(o.status.success());
    f.ok("", &["session", HERS]);
    assert_eq!(f.text(all), before);
    assert!(before.contains("no"), "something was still unread");
}

#[test]
fn a_session_that_is_not_known_is_an_error() {
    let f = two_sessions();
    for id in ["33333333-aaaa-4bbb-8ccc-000000000003", "11111111", "%", ""] {
        assert!(f.err("", &["session", id]).contains("is known here"), "{id}");
    }
    assert!(!f.cmd("", &["session", "nobody"]).output().unwrap().status.success());
}

#[test]
fn an_allele_session_is_known_by_its_workspace_and_never_guessed() {
    let f = two_sessions();
    let id = "4444dddd-aaaa-4bbb-8ccc-000000000004";
    f.sql("INSERT INTO agents (key,project,area) VALUES ('allele:bakery/4444dddd','bakery','4444dddd')");
    assert_eq!(f.ok("", &["session", id])["area"], "4444dddd");
    f.sql("INSERT INTO agents (key,project,area) VALUES ('allele:other/4444dddd','other','4444dddd')");
    assert!(f.err("", &["session", id]).contains("more than one"));
}

#[test]
fn a_session_can_be_limited_by_time_and_by_number() {
    let f = two_sessions();
    let v = f.ok("", &["session", HERS, "--limit", "1"]);
    assert_eq!((numbers(&v["posts"]), &v["counts"]["posts"]), (vec![2], &json!(2)));
    f.sql("DROP TRIGGER entries_no_update; UPDATE entries SET created_at=datetime('now','-3 hours') WHERE id=1");
    let v = f.ok("", &["session", HERS, "--since", "2h"]);
    assert_eq!((numbers(&v["posts"]), &v["counts"]["posts"]), (vec![2], &json!(1)));
    assert!(f.err("", &["session", HERS, "--since", "soon"]).contains("not a length of time"));
}
