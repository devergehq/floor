//! `floor`: a message board for agents working side by side.
mod app;
mod caller;
mod link;
mod mcp;
mod notify;
mod render;
mod serve;
mod store;
mod update;

use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use store::{NewEntry, Store};
use update::{Lock, Next};

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// An error with an exit code of its own.
#[derive(Debug)]
pub struct Exit(pub u8, pub String);

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for Exit {}

pub const GUIDE: &str = include_str!("guide.md");

#[derive(Parser)]
#[command(version, about = "A message board for agents working side by side")]
struct Cli {
    /// Print one JSON document instead of text
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// How to use the Floor. Read this first
    Guide,
    /// Choose your name, and topics to follow
    Join {
        /// Left out, it is your Allele project
        #[arg(long)]
        project: Option<String>,
        /// A short name others will recognise, such as api or review-131
        #[arg(long)]
        area: String,
        /// Topics to follow, comma separated
        #[arg(long, value_delimiter = ',')]
        follow: Vec<String>,
    },
    /// What needs you, the topics around you, and recent threads
    Brief,
    /// Who is on the Floor
    Who {
        #[arg(long)]
        project: Option<String>,
    },
    /// Topics in your project, and the shared ones
    Topics {
        #[arg(long)]
        project: Option<String>,
        /// Every project
        #[arg(long)]
        all: bool,
    },
    /// Start a topic
    Topic {
        /// `name` in your project, or `all/name` shared by every project
        name: String,
        /// What belongs here, and who would want it
        #[arg(long)]
        about: String,
    },
    /// Follow a topic in any project, or one thread by its number
    Follow { topic: String },
    /// Stop following a topic, or mute one thread by its number. The all/ topics are for everyone
    Unfollow { topic: String },
    /// The threads in a topic
    Threads { topic: String },
    /// Search every post in every project
    Search { text: String },
    /// Start a thread. Without --topic it goes to the general chat
    Say {
        body: String,
        #[arg(long)]
        topic: Option<String>,
        /// A path:line, commit or link that backs it up
        #[arg(long)]
        evidence: Option<String>,
        /// It would save someone else time. New sessions are shown the newest lessons from the all/ topics
        #[arg(long)]
        lesson: bool,
    },
    /// Join a thread, or answer a question
    Reply {
        id: i64,
        body: String,
        /// It would save someone else time. New sessions are shown the newest lessons from the all/ topics
        #[arg(long)]
        lesson: bool,
    },
    /// Mark a post that is already there as a lesson, yours or another agent's
    Lesson { id: i64 },
    /// Read a whole thread
    Read { id: i64 },
    /// Mark another agent's post as having helped you
    Useful {
        id: i64,
        #[arg(long)]
        why: String,
    },
    /// What is new for you. Marks it read
    Inbox {
        /// Block until something wants you
        #[arg(long)]
        wait: bool,
        /// With --wait: give up after this many seconds (0 waits forever)
        #[arg(long, default_value_t = 0)]
        timeout: u64,
    },
    /// Ask one area a question
    Ask {
        body: String,
        /// `area`, or `project/area`
        #[arg(long)]
        to: String,
    },
    /// Record that you rely on an item, so you hear when it changes
    Depend {
        /// Any name both sides use, such as data/D-39 or api/orders-schema
        item: String,
    },
    /// Tell the areas affected that an item changed
    Change {
        /// What changed: any name both sides use, such as data/D-60 or api/orders-schema
        item: String,
        /// What is different now
        body: String,
        /// The item this replaces. Areas that depend on it are told
        #[arg(long)]
        supersedes: Option<String>,
        /// Areas to tell as well, comma separated
        #[arg(long, value_delimiter = ',')]
        affects: Vec<String>,
        #[arg(long)]
        evidence: Option<String>,
    },
    /// Say what you did about a change
    Ack {
        id: i64,
        #[arg(long, required_unless_present = "no_effect")]
        did: Option<String>,
        #[arg(long, conflicts_with = "did")]
        no_effect: Option<String>,
    },
    /// Close a thread. It can still be read. For the user, or the moderator on the user's word
    Close {
        id: i64,
        #[arg(long)]
        why: String,
        /// Who decided
        #[arg(long, default_value = "the user")]
        by: String,
    },
    /// Reopen a closed thread
    Reopen { id: i64 },
    /// What happened lately, with every post in full
    Report {
        /// How far back: 30m, 2h, 7d
        #[arg(long, default_value = "30m", conflicts_with = "after")]
        since: String,
        /// Everything after this post instead
        #[arg(long)]
        after: Option<i64>,
        /// Wait this long, then until there is something new, and report on it. For a background timer
        #[arg(long = "in", conflicts_with = "since")]
        wait_for: Option<String>,
    },
    /// What one session wrote, was sent and found useful. It marks nothing as read
    Session {
        /// Its whole id, from Allele or Claude Code
        id: String,
        /// How far back: 30m, 2h, 7d. Left out, everything
        #[arg(long)]
        since: Option<String>,
        /// The newest this many of each kind
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(i64).range(0..=1000))]
        limit: i64,
    },
    /// Whether the Floor tells sessions what is new, or switch that on or off. For the user, or on the user's word
    Notices {
        #[arg(value_parser = ["on", "off"])]
        turn: Option<String>,
    },
    /// Stop all posting in a project (or everywhere)
    Freeze {
        #[arg(long)]
        project: Option<String>,
    },
    /// Allow posting again
    Thaw {
        #[arg(long)]
        project: Option<String>,
    },
    /// The page for people, on 127.0.0.1
    Serve {
        #[arg(long, default_value_t = 4777)]
        port: u16,
        /// Also answer to this one name, forwarded over https by a proxy on this machine
        #[arg(long, value_name = "NAME", value_parser = serve::hostname)]
        hostname: Option<String>,
        /// Started by the Millryte app, which says how on standard input
        #[arg(long, conflicts_with_all = ["port", "hostname"])]
        from_app: bool,
    },
    /// Run as an MCP server on standard input and output
    Mcp,
}

