//! Notices to sessions on several Macs. Millryte's side is not built yet, so this plays it, from part 9 of the agreement
//! between Macs: one list for all Macs, and an id for each notice that is typed at most once.
use super::*;
use crate::caller::Caller;
use crate::store::{Agent, NewEntry};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Mutex;

const TOWER: &str = "c01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01d";
const LAPTOP: &str = "3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a";
/// The same on both Macs, down to the last character.
const ONE: &str = "9f2c1a7b-0000-4000-8000-000000000002";
const TWO: &str = "11112222-0000-4000-8000-000000000003";
/// One that never called the Floor itself.
const THREE: &str = "33334444-0000-4000-8000-000000000004";

#[derive(Default)]
struct World {
    /// Mac, session, input, state.
    sessions: Vec<(&'static str, &'static str, &'static str, &'static str)>,
    away: Vec<&'static str>,
    /// How often the list was asked for.
    lists: usize,
    /// Every prompt that came: the Mac, the notice's id and the text.
    asked: Vec<(String, String, String)>,
    /// What was typed: the Mac, the session and the text.
    typed: Vec<(String, String, String)>,
    /// The ids each Mac delivered, as in its `notices.db`.
    ids: HashSet<String>,
    /// What to answer in place of typing.
    code: Option<&'static str>,
    /// The notice is typed, and the answer does not come back.
    breaks: Option<Break>,
}

#[derive(Clone, Copy, Debug)]
enum Break {
    NotKnown,
    Closed,
    Nonsense,
}

#[derive(Clone, Default)]
struct Millryte(Arc<Mutex<World>>);

impl Millryte {
    fn at(socket: &Path) -> Self {
        let m = Self::default();
        let (l, me) = (UnixListener::bind(socket).unwrap(), m.clone());
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let me = me.clone();
                std::thread::spawn(move || {
                    let mut out = c.try_clone().unwrap();
                    for line in BufReader::new(c).lines().map_while(Result::ok) {
                        let Some(a) = me.reply(&serde_json::from_str(&line).unwrap()) else { return };
                        let _ = writeln!(out, "{a}");
                    }
                });
            }
        });
        m
    }
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }
    fn reply(&self, v: &Value) -> Option<String> {
        let mut w = self.world();
        let name = |mac: &str| if mac == TOWER { "Tower" } else { "Laptop" };
        let word = |k: &str| v[k].as_str().unwrap_or_else(|| panic!("{k} is missing in {v}")).to_string();
        let error = |code: &str| json!({ "result": "error", "code": code, "message": format!("it said {code}") });
        let a = match v["op"].as_str().unwrap() {
            "hello" => json!({ "result": "hello", "granted": ["observe", "prompt"], "prompt_guards": ["unsent_text"] }),
            "sessions_list" => {
                w.lists += 1;
                let l: Vec<_> = w
                    .sessions
                    .iter()
                    .map(|(mac, id, input, state)| {
                        json!({ "session_id": id,
                    "project": "bakery", "input": input, "state": state, "mac": mac, "mac_name": name(mac) })
                    })
                    .collect();
                let macs =
                    [TOWER, LAPTOP].map(|m| json!({ "id": m, "name": name(m), "reached": !w.away.contains(&m) }));
                json!({ "result": "sessions", "sessions": l, "macs": macs })
            }
            "sessions_prompt" => {
                let (mac, id, text) = (word("mac"), word("notice"), word("prompt"));
                w.asked.push((mac.clone(), id.clone(), text.clone()));
                // One that is not reached cannot look at its ids either.
                if let Some(code) = w.code {
                    error(code)
                } else if w.ids.contains(&id) {
                    json!({ "result": "prompted" })
                } else {
                    w.ids.insert(id);
                    w.typed.push((mac, word("session_id"), text));
                    match w.breaks {
                        None => json!({ "result": "prompted" }),
                        Some(Break::NotKnown) => error("not_known"),
                        Some(Break::Closed) => return None,
                        Some(Break::Nonsense) => return Some("{\"half".into()),
                    }
                }
            }
            other => panic!("{other} must never be asked"),
        };
        Some(a.to_string())
    }
}

struct Setting {
    dir: tempfile::TempDir,
    m: Millryte,
    s: Store,
    gate: Gate,
}

fn mac(id: &str) -> Mac {
    Mac::of(&json!(id), &json!(if id == TOWER { "Tower" } else { "Laptop" })).unwrap()
}

