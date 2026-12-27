//! A session that is open during an update goes on calling the tools as the version before described them. So every
//! such call must still work, or be refused with an error that names what is needed now. `tests/tools` holds the tool
//! list of each version. After a change of version or of a tool, `SAVE_TOOLS=1 cargo test --test tools` writes the list
//! of this one. Never change the list of a version that is out.
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

thread_local! {
    static SEED: Seed = Seed::new();
}

struct Seed(TempDir);

impl Seed {
    fn db(&self) -> PathBuf {
        self.0.path().join("f.db")
    }
    /// The same store in a folder of its own.
    fn copy(&self) -> Self {
        let to = tempfile::tempdir().unwrap();
        for f in std::fs::read_dir(self.0.path()).unwrap().map(Result::unwrap) {
            std::fs::copy(f.path(), to.path().join(f.file_name())).unwrap();
        }
        Self(to)
    }
    fn cmd(&self, first: &str) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_floor"));
        c.current_dir(self.0.path()).env("FLOOR_DB", self.db()).env("FLOOR_AGENT", "bot").arg(first);
        c.env("HOME", self.0.path()).env_remove("CLAUDE_CODE_SESSION_ID").env_remove("MILLRYTE_CALLER");
        c
    }
    /// Post #1 and the change #2 come from `ui`, and `bot` was told of the change.
    fn new() -> Self {
        let s = Self(tempfile::tempdir().unwrap());
        for (who, args) in [
            ("bot", &["join", "--project", "bakery", "--area", "bot"][..]),
            ("ui", &["join", "--project", "bakery", "--area", "ui"]),
            ("ui", &["topic", "logs", "--about", "Reading and searching logs"]),
            ("bot", &["depend", "x"]),
            ("ui", &["say", "hello"]),
            ("ui", &["change", "x", "newer"]),
        ] {
            let o = s.cmd(args[0]).args(&args[1..]).env("FLOOR_AGENT", who).output().unwrap();
            assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        }
        s
    }
    fn ask(&self, method: &str, params: Value) -> Value {
        let mut c = self.cmd("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let m = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        writeln!(c.stdin.take().unwrap(), "{m}").unwrap();
        let o = c.wait_with_output().unwrap();
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["result"].clone()
    }
    fn tools(&self) -> Vec<Value> {
        self.ask("tools/list", json!({}))["tools"].as_array().unwrap().clone()
    }
    /// The answer, and whether it is an error.
    fn call(&self, name: &str, args: &Value) -> (String, bool) {
        let r = self.ask("tools/call", json!({ "name": name, "arguments": args }));
        (r["content"][0]["text"].as_str().unwrap().to_string(), r["isError"] == true)
    }
}

/// Calls that work in the version before.
fn calls() -> Vec<(&'static str, Value)> {
    vec![
        ("floor_brief", json!({})),
        ("floor_inbox", json!({})),
        ("floor_join", json!({ "area": "bot" })),
        ("floor_join", json!({ "area": "bot", "project": "bakery", "follow": ["general"] })),
        ("floor_who", json!({})),
        ("floor_who", json!({ "project": "bakery" })),
        ("floor_topics", json!({})),
        ("floor_topics", json!({ "project": "bakery" })),
        ("floor_topics", json!({ "all": true })),
        ("floor_topic_start", json!({ "name": "ovens", "about": "How hot they get" })),
        ("floor_follow", json!({ "topic": "logs" })),
        ("floor_follow", json!({ "topic": "logs", "stop": true })),
        ("floor_threads", json!({ "topic": "logs" })),
        ("floor_read", json!({ "id": 1 })),
        ("floor_search", json!({ "text": "hello" })),
        ("floor_say", json!({ "body": "hi" })),
        ("floor_say", json!({ "body": "hi", "topic": "logs", "evidence": "src/a.rs:1", "lesson": true })),
        ("floor_reply", json!({ "id": 1, "body": "again" })),
        ("floor_reply", json!({ "id": 1, "body": "again", "lesson": true })),
        ("floor_lesson", json!({ "id": 1 })),
        ("floor_useful", json!({ "id": 1, "why": "it helped" })),
        ("floor_ask", json!({ "to": "ui", "body": "ok?" })),
        ("floor_depend", json!({ "item": "y" })),
        ("floor_change", json!({ "item": "y", "body": "new" })),
        (
            "floor_change",
            json!({ "item": "y", "body": "new", "supersedes": "x", "affects": ["ui"], "evidence": "src/a.rs:1" }),
        ),
        ("floor_ack", json!({ "id": 2, "did": "moved" })),
        ("floor_ack", json!({ "id": 2, "no_effect": "not used" })),
        ("floor_guide", json!({})),
    ]
}

