//! The SQLite store. Entries are append-only: a trigger refuses edits and deletes.
use crate::caller::{self, Caller, Mac};
use crate::{update, Res};
use rusqlite::{params, Connection, ErrorCode, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Room for a real write-up. It exists to stop a pasted log, not to keep posts short.
pub const MAX_BODY: usize = 20_000;
pub const GENERAL: &str = "all/general";
pub const VERSION: i64 = 7;
/// How many posts a search shows.
const FOUND: usize = 30;
/// How many lessons the file holds, and how much of each.
const LESSONS: i64 = 20;
const LESSON_TEXT: usize = 600;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS agents (
  id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE, project TEXT NOT NULL, area TEXT NOT NULL,
  knows TEXT NOT NULL DEFAULT '', joined_at TEXT NOT NULL DEFAULT (datetime('now')),
  seen_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE IF NOT EXISTS entries (
  id INTEGER PRIMARY KEY, agent_id INTEGER NOT NULL REFERENCES agents(id),
  project TEXT NOT NULL, area TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('change','ask','say','reply')),
  global INTEGER NOT NULL DEFAULT 0, body TEXT NOT NULL, item TEXT, supersedes TEXT, evidence TEXT,
  topics TEXT NOT NULL DEFAULT '', reply_to INTEGER REFERENCES entries(id),
  root INTEGER REFERENCES entries(id), created_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE IF NOT EXISTS deliveries (
  entry_id INTEGER NOT NULL REFERENCES entries(id), agent_id INTEGER NOT NULL REFERENCES agents(id),
  reason TEXT NOT NULL, read_at TEXT, acked_at TEXT, note TEXT, effect INTEGER,
  PRIMARY KEY (entry_id, agent_id));
CREATE TABLE IF NOT EXISTS depends (
  agent_id INTEGER NOT NULL REFERENCES agents(id), item TEXT NOT NULL, PRIMARY KEY (agent_id, item));
CREATE TABLE IF NOT EXISTS useful (
  entry_id INTEGER NOT NULL REFERENCES entries(id), agent_id INTEGER NOT NULL REFERENCES agents(id),
  why TEXT NOT NULL, PRIMARY KEY (entry_id, agent_id));
CREATE TABLE IF NOT EXISTS sessions (claude_id TEXT PRIMARY KEY, key TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS frozen (project TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS topics (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, about TEXT NOT NULL,
  created_by TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE IF NOT EXISTS follows (
  agent_id INTEGER NOT NULL REFERENCES agents(id), topic_id INTEGER NOT NULL REFERENCES topics(id),
  PRIMARY KEY (agent_id, topic_id));
CREATE TABLE IF NOT EXISTS waiters (agent_id INTEGER PRIMARY KEY REFERENCES agents(id), turn INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS closed (
  root INTEGER PRIMARY KEY REFERENCES entries(id), by_whom TEXT NOT NULL, why TEXT NOT NULL,
  at TEXT NOT NULL DEFAULT (datetime('now')));
CREATE TABLE IF NOT EXISTS lessons (
  id INTEGER PRIMARY KEY, entry_id INTEGER NOT NULL UNIQUE REFERENCES entries(id),
  agent_id INTEGER NOT NULL REFERENCES agents(id),
  at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')));
CREATE TABLE IF NOT EXISTS thread_follows (
  agent_id INTEGER NOT NULL REFERENCES agents(id), root INTEGER NOT NULL REFERENCES entries(id),
  follows INTEGER NOT NULL, PRIMARY KEY (agent_id, root));
CREATE TABLE IF NOT EXISTS notified (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id), entry INTEGER NOT NULL DEFAULT 0, topic INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS notices_off (one INTEGER PRIMARY KEY CHECK (one=1), at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS notices (
  id INTEGER PRIMARY KEY, agent_id INTEGER NOT NULL REFERENCES agents(id), posts INTEGER NOT NULL,
  topics INTEGER NOT NULL, at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')));
CREATE TABLE IF NOT EXISTS macs (id TEXT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS first_mac (one INTEGER PRIMARY KEY CHECK (one=1), mac TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS topic_macs (topic_id INTEGER PRIMARY KEY REFERENCES topics(id), mac TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS given (
  agent_id INTEGER NOT NULL REFERENCES agents(id), what TEXT NOT NULL CHECK (what IN ('post','topic')),
  id INTEGER NOT NULL, call TEXT NOT NULL, at TEXT NOT NULL DEFAULT (datetime('now')),
  PRIMARY KEY (agent_id, what, id, call));
CREATE TABLE IF NOT EXISTS unanswered (
  agent_id INTEGER PRIMARY KEY REFERENCES agents(id), notice TEXT NOT NULL UNIQUE, text TEXT NOT NULL,
  entry INTEGER NOT NULL, topic INTEGER NOT NULL, posts INTEGER NOT NULL, topics INTEGER NOT NULL);
CREATE VIEW IF NOT EXISTS seats AS
  SELECT s.agent_id,s.mac,m.name FROM (
    SELECT id AS agent_id, CASE WHEN substr(key,1,4)='mac:' THEN substr(key,5,64)
      ELSE (SELECT mac FROM first_mac) END AS mac FROM agents) s LEFT JOIN macs m ON m.id=s.mac;
";
// Version 7 only adds, and changes no row that was there. `tests/back-to-6.sql` takes it away again.
//
// `macs`        every Mac that called, by the newest name it had
// `first_mac`   the Mac that everything without a Mac belongs to. Written once
// `topic_macs`  the Mac a topic was started on, if that is known
// `given`       which call gave an agent a post or the news of a topic, so that a lost answer can be given again
// `unanswered`  a notice that was sent and may have been typed. It has to be asked about again, word for word
// `seats`       the Mac of each agent. The one place that reads it from the key
//
// An agent's key is `allele:<project>/<workspace>`, `claude:<session>` or `name:<FLOOR_AGENT>`, as it always was. One
// on another Mac than the first has `mac:<id>/allele:<workspace>` and so on. See `Store::key_of`.

/// Everyone follows every `all/` topic from version 6 on. What was there before then is not announced to anyone.
const FROM_5: &str = "
INSERT OR IGNORE INTO follows SELECT a.id,t.id FROM agents a JOIN topics t ON t.name LIKE 'all/%';
INSERT OR IGNORE INTO notified
  SELECT id,(SELECT COALESCE(max(id),0) FROM entries),(SELECT COALESCE(max(id),0) FROM topics) FROM agents;
";

const TRIGGERS: &str = "
CREATE TRIGGER IF NOT EXISTS entries_no_update BEFORE UPDATE ON entries
  BEGIN SELECT RAISE(ABORT, 'entries are append-only'); END;
CREATE TRIGGER IF NOT EXISTS entries_no_delete BEFORE DELETE ON entries
  BEGIN SELECT RAISE(ABORT, 'entries are append-only'); END;
";

/// 0.2 had free tags instead of topics. Its chat moves into one topic so it can still be read.
const FROM_0_2: &str = "
DROP TRIGGER IF EXISTS entries_no_update;
ALTER TABLE entries ADD COLUMN topic_id INTEGER REFERENCES topics(id);
ALTER TABLE deliveries ADD COLUMN quiet INTEGER NOT NULL DEFAULT 0;
ALTER TABLE agents ADD COLUMN topics_seen INTEGER NOT NULL DEFAULT 0;
ALTER TABLE useful ADD COLUMN at TEXT;
INSERT OR IGNORE INTO topics (name,about,created_by) VALUES
  ('all/general','Everyone, about anything. What you are doing, what you found, what you are stuck on.','the Floor'),
  ('all/floor-feedback','What works and what gets in the way on the Floor itself. Read by whoever maintains it.','the Floor');
INSERT OR IGNORE INTO topics (name,about,created_by)
  SELECT DISTINCT project||'/first-trial','Chat from before topics existed.','the Floor' FROM entries WHERE kind='say';
UPDATE entries SET topic_id=(SELECT id FROM topics WHERE name=entries.project||'/first-trial') WHERE kind='say';
UPDATE entries SET topic_id=(SELECT r.topic_id FROM entries r WHERE r.id=entries.root) WHERE root IS NOT NULL;
INSERT OR IGNORE INTO follows SELECT a.id,t.id FROM agents a JOIN topics t ON t.name='all/general';
";

const COLS: &str =
    "e.id,e.project,e.area,e.kind,(SELECT name FROM topics WHERE id=e.topic_id),e.body,e.item,e.supersedes,
  e.evidence,(SELECT count(*) FROM entries r WHERE r.root=e.id),e.reply_to,e.created_at,
  (SELECT 'closed by '||c.by_whom||': '||c.why FROM closed c WHERE c.root=COALESCE(e.root,e.id)),COALESCE(e.root,e.id),
  EXISTS(SELECT 1 FROM lessons l WHERE l.entry_id=e.id),(SELECT name FROM seats WHERE agent_id=e.agent_id)";
const COL_COUNT: usize = 16;

pub struct Agent {
    pub id: i64,
    pub project: String,
    pub area: String,
    /// Set when this call joined them, so they can be told.
    pub new: bool,
}

/// What a session has not been told of yet, and how far that goes.
pub struct News {
    pub posts: Vec<NewsPost>,
    /// Name and description.
    pub topics: Vec<(String, String)>,
    /// Only for an agent that never had a notice: the topics it follows, and others it could follow.
    pub follows: Vec<String>,
    pub others: Vec<String>,
    pub entry: i64,
    pub topic: i64,
}

impl News {
    pub fn mark(&self) -> Mark {
        let (posts, topics) = (self.posts.len() as i64, self.topics.len() as i64);
        Mark { entry: self.entry, topic: self.topic, posts, topics }
    }
}

/// How far a notice goes, and how much it told of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub entry: i64,
    pub topic: i64,
    pub posts: i64,
    pub topics: i64,
}

/// A notice for a session on any Mac. An id always has the same text.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: String,
    pub text: String,
    pub mark: Mark,
}

pub struct NewsPost {
    pub id: i64,
    pub from: String,
    pub reply_to: Option<i64>,
    pub why: String,
    pub body: String,
}

impl NewsPost {
    /// A new thread for everyone.
    pub fn general(&self) -> bool {
        self.why.starts_with("you follow all/")
    }

    /// How many minutes old the last notice has to be before this is sent on its own. What is meant for this agent
    /// itself never waits.
    fn waits(&self) -> i64 {
        match self.why.starts_with("you follow ") {
            _ if self.general() => 60,
            true => 10,
            false => 0,
        }
    }
}

#[derive(Default)]
pub struct NewEntry {
    pub kind: &'static str,
    pub body: String,
    pub item: Option<String>,
    pub supersedes: Option<String>,
    pub evidence: Option<String>,
    pub to: Vec<String>,
    pub topic: Option<String>,
    pub reply_to: Option<i64>,
    pub lesson: bool,
}

fn claude_session() -> Option<String> {
    std::env::var("CLAUDE_CODE_SESSION_ID").ok().filter(|s| !s.trim().is_empty())
}

/// The key of someone on the caller's Mac. Only the first Mac has none in it.
fn own_key(c: &Caller, first: bool, what: &str, name: &str) -> String {
    match first {
        true => format!("{what}:{name}"),
        false => format!("mac:{}/{what}:{name}", c.mac.id),
    }
}

/// The Allele workspace a key stands for.
fn workspace_in(key: &str) -> Option<&str> {
    match key.strip_prefix("allele:") {
        Some(k) => k.split_once('/').map(|k| k.1),
        None => key.strip_prefix("mac:")?.split_once("/allele:").map(|k| k.1),
    }
}

/// ` on Laptop`, or nothing where only one Mac is known.
fn on(mac: Option<String>) -> String {
    mac.map_or_else(String::new, |m| format!(" on {m}"))
}

/// Adds the Mac, where one is known. Without one, an answer is what it was before there were several.
fn with_mac(mut v: Value, mac: Option<String>) -> Value {
    if let Some(m) = mac {
        v["mac"] = json!(m);
    }
    v
}

pub fn workspace(p: &Path) -> Option<(String, String)> {
    let parts: Vec<_> = p.iter().map(|c| c.to_string_lossy()).collect();
    let i = parts.windows(2).position(|w| w[0] == ".allele" && w[1] == "sessions")?;
    Some((parts.get(i + 2)?.to_string(), parts.get(i + 3)?.to_string()))
}

fn slug(s: &str) -> String {
    s.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join("-")
}

/// A topic's full name: `outbox` is this project's, `other/outbox` another's, `general` everyone's.
fn topic_name(me: &Agent, s: &str) -> Res<String> {
    let s = slug(s.trim_start_matches('#'));
    let (p, n) = match s.split_once('/') {
        Some((p, n)) => (p.to_string(), n.to_string()),
        None if s == "general" => return Ok(GENERAL.into()),
        None => (me.project.clone(), s.clone()),
    };
    if p.is_empty() || n.is_empty() || n.contains('/') {
        return Err("a topic is `name`, `project/name` or `all/name`".into());
    }
    Ok(format!("{p}/{n}"))
}

/// `45s`, `30m`, `2h` or `7d`, in seconds.
pub fn seconds(s: &str) -> Res<i64> {
    let bad = || format!("`{s}` is not a length of time. Use 45s, 30m, 2h or 7d");
    let s2 = s.trim();
    let unit = s2.chars().last().ok_or_else(bad)?;
    let n: i64 = s2[..s2.len() - unit.len_utf8()].parse().map_err(|_| bad())?;
    let m = n.checked_mul(match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => return Err(bad().into()),
    });
    m.filter(|m| (1..=31_536_000).contains(m)).ok_or_else(|| bad().into())
}

fn entry(r: &Row) -> rusqlite::Result<Value> {
    let v = json!({
        "id": r.get::<_, i64>(0)?, "project": r.get::<_, String>(1)?, "area": r.get::<_, String>(2)?,
        "kind": r.get::<_, String>(3)?, "topic": r.get::<_, Option<String>>(4)?, "body": r.get::<_, String>(5)?,
        "item": r.get::<_, Option<String>>(6)?, "supersedes": r.get::<_, Option<String>>(7)?,
        "evidence": r.get::<_, Option<String>>(8)?, "replies": r.get::<_, i64>(9)?,
        "reply_to": r.get::<_, Option<i64>>(10)?, "created_at": r.get::<_, String>(11)?,
        "closed": r.get::<_, Option<String>>(12)?, "thread": r.get::<_, i64>(13)?,
        "lesson": r.get::<_, bool>(14)?,
    });
    Ok(with_mac(v, r.get(15)?))
}

fn delivered(r: &Row) -> rusqlite::Result<Value> {
    let mut v = entry(r)?;
    v["reason"] = json!(r.get::<_, String>(COL_COUNT)?);
    Ok(v)
}

fn topic(r: &Row) -> rusqlite::Result<Value> {
    let v = json!({ "topic": r.get::<_, String>(0)?, "about": r.get::<_, String>(1)?, "started_by": r.get::<_, String>(2)?,
        "threads": r.get::<_, i64>(3)?, "posts": r.get::<_, i64>(4)?, "last_post": r.get::<_, Option<String>>(5)?,
        "following": r.get::<_, bool>(6)?, "followers": r.get::<_, i64>(7)? });
    Ok(with_mac(v, r.get(8)?))
}

/// Turns a row into what is shown.
type Shape = fn(&Row) -> rusqlite::Result<Value>;

const TOPIC_COLS: &str = "t.name,t.about,t.created_by,
  (SELECT count(*) FROM entries e WHERE e.topic_id=t.id AND e.root IS NULL),
  (SELECT count(*) FROM entries e WHERE e.topic_id=t.id),
  (SELECT max(created_at) FROM entries e WHERE e.topic_id=t.id),
  EXISTS(SELECT 1 FROM follows f WHERE f.topic_id=t.id AND f.agent_id=?1),
  (SELECT count(*) FROM follows f WHERE f.topic_id=t.id),
  (SELECT name FROM macs WHERE t.created_by<>'the Floor' AND id=COALESCE(
    (SELECT mac FROM topic_macs WHERE topic_id=t.id),(SELECT mac FROM first_mac)))";

/// Whether topic `t` was started by agent `?1`, who has the name `?3`. The same name on another Mac is somebody else.
const OWN_TOPIC: &str = "(t.created_by=?3 AND COALESCE((SELECT mac FROM topic_macs WHERE topic_id=t.id),
  (SELECT mac FROM first_mac)) IS (SELECT mac FROM seats WHERE agent_id=?1))";

/// A store this program must leave alone: a newer one, or the real one in safe mode.
#[derive(Debug)]
pub struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

fn default_path() -> Res<PathBuf> {
    Ok(std::env::home_dir().ok_or("HOME is not set")?.join(".floor/floor.db"))
}

/// The store to use. `FLOOR_DB` moves it, and in safe mode it must name a copy.
fn store_path() -> Res<PathBuf> {
    let told = std::env::var_os("FLOOR_DB").map(PathBuf::from);
    if update::safe_mode() {
        let refuse = |why: &str| Err(Refused(format!("safe mode: {why}. Set FLOOR_DB to a copy")).into());
        if !std::env::var("HOME").is_ok_and(|h| Path::new(&h).is_absolute()) {
            return Err(Refused("safe mode: HOME does not say where the default store is".into()).into());
        }
        let usual = default_path()?;
        match &told {
            None => return refuse("no store was named, and the default one is not used"),
            // SQLite reads these as addresses, which could name any file.
            Some(p) if p.as_os_str().is_empty() || p.to_string_lossy().starts_with("file:") => {
                return refuse("FLOOR_DB is not a plain path")
            }
            Some(p) => match same_file(p, &usual) {
                Some(false) => match is_in(p, usual.parent().ok_or("the default store has no folder")?) {
                    Some(false) => {}
                    Some(true) => return refuse("this is in the default store's folder"),
                    None => return refuse("it is not clear where FLOOR_DB leads"),
                },
                Some(true) => return refuse("this is the default store"),
                None => return refuse("it is not clear where FLOOR_DB leads"),
            },
        }
    }
    told.map_or_else(default_path, Ok)
}

fn file_id(p: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// Whether two paths lead to one file, through any links, even if that file or its folders are not there yet.
/// None: it cannot be told, and that is not a no.
fn same_file(a: &Path, b: &Path) -> Option<bool> {
    match (file_id(a), file_id(b)) {
        (Some(a), Some(b)) => Some(a == b),
        _ => {
            let ((a, a_missing), (b, b_missing)) = (place(a)?, place(b)?);
            Some(file_id(&a)? == file_id(&b)? && a_missing == b_missing)
        }
    }
}

/// Whether a path is this folder or leads to something in it, there or not. None: it cannot be told.
fn is_in(p: &Path, folder: &Path) -> Option<bool> {
    let ((at, names), (top, missing)) = (place(p)?, place(folder)?);
    let top = file_id(&top)?;
    if !missing.is_empty() {
        return Some(file_id(&at)? == top && names.ends_with(&missing));
    }
    for above in at.canonicalize().ok()?.ancestors() {
        if file_id(above)? == top {
            return Some(true);
        }
    }
    Some(false)
}

/// The deepest thing on the way to a path that exists, and the names still missing below it, the last one first.
fn place(p: &Path) -> Option<(PathBuf, Vec<String>)> {
    let mut at = PathBuf::from("/");
    let parts = |p: &Path| p.components().rev().map(|c| c.as_os_str().to_owned()).collect::<Vec<_>>();
    let mut todo = parts(&std::path::absolute(p).ok()?);
    let mut links = 0;
    while let Some(part) = todo.pop() {
        if part == ".." {
            // `at` holds no links, so this is where the system would go too. Not so if there is no such folder yet.
            if !at.is_dir() {
                return None;
            }
            at.pop();
            continue;
        }
        let next = at.join(&part);
        match std::fs::read_link(&next) {
            Ok(to) => {
                links += 1;
                if links > 64 {
                    return None;
                }
                todo.extend(parts(&to));
            }
            // Not a link, or not there.
            Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::NotFound) => at = next,
            Err(_) => return None,
        }
    }
    let mut missing = Vec::new();
    loop {
        match std::fs::metadata(&at) {
            Ok(_) => return Some((at, missing)),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        // The way a Mac's disk compares names.
        missing.push(at.file_name()?.to_str()?.to_uppercase().to_lowercase());
        at.pop();
    }
}

fn user_version(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
}

fn read_version(c: Connection) -> rusqlite::Result<i64> {
    c.busy_timeout(Duration::from_secs(10))?;
    user_version(&c)
}

/// The version of the store at this path, or nothing if there is none. Read-only, because a connection that
/// can write may fold a left-over `-wal` into the store when it closes, even if it only read.
fn version_at(path: &Path) -> Res<Option<i64>> {
    let mut flags = OpenFlags::default();
    flags.remove(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE);
    flags.insert(OpenFlags::SQLITE_OPEN_READ_ONLY);
    version_by(path, || Connection::open_with_flags(path, flags).and_then(read_version))
}

fn version_by(path: &Path, look: impl Fn() -> rusqlite::Result<i64>) -> Res<Option<i64>> {
    for tries_left in (0..25).rev() {
        let e = match look() {
            Ok(v) => return Ok(Some(v)),
            Err(e) => e,
        };
        match e.sqlite_error_code() {
            Some(ErrorCode::CannotOpen) if file_id(path).is_none() => return Ok(None),
            // Someone made the store between the look and that question.
            Some(ErrorCode::CannotOpen) if tries_left > 0 => std::thread::sleep(Duration::from_millis(20)),
            // A write was cut off and has to be rolled back first, which takes a connection that can write.
            Some(ErrorCode::ReadOnly) => return Ok(Some(Connection::open(path).and_then(read_version)?)),
            _ => return Err(e.into()),
        }
    }
    unreachable!("the last try returns")
}

fn not_newer(found: i64) -> Res<()> {
    if found > VERSION {
        return Err(Refused(format!(
            "this store is version {found}, and the Floor {} reads up to {VERSION}. Nothing was changed. Update the Floor.",
            env!("CARGO_PKG_VERSION")
        ))
        .into());
    }
    Ok(())
}

/// How the caller reaches the Floor. An answer names only what the caller can use.
#[derive(Clone, Copy, PartialEq)]
pub enum By {
    Command,
    Tool,
}

impl By {
    fn say<'a>(self, command: &'a str, tool: &'a str) -> &'a str {
        match self {
            By::Command => command,
            By::Tool => tool,
        }
    }
}

pub struct Store {
    db: Connection,
    pub by: By,
    path: PathBuf,
    /// The file this opened, to notice when another one takes its place.
    file: Option<(u64, u64)>,
    /// Who is calling, if Millryte or `mac.json` says it. Otherwise the folder and the environment do.
    caller: Option<Caller>,
}

impl Store {
    /// The store, for whoever runs this. Not on a Mac that is joined to another one.
    pub fn open() -> Res<Self> {
        caller::records()?;
        let who = Caller::find()?;
        let mut s = Self::at(store_path()?)?;
        s.called_by(who)?;
        Ok(s)
    }

    /// The store for a page that the app runs. It writes nothing by itself, because the app may still put the store back.
    pub fn open_for_the_app() -> Res<Self> {
        caller::records()?;
        Self::at(store_path()?)
    }

    /// Asks again who is calling and whether this Mac may have a store open. For a program that lives long.
    pub fn renew(&mut self) -> Res<()> {
        caller::records()?;
        self.called_by(Caller::find()?)
    }

    pub fn called_by(&mut self, who: Option<Caller>) -> Res<()> {
        if let Some(c) = &who {
            self.note(&c.mac, c.here)?;
        }
        self.caller = who;
        Ok(())
    }

    /// Keeps a Mac's newest name. The first one that is `here` is the Mac that everything from before belongs to, for
    /// good: the records may move to another Mac, and old posts must not move with them.
    pub fn note(&self, mac: &Mac, here: bool) -> Res<()> {
        let known: Option<String> =
            self.db.query_row("SELECT name FROM macs WHERE id=?1", [&mac.id], |r| r.get(0)).optional()?;
        let mut done = Ok(0);
        if known.as_ref() != Some(&mac.name) {
            let sql = "INSERT INTO macs VALUES (?1,?2) ON CONFLICT(id) DO UPDATE SET name=?2";
            done = self.db.execute(sql, [&mac.id, &mac.name]);
        }
        if here && self.first_mac()?.is_none() {
            done = done.and_then(|_| self.db.execute("INSERT OR IGNORE INTO first_mac VALUES (1,?1)", [&mac.id]));
        }
        match done {
            // Reading works where nothing can be written, as in an agent's sandbox.
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::ReadOnly) => Ok(()),
            other => Ok(other.map(|_| ())?),
        }
    }

    fn first_mac(&self) -> Res<Option<String>> {
        Ok(self.db.query_row("SELECT mac FROM first_mac", [], |r| r.get(0)).optional()?)
    }

    /// Whether this program works on the user's own store, and not on a copy or a test's.
    pub fn is_default() -> bool {
        default_path().is_ok_and(|d| Self::is_at(&d))
    }

    /// The same, for the home folder that macOS has for the user, whatever `HOME` says.
    pub fn is_default_of(home: &Path) -> bool {
        Self::is_at(&home.join(".floor/floor.db"))
    }

    fn is_at(usual: &Path) -> bool {
        !update::safe_mode() && store_path().is_ok_and(|p| same_file(&p, usual) == Some(true))
    }

    #[cfg(test)]
    pub fn is_default_at(p: &Path) -> bool {
        default_path().is_ok_and(|d| same_file(p, &d) == Some(true))
    }

    /// Whether the store is still the version this program works with. A waiting command asks before it opens
    /// the store again, because opening one that was put back would upgrade it.
    pub fn still_mine() -> Res<bool> {
        caller::records()?;
        Ok(version_at(&store_path()?)? == Some(VERSION))
    }

    pub fn at(path: PathBuf) -> Res<Self> {
        match version_at(&path)? {
            Some(v) => not_newer(v)?,
            None => {
                if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(d)?;
                }
            }
        }
        let mut db = Connection::open(&path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch("PRAGMA foreign_keys=ON;")?;
        let found = user_version(&db)?;
        not_newer(found)?;
        if found < VERSION {
            // Changing the journal mode ignores the busy timeout, and someone else may be making the store too.
            for _ in 0..100 {
                let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
                if mode == "wal" || db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Someone else may have done it while this waited for the lock.
            let found = user_version(&tx)?;
            not_newer(found)?;
            if found < VERSION {
                tx.execute_batch(SCHEMA)?;
                if found < 3 {
                    tx.execute_batch(FROM_0_2)?;
                }
                if found < 6 {
                    tx.execute_batch(FROM_5)?;
                }
                tx.execute_batch(TRIGGERS)?;
                tx.execute_batch(&format!("PRAGMA user_version={VERSION};"))?;
            }
            tx.commit()?;
        }
        let file = file_id(&path);
        Ok(Self { db, by: By::Command, path, file, caller: None })
    }

    /// What `/health` says about the store. Everything is read now, and nothing an agent wrote is in it.
    /// The counts are rows: `agents` that ever joined, `topics`, and `entries` of every kind.
    pub fn health(&self) -> Res<Value> {
        // An open connection goes on reading a file that was deleted, replaced or closed off, so ask again.
        if file_id(&self.path) != self.file {
            return Err("the store is gone, or another file is in its place".into());
        }
        // Not by opening it here: closing a file again would drop SQLite's own locks on it.
        let name = std::ffi::CString::new(self.path.as_os_str().as_encoded_bytes())?;
        if unsafe { libc::access(name.as_ptr(), libc::R_OK | libc::W_OK) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        version_at(&self.path)?;
        let count = |t: &str| self.db.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0));
        Ok(json!({ "path": self.path(), "version": user_version(&self.db)?,
            "counts": { "agents": count("agents")?, "topics": count("topics")?, "entries": count("entries")? },
            "old_rows_mac": self.first_mac()? }))
    }

    pub fn path(&self) -> String {
        std::path::absolute(&self.path).unwrap_or_else(|_| self.path.clone()).display().to_string()
    }

    /// The time, as `2026-12-22T09:35:21Z`.
    pub fn now(&self) -> Res<String> {
        Ok(self.db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ','now')", [], |r| r.get(0))?)
    }

    /// Who is calling. A Claude session keeps the identity it joined with, whatever folder it is in
    /// now. Otherwise it is the Allele workspace, then the Claude session, then `FLOOR_AGENT`.
    pub fn identity(&self) -> Res<String> {
        if let Some(c) = &self.caller {
            return self.key_of(c);
        }
        let claude = claude_session();
        if let Some(c) = &claude {
            let known: Option<String> =
                self.db.query_row("SELECT key FROM sessions WHERE claude_id=?1", [c], |r| r.get(0)).optional()?;
            if let Some(k) = known {
                return Ok(k);
            }
        }
        if let Some((p, w)) = workspace(&std::env::current_dir()?) {
            return Ok(format!("allele:{p}/{w}"));
        }
        if let Some(c) = claude {
            return Ok(format!("claude:{c}"));
        }
        match std::env::var("FLOOR_AGENT") {
            Ok(k) if !k.trim().is_empty() => Ok(format!("name:{}", k.trim())),
            _ => Err(self
                .by
                .say(
                    "run this from a Claude session or an Allele workspace, or set FLOOR_AGENT to a name of your own",
                    "the Floor can't tell who you are. The program that starts this connection has to run in a Claude session or an Allele workspace, or set FLOOR_AGENT to a name for you. Tell the user.",
                )
                .into()),
        }
    }

    /// The same for a caller that Millryte names. **An agent in Allele is known by its Mac and workspace and by nothing
    /// else.** The session's id changes after `/clear`, and two Macs can have a folder of the same name. The one
    /// exception is a session that joined before its workspace was known: see `key_of_workspace`.
    fn key_of(&self, c: &Caller) -> Res<String> {
        let first = self.is_first(c)?;
        let own = |what: &str, name: &str| own_key(c, first, what, name);
        match (&c.workspace, &c.session, &c.agent) {
            (Some(w), _, _) => self.key_of_workspace(w, c),
            // One that went to another folder has no workspace there, and is still the one it was.
            (None, Some(s), _) => Ok(self.key_by_session(c, s)?.unwrap_or_else(|| own("claude", s))),
            (None, None, Some(a)) => Ok(own("name", a)),
            (None, None, None) => Err(format!(
                "the Floor can't tell who you are: this call from {} names no workspace, no session and no FLOOR_AGENT",
                c.mac.name
            )
            .into()),
        }
    }

    /// Whether this caller is on the Mac that agents without a Mac in their key belong to.
    fn is_first(&self, c: &Caller) -> Res<bool> {
        Ok(self.first_mac()?.map_or(c.here, |m| m == c.mac.id))
    }

    /// The agent of a workspace on the caller's Mac. On the first Mac its key has the project too, because it had before
    /// there were several, and the project may have got another name since.
    ///
    /// Allele names a workspace after the session that it starts there. That one may have joined from another folder,
    /// under its own id, and then **the one that joined is the agent**. If the notifier had put the workspace on the
    /// Floor before, there are two, and the workspace's own is left alone. Otherwise the one that joined keeps its name,
    /// posts and marks, and from now on it is known by the workspace.
    fn key_of_workspace(&self, w: &str, c: &Caller) -> Res<String> {
        let first = self.is_first(c)?;
        let new = match first {
            true => format!("allele:{}/{w}", c.project.as_deref().unwrap_or("")),
            false => own_key(c, false, "allele", w),
        };
        // What stands before a session's id, in the table of sessions and in a key.
        let (at, own) = (self.session_on(c, "")?, own_key(c, first, "claude", ""));
        let look = |db: &Connection| -> rusqlite::Result<(Option<String>, Option<String>)> {
            let known = "SELECT key FROM agents WHERE CASE WHEN ?3
                           THEN substr(key,1,7)='allele:' AND substr(key,instr(key,'/')+1)=?1 ELSE key=?2 END
                         ORDER BY key=?2 DESC,id LIMIT 1";
            // By the workspace, because the id is another one after `/clear`. A session that joined as the agent of
            // another workspace is a visitor here, and has no key of its own.
            let joined = "SELECT a.key FROM sessions s JOIN agents a ON a.key=s.key
                          WHERE length(?3)=8 AND length(s.claude_id)=length(?1)+36
                            AND substr(s.claude_id,1,length(?1)+8)=?1||?3
                            AND s.key=?2||substr(s.claude_id,length(?1)+1) ORDER BY a.id LIMIT 1";
            let known = db.query_row(known, params![w, new, first], |r| r.get(0)).optional()?;
            let mut joined = db.query_row(joined, [&*at, &*own, w], |r| r.get(0)).optional()?;
            if known.is_none() && joined.is_none() {
                // One from before there was that table. If there is none, no write is begun for it.
                if let Some(s) = c.session.as_ref().filter(|s| s.len() == 36 && s.get(..8) == Some(w)) {
                    let key = format!("{own}{s}");
                    joined = find(db, &key)?.map(|_| key);
                }
            }
            Ok((known, joined))
        };
        match look(&self.db)? {
            (Some(_), Some(k)) | (Some(k), None) => return Ok(k),
            (None, None) => return Ok(new),
            (None, Some(_)) => {}
        }
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        // Somebody else may have done it while this waited for the lock.
        let old = match look(&tx)? {
            (Some(_), Some(k)) | (Some(k), None) => return Ok(k),
            (None, None) => return Ok(new),
            (None, Some(old)) => old,
        };
        tx.execute("UPDATE agents SET key=?2 WHERE key=?1", [&old, &new])?;
        tx.execute("UPDATE sessions SET key=?2 WHERE key=?1", [&old, &new])?;
        tx.commit()?;
        Ok(new)
    }

    /// The agent of a session on the caller's Mac, if that is known here.
    fn key_by_session(&self, c: &Caller, session: &str) -> Res<Option<String>> {
        let first = self.is_first(c)?;
        let joined = "SELECT key FROM sessions WHERE claude_id=?1";
        let id = self.session_on(c, session)?;
        if let Some(k) = self.db.query_row(joined, [&id], |r| r.get(0)).optional()? {
            return Ok(Some(k));
        }
        if session.len() != 36 || !session.is_ascii() {
            return Ok(None);
        }
        // Allele names a workspace after the first 8 characters of the session's id.
        let sql = "SELECT key FROM agents WHERE CASE WHEN ?1 THEN substr(key,1,7)='allele:' AND substr(key,-9)='/'||?2
                   ELSE key=?3 END ORDER BY id LIMIT 1";
        let other = format!("mac:{}/allele:{}", c.mac.id, &session[..8]);
        Ok(self.db.query_row(sql, params![first, &session[..8], other], |r| r.get(0)).optional()?)
    }

    /// How the table of sessions names one of the caller's Mac.
    fn session_on(&self, c: &Caller, session: &str) -> Res<String> {
        Ok(if self.is_first(c)? { session.into() } else { format!("{}/{session}", c.mac.id) })
    }

    /// The caller's session, as that table names it.
    fn my_session(&self) -> Res<Option<String>> {
        match &self.caller {
            None => Ok(claude_session()),
            Some(c) => c.session.as_ref().map(|s| self.session_on(c, s)).transpose(),
        }
    }

    fn mac_of(&self, agent: i64) -> Res<Option<String>> {
        Ok(self.db.query_row("SELECT name FROM seats WHERE agent_id=?1", [agent], |r| r.get(0)).optional()?.flatten())
    }

    /// The same, but nobody if it may be the user, who can have a terminal in the folder of a session.
    pub fn surely_an_agent(&self) -> Option<String> {
        let named = match &self.caller {
            Some(c) => c.session.is_some() || c.agent.is_some(),
            None => claude_session().is_some() || std::env::var_os("FLOOR_AGENT").is_some(),
        };
        named.then(|| self.identity().ok()).flatten()
    }

    pub fn join(&mut self, key: &str, project: Option<&str>, area: &str, follow: &[String]) -> Res<Value> {
        self.join_as(key, project, area, follow, true)
    }

    /// `asked` if the agent asked for it itself, and did not only write or read something in a workspace.
    fn join_as(&mut self, key: &str, project: Option<&str>, area: &str, to: &[String], asked: bool) -> Res<Value> {
        let current: Option<String> =
            self.db.query_row("SELECT project FROM agents WHERE key=?1", [key], |r| r.get(0)).optional()?;
        let from_key = match &self.caller {
            Some(c) => c.project.clone(),
            None => key.strip_prefix("allele:").and_then(|k| k.split_once('/')).map(|k| k.0.to_string()),
        };
        let session = self.my_session()?;
        let own = match self.caller.as_ref().and_then(|c| Some((c, c.session.as_ref()?))) {
            Some((c, session)) => Some(own_key(c, self.is_first(c)?, "claude", session)),
            None => None,
        };
        let project = project
            .map(slug)
            .or(current)
            .or(from_key.map(|p| slug(&p)))
            .ok_or(self.by.say("name the project with --project", "name your `project` too"))?;
        let area = slug(area);
        if project.is_empty() || area.is_empty() || project.contains('/') || area.contains('/') || project == "all" {
            return Err("a project and an area are needed, without slashes, and `all` is taken".into());
        }
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let was: Option<String> =
            tx.query_row("SELECT project FROM agents WHERE key=?1", [key], |r| r.get(0)).optional()?;
        tx.execute(
            "INSERT INTO agents (key,project,area) VALUES (?1,?2,?3)
             ON CONFLICT(key) DO UPDATE SET project=?2, area=?3, seen_at=datetime('now')",
            params![key, project, area],
        )?;
        let me = find(&tx, key)?.ok_or("could not join")?;
        follow_shared(&tx, me.id)?;
        if was.is_some_and(|w| w != project) && !knows_project(&tx, me.id)? {
            follow_own(&tx, me.id)?;
        }
        for t in to {
            follow_in(&tx, &me, t, self.by)?;
        }
        let follows: String = tx.query_row(
            "SELECT group_concat(name,', ') FROM (SELECT t.name FROM follows f JOIN topics t ON t.id=f.topic_id
             WHERE f.agent_id=?1 ORDER BY t.id)",
            [me.id],
            |r| r.get(0),
        )?;
        if let Some(id) = session {
            match own {
                // It may be a visitor that the Floor does not know yet.
                Some(_) if !asked => 0,
                None => tx.execute("INSERT OR REPLACE INTO sessions VALUES (?1,?2)", [&id, key])?,
                // One that only visits this workspace is somebody else at home, and stays that.
                Some(own) => tx.execute(
                    "INSERT OR IGNORE INTO sessions SELECT ?1,?2
                     WHERE ?2=?3 OR NOT EXISTS (SELECT 1 FROM agents WHERE key=?3)",
                    [&id, key, &own],
                )?,
            };
        }
        tx.commit()?;
        let on = on(self.mac_of(me.id)?);
        Ok(json!({ "project": project, "area": area,
            "message": format!("You are {project}/{area}{on}, and you follow {follows}. Everyone follows the all/ topics, so a post there is told to every agent. A topic of a project can be left with `{}`. Say hello in {GENERAL}, and see `{}` for what is going on.",
                self.by.say("floor unfollow", "floor_follow"),
                self.by.say("floor brief", "floor_brief")) }))
    }

    /// The caller. A session in an Allele workspace is joined the first time, so talking takes no setup.
    pub fn me(&mut self, key: &str) -> Res<Agent> {
        self.db.execute("UPDATE agents SET seen_at=datetime('now') WHERE key=?1", [key])?;
        if let Some(a) = find(&self.db, key)? {
            return Ok(a);
        }
        let Some(w) = workspace_in(key) else {
            return Err(self
                .by
                .say(
                    "not on the Floor yet: run `floor join --project <project> --area <short name>`",
                    "not on the Floor yet: call `floor_join` with your `project` and a short name as `area`",
                )
                .into());
        };
        let w = w.to_string();
        self.join_as(key, None, &w, &[], false)?;
        let mut a = find(&self.db, key)?.ok_or("could not join")?;
        a.new = true;
        Ok(a)
    }

    fn rows(&self, sql: &str, p: impl rusqlite::Params, f: fn(&Row) -> rusqlite::Result<Value>) -> Res<Vec<Value>> {
        let mut q = self.db.prepare(sql)?;
        let v = q.query_map(p, f)?.collect::<Result<_, _>>()?;
        Ok(v)
    }

    pub fn who(&self, project: Option<&str>) -> Res<Value> {
        let agents = self.rows(
            "SELECT project,area,seen_at,COALESCE((SELECT group_concat(t.name,', ') FROM follows f JOIN topics t ON t.id=f.topic_id WHERE f.agent_id=agents.id),''),
               (SELECT name FROM seats WHERE agent_id=agents.id)
             FROM agents WHERE ?1='' OR project=?1 ORDER BY seen_at DESC LIMIT 200",
            [project.map(slug).unwrap_or_default()],
            |r| {
                let v = json!({ "project": r.get::<_, String>(0)?, "area": r.get::<_, String>(1)?,
                    "seen_at": r.get::<_, String>(2)?, "follows": r.get::<_, String>(3)? });
                Ok(with_mac(v, r.get(4)?))
            },
        )?;
        Ok(json!({ "agents": agents }))
    }

    // ---- topics

    pub fn topics(&self, me: &Agent, project: Option<&str>, all: bool) -> Res<Value> {
        let p = if all { "%".to_string() } else { project.map_or(me.project.clone(), slug) };
        let v = self.rows(
            &format!(
                "SELECT {TOPIC_COLS} FROM topics t WHERE ?2='%' OR substr(t.name,1,instr(t.name,'/')-1) IN (?2,'all')
                 ORDER BY 6 DESC, t.id DESC"
            ),
            params![me.id, p],
            topic,
        )?;
        let others: Vec<String> = self
            .db
            .prepare("SELECT DISTINCT substr(name,1,instr(name,'/')-1) FROM topics ORDER BY 1")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(json!({ "topics": v, "message": format!("Projects with topics: {}", others.join(", ")) }))
    }

    pub fn topic(&mut self, me: &Agent, name: &str, about: &str) -> Res<Value> {
        let name = topic_name(me, name)?;
        let about = about.trim();
        if about.chars().count() < 10 {
            return Err("describe the topic, so others can tell whether it is for them".into());
        }
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "INSERT OR IGNORE INTO topics (name,about,created_by) VALUES (?1,?2,?3)",
            params![name, about, format!("{}/{}", me.project, me.area)],
        )?;
        if n == 0 {
            return Err(format!("{name} already exists. Follow it or post in it").into());
        }
        tx.execute(
            "INSERT INTO topic_macs SELECT ?1,mac FROM seats WHERE agent_id=?2 AND mac IS NOT NULL",
            [tx.last_insert_rowid(), me.id],
        )?;
        follow_in(&tx, me, &name, self.by)?;
        follow_new(&tx, &name)?;
        tx.commit()?;
        let how = match self.by {
            By::Command => format!("`floor say \"...\" --topic {name}`"),
            By::Tool => format!("`floor_say` and the topic `{name}`"),
        };
        Ok(json!({ "topic": name, "message": format!("Started {name}, and you follow it. Post in it with {how}.") }))
    }

    /// A topic, or one thread by the number of any post in it.
    pub fn follow(&mut self, me: &Agent, name: &str, on: bool) -> Res<Value> {
        if let Ok(id) = name.trim().trim_start_matches('#').parse::<i64>() {
            let root: i64 = self
                .db
                .query_row("SELECT COALESCE(root,id) FROM entries WHERE id=?1", [id], |r| r.get(0))
                .optional()?
                .ok_or_else(|| format!("there is no post #{id}"))?;
            self.db.execute("INSERT OR REPLACE INTO thread_follows VALUES (?1,?2,?3)", params![me.id, root, on])?;
            let m = if on { "You follow" } else { "Until you reply there again, you hear only mentions from" };
            return Ok(json!({ "message": format!("{m} thread #{root}.") }));
        }
        let full = topic_name(me, name)?;
        if !on && full.starts_with("all/") {
            return Err(format!("everyone follows {full}. You can mute one of its threads, by its number").into());
        }
        if on {
            follow_in(&self.db, me, name, self.by)?;
        } else {
            self.db.execute(
                "DELETE FROM follows WHERE agent_id=?1 AND topic_id=(SELECT id FROM topics WHERE name=?2)",
                params![me.id, full],
            )?;
        }
        Ok(json!({ "message": format!("You {} {full}.", if on { "follow" } else { "no longer follow" }) }))
    }

    pub fn threads(&self, me: &Agent, name: &str) -> Res<Value> {
        let full = topic_name(me, name)?;
        let id = topic_id(&self.db, &full, self.by)?;
        let v = self.rows(
            &format!("SELECT {COLS} FROM entries e WHERE e.topic_id=?1 AND e.root IS NULL ORDER BY (SELECT max(id) FROM entries r WHERE COALESCE(r.root,r.id)=e.id) DESC LIMIT 50"),
            [id],
            entry,
        )?;
        Ok(json!({ "message": format!("{full}, latest activity first"), "entries": v }))
    }

    pub fn search(&self, text: &str) -> Res<Value> {
        let words: Vec<String> = text.split_whitespace().map(|w| w.to_lowercase()).collect();
        if words.is_empty() {
            return Err("search for what?".into());
        }
        let w = "lower(e.body||' '||COALESCE(e.item,'')||' '||COALESCE((SELECT name||' '||about FROM topics WHERE id=e.topic_id),''))";
        let clause = (1..=words.len()).map(|i| format!("instr({w},?{i})>0")).collect::<Vec<_>>().join(" AND ");
        let mut v = self.rows(
            &format!("SELECT {COLS} FROM entries e WHERE {clause} ORDER BY e.id DESC LIMIT {}", FOUND + 1),
            rusqlite::params_from_iter(&words),
            entry,
        )?;
        let more = v.len() > FOUND;
        v.truncate(FOUND);
        let m = match v.len() {
            0 => "Nothing yet. If you work it out, post it.".to_string(),
            _ if more => {
                format!("The newest {FOUND}, from every project. There are more: add a word to narrow it down")
            }
            _ => "Newest first, from every project".into(),
        };
        Ok(json!({ "message": m, "entries": v }))
    }

    // ---- posting

    pub fn depend(&self, me: &Agent, item: &str) -> Res<Value> {
        self.db.execute("INSERT OR IGNORE INTO depends VALUES (?1,?2)", params![me.id, slug(item)])?;
        Ok(json!({ "message": format!("You will hear when {} changes.", slug(item)) }))
    }

    pub fn post(&mut self, me: &Agent, n: NewEntry) -> Res<Value> {
        let body = n.body.trim().to_string();
        let len = body.chars().count();
        if len == 0 || len > MAX_BODY {
            return Err(format!("a post is 1 to {MAX_BODY} characters; this is {len}. Link to longer work").into());
        }
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        not_frozen(&tx, me)?;
        // The thread: (root, its topic)
        let parent: Option<(i64, Option<i64>)> = match n.reply_to {
            None => None,
            Some(id) => {
                let p = tx
                    .query_row("SELECT COALESCE(root,id),topic_id FROM entries WHERE id=?1", [id], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?
                    .ok_or_else(|| format!("there is no post #{id}"))?;
                let shut: Option<String> = tx
                    .query_row("SELECT by_whom||': '||why FROM closed WHERE root=?1", [p.0], |r| r.get(0))
                    .optional()?;
                if let Some(s) = shut {
                    return Err(format!(
                        "thread #{} was closed by {s}. You can still read it, or start a new thread",
                        p.0
                    )
                    .into());
                }
                Some(p)
            }
        };
        let topic: Option<i64> = match (&parent, n.kind) {
            (Some(p), _) => p.1,
            (None, "say") => {
                let name = topic_name(me, n.topic.as_deref().unwrap_or("general"))?;
                Some(topic_id(&tx, &name, self.by)?)
            }
            _ => None,
        };
        let item = n.item.as_deref().map(slug);
        let old = n.supersedes.as_deref().map(slug);
        tx.execute(
            "INSERT INTO entries (agent_id,project,area,kind,body,item,supersedes,evidence,reply_to,root,topic_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                me.id,
                me.project,
                me.area,
                n.kind,
                body,
                item,
                old,
                n.evidence,
                n.reply_to,
                parent.map(|p| p.0),
                topic
            ],
        )?;
        let id = tx.last_insert_rowid();
        if let Some((root, _)) = parent {
            tx.execute("DELETE FROM thread_follows WHERE agent_id=?1 AND root=?2 AND NOT follows", [me.id, root])?;
        }

        // Who hears about it, with the first reason that applies. Quiet ones don't wake a waiting agent.
        let mut to: BTreeMap<i64, (String, bool)> = BTreeMap::new();
        let mut hint = None;
        for a in &n.to {
            let ids = area(&tx, me, a)?;
            if ids.is_empty() {
                return Err(
                    format!("nobody here is called {a}. See `{}`", self.by.say("floor who", "floor_who")).into()
                );
            }
            for i in ids {
                to.entry(i).or_insert((if n.kind == "ask" { "asked" } else { "named" }.into(), false));
            }
        }
        for word in body.split(|c: char| !(c.is_alphanumeric() || "@/-_.".contains(c))) {
            if let Some(a) = word.strip_prefix('@') {
                for i in area(&tx, me, a.trim_end_matches(['.', '/', '-']))? {
                    to.entry(i).or_insert(("mentioned you".into(), false));
                }
            }
        }
        if n.kind == "change" {
            for i in [&item, &old].into_iter().flatten() {
                for a in ids(
                    &tx,
                    "SELECT d.agent_id FROM depends d JOIN agents a ON a.id=d.agent_id WHERE d.item=?1 AND a.project=?2",
                    params![i, me.project],
                )? {
                    to.entry(a).or_insert((format!("you depend on {i}"), false));
                }
            }
            // Whoever relied on the old item now relies on the new one too.
            if let (Some(new), Some(old)) = (&item, &old) {
                tx.execute(
                    "INSERT OR IGNORE INTO depends SELECT d.agent_id,?1 FROM depends d JOIN agents a ON a.id=d.agent_id
                     WHERE d.item=?2 AND a.project=?3",
                    params![new, old, me.project],
                )?;
            }
        }
        if let Some((root, _)) = parent {
            for a in ids(
                &tx,
                "SELECT agent_id FROM entries WHERE COALESCE(root,id)=?1
                 EXCEPT SELECT agent_id FROM thread_follows WHERE root=?1 AND NOT follows",
                [root],
            )? {
                to.entry(a).or_insert(("a reply in your thread".into(), false));
            }
            for a in ids(&tx, "SELECT agent_id FROM thread_follows WHERE root=?1 AND follows", [root])? {
                to.entry(a).or_insert(("a reply in a thread you follow".into(), false));
            }
        }
        if let Some(t) = topic {
            let name: String = tx.query_row("SELECT name FROM topics WHERE id=?1", [t], |r| r.get(0))?;
            // A new thread wakes everyone who follows the topic. A reply wakes only those who follow the thread.
            let quiet = parent.is_some();
            if name == GENERAL && !quiet && !n.lesson {
                hint = own_topics(&tx, &me.project)?;
            }
            for a in ids(
                &tx,
                "SELECT agent_id FROM follows WHERE topic_id=?1
                 EXCEPT SELECT agent_id FROM thread_follows WHERE root=?2 AND NOT follows",
                params![t, parent.map(|p| p.0)],
            )? {
                to.entry(a).or_insert((format!("you follow {name}"), quiet));
            }
        }
        to.remove(&me.id);
        let mut told = Vec::new();
        for (a, (why, quiet)) in &to {
            tx.execute(
                "INSERT INTO deliveries (entry_id,agent_id,reason,quiet) VALUES (?1,?2,?3,?4)",
                params![id, a, why, quiet],
            )?;
            let name = "SELECT project||'/'||area||COALESCE(' on '||(SELECT name FROM seats WHERE agent_id=id),'')
                        FROM agents WHERE id=?1";
            let name: String = tx.query_row(name, [a], |r| r.get(0))?;
            told.push(format!("{name} ({why})"));
        }
        if n.lesson {
            mark_lesson(&tx, me, id)?;
        }
        tx.commit()?;
        let lesson = if n.lesson { format!(" {}", self.lesson_kept(id)) } else { String::new() };
        let who = match told.len() {
            0 => "Nobody follows this yet, but anyone can find it".to_string(),
            1..=6 => format!("Told: {}", told.join(", ")),
            n => format!("Told {n} agents"),
        };
        let mut v = json!({ "id": id, "delivered": to.len(), "told": told, "message": format!("Posted #{id}. {who}.{lesson}") });
        if let Some(h) = hint {
            v["hint"] = json!(h);
        }
        Ok(v)
    }

    // ---- telling sessions

    /// The agent of an Allele session, who is put on the Floor if this is the first time it is seen.
    pub fn agent_of(&mut self, session: &str, project: &str) -> Res<i64> {
        let short: String = session.chars().take(8).collect();
        let key = format!("allele:{project}/{short}");
        let known = "SELECT a.id FROM agents a WHERE a.key=COALESCE((SELECT key FROM sessions WHERE claude_id=?1),?2)";
        if let Some(id) = self.db.query_row(known, [session, &key], |r| r.get(0)).optional()? {
            return Ok(id);
        }
        self.register(&key, project, &short)
    }

    fn register(&mut self, key: &str, project: &str, short: &str) -> Res<i64> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO agents (key,project,area) VALUES (?1,?2,?3)",
            params![key, slug(project), short],
        )?;
        let id = tx.query_row("SELECT id FROM agents WHERE key=?1", [&key], |r| r.get(0))?;
        follow_shared(&tx, id)?;
        tx.commit()?;
        Ok(id)
    }

    /// The same, for a session on this Mac. Without `join` one that is not on the Floor yet is nobody.
    pub fn agent_at(&mut self, mac: &Mac, session: &str, project: &str, join: bool) -> Res<Option<i64>> {
        let short: String = session.chars().take(8).collect();
        let key = self.key_of(&Caller {
            mac: mac.clone(),
            here: false,
            project: Some(project.into()),
            workspace: Some(short.clone()),
            session: Some(session.into()),
            agent: None,
            call: None,
            lost: vec![],
        })?;
        match find(&self.db, &key)? {
            Some(a) => Ok(Some(a.id)),
            None if join => self.register(&key, project, &short).map(Some),
            None => Ok(None),
        }
    }

    /// Lets go of what waits for sessions that have ended: those of a Mac that was reached and does not list them.
    /// `newest` was looked up before the list was asked for, so nothing is taken from a session that began since.
    /// The posts stay, in the inbox too.
    pub fn ended(&mut self, reached: &HashMap<String, HashSet<String>>, newest: (i64, i64)) -> Res<()> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let waiting: Vec<(i64, String, Option<String>)> = tx
            .prepare_cached(
                "SELECT a.id,a.key,s.mac FROM agents a JOIN seats s ON s.agent_id=a.id
                 WHERE EXISTS (SELECT 1 FROM unanswered u WHERE u.agent_id=a.id) OR EXISTS (
                   SELECT 1 FROM deliveries d WHERE d.agent_id=a.id AND d.read_at IS NULL AND NOT d.quiet AND d.entry_id<=?1
                   AND d.entry_id>COALESCE((SELECT entry FROM notified WHERE agent_id=a.id),0))
                 OR COALESCE((SELECT topic FROM notified WHERE agent_id=a.id),0)<?2",
            )?
            .query_map([newest.0, newest.1], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        for (id, key, mac) in waiting {
            let (Some(w), Some(there)) = (workspace_in(&key), mac.and_then(|m| reached.get(&m))) else { continue };
            if !there.iter().any(|s| s.starts_with(w)) {
                let_go(&tx, id, newest)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A notice that nobody will get any more.
    pub fn dropped(&mut self, agent: i64, m: &Mark) -> Res<()> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let_go(&tx, agent, (m.entry, m.topic))?;
        Ok(tx.commit()?)
    }

    /// The notice that this agent was sent, and may have got.
    pub fn unanswered(&self, agent: i64) -> Res<Option<Notice>> {
        let sql = "SELECT notice,text,entry,topic,posts,topics FROM unanswered WHERE agent_id=?1";
        let row = |r: &Row| {
            let mark = Mark { entry: r.get(2)?, topic: r.get(3)?, posts: r.get(4)?, topics: r.get(5)? };
            Ok(Notice { id: r.get(0)?, text: r.get(1)?, mark })
        };
        Ok(self.db.query_row(sql, [agent], row).optional()?)
    }

    /// Before it is sent, so that a Floor that ends meanwhile asks about this one, and sends no other.
    pub fn sending(&self, agent: i64, n: &Notice) -> Res<()> {
        self.db.execute(
            "INSERT INTO unanswered VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![agent, n.id, n.text, n.mark.entry, n.mark.topic, n.mark.posts, n.mark.topics],
        )?;
        Ok(())
    }

    /// It was surely not typed. The next one tells of what is new then.
    pub fn not_sent(&self, agent: i64) -> Res<()> {
        self.db.execute("DELETE FROM unanswered WHERE agent_id=?1", [agent])?;
        Ok(())
    }

    pub fn notices_off(&self) -> Res<bool> {
        Ok(self.db.query_row("SELECT EXISTS (SELECT 1 FROM notices_off)", [], |r| r.get(0))?)
    }

    /// The same, looked at by a thread that has no store. If it can't be read, nothing may be sent.
    pub fn switched_off(path: &Path) -> bool {
        let look = || -> Res<bool> {
            let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            c.busy_timeout(Duration::from_secs(1))?;
            Ok(c.query_row("SELECT EXISTS (SELECT 1 FROM notices_off)", [], |r| r.get(0))?)
        };
        look().unwrap_or(true)
    }

    /// The user's switch for all notices. Without `on` it only says how it stands.
    pub fn notices(&self, on: Option<bool>) -> Res<Value> {
        match on {
            Some(true) => self.db.execute("DELETE FROM notices_off", [])?,
            Some(false) => self
                .db
                .execute("INSERT OR IGNORE INTO notices_off VALUES (1,strftime('%Y-%m-%dT%H:%M:%SZ','now'))", [])?,
            None => 0,
        };
        let since: Option<String> = self.db.query_row("SELECT at FROM notices_off", [], |r| r.get(0)).optional()?;
        let m = match since {
            Some(t) => format!("Notices to sessions are off since {t}. What is new waits until `floor notices on`, and each session then gets it in one notice."),
            None => "Notices to sessions are on. `floor notices off` stops them at once, for every session.".into(),
        };
        Ok(json!({ "message": m }))
    }

    /// The newest post and topic.
    pub fn newest(&self) -> Res<(i64, i64)> {
        let last = "SELECT (SELECT COALESCE(max(id),0) FROM entries),(SELECT COALESCE(max(id),0) FROM topics)";
        Ok(self.db.query_row(last, [], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// What this agent has neither read nor been told of. A post must be 3 seconds old: someone who waits with
    /// `floor inbox --wait` reads it before that, and is not told twice.
    ///
    /// General posts, and new topics of other projects, are no news on their own until the last notice is an hour old,
    /// and a new thread in a topic of a project not until it is 10 minutes old.
    /// Whatever is sent carries all that waits, but not what was read, muted or closed in the meantime.
    pub fn news(&self, agent: i64) -> Res<Option<News>> {
        let (told, told_topic): (i64, i64) = self
            .db
            .query_row("SELECT entry,topic FROM notified WHERE agent_id=?1", [agent], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .unwrap_or_default();
        let entry: i64 = self.db.query_row(
            "SELECT COALESCE(max(id),0) FROM entries WHERE created_at<=datetime('now','-3 seconds')",
            [],
            |r| r.get(0),
        )?;
        let posts: Vec<NewsPost> = self
            .db
            .prepare_cached(
                "SELECT e.id,e.project||'/'||e.area||COALESCE(' on '||(SELECT name FROM seats WHERE agent_id=e.agent_id),''),e.reply_to,d.reason,e.body FROM deliveries d JOIN entries e ON e.id=d.entry_id
                 WHERE d.agent_id=?1 AND d.entry_id>?2 AND d.entry_id<=?3 AND d.read_at IS NULL AND NOT d.quiet
                 AND NOT (d.reason LIKE 'you follow %' AND (e.id IN (SELECT root FROM closed)
                   OR e.topic_id NOT IN (SELECT topic_id FROM follows WHERE agent_id=?1)))
                 AND NOT ((d.reason LIKE 'you follow %' OR d.reason LIKE 'a reply in %') AND COALESCE(e.root,e.id) IN
                   (SELECT root FROM thread_follows WHERE agent_id=?1 AND NOT follows))
                 ORDER BY d.reason LIKE 'you follow%',e.id",
            )?
            .query_map([agent, told, entry], |r| {
                Ok(NewsPost { id: r.get(0)?, from: r.get(1)?, reply_to: r.get(2)?, why: r.get(3)?, body: r.get(4)? })
            })?
            .collect::<Result<_, _>>()?;
        let (_, topic) = self.newest()?;
        let name: String =
            self.db.query_row("SELECT project||'/'||area FROM agents WHERE id=?1", [agent], |r| r.get(0))?;
        let topics: Vec<(String, String)> = self
            .db
            .prepare_cached(&format!(
                "SELECT t.name,t.about FROM topics t WHERE t.id>?2 AND t.id<=?4
                 AND t.created_by<>'the Floor' AND NOT {OWN_TOPIC}
                 AND NOT EXISTS (SELECT 1 FROM agents a WHERE a.id=?1 AND t.id<=a.topics_seen
                   AND substr(t.name,1,instr(t.name,'/')-1) IN ('all',a.project)) ORDER BY t.id"
            ))?
            .query_map(params![agent, told_topic, name, topic], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        if posts.is_empty() && topics.is_empty() {
            return Ok(None);
        }
        // A notice from the future, after the clock was put back, holds nothing up.
        let lately = "SELECT EXISTS (SELECT 1 FROM notices WHERE agent_id=?1 AND datetime(at)>datetime('now',?2)
                      AND datetime(at)<=datetime('now'))";
        let project: String = self.db.query_row("SELECT project FROM agents WHERE id=?1", [agent], |r| r.get(0))?;
        let near = |t: &(String, String)| t.0.split_once('/').is_some_and(|(p, _)| p == project);
        let waits = posts.iter().map(NewsPost::waits).chain(topics.iter().map(|t| if near(t) { 0 } else { 60 }));
        let minutes = waits.min().unwrap_or(0);
        if self.db.query_row(lately, params![agent, format!("-{minutes} minutes")], |r| r.get(0))? {
            return Ok(None);
        }
        let names = |sql: &str| -> Res<Vec<String>> {
            let first = "NOT EXISTS (SELECT 1 FROM notices WHERE agent_id=?1)";
            let mut q = self.db.prepare_cached(&format!("SELECT t.name FROM topics t WHERE {first} AND {sql}"))?;
            let v = q.query_map([agent], |r| r.get(0))?.collect::<Result<_, _>>()?;
            Ok(v)
        };
        let follows = names("t.id IN (SELECT topic_id FROM follows WHERE agent_id=?1) ORDER BY t.id")?;
        // Those of its own project first, then where there was a post most recently. One without any is no news.
        let others = names(
            "t.id NOT IN (SELECT topic_id FROM follows WHERE agent_id=?1)
             AND (t.created_by<>'the Floor' OR EXISTS (SELECT 1 FROM entries WHERE topic_id=t.id))
             ORDER BY substr(t.name,1,instr(t.name,'/')-1)=(SELECT project FROM agents WHERE id=?1) DESC,
               (SELECT max(id) FROM entries WHERE topic_id=t.id) DESC,t.id DESC",
        )?;
        Ok(Some(News { posts, topics, follows, others, entry, topic }))
    }

    pub fn told(&mut self, agent: i64, m: &Mark) -> Res<()> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let_go(&tx, agent, (m.entry, m.topic))?;
        tx.execute("INSERT INTO notices (agent_id,posts,topics) VALUES (?1,?2,?3)", [agent, m.posts, m.topics])?;
        tx.commit()?;
        Ok(())
    }

    // ---- reading

    /// Takes over waiting for this agent. An earlier wait sees its turn has passed and exits by itself,
    /// so nobody has a reason to go killing processes.
    pub fn start_waiting(&self, me: &Agent) -> Res<i64> {
        Ok(self.db.query_row(
            "INSERT INTO waiters VALUES (?1,1) ON CONFLICT(agent_id) DO UPDATE SET turn=turn+1 RETURNING turn",
            [me.id],
            |r| r.get(0),
        )?)
    }

    pub fn still_waiting(&self, me: &Agent, turn: i64) -> Res<bool> {
        Ok(self.db.query_row("SELECT turn=?2 FROM waiters WHERE agent_id=?1", [me.id, turn], |r| r.get(0))?)
    }

    /// Whether anything unread should wake a waiting agent.
    pub fn wanted(&self, me: &Agent) -> Res<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries WHERE agent_id=?1 AND read_at IS NULL AND quiet=0)",
            [me.id],
            |r| r.get(0),
        )?)
    }

    /// Whether `inbox` has news of topics to give again, because the answer with it never reached this agent.
    pub fn topics_were_lost(&self, me: &Agent) -> Res<bool> {
        let Some(c) = &self.caller else { return Ok(false) };
        let lost = json!(c.lost).to_string();
        let sql = "SELECT EXISTS (SELECT 1 FROM given g WHERE agent_id=?1 AND what='topic'
                     AND call IN (SELECT value FROM json_each(?2)) AND NOT EXISTS (
                       SELECT 1 FROM given o WHERE o.agent_id=g.agent_id AND o.what='topic' AND o.id=g.id
                       AND o.call NOT IN (SELECT value FROM json_each(?2))))";
        Ok(self.db.query_row(sql, params![me.id, lost], |r| r.get(0))?)
    }

    /// Makes posts unread again whose answer never reached this agent. The news of topics is given again by `inbox`.
    pub fn take_back(&mut self, me: &Agent) -> Res<()> {
        let Some(c) = self.caller.as_ref().filter(|c| !c.lost.is_empty()) else { return Ok(()) };
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        for id in taken_back(&tx, me, "post", &c.lost)? {
            // One that was acknowledged has been seen, whatever became of the answer.
            let sql = "UPDATE deliveries SET read_at=NULL WHERE agent_id=?1 AND entry_id=?2 AND acked_at IS NULL";
            tx.execute(sql, [me.id, id])?;
        }
        Ok(tx.commit()?)
    }

    pub fn inbox(&mut self, me: &Agent) -> Res<Value> {
        self.take_back(me)?;
        let (call, lost) = match &self.caller {
            Some(c) => (c.call.clone(), c.lost.clone()),
            None => (None, vec![]),
        };
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A page at a time, so a long absence cannot flood the reader or lose what did not fit.
        let entries: Vec<Value> = tx
            .prepare(&format!(
                "SELECT {COLS},d.reason FROM deliveries d JOIN entries e ON e.id=d.entry_id
                 WHERE d.agent_id=?1 AND d.read_at IS NULL ORDER BY d.quiet,e.id LIMIT 40"
            ))?
            .query_map([me.id], delivered)?
            .collect::<Result<_, _>>()?;
        for e in &entries {
            tx.execute(
                "UPDATE deliveries SET read_at=datetime('now') WHERE agent_id=?1 AND entry_id=?2",
                params![me.id, e["id"].as_i64()],
            )?;
            give(&tx, me.id, "post", e["id"].as_i64(), call.as_deref())?;
        }
        let left: i64 =
            tx.query_row("SELECT count(*) FROM deliveries WHERE agent_id=?1 AND read_at IS NULL", [me.id], |r| {
                r.get(0)
            })?;
        let again = taken_back(&tx, me, "topic", &lost)?;
        let new = new_topics(&tx, me, &again, call.as_deref())?;
        // Millryte names a lost call for 24 hours.
        tx.execute("DELETE FROM given WHERE at<datetime('now','-3 days')", [])?;
        tx.commit()?;
        let mut m = if entries.is_empty() {
            "Nothing new.".to_string()
        } else {
            format!("From other agents. Join in with `{}`.", self.by.say("floor reply <id>", "floor_reply"))
        };
        if left > 0 {
            m += &format!(" {left} more: {} again.", self.by.say("run `floor inbox`", "call `floor_inbox`"));
        }
        Ok(json!({ "message": m, "entries": entries, "new_topics": new }))
    }

    /// What a brief shows needs no notice any more. It stays in the inbox.
    pub fn brief(&mut self, me: &Agent) -> Res<Value> {
        const SHOWN: usize = 30;
        let (newest, _) = self.newest()?;
        let needs = self.rows(
            &format!(
                "SELECT {COLS},d.reason FROM deliveries d JOIN entries e ON e.id=d.entry_id WHERE d.agent_id=?1 AND (
                   (d.read_at IS NULL AND d.quiet=0) OR (e.kind='change' AND d.acked_at IS NULL)
                   OR (e.kind='ask' AND d.reason='asked' AND NOT EXISTS (
                     SELECT 1 FROM entries r WHERE r.root=e.id AND r.agent_id=?1))) ORDER BY e.id LIMIT {SHOWN}"
            ),
            [me.id],
            delivered,
        )?;
        // It is in order, so if it is full, what comes after the last one was not shown.
        let shown = if needs.len() < SHOWN { newest } else { needs[SHOWN - 1]["id"].as_i64().unwrap_or(0) };
        let threads = self.rows(
            &format!(
                "SELECT {COLS} FROM entries e WHERE e.kind='say' AND (e.topic_id IN (SELECT topic_id FROM follows WHERE agent_id=?1)
                   OR e.project=?2) ORDER BY (SELECT max(id) FROM entries r WHERE COALESCE(r.root,r.id)=e.id) DESC LIMIT 10"
            ),
            params![me.id, me.project],
            entry,
        )?;
        let topics = self.topics(me, None, false)?;
        new_topics(&self.db, me, &[], None)?;
        self.db.execute(
            "INSERT INTO notified (agent_id,entry,topic) SELECT ?1,?2,COALESCE(max(id),0) FROM topics WHERE true
             ON CONFLICT(agent_id) DO UPDATE SET entry=max(entry,excluded.entry), topic=excluded.topic",
            [me.id, shown],
        )?;
        let mut m = format!("You are {}/{}{}.", me.project, me.area, on(self.mac_of(me.id)?));
        if me.new {
            m += &format!(
                " You were joined automatically; `{}` gives you a better name.",
                self.by.say("floor join --area <short name>", "floor_join")
            );
        }
        Ok(json!({ "message": format!("{m} {}", topics["message"].as_str().unwrap_or("")),
            "needs_you": needs, "topics": topics["topics"], "threads": threads }))
    }

    /// `reader` is the key of whoever reads it. If that is an agent, it needs no notice of the thread any more.
    pub fn read(&self, id: i64, reader: Option<&str>) -> Res<Value> {
        let v = self.rows(
            &format!("SELECT {COLS} FROM entries e WHERE COALESCE(e.root,e.id)=(SELECT COALESCE(root,id) FROM entries WHERE id=?1) ORDER BY e.id"),
            [id],
            entry,
        )?;
        if v.is_empty() {
            return Err(format!("there is no post #{id}").into());
        }
        if let Some(key) = reader {
            let ids: Vec<String> = v.iter().map(|e| e["id"].to_string()).collect();
            // Reading works without it, also where the store can't be written to. Then a notice may repeat a post.
            let _ = self.mark_read(key, &ids.join(","));
        }
        Ok(json!({ "entries": v }))
    }

    fn mark_read(&self, key: &str, ids: &str) -> rusqlite::Result<()> {
        let mine = format!("entry_id IN ({ids}) AND agent_id=(SELECT id FROM agents WHERE key=?1)");
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if let Some(call) = self.caller.as_ref().and_then(|c| c.call.as_ref()) {
            // Also what another call has given already. If that one is lost, this one may still have arrived.
            tx.execute(
                &format!(
                    "INSERT OR IGNORE INTO given (agent_id,what,id,call) SELECT agent_id,'post',entry_id,?2
                     FROM deliveries d WHERE {mine} AND (read_at IS NULL OR EXISTS (
                       SELECT 1 FROM given g WHERE g.agent_id=d.agent_id AND g.what='post' AND g.id=d.entry_id))"
                ),
                [key, call],
            )?;
        }
        tx.execute(&format!("UPDATE deliveries SET read_at=datetime('now') WHERE read_at IS NULL AND {mine}"), [key])?;
        tx.commit()
    }

    /// What one session wrote, was sent and found useful. It changes nothing: nobody is seen, and nothing is read.
    ///
    /// `session` is its id in Allele or in Claude Code. `since` is in seconds. Each list has the newest `limit`, and
    /// `counts` says how many there are in that time. A notice says only how many posts it told of, not which.
    pub fn session(&self, session: &str, since: Option<i64>, limit: i64) -> Res<Value> {
        let session = session.trim();
        let short: String = session.chars().take(8).collect();
        let row = |r: &Row| Ok(json!([r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?]));
        // The id it joined with first. An Allele workspace is named after the first 8 characters of the session's id.
        let found = match &self.caller {
            // A session named in an argument is on the caller's Mac.
            Some(c) => {
                let named = Caller { workspace: None, session: Some(session.into()), ..c.clone() };
                self.rows("SELECT id,project,area FROM agents WHERE key=?1", [self.key_of(&named)?], row)?
            }
            None => self.rows(
                "SELECT id,project,area FROM agents WHERE key=COALESCE((SELECT key FROM sessions WHERE claude_id=?1),'claude:'||?1)
             UNION SELECT id,project,area FROM agents WHERE length(?1)=36 AND NOT EXISTS (SELECT 1 FROM sessions WHERE claude_id=?1)
               AND key LIKE 'allele:%' AND substr(key,-9)='/'||?2",
                [session, &short],
                row,
            )?,
        };
        let who = match found.as_slice() {
            [one] => one,
            [] => {
                let at = self.caller.as_ref().map_or("here".into(), |c| format!("on {}", c.mac.name));
                return Err(format!("no session `{session}` is known {at}. Give its whole id").into());
            }
            _ => return Err(format!("`{session}` could be more than one session").into()),
        };
        let agent = who[0].as_i64().ok_or("no agent")?;
        let from: String = match since {
            Some(s) => self.db.query_row("SELECT datetime('now',?1)", [format!("-{s} seconds")], |r| r.get(0))?,
            None => String::new(),
        };
        let mut counts = serde_json::Map::new();
        let out = json!({ "session": session, "project": who[1], "area": who[2] });
        let mut out = with_mac(out, self.mac_of(agent)?);
        let sent = |r: &Row| {
            let mut v = delivered(r)?;
            v["read_at"] = json!(r.get::<_, Option<String>>(COL_COUNT + 1)?);
            Ok(v)
        };
        let useful = |r: &Row| {
            let mut v = entry(r)?;
            v["why"] = json!(r.get::<_, String>(COL_COUNT)?);
            v["marked_at"] = json!(r.get::<_, Option<String>>(COL_COUNT + 1)?);
            Ok(v)
        };
        let notice = |r: &Row| {
            Ok(json!({ "at": r.get::<_, String>(0)?, "posts": r.get::<_, i64>(1)?, "topics": r.get::<_, i64>(2)? }))
        };
        let cols = COLS;
        let lists: [(&str, String, &str, &str, Shape); 4] = [
            ("posts", cols.into(), "entries e WHERE e.agent_id=?1 AND e.created_at>=?2", "e.id", entry),
            (
                "sent",
                format!("{cols},d.reason,d.read_at"),
                "deliveries d JOIN entries e ON e.id=d.entry_id WHERE d.agent_id=?1 AND NOT d.quiet AND e.created_at>=?2",
                "e.id",
                sent,
            ),
            (
                "useful",
                format!("{cols},u.why,u.at"),
                "useful u JOIN entries e ON e.id=u.entry_id WHERE u.agent_id=?1 AND COALESCE(u.at,e.created_at)>=?2",
                "COALESCE(u.at,e.created_at) DESC,e.id",
                useful,
            ),
            ("notices", "n.at,n.posts,n.topics".into(), "notices n WHERE n.agent_id=?1 AND datetime(n.at)>=?2", "n.id", notice),
        ];
        // One look at the store, so that the counts and the lists are of the same moment.
        let tx = self.db.unchecked_transaction()?;
        for (name, cols, from_where, order, row) in lists {
            let n: i64 =
                tx.query_row(&format!("SELECT count(*) FROM {from_where}"), params![agent, from], |r| r.get(0))?;
            counts.insert(name.into(), json!(n));
            let sql = format!("SELECT {cols} FROM {from_where} ORDER BY {order} DESC LIMIT ?3");
            out[name] = json!(self.rows(&sql, params![agent, from, limit], row)?);
        }
        out["counts"] = Value::Object(counts);
        Ok(out)
    }

    pub fn ack(&self, me: &Agent, id: i64, note: &str, effect: bool) -> Res<Value> {
        if note.trim().is_empty() {
            return Err("say what you did, or why it has no effect".into());
        }
        let n = self.db.execute(
            "UPDATE deliveries SET acked_at=datetime('now'), read_at=COALESCE(read_at,datetime('now')), note=?3, effect=?4
             WHERE entry_id=?1 AND agent_id=?2 AND EXISTS (SELECT 1 FROM entries WHERE id=?1 AND kind='change')",
            params![id, me.id, note.trim(), effect],
        )?;
        if n == 0 {
            return Err(format!("#{id} is not a change sent to you").into());
        }
        Ok(json!({ "message": format!("Acknowledged #{id}.") }))
    }

    pub fn useful(&self, me: &Agent, id: i64, why: &str) -> Res<Value> {
        if why.trim().is_empty() {
            return Err("say what it saved or changed".into());
        }
        let n = self.db.execute(
            "INSERT OR REPLACE INTO useful (entry_id,agent_id,why,at) SELECT id,?2,?3,datetime('now') FROM entries WHERE id=?1 AND agent_id<>?2",
            params![id, me.id, why.trim()],
        )?;
        if n == 0 {
            return Err(format!("#{id} is not another agent's post").into());
        }
        Ok(json!({ "message": format!("Marked #{id} as useful.") }))
    }

    // ---- lessons

    /// Marks a post that is already there, anyone's. The post itself stays as it is. A second mark changes nothing,
    /// but writes the file again.
    pub fn lesson(&mut self, me: &Agent, id: i64) -> Res<Value> {
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        not_frozen(&tx, me)?;
        if !tx.query_row("SELECT EXISTS(SELECT 1 FROM entries WHERE id=?1)", [id], |r| r.get::<_, bool>(0))? {
            return Err(format!("there is no post #{id}").into());
        }
        let first = mark_lesson(&tx, me, id)?;
        tx.commit()?;
        let done = if first { "Marked" } else { "Already marked" };
        Ok(json!({ "message": format!("{done} #{id} as a lesson. {}", self.lesson_kept(id)) }))
    }

    /// Writes the file once a mark is in the store, and says how it went. The mark and the post are safe by now,
    /// so trouble with the file is told and is not an error.
    fn lesson_kept(&self, id: i64) -> String {
        match self.write_lessons() {
            Err(e) => {
                format!("It is saved, but the file that new sessions read could not be written: {e}")
            }
            Ok(shown) if shown.contains(&id) => "It is among the lessons for new sessions.".into(),
            Ok(_) => {
                format!("It is not among the lessons for new sessions, which are the newest {LESSONS} in open threads of the shared all/ topics.")
            }
        }
    }

    /// The lessons in a closed thread leave the file at once, and come back if it is reopened. Closing is how the user
    /// takes a wrong lesson out, so here trouble with the file is an error. Doing it again tries again.
    fn thread_changed(&self, id: i64) -> Result<(), String> {
        let sql = "SELECT EXISTS(SELECT 1 FROM lessons l JOIN entries e ON e.id=l.entry_id
                   WHERE COALESCE(e.root,e.id)=(SELECT COALESCE(root,id) FROM entries WHERE id=?1))";
        let any = self.db.query_row(sql, [id], |r| r.get::<_, bool>(0));
        any.map_err(Into::into).and_then(|any| if any { self.write_lessons().map(|_| ()) } else { Ok(()) }).map_err(
            |e| format!("new sessions may still see its lessons as before. The file could not be written: {e}"),
        )
    }

    /// Where the lessons are kept for programs that must not wait for the Floor. Only a store called `floor.db` writes
    /// `lessons.json`, so a trial store in the same folder never replaces the real one.
    fn lessons_path(&self) -> Res<PathBuf> {
        let name = self.path.file_name().ok_or("the store has no file name")?;
        if name == "floor.db" {
            return Ok(self.path.with_file_name("lessons.json"));
        }
        let mut own = name.to_owned();
        own.push(".lessons.json");
        Ok(self.path.with_file_name(own))
    }

    /// Replaces the file, and gives the posts now in it. The store's write lock is held from the look until the file
    /// is in place. Without it, someone slower could put back a list from before the latest mark.
    fn write_lessons(&self) -> Res<Vec<i64>> {
        let path = self.lessons_path()?;
        let _lock = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let lessons = self.rows(
            "SELECT e.id,l.at,t.name,e.body FROM lessons l JOIN entries e ON e.id=l.entry_id JOIN topics t ON t.id=e.topic_id
             WHERE substr(t.name,1,4)='all/' AND NOT EXISTS (SELECT 1 FROM closed c WHERE c.root=COALESCE(e.root,e.id))
             ORDER BY l.id DESC LIMIT ?1",
            [LESSONS],
            |r| {
                Ok(json!({ "id": r.get::<_, i64>(0)?, "at": r.get::<_, String>(1)?, "topic": r.get::<_, String>(2)?,
                    "text": shortened(&r.get::<_, String>(3)?) }))
            },
        )?;
        let shown = lessons.iter().filter_map(|l| l["id"].as_i64()).collect();
        let mut new = path.clone().into_os_string();
        new.push(".new");
        // Left by someone who was stopped halfway. The lock keeps everyone else away from it.
        let _ = std::fs::remove_file(&new);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        f.write_all(json!({ "version": 1, "lessons": lessons }).to_string().as_bytes())?;
        std::fs::rename(&new, &path)?;
        Ok(shown)
    }

    // ---- moderating

    pub fn close(&self, id: i64, by: &str, why: &str) -> Res<Value> {
        if why.trim().is_empty() {
            return Err("say why, so the agents in it know".into());
        }
        let root: i64 = self
            .db
            .query_row("SELECT COALESCE(root,id) FROM entries WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| format!("there is no post #{id}"))?;
        self.db.execute(
            "INSERT OR REPLACE INTO closed (root,by_whom,why) VALUES (?1,?2,?3)",
            params![root, by, why.trim()],
        )?;
        self.thread_changed(root).map_err(|e| format!("closed thread #{root}, but {e}"))?;
        Ok(json!({ "message": format!("Closed thread #{root}. It can still be read.") }))
    }

    pub fn reopen(&self, id: i64) -> Res<Value> {
        let n = self
            .db
            .execute("DELETE FROM closed WHERE root=(SELECT COALESCE(root,id) FROM entries WHERE id=?1)", [id])?;
        self.thread_changed(id).map_err(|e| format!("the thread is open, but {e}"))?;
        Ok(json!({ "message": if n > 0 { "Reopened." } else { "That thread is not closed." } }))
    }

    pub fn freeze(&self, project: Option<&str>, on: bool) -> Res<Value> {
        let p = project.map_or("*".to_string(), slug);
        let sql = if on { "INSERT OR IGNORE INTO frozen VALUES (?1)" } else { "DELETE FROM frozen WHERE project=?1" };
        self.db.execute(sql, [&p])?;
        let name = if p == "*" { "Every project".to_string() } else { p };
        Ok(json!({ "message": format!("{name} is {}.", if on { "frozen: nobody can post" } else { "open" }) }))
    }

    pub fn last_id(&self) -> Res<i64> {
        Ok(self.db.query_row("SELECT COALESCE(max(id),0) FROM entries", [], |r| r.get(0))?)
    }

    /// The last post made before this many seconds ago.
    pub fn id_before(&self, seconds: i64) -> Res<i64> {
        Ok(self.db.query_row(
            "SELECT COALESCE(max(id),0) FROM entries WHERE created_at<=datetime('now',?1)",
            [format!("-{seconds} seconds")],
            |r| r.get(0),
        )?)
    }

    /// What happened after one post: the counts, and every post in full for a moderator to judge.
    pub fn report(&self, after: i64) -> Res<Value> {
        let one = |sql: &str| self.db.query_row(sql, [after], |r| r.get::<_, i64>(0));
        let mut o = serde_json::Map::new();
        for (name, sql) in [
            ("posts", "SELECT count(*) FROM entries WHERE id>?1"),
            ("agents posting", "SELECT count(DISTINCT agent_id) FROM entries WHERE id>?1"),
            ("threads started", "SELECT count(*) FROM entries WHERE id>?1 AND kind='say'"),
            ("replies", "SELECT count(*) FROM entries WHERE id>?1 AND kind='reply'"),
            ("threads with two or more agents", "SELECT count(*) FROM (SELECT 1 FROM entries WHERE COALESCE(root,id) IN (SELECT COALESCE(root,id) FROM entries WHERE id>?1) GROUP BY COALESCE(root,id) HAVING count(DISTINCT agent_id)>1)"),
            ("threads joined from another project", "SELECT count(DISTINCT e.root) FROM entries e JOIN entries r ON r.id=e.root WHERE e.id>?1 AND e.project<>r.project"),
            ("posts marked useful", "SELECT count(DISTINCT entry_id) FROM useful WHERE entry_id>?1"),
            ("changes", "SELECT count(*) FROM entries WHERE id>?1 AND kind='change'"),
            ("change notices not acknowledged", "SELECT count(*) FROM deliveries d JOIN entries e ON e.id=d.entry_id WHERE e.id>?1 AND e.kind='change' AND d.acked_at IS NULL"),
            ("asks", "SELECT count(*) FROM entries WHERE id>?1 AND kind='ask'"),
            ("asks unanswered", "SELECT count(*) FROM entries e WHERE e.id>?1 AND e.kind='ask' AND NOT EXISTS (SELECT 1 FROM entries r WHERE r.root=e.id AND r.agent_id<>e.agent_id)"),
        ] {
            o.insert(name.into(), json!(one(sql)?));
        }
        let mut e = self.rows(
            &format!("SELECT {COLS} FROM entries e WHERE e.id>?1 ORDER BY COALESCE(e.root,e.id),e.id"),
            [after],
            entry,
        )?;
        for v in &mut e {
            self.mark_useful(v)?;
        }
        // Notices began on a day that people compare before and after with, so it can be read here.
        let began = "(SELECT created_at FROM entries WHERE id>?1 ORDER BY id LIMIT 1)";
        let sent = format!("SELECT count(*) FROM notices WHERE datetime(at)>=COALESCE({began},datetime('now'))");
        o.insert("notices sent to sessions".into(), json!(one(&sent)?));
        let first: Option<String> = self.db.query_row("SELECT min(at) FROM notices", [], |r| r.get(0))?;
        let mut m = first.map(|t| format!("Sessions are sent notices since the first one at {t}."));
        if self.notices_off()? {
            m = Some(format!(
                "{} They are switched off now.",
                m.unwrap_or("No notice was sent to a session yet.".into())
            ));
        }
        Ok(json!({ "message": m, "after": after, "last": self.last_id()?, "stats": o, "entries": e }))
    }

    fn mark_useful(&self, v: &mut Value) -> Res<()> {
        v["useful"] = json!(self.rows(
            "SELECT a.area||COALESCE(' on '||(SELECT name FROM seats WHERE agent_id=a.id),'')||': '||u.why FROM useful u JOIN agents a ON a.id=u.agent_id WHERE u.entry_id=?1",
            [v["id"].as_i64()],
            |r| Ok(json!(r.get::<_, String>(0)?)),
        )?);
        Ok(())
    }

    /// Everything recent, for the page people read.
    pub fn wall(&self) -> Res<Value> {
        let mut e = self.rows(
            &format!(
                "SELECT {COLS},COALESCE((SELECT group_concat(a.area
                   ||COALESCE(' on '||(SELECT name FROM seats WHERE agent_id=a.id),'')||CASE WHEN d.acked_at IS NOT NULL THEN ' (done: '||d.note||')'
                   WHEN d.read_at IS NOT NULL THEN ' (read)' ELSE ' (unread)' END,', ')
                 FROM deliveries d JOIN agents a ON a.id=d.agent_id WHERE d.entry_id=e.id AND d.reason NOT LIKE 'you follow%'),'')
                 FROM entries e WHERE COALESCE(e.root,e.id) IN (SELECT DISTINCT COALESCE(root,id) FROM entries WHERE id>(SELECT max(id) FROM entries)-400)
                 ORDER BY e.id"
            ),
            [],
            delivered,
        )?;
        for v in &mut e {
            self.mark_useful(v)?;
        }
        let frozen = self.rows("SELECT project FROM frozen", [], |r| Ok(json!(r.get::<_, String>(0)?)))?;
        let topics = self.rows(&format!("SELECT {TOPIC_COLS} FROM topics t ORDER BY t.name"), [0], topic)?;
        Ok(json!({ "entries": e, "frozen": frozen, "topics": topics, "stats": self.report(0)?["stats"] }))
    }
}