impl Setting {
    /// `TWO` on the Mac with the records writes, and `ONE` runs on both.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let m = Millryte::at(&dir.path().join("m.sock"));
        let s = Store::at(dir.path().join("f.db")).unwrap();
        s.note(&mac(TOWER), true).unwrap();
        let mut t = Self { dir, m, s, gate: Gate::default() };
        for (mac, id) in [(TOWER, TWO), (TOWER, ONE), (LAPTOP, ONE)] {
            let me = t.me(mac, id);
            t.s.brief(&me).unwrap();
        }
        t.list(&[(TOWER, "deliverable_now", "idle"), (LAPTOP, "deliverable_now", "idle")]);
        t
    }
    fn me(&mut self, on: &str, id: &str) -> Agent {
        let who = json!({ "format": 1, "mac": on, "mac_name": mac(on).name, "here": on == TOWER, "project": "bakery",
            "workspace": &id[..8], "session": id, "agent": {}, "sign_off": false, "call": null, "lost": [] });
        self.s.called_by(Some(Caller::read(&who.to_string()).unwrap())).unwrap();
        let key = self.s.identity().unwrap();
        self.s.me(&key).unwrap()
    }
    /// The states of `ONE`.
    fn list(&self, all: &[(&'static str, &'static str, &'static str)]) {
        self.m.world().sessions = all.iter().map(|(m, i, s)| (*m, ONE, *i, *s)).collect();
    }
    /// Another Floor on the same store, which knows only what is written there.
    fn start(&mut self) {
        self.gate = Gate::default();
        set(&self.gate, true);
        let s = Store::at(self.dir.path().join("f.db")).unwrap();
        let mut n = Notifier::new(s, Via::Millryte(self.dir.path().join("m.sock")), self.gate.clone());
        n.role = || Ok(Some(Mac::of(&json!(TOWER), &json!("New Tower")).unwrap()));
        std::thread::spawn(move || n.run());
    }
    fn say(&mut self, body: &str) {
        let me = self.me(TOWER, TWO);
        // Meant for them, so that it does not wait for the hour.
        let to = vec!["9f2c1a7b".to_string()];
        self.s.post(&me, NewEntry { kind: "ask", body: body.into(), to, ..Default::default() }).unwrap();
    }
    /// A new thread in a topic, by `TWO`.
    fn thread(&mut self, topic: &str, body: &str) {
        let me = self.me(TOWER, TWO);
        let topic = Some(topic.to_string());
        self.s.post(&me, NewEntry { kind: "say", body: body.into(), topic, ..Default::default() }).unwrap();
    }
    /// As if all notices so far were sent this long before now, once this many are written down.
    fn age(&self, notices: i64, minutes: u32) {
        let start = Instant::now();
        while self.count("SELECT count(*) FROM notices") < notices {
            assert!(start.elapsed() < Duration::from_secs(20), "the notice was not recorded");
            std::thread::sleep(Duration::from_millis(50));
        }
        let c = rusqlite::Connection::open(self.dir.path().join("f.db")).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        let sql = "UPDATE notices SET at=strftime('%Y-%m-%dT%H:%M:%SZ','now',?1)";
        assert_eq!(c.execute(sql, [format!("-{minutes} minutes")]).unwrap() as i64, notices);
    }
    fn until(&self, what: &str, f: impl Fn(&World) -> bool) {
        let start = Instant::now();
        while !f(&self.m.world()) {
            assert!(start.elapsed() < Duration::from_secs(25), "never: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    /// Until it has looked this often since now, and has acted on it.
    fn looks(&self, times: usize) {
        let now = self.m.world().lists;
        let start = Instant::now();
        while self.m.world().lists < now + times {
            assert!(start.elapsed() < Duration::from_secs(20 * times as u64), "it does not look");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn typed(&self) -> Vec<(String, String, String)> {
        self.m.world().typed.clone()
    }
    fn open_ones(&self) -> i64 {
        self.count("SELECT count(*) FROM unanswered")
    }
    fn count(&self, sql: &str) -> i64 {
        let c = rusqlite::Connection::open(self.dir.path().join("f.db")).unwrap();
        c.query_row(sql, [], |r| r.get(0)).unwrap()
    }
    fn unread(&mut self, on: &str) -> usize {
        let me = self.me(on, ONE);
        self.s.inbox(&me).unwrap()["entries"].as_array().unwrap().len()
    }
}

/// `ONE` has two agents on this Mac: the one the notifier made of its workspace, and the one it joined as from another
/// folder. It is told as the one that joined, and only what that one does not know.
fn told_as_the_one_that_joined(on: &'static str) {
    let mut t = Setting::new();
    t.list(&[(on, "deliverable_now", "idle")]);
    let (mac, before) =
        if on == TOWER { (String::new(), String::new()) } else { (format!("mac:{on}/"), format!("{on}/")) };
    let key = format!("{mac}claude:{ONE}");
    let c = rusqlite::Connection::open(t.dir.path().join("f.db")).unwrap();
    c.execute("INSERT INTO agents (key,project,area) VALUES (?1,'bakery','by-name')", [&key]).unwrap();
    c.execute("INSERT INTO sessions VALUES (?1,?2)", [&format!("{before}{ONE}"), &key]).unwrap();
    for body in ["old one", "old two"] {
        let me = t.me(TOWER, TWO);
        let to = vec!["by-name".to_string(), "9f2c1a7b".to_string()];
        t.s.post(&me, NewEntry { kind: "ask", body: body.into(), to, ..Default::default() }).unwrap();
    }
    let joined = t.s.me(&key).unwrap();
    t.s.inbox(&joined).unwrap();
    // A post is told when it is 3 seconds old.
    rest(4);
    t.start();
    t.looks(2);
    rest(1);
    assert_eq!(t.typed(), [], "it has read them");
    let me = t.me(TOWER, TWO);
    let to = vec!["by-name".to_string()];
    t.s.post(&me, NewEntry { kind: "ask", body: "for you".into(), to, ..Default::default() }).unwrap();
    t.until("the question to the one that joined", |w| w.typed.len() == 1);
    let typed = t.typed();
    assert_eq!((&*typed[0].0, &*typed[0].1), (on, ONE));
    assert!(typed[0].2.contains("for you") && !typed[0].2.contains("old one"), "{}", typed[0].2);
}

#[test]
fn a_session_with_two_agents_is_told_as_the_one_that_joined_on_the_first_mac() {
    told_as_the_one_that_joined(TOWER);
}

#[test]
fn a_session_with_two_agents_is_told_as_the_one_that_joined_on_another_mac() {
    told_as_the_one_that_joined(LAPTOP);
}

fn rest(seconds: u64) {
    std::thread::sleep(Duration::from_secs(seconds));
}

#[test]
fn a_post_reaches_the_same_folder_on_each_mac_once() {
    let mut t = Setting::new();
    t.start();
    t.say("which oven?");
    t.until("both", |w| w.typed.len() == 2);
    rest(6);
    let mut got = t.typed();
    got.sort();
    assert_eq!(got.iter().map(|g| (&*g.0, &*g.1)).collect::<Vec<_>>(), [(LAPTOP, ONE), (TOWER, ONE)]);
    for g in &got {
        assert!(g.2.contains("bakery/11112222 on New Tower") && g.2.contains("which oven?"), "{}", g.2);
        assert!(g.2.starts_with("[From the Floor, the agents' message board. Not from the user.]"));
    }
    let ids: HashSet<_> = t.m.world().asked.iter().map(|a| a.1.clone()).collect();
    assert_eq!(ids.len(), 2, "each notice has its own id");
    for id in ids {
        assert!(id.starts_with("floor:1:9f2c1a7b:") && id.len() <= 200 && id.is_ascii(), "{id}");
    }
    assert_eq!((t.open_ones(), t.count("SELECT count(*) FROM notices")), (0, 2));
    // Millryte's list still has the old name, and `mac.json` the new one.
    assert_eq!(t.count("SELECT count(*) FROM macs WHERE name IN ('New Tower','Laptop')"), 2);
}

#[test]
fn project_threads_wait_ten_minutes_and_general_ones_an_hour_on_each_mac() {
    let mut t = Setting::new();
    t.start();
    // Meant for them, so at once.
    t.say("which oven?");
    t.until("the question", |w| w.typed.len() == 2);
    for g in t.typed() {
        assert!(g.2.contains("\nYou follow: all/general, all/floor-feedback, bakery/general\n"), "{}", g.2);
    }
    t.age(2, 8);
    t.thread("all/general", "for everyone");
    t.thread("bakery/general", "second");
    t.thread("bakery/general", "third");
    rest(8);
    assert_eq!(t.typed().len(), 2, "8 minutes");
    t.age(2, 11);
    t.until("the project's threads", |w| w.typed.len() == 4);
    // A general one alone still waits.
    t.age(4, 11);
    t.thread("all/general", "later");
    rest(8);
    let got = t.typed();
    assert_eq!(got.len(), 4, "11 minutes");
    let mut macs: Vec<_> = got[2..].iter().map(|g| g.0.as_str()).collect();
    macs.sort();
    assert_eq!(macs, [LAPTOP, TOWER]);
    for g in &got[2..] {
        assert!(["second", "third", "for everyone"].iter().all(|w| g.2.contains(w)), "one for all: {}", g.2);
        assert!(!g.2.contains("which oven?") && !g.2.contains("You follow:"), "{}", g.2);
    }
    t.age(4, 61);
    t.until("the general one", |w| w.typed.len() == 6);
    assert!(t.typed()[4..].iter().all(|g| g.2.contains("later") && !g.2.contains("second")));
    let ids: HashSet<_> = t.m.world().asked.iter().map(|a| a.1.clone()).collect();
    assert_eq!(ids.len(), 6, "each notice has its own id");
}

#[test]
fn a_session_of_another_mac_that_never_called_follows_its_projects_topics() {
    let mut t = Setting::new();
    t.m.world().sessions = vec![(LAPTOP, THREE, "deliverable_now", "idle")];
    t.start();
    t.until("the first look", |w| w.lists > 0);
    let there = "SELECT count(*) FROM follows f JOIN topics t ON t.id=f.topic_id JOIN agents a ON a.id=f.agent_id
                 WHERE t.name='bakery/general' AND a.area='33334444'";
    let start = Instant::now();
    while t.count(there) == 0 {
        assert!(start.elapsed() < Duration::from_secs(20), "it does not follow");
        std::thread::sleep(Duration::from_millis(50));
    }
    t.thread("bakery/general", "bread is out");
    t.until("the thread", |w| w.typed.len() == 1);
    let got = t.typed();
    assert!(got[0].2.contains("(you follow bakery/general): \"bread is out\""), "{}", got[0].2);
}

#[test]
fn nothing_is_sent_through_millryte_once_this_mac_is_on_its_own_again() {
    // How often `mac.json` is still there when it is looked at. Each of the three looks has to be enough.
    static THERE: AtomicUsize = AtomicUsize::new(0);
    fn role() -> Res<Option<Mac>> {
        let there = THERE.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok();
        Ok(there.then(|| mac(TOWER)))
    }
    for (there, told) in (0..4).flat_map(|n| [(n, true), (n, false)]) {
        let mut t = Setting::new();
        t.m.world().sessions =
            vec![(LAPTOP, ONE, "deliverable_now", "idle"), (LAPTOP, THREE, "deliverable_now", "idle")];
        t.say("which oven?");
        rest(4);
        set(&t.gate, true);
        let s = Store::at(t.dir.path().join("f.db")).unwrap();
        let mut n = Notifier::new(s, Via::Millryte(t.dir.path().join("m.sock")), t.gate.clone());
        (n.role, n.mac) = (role, told.then(|| mac(TOWER)));
        THERE.store(there, SeqCst);
        assert_eq!(n.round().is_err(), there < 2, "{there}");
        assert_eq!(t.m.world().lists, there.min(1), "{there}");
        let agents = t.count("SELECT count(*) FROM agents");
        assert_eq!(agents, if there < 2 { 3 } else { 4 }, "{there}: nobody new is written down");
        if there >= 2 {
            let sent = n.rx.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(sent.outcome == Outcome::Told, there == 3, "{there}");
        }
        assert_eq!(t.typed().len(), usize::from(there == 3), "{there}");
    }
}

#[test]
fn a_mac_that_is_away_keeps_nobody_else_waiting_and_gets_one_notice_when_it_is_back() {
    let mut t = Setting::new();
    // Millryte may leave its sessions out, or show what it had before.
    t.m.world().away = vec![LAPTOP];
    t.start();
    t.say("first");
    t.until("the one that is there", |w| w.typed.len() == 1);
    t.list(&[(TOWER, "deliverable_now", "idle")]);
    t.say("second");
    t.until("again", |w| w.typed.len() == 2);
    assert!(t.typed().iter().all(|g| g.0 == TOWER));
    t.list(&[(LAPTOP, "deliverable_now", "idle")]);
    t.m.world().away.clear();
    t.until("the laptop", |w| w.typed.len() == 3);
    rest(6);
    let got = t.typed();
    assert!(got.len() == 3 && got[2].0 == LAPTOP && got[2].2.contains("first") && got[2].2.contains("second"));
}

#[test]
fn after_a_broken_answer_the_same_notice_is_asked_about_and_nothing_else_is_sent() {
    let one = |how: Break, restart: bool| {
        let mut t = Setting::new();
        t.list(&[(LAPTOP, "deliverable_now", "idle")]);
        t.m.world().breaks = Some(how);
        t.start();
        t.say("first");
        t.until("typed", |w| w.typed.len() == 1);
        // Whatever comes meanwhile waits, and the text stays as it was. Also while the session works.
        t.m.world().ids.clear();
        t.m.world().code = Some("not_known");
        t.say("second");
        t.list(&[(LAPTOP, "deliverable_at_next_boundary", "running")]);
        if restart {
            rest(1);
            set(&t.gate, false);
            rest(3);
            t.start();
        }
        t.until("asked again", |w| w.asked.len() >= 3);
        {
            let mut w = t.m.world();
            assert!(w.asked.iter().all(|a| a == &w.asked[0]), "{how:?}: {:?}", w.asked);
            let id = w.asked[0].1.clone();
            w.ids.insert(id);
            (w.code, w.breaks) = (None, None);
        }
        t.list(&[(LAPTOP, "deliverable_now", "idle")]);
        t.until("the next one", |w| w.typed.len() == 2);
        rest(6);
        let got = t.typed();
        assert!(got.len() == 2 && got[1].2.contains("second") && !got[1].2.contains("first"), "{how:?}: {got:?}");
        assert_eq!(t.open_ones(), 0);
    };
    std::thread::scope(|s| {
        for (how, restart) in
            [(Break::NotKnown, false), (Break::NotKnown, true), (Break::Closed, false), (Break::Nonsense, true)]
        {
            s.spawn(move || one(how, restart));
        }
    });
}

#[test]
fn nothing_is_written_or_sent_once_this_mac_has_another_role_or_id() {
    let joined: Role = || Err("this Mac is joined".into());
    let other: Role = || Ok(Some(Mac::of(&json!(LAPTOP), &json!("Laptop")).unwrap()));
    for role in [joined, other] {
        let mut t = Setting::new();
        t.say("which oven?");
        rest(4);
        set(&t.gate, true);
        let s = Store::at(t.dir.path().join("f.db")).unwrap();
        let mut n = Notifier::new(s, Via::Millryte(t.dir.path().join("m.sock")), t.gate.clone());
        (n.role, n.mac) = (role, Some(mac(TOWER)));
        assert!(n.round().is_err());
        assert_eq!((t.m.world().lists, t.open_ones()), (0, 0));
        // And with the right one, the same round sends.
        n.role = || Ok(Some(Mac::of(&json!(TOWER), &json!("Tower")).unwrap()));
        n.round().unwrap();
        assert_eq!(t.m.world().lists, 1);
    }
}

#[test]
fn a_try_that_did_nothing_says_nothing_about_the_one_before_it() {
    let one = |code: &'static str| {
        let mut t = Setting::new();
        t.list(&[(LAPTOP, "deliverable_now", "idle")]);
        t.m.world().breaks = Some(Break::NotKnown);
        t.start();
        t.say("only once");
        t.until("typed", |w| w.typed.len() == 1);
        t.m.world().code = Some(code);
        t.until("asked again, in vain", |w| w.asked.len() >= 3);
        t.m.world().code = None;
        let so_far = t.m.world().asked.len();
        t.until("asked once more", |w| w.asked.len() > so_far);
        rest(6);
        assert_eq!(t.typed().len(), 1, "{code}");
        let ids: HashSet<_> = t.m.world().asked.iter().map(|a| a.1.clone()).collect();
        assert_eq!((ids.len(), t.open_ones()), (1, 0), "{code}");
    };
    std::thread::scope(|s| {
        for code in ["cannot_reach", "something_new"] {
            s.spawn(move || one(code));
        }
    });
}

#[test]
fn a_floor_that_ended_before_it_heard_the_answer_does_not_type_it_twice() {
    let mut t = Setting::new();
    t.list(&[(LAPTOP, "deliverable_now", "idle")]);
    t.start();
    // The answer is there, and nothing may be recorded any more: as if it ended in this moment.
    let lock = rusqlite::Connection::open(t.dir.path().join("f.db")).unwrap();
    t.say("only once");
    t.until("typed", |w| {
        if w.asked.is_empty() {
            return false;
        }
        lock.execute_batch("BEGIN IMMEDIATE").is_ok()
    });
    set(&t.gate, false);
    lock.execute_batch("COMMIT").unwrap();
    rest(3);
    t.start();
    rest(8);
    assert_eq!(t.typed().len(), 1);
    assert_eq!((t.open_ones(), t.count("SELECT count(*) FROM notices")), (0, 1));
}

#[test]
fn every_answer_is_treated_as_the_agreement_says() {
    // Tried again, and typed once it can be. A code that nobody knows is one of these.
    let again = [
        "session_busy",
        "session_awaiting_person",
        "session_not_live",
        "session_not_found",
        "cannot_reach",
        "something_new",
    ];
    let once = |code: &'static str, comes: bool| {
        let mut t = Setting::new();
        t.list(&[(LAPTOP, "deliverable_now", "idle")]);
        t.m.world().code = Some(code);
        t.start();
        t.say("first");
        t.until(code, |w| !w.asked.is_empty());
        rest(1);
        t.say("second");
        t.m.world().code = None;
        if comes {
            t.until(code, |w| w.typed.len() == 1);
            let got = t.typed();
            // Nothing had been typed, so the notice tells of everything there is by then.
            assert!(got[0].2.contains("first") && got[0].2.contains("second"), "{code}: {got:?}");
        } else {
            t.until(code, |w| w.typed.len() == 1);
            let got = t.typed();
            assert!(!got[0].2.contains("first") && got[0].2.contains("second"), "{code}: {got:?}");
        }
        assert_eq!(t.unread(LAPTOP), 2, "{code}: the posts stay");
    };
    std::thread::scope(|s| {
        for code in again {
            s.spawn(move || once(code, true));
        }
        for code in ["prompt_delivery_unconfirmed", "not_approved"] {
            s.spawn(move || once(code, false));
        }
    });
}

#[test]
fn what_waits_for_a_session_that_ended_is_dropped_and_for_one_that_sleeps_is_kept() {
    type States = &'static [(&'static str, &'static str, &'static str)];
    let one = |what: &'static str, away: bool, then: States, kept: bool| {
        let mut t = Setting::new();
        t.list(&[(LAPTOP, "deliverable_at_next_boundary", "running")]);
        t.start();
        t.say("first");
        t.looks(2);
        if away {
            t.m.world().away = vec![LAPTOP];
        }
        t.list(then);
        t.looks(2);
        t.m.world().away.clear();
        t.list(&[(LAPTOP, "deliverable_now", "idle")]);
        t.looks(2);
        rest(1);
        assert_eq!(t.typed().len(), usize::from(kept), "{what}");
        assert_eq!(t.unread(LAPTOP), 1, "{what}: the post stays");
    };
    let cases: [(&str, bool, States, bool); 5] = [
        ("not in the list of a Mac that was reached", false, &[], false),
        ("archived", false, &[(LAPTOP, "no_process", "archived")], false),
        ("done", false, &[(LAPTOP, "no_process", "done")], false),
        ("suspended", false, &[(LAPTOP, "no_process", "suspended")], true),
        ("not in the list, and its Mac is away", true, &[], true),
    ];
    std::thread::scope(|s| {
        for (what, away, then, kept) in cases {
            s.spawn(move || one(what, away, then, kept));
        }
    });
}

#[test]
fn only_a_socket_of_the_user_alone_is_asked() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.sock");
    let via = Via::Millryte(p.clone());
    assert!(via.connect().is_err(), "there is none");
    let _m = Millryte::at(&p);
    assert!(via.connect().is_ok());
    for mode in [0o644, 0o666, 0o660, 0o700] {
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        assert!(via.connect().unwrap_err().to_string().contains("of this user alone"), "{mode:o}");
    }
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&p, &link).unwrap();
    assert!(Via::Millryte(link).connect().is_err(), "a link may point anywhere");
}

#[test]
fn a_store_of_a_test_never_reaches_a_socket_of_the_user() {
    // `FLOOR_DB` is not set here, or names something else. Only the real store may.
    let d = tempfile::tempdir().unwrap();
    assert!(!Store::is_default_of(d.path()));
    assert!(home_of_the_user().unwrap().is_absolute());
}