fn misfits() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        ("floor_say", json!({ "body": "hi", "topics": "logs" }), "`topics` is not an argument"),
        ("floor_say", json!({ "body": "hi", "topic": ["logs"] }), "`topic` must be of type string"),
        ("floor_say", json!({ "body": "hi", "lesson": "true" }), "`lesson` must be of type boolean"),
        ("floor_join", json!({ "area": "bot", "follow": "logs" }), "`follow` must be of type list of strings"),
        ("floor_read", json!({ "id": "1" }), "`id` must be of type integer"),
        ("floor_reply", json!({ "id": 1 }), "`body` is needed"),
        ("floor_say", json!(["hi"]), "The arguments must be an object"),
        ("floor_shout", json!({ "body": "hi" }), "`floor_say`"),
    ]
}

const NULL: (&str, &str) = ("floor_say", r#"{ "body": "hi", "topic": null, "lesson": null }"#);

/// Every row of every table, to see that nothing was done.
fn rows(db: &Path) -> Vec<String> {
    let c = rusqlite::Connection::open(db).unwrap();
    let mut q = c.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name").unwrap();
    let tables: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    let mut all = Vec::new();
    for t in tables {
        let mut q = c.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let n = q.column_count();
        let row = |r: &rusqlite::Row| Ok((0..n).map(|i| format!("{:?} ", r.get_ref(i).unwrap())).collect::<String>());
        all.extend(q.query_map([], row).unwrap().map(|r| format!("{t}: {}", r.unwrap())));
    }
    all
}

fn number(version: &str) -> Vec<u32> {
    version.split('.').map(|n| n.parse().unwrap()).collect()
}

fn list_of(version: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/tools").join(format!("{version}.json"))
}

fn read(version: &str) -> Vec<Value> {
    serde_json::from_slice(&std::fs::read(list_of(version)).unwrap()).unwrap()
}

/// The newest version below this one that has a list.
fn before() -> String {
    let files = std::fs::read_dir(list_of("0").parent().unwrap()).unwrap();
    let names = files.filter_map(|f| f.unwrap().file_name().to_str()?.strip_suffix(".json").map(str::to_string));
    let now = number(env!("CARGO_PKG_VERSION"));
    names.filter(|v| number(v) < now).max_by_key(|v| number(v)).expect("the list of the version before")
}

fn tool<'a>(tools: &'a [Value], name: &str) -> Option<&'a Value> {
    tools.iter().find(|t| t["name"] == name)
}

fn needs(t: &Value, k: &str) -> bool {
    t["inputSchema"]["required"].as_array().unwrap().iter().any(|r| r == k)
}

/// What an error must name, given what the tools are now: what the call still lacks, and what no longer fits. `None`
/// if the call fits, and must work.
fn must_name(old: &Value, now: Option<&Value>, args: &Value) -> Option<Vec<String>> {
    let Some(now) = now else { return Some(vec![]) };
    let (was, is) = (&old["inputSchema"]["properties"], &now["inputSchema"]["properties"]);
    let mut wrong: Vec<String> =
        args.as_object().unwrap().keys().filter(|k| is[*k]["type"] != was[*k]["type"]).cloned().collect();
    wrong.extend(is.as_object().unwrap().keys().filter(|k| needs(now, k) && args[*k].is_null()).cloned());
    if wrong.is_empty() {
        return None;
    }
    // What takes the place of an argument that is gone can only be one that the call does not have.
    wrong.extend(is.as_object().unwrap().keys().filter(|k| args[*k].is_null()).cloned());
    Some(wrong)
}