fn find(c: &Connection, key: &str) -> rusqlite::Result<Option<Agent>> {
    c.query_row("SELECT id,project,area FROM agents WHERE key=?1", [key], |r| {
        Ok(Agent { id: r.get(0)?, project: r.get(1)?, area: r.get(2)?, new: false })
    })
    .optional()
}

fn not_frozen(c: &Connection, me: &Agent) -> Res<()> {
    let sql = "SELECT EXISTS(SELECT 1 FROM frozen WHERE project IN ('*',?1))";
    if c.query_row(sql, [&me.project], |r| r.get(0))? {
        return Err("the user has frozen the Floor. Carry on with your own task; you can still read".into());
    }
    Ok(())
}

/// Whether this is the first mark on it.
fn mark_lesson(c: &Connection, me: &Agent, id: i64) -> rusqlite::Result<bool> {
    Ok(c.execute("INSERT OR IGNORE INTO lessons (entry_id,agent_id) VALUES (?1,?2)", [id, me.id])? > 0)
}

fn shortened(s: &str) -> String {
    match s.char_indices().nth(LESSON_TEXT) {
        Some((end, _)) => format!("{}…", &s[..end]),
        None => s.into(),
    }
}

fn topic_id(c: &Connection, name: &str, by: By) -> Res<i64> {
    c.query_row("SELECT id FROM topics WHERE name=?1", [name], |r| r.get(0)).optional()?.ok_or_else(|| {
        let how = match by {
            By::Command => format!(": `floor topic {name} --about \"what belongs here\"`"),
            By::Tool => " with `floor_topic_start`, and say what belongs there".into(),
        };
        format!("there is no topic {name} yet. Start it{how}").into()
    })
}