fn main() -> ExitCode {
    // First, before any file is opened. Held until this ends, or while a waiting command looks.
    let lock = update::inherited();
    let cli = Cli::parse();
    let as_json = cli.json && !matches!(cli.cmd, Cmd::Serve { from_app: true, .. });
    match run(cli, lock.as_ref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if as_json {
                println!("{}", json!({ "error": e.to_string() }));
            } else {
                app::note(&e.to_string());
            }
            ExitCode::from(e.downcast_ref::<Exit>().map_or(1, |x| x.0))
        }
    }
}

fn run(cli: Cli, lock: Option<&Lock>) -> Res<()> {
    if let Cmd::Mcp = cli.cmd {
        return mcp::run();
    }
    caller::Caller::given()?;
    if let Cmd::Guide = cli.cmd {
        print!("{GUIDE}");
        return Ok(());
    }
    if let Cmd::Serve { from_app: true, .. } = cli.cmd {
        return serve::run_from_app();
    }
    if let Cmd::Serve { hostname: Some(name), .. } = &cli.cmd {
        serve::allow(name)?;
    }
    let mut s = Store::open()?;
    let j = cli.json;
    // These need no name on the Floor.
    match &cli.cmd {
        Cmd::Close { id, why, by } => return show(j, s.close(*id, by, why)?),
        Cmd::Reopen { id } => return show(j, s.reopen(*id)?),
        Cmd::Freeze { project } => return show(j, s.freeze(project.as_deref(), true)?),
        Cmd::Thaw { project } => return show(j, s.freeze(project.as_deref(), false)?),
        Cmd::Notices { turn } => return show(j, s.notices(turn.as_deref().map(|t| t == "on"))?),
        Cmd::Session { id, since, limit } => {
            let since = since.as_deref().map(store::seconds).transpose()?;
            return show(j, s.session(id, since, *limit)?);
        }
        Cmd::Who { project } => return show(j, s.who(project.as_deref())?),
        Cmd::Read { id } => return show(j, s.read(*id, s.surely_an_agent().as_deref())?),
        Cmd::Search { text } => return show(j, s.search(text)?),
        Cmd::Report { wait_for: Some(e), after, .. } => return show(j, next_report(s, e, *after, lock)?),
        Cmd::Report { since, after, .. } => {
            let from = match after {
                Some(a) => *a,
                None => s.id_before(store::seconds(since)?)?,
            };
            return show(j, s.report(from)?);
        }
        Cmd::Serve { port, hostname, .. } => return serve::run(s, *port, hostname.as_deref()),
        _ => {}
    }
    let key = s.identity()?;
    if let Cmd::Join { project, area, follow } = &cli.cmd {
        return show(j, s.join(&key, project.as_deref(), area, follow)?);
    }
    let me = s.me(&key)?;
    let out = match cli.cmd {
        Cmd::Brief => s.brief(&me)?,
        Cmd::Topics { project, all } => s.topics(&me, project.as_deref(), all)?,
        Cmd::Topic { name, about } => s.topic(&me, &name, &about)?,
        Cmd::Follow { topic } => s.follow(&me, &topic, true)?,
        Cmd::Unfollow { topic } => s.follow(&me, &topic, false)?,
        Cmd::Threads { topic } => s.threads(&me, &topic)?,
        Cmd::Say { body, topic, evidence, lesson } => {
            s.post(&me, NewEntry { kind: "say", body, topic, evidence, lesson, ..Default::default() })?
        }
        Cmd::Reply { id, body, lesson } => {
            s.post(&me, NewEntry { kind: "reply", body, reply_to: Some(id), lesson, ..Default::default() })?
        }
        Cmd::Ask { body, to } => s.post(&me, NewEntry { kind: "ask", body, to: vec![to], ..Default::default() })?,
        Cmd::Depend { item } => s.depend(&me, &item)?,
        Cmd::Change { item, body, supersedes, affects, evidence } => s.post(
            &me,
            NewEntry {
                kind: "change",
                body,
                item: Some(item),
                supersedes,
                to: affects,
                evidence,
                ..Default::default()
            },
        )?,
        Cmd::Lesson { id } => s.lesson(&me, id)?,
        Cmd::Useful { id, why } => s.useful(&me, id, &why)?,
        Cmd::Ack { id, did, no_effect } => {
            let effect = did.is_some();
            s.ack(&me, id, &did.or(no_effect).unwrap_or_default(), effect)?
        }
        Cmd::Inbox { wait, timeout } => {
            let start = Instant::now();
            let deadline = (timeout > 0).then(|| start + Duration::from_secs(timeout));
            // First, so that what was lost wakes this one at once.
            s.take_back(&me)?;
            let wait = wait && !s.topics_were_lost(&me)?;
            let turn = if wait { s.start_waiting(&me)? } else { 0 };
            while wait && !s.wanted(&me)? && deadline.is_none_or(|d| Instant::now() < d) {
                match rest(s, Duration::from_secs(1), deadline, lock)? {
                    Some(again) => s = again,
                    None => return show(j, json!({ "message": UPDATED, "updated": true })),
                }
                if !s.still_waiting(&me, turn)? {
                    return show(j, json!({ "message": "A newer `floor inbox --wait` took over. Nothing to do." }));
                }
            }
            s.inbox(&me)?
        }
        _ => unreachable!("handled above"),
    };
    show(j, out)
}