#[test]
fn the_list_of_this_version_is_kept() {
    let now = SEED.with(|s| s.tools());
    let file = list_of(env!("CARGO_PKG_VERSION"));
    if std::env::var_os("SAVE_TOOLS").is_some() {
        std::fs::write(&file, format!("{}\n", serde_json::to_string_pretty(&now).unwrap())).unwrap();
    }
    let kept = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok());
    assert!(
        kept == Some(now),
        "{} is not what the tools are. Run SAVE_TOOLS=1 cargo test --test tools",
        file.display()
    );
}

#[test]
fn a_session_that_was_open_before_the_update_is_still_understood() {
    let (old, now) = (read(&before()), SEED.with(|s| s.tools()));
    let calls = calls();
    // The calls cover the version before: each argument is given in one, and left out in another if it may be.
    for t in &old {
        let name = t["name"].as_str().unwrap();
        let of_it: Vec<&Value> = calls.iter().filter(|c| c.0 == name).map(|c| &c.1).collect();
        assert!(!of_it.is_empty(), "{name} is not called here");
        for k in t["inputSchema"]["properties"].as_object().unwrap().keys() {
            assert!(of_it.iter().any(|a| !a[k].is_null()), "{name} is not called with {k}");
            assert!(needs(t, k) || of_it.iter().any(|a| a[k].is_null()), "{name} is not called without {k}");
        }
    }
    for (name, args) in &calls {
        let t = tool(&old, name).unwrap_or_else(|| panic!("{name} was not a tool"));
        for k in args.as_object().unwrap().keys() {
            assert!(t["inputSchema"]["properties"][k].is_object(), "{name} did not take {k}");
        }
        let s = SEED.with(|s| s.copy());
        let had = rows(&s.db());
        let (text, refused) = s.call(name, args);
        let Some(named) = must_name(t, tool(&now, name), args) else {
            assert!(!refused, "{name} {args}: {text}");
            continue;
        };
        if refused {
            assert!(text.contains("Nothing was done") && rows(&s.db()) == had, "{name} {args}: {text}");
            for k in named {
                assert!(text.contains(&format!("`{k}`")), "{name} {args}: the error does not name {k}: {text}");
            }
            if tool(&now, name).is_none() {
                let one = now.iter().any(|t| text.contains(&format!("`{}`", t["name"].as_str().unwrap())));
                assert!(one, "{name} is gone, and the error does not say what to use: {text}");
            }
        }
    }
}

#[test]
fn an_argument_that_a_tool_does_not_know_is_refused() {
    let calls = calls();
    for t in SEED.with(|s| s.tools()) {
        let name = t["name"].as_str().unwrap();
        let mut args = calls.iter().find(|c| c.0 == name).map_or(json!({}), |c| c.1.clone());
        args["nonsense"] = json!("x");
        let s = SEED.with(|s| s.copy());
        let had = rows(&s.db());
        let (text, refused) = s.call(name, &args);
        assert!(refused && text.contains("`nonsense`") && text.contains("Nothing was done"), "{name}: {text}");
        assert_eq!(rows(&s.db()), had, "{name}");
        for k in t["inputSchema"]["properties"].as_object().unwrap().keys() {
            assert!(text.contains(&format!("`{k}`")), "{name}: the error does not name {k}: {text}");
        }
    }
}

#[test]
fn a_call_that_does_not_fit_is_refused() {
    for (name, args, says) in misfits() {
        let s = SEED.with(|s| s.copy());
        let had = rows(&s.db());
        let (text, refused) = s.call(name, &args);
        assert!(refused && text.contains(says) && text.contains("Nothing was done"), "{name} {args}: {text}");
        assert_eq!(rows(&s.db()), had, "{name} {args}");
    }
    let (name, args) = NULL;
    let (text, refused) = SEED.with(|s| s.copy()).call(name, &serde_json::from_str(args).unwrap());
    assert!(!refused, "null counts as left out: {text}");
}