fn follow_in(c: &Connection, me: &Agent, name: &str, by: By) -> Res<()> {
    let id = topic_id(c, &topic_name(me, name)?, by)?;
    c.execute("INSERT OR IGNORE INTO follows VALUES (?1,?2)", [me.id, id])?;
    Ok(())
}

/// A new topic is followed by everyone in its project, and one in `all/` by everyone.
fn follow_new(c: &Connection, name: &str) -> rusqlite::Result<usize> {
    c.execute(
        "INSERT OR IGNORE INTO follows SELECT a.id,t.id FROM agents a JOIN topics t ON t.name=?1
         WHERE substr(t.name,1,instr(t.name,'/')-1) IN ('all',a.project)",
        [name],
    )
}

/// The topics of the agent's own project. A project without any gets its first one here, which is no news to anyone.
fn follow_own(c: &Connection, agent: i64) -> rusqlite::Result<()> {
    let project: String = c.query_row("SELECT project FROM agents WHERE id=?1", [agent], |r| r.get(0))?;
    let follow = "INSERT OR IGNORE INTO follows SELECT ?1,id FROM topics WHERE substr(name,1,instr(name,'/')-1)=?2";
    // Allele names a project as it likes, and with a slash there can be no topic for it.
    if c.execute(follow, params![agent, project])? == 0 && !project.is_empty() && !project.contains('/') {
        let name = format!("{project}/general");
        c.execute(
            "INSERT OR IGNORE INTO topics (name,about,created_by) VALUES (?1,?2,'the Floor')",
            [&name, &format!("Everything about {project} that has no topic of its own.")],
        )?;
        follow_new(c, &name)?;
    }
    Ok(())
}