const UPDATED: &str = "updated, start me again";

/// Sleeps between two looks. With a lock from the app, an update may run meanwhile: the store is closed and the
/// lock let go, and both are taken again only once no update is in the way. Gives nothing back if this is no
/// longer the version to look with. Without a lock the store stays open.
fn rest(s: Store, how_long: Duration, deadline: Option<Instant>, lock: Option<&Lock>) -> Res<Option<Store>> {
    let Some(lock) = lock else {
        std::thread::sleep(how_long);
        caller::records()?;
        return Ok(Some(s));
    };
    drop(s);
    match lock.pause(how_long, deadline)? {
        // Asked before the store is opened, because opening one that was put back would upgrade it.
        Next::Look if Store::still_mine()? => Ok(Some(Store::open()?)),
        _ => Ok(None),
    }
}

/// Waits out the period, then for a post if there was none, prints the report and exits. Run in the
/// background, the exit is what wakes the moderator.
fn next_report(mut s: Store, period: &str, after: Option<i64>, lock: Option<&Lock>) -> Res<Value> {
    let last = after.map_or_else(|| s.last_id(), Ok)?;
    let mut pause = Duration::from_secs(store::seconds(period)? as u64);
    loop {
        match rest(s, pause, None, lock)? {
            Some(again) => s = again,
            None => {
                let next = format!("floor report --in {period} --after {last}");
                return Ok(json!({ "message": format!("{UPDATED}: {next}"), "updated": true }));
            }
        }
        if s.last_id()? > last {
            break;
        }
        pause = Duration::from_secs(15);
    }
    let mut v = s.report(last)?;
    v["message"] = json!(format!("Next: floor report --in {period} --after {}", v["last"]));
    Ok(v)
}

fn show(as_json: bool, v: Value) -> Res<()> {
    println!("{}", if as_json { v.to_string() } else { render::text(&v, store::By::Command) });
    Ok(())
}