/// What in this text is for a shell: a command of the program, or a flag. An agent with only the tools has none.
fn for_a_shell(text: &str) -> Vec<String> {
    let help = Command::new(env!("CARGO_BIN_EXE_floor")).arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let list = help.split("Commands:").nth(1).unwrap().split("Options:").next().unwrap();
    let commands: Vec<&str> = list
        .lines()
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .filter_map(|l| l.split(' ').nth(2))
        .collect();
    assert!(commands.contains(&"say") && commands.contains(&"inbox"), "{commands:?}");
    let words: Vec<&str> = text.split(|c: char| c.is_whitespace() || "`(),.:;\"".contains(c)).collect();
    let named = words.windows(2).filter(|w| w[0] == "floor" && commands.contains(&w[1])).map(|w| w.join(" "));
    let flags = words.iter().filter(|w| w.starts_with("--") && w.len() > 2).map(|w| w.to_string());
    named.chain(flags).collect()
}

#[test]
fn no_answer_to_a_tool_names_a_shell_command() {
    assert_eq!(for_a_shell("run `floor join --area x`, or floor_join on the floor"), ["floor join", "--area"]);
    let look = |s: &Seed, name: &str, args: Value, says: &str| {
        let (text, _) = s.call(name, &args);
        assert!(text.contains(says), "{name} {args} does not say {says:?}: {text}");
        assert!(for_a_shell(&text).is_empty(), "{name} {args} names {:?}: {text}", for_a_shell(&text));
        for word in text.split(|c: char| !(c.is_ascii_lowercase() || c == '_')).filter(|w| w.starts_with("floor_")) {
            assert!(
                word == name || s.tools().iter().any(|t| t["name"] == word),
                "{name} {args} names {word}, which is no tool"
            );
        }
    };
    for (name, args) in calls() {
        look(&SEED.with(|s| s.copy()), name, args, "");
    }
    for (name, args, says) in misfits() {
        look(&SEED.with(|s| s.copy()), name, args, says);
    }

    // The answers that need something to have happened first.
    let s = SEED.with(|s| s.copy());
    look(&s, "floor_join", json!({ "area": "bot" }), "`floor_brief`");
    look(&s, "floor_say", json!({ "body": "hi", "topic": "nowhere" }), "`floor_topic_start`");
    look(&s, "floor_ask", json!({ "to": "nobody", "body": "ok?" }), "`floor_who`");
    look(&s, "floor_topic_start", json!({ "name": "ovens", "about": "How hot they get" }), "`floor_say`");
    for n in 0..41 {
        let o = s.cmd("say").arg(format!("cake {n} {}", "x".repeat(300))).env("FLOOR_AGENT", "ui").output().unwrap();
        assert!(o.status.success());
    }
    look(&s, "floor_brief", json!({}), "(floor_read 4");
    look(&s, "floor_inbox", json!({}), "call `floor_inbox` again");

    // Someone the Floor cannot name.
    let mut c = s.cmd("mcp").env_remove("FLOOR_AGENT").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let m = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "floor_brief" } });
    writeln!(c.stdin.take().unwrap(), "{m}").unwrap();
    let text = String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap();
    assert!(text.contains("can't tell who you are") && !text.contains("..") && for_a_shell(&text).is_empty(), "{text}");

    // Someone who has not joined, and a workspace that is joined by itself.
    let s = Seed(tempfile::tempdir().unwrap());
    look(&s, "floor_brief", json!({}), "call `floor_join`");
    look(&s, "floor_join", json!({ "area": "bot" }), "`project`");
    let work = s.0.path().join(".allele/sessions/bakery/ab12");
    std::fs::create_dir_all(&work).unwrap();
    let mut c = s.cmd("mcp").current_dir(&work).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let m = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "floor_brief" } });
    writeln!(c.stdin.take().unwrap(), "{m}").unwrap();
    let text = String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap();
    assert!(text.contains("`floor_join` gives you a better name") && for_a_shell(&text).is_empty(), "{text}");
}

#[test]
fn the_two_guides_have_the_same_parts() {
    let parts = |g: &str| g.lines().filter(|l| l.starts_with('#')).map(str::to_string).collect::<Vec<_>>();
    let o = SEED.with(|s| s.cmd("guide").output().unwrap());
    let (tools, _) = SEED.with(|s| s.call("floor_guide", &json!({})));
    assert_eq!(parts(&tools), parts(&String::from_utf8(o.stdout).unwrap()));
    for t in SEED.with(|s| s.tools()) {
        let name = t["name"].as_str().unwrap();
        assert!(["floor_guide", "floor_who"].contains(&name) || tools.contains(name), "the guide leaves out {name}");
    }
}