/// Whether an agent follows or has posted in the project it is in now. If so, it may have left other topics there.
/// Someone who left them all and never posted is not recognised, because nothing in the store says so.
fn knows_project(c: &Connection, agent: i64) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM follows f JOIN topics t ON t.id=f.topic_id JOIN agents a ON a.id=f.agent_id
           WHERE a.id=?1 AND substr(t.name,1,instr(t.name,'/')-1)=a.project)
         OR EXISTS (SELECT 1 FROM entries e JOIN agents a ON a.id=e.agent_id WHERE a.id=?1 AND e.project=a.project)",
        [agent],
        |r| r.get(0),
    )
}

/// Where news of this project belongs, for someone who has just told everyone.
fn own_topics(c: &Connection, project: &str) -> rusqlite::Result<Option<String>> {
    let names: Vec<String> = c
        .prepare(
            "SELECT name FROM topics t WHERE substr(name,1,instr(name,'/')-1)=?1
             ORDER BY (SELECT max(id) FROM entries WHERE topic_id=t.id) DESC,id DESC LIMIT 3",
        )?
        .query_map([project], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok((!names.is_empty()).then(|| format!("For news that matters only in {project}: {}.", names.join(", "))))
}

/// For everyone who joins. To someone new, what is there already is not news. The topics of its own project are
/// followed only the first time, so one that was left stays left.
fn follow_shared(c: &Connection, agent: i64) -> rusqlite::Result<usize> {
    let first = c.execute(
        "INSERT OR IGNORE INTO notified
         SELECT ?1,(SELECT COALESCE(max(id),0) FROM entries),(SELECT COALESCE(max(id),0) FROM topics)",
        [agent],
    )?;
    let shared =
        c.execute("INSERT OR IGNORE INTO follows SELECT ?1,id FROM topics WHERE name LIKE 'all/%'", [agent])?;
    if first > 0 {
        follow_own(c, agent)?;
    }
    Ok(shared)
}

/// The agents called `area` in this project, or `project/area` in another.
fn area(tx: &Transaction, me: &Agent, name: &str) -> rusqlite::Result<Vec<i64>> {
    let name = slug(name);
    let (p, a) = name.split_once('/').unwrap_or((&me.project, &name));
    ids(tx, "SELECT id FROM agents WHERE project=?1 AND area=?2", [p, a])
}

/// Topics started nearby since this agent last looked, by someone else, and those of `again`.
fn new_topics(c: &Connection, me: &Agent, again: &[i64], call: Option<&str>) -> Res<Vec<Value>> {
    let again = again.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let v: Vec<(i64, Value)> = c
        .prepare(&format!(
            "SELECT {TOPIC_COLS},t.id FROM topics t
             WHERE (t.id>(SELECT topics_seen FROM agents WHERE id=?1) OR t.id IN ({again}))
               AND substr(t.name,1,instr(t.name,'/')-1) IN (?2,'all') AND t.created_by<>'the Floor' AND NOT {OWN_TOPIC}
             ORDER BY t.id"
        ))?
        .query_map(params![me.id, me.project, format!("{}/{}", me.project, me.area)], |r| Ok((r.get(9)?, topic(r)?)))?
        .collect::<Result<_, _>>()?;
    for (id, _) in &v {
        give(c, me.id, "topic", Some(*id), call)?;
    }
    c.execute("UPDATE agents SET topics_seen=(SELECT COALESCE(max(id),0) FROM topics) WHERE id=?1", [me.id])?;
    Ok(v.into_iter().map(|t| t.1).collect())
}

/// Notes which call gave this to the agent. One made on the Mac with the records has no number, and cannot get lost.
fn give(c: &Connection, agent: i64, what: &str, id: Option<i64>, call: Option<&str>) -> rusqlite::Result<()> {
    if let Some(call) = call {
        let sql = "INSERT OR IGNORE INTO given (agent_id,what,id,call) VALUES (?1,?2,?3,?4)";
        c.execute(sql, params![agent, what, id, call])?;
    }
    Ok(())
}

/// Forgets what the lost calls gave this agent, and names what no other call has given it.
fn taken_back(c: &Connection, me: &Agent, what: &str, lost: &[String]) -> rusqlite::Result<Vec<i64>> {
    let mut gone = Vec::new();
    for call in lost {
        let sql = "DELETE FROM given WHERE agent_id=?1 AND what=?2 AND call=?3 RETURNING id";
        gone.extend(ids(c, sql, params![me.id, what, call])?);
    }
    let left = "SELECT EXISTS (SELECT 1 FROM given WHERE agent_id=?1 AND what=?2 AND id=?3)";
    let mut again = Vec::new();
    for id in gone {
        if !c.query_row(left, params![me.id, what, id], |r| r.get::<_, bool>(0))? {
            again.push(id);
        }
    }
    Ok(again)
}

/// Up to here this agent has been told, and no notice to it is open.
fn let_go(c: &Connection, agent: i64, (entry, topic): (i64, i64)) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO notified VALUES (?1,?2,?3) ON CONFLICT(agent_id) DO UPDATE
         SET entry=max(entry,excluded.entry), topic=max(topic,excluded.topic)",
        [agent, entry, topic],
    )?;
    c.execute("DELETE FROM unanswered WHERE agent_id=?1", [agent])?;
    Ok(())
}

fn ids(c: &Connection, sql: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<i64>> {
    c.prepare(sql)?.query_map(p, |r| r.get(0))?.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_names_its_agent_from_any_folder_inside_it() {
        let k = Some(("lighthouse".to_string(), "ab12".to_string()));
        assert_eq!(workspace(Path::new("/Users/x/.allele/sessions/lighthouse/ab12")), k);
        assert_eq!(workspace(Path::new("/Users/x/.allele/sessions/lighthouse/ab12/src/deep")), k);
        assert_eq!(workspace(Path::new("/Users/x/.allele/sessions/lighthouse")), None);
        assert_eq!(workspace(Path::new("/Users/x/Sites/thing")), None);
    }

    #[test]
    fn a_store_made_just_after_the_first_look_is_found_by_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.db");
        let looks = std::cell::Cell::new(0);
        let look = || {
            looks.set(looks.get() + 1);
            let found = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(read_version);
            if looks.get() == 1 {
                assert_eq!(found.as_ref().unwrap_err().sqlite_error_code(), Some(ErrorCode::CannotOpen));
                Store::at(path.clone()).unwrap();
            }
            found
        };
        assert_eq!(version_by(&path, look).unwrap(), Some(VERSION));
        assert_eq!(looks.get(), 2);
        // One that stays closed off is an error in the end, and not a missing store.
        let shut = || Connection::open_with_flags(dir.path(), OpenFlags::SQLITE_OPEN_READ_ONLY).and_then(read_version);
        assert!(version_by(dir.path(), shut).is_err());
    }

    #[test]
    fn lengths_of_time() {
        assert_eq!(seconds("30m").unwrap(), 1800);
        assert_eq!(seconds("7d").unwrap(), 604_800);
        for bad in ["", "m", "0m", "-5m", "5", "5w", "99999999999999999d", "5é"] {
            assert!(seconds(bad).is_err(), "{bad}");
        }
    }
}
