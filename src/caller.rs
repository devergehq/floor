//! Who calls, on which Mac, and whether this Mac may open the store at all.
//!
//! The agreement between two Macs (docs/mac-agreement.md in the millryte repository) says how. Millryte tells a tool in
//! one JSON object who made a call. `~/.millryte/mac.json` says which role this Mac has. Without either, and that is
//! every Mac that never joined another one, nothing here changes anything.
use crate::{update, Exit, Res};
use serde_json::Value;
use std::io::ErrorKind;
use std::path::Path;

/// For a command and an agent tool.
const VARIABLE: &str = "MILLRYTE_CALLER";
/// For a page request.
pub const HEADER: &str = "Millryte-Caller";

/// A Mac is known by its id. The name is only for showing it.
#[derive(Clone, Debug, PartialEq)]
pub struct Mac {
    pub id: String,
    pub name: String,
}

impl Mac {
    /// `{"id":"…","name":"…"}`, as in the start line and in `mac.json`.
    pub fn read(v: &Value) -> Result<Self, String> {
        Self::of(&v["id"], &v["name"])
    }

    pub fn of(id: &Value, name: &Value) -> Result<Self, String> {
        let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
        let id = id.as_str().filter(|i| i.len() == 64 && i.chars().all(hex)).ok_or("no Mac is named by its id")?;
        // It is shown between other words, also in what is typed into a session.
        let name = name.as_str().unwrap_or("").split(|c: char| c.is_whitespace() || c.is_control());
        let name: String = name.filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ").chars().take(60).collect();
        Ok(Self { id: id.into(), name: if name.is_empty() { id[..8].into() } else { name } })
    }
}

/// What the object says. A field that is null stays nothing: it is never filled in from the folder or the environment.
#[derive(Clone, Debug, PartialEq)]
pub struct Caller {
    pub mac: Mac,
    /// Made on the Mac with the records itself.
    pub here: bool,
    pub project: Option<String>,
    pub workspace: Option<String>,
    pub session: Option<String>,
    /// `FLOOR_AGENT`.
    pub agent: Option<String>,
    /// The call's number, for what it marks as read. None for a call made here.
    pub call: Option<String>,
    /// Calls whose answers never reached this agent.
    pub lost: Vec<String>,
}

impl Caller {
    pub fn read(text: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(text).map_err(|_| "it is not JSON")?;
        if v["format"] != 1 {
            return Err(format!("its format is {}, and this Floor knows 1", v["format"]));
        }
        let word = |v: &Value, what: &str| match v {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            _ => Err(format!("`{what}` is not text")),
        };
        let lost = match &v["lost"] {
            Value::Null => vec![],
            Value::Array(l) => l
                .iter()
                .map(|n| n.as_str().map(str::to_string).ok_or("`lost` has something else than numbers of calls"))
                .collect::<Result<_, _>>()?,
            _ => return Err("`lost` is not a list".into()),
        };
        Ok(Self {
            mac: Mac::of(&v["mac"], &v["mac_name"])?,
            here: v["here"].as_bool().ok_or("`here` must be true or false")?,
            project: word(&v["project"], "project")?,
            workspace: word(&v["workspace"], "workspace")?,
            session: word(&v["session"], "session")?,
            agent: word(&v["agent"]["floor"], "agent")?,
            call: word(&v["call"], "call")?,
            lost,
        })
    }

    /// What Millryte said about this call. If it said something that cannot be read, that is an error, and never
    /// taken for a call from here.
    pub fn given() -> Res<Option<Self>> {
        let Some(v) = std::env::var_os(VARIABLE) else { return Ok(None) };
        let read = v.to_str().ok_or("it is not text".to_string()).and_then(Self::read);
        read.map(Some).map_err(|e| {
            let why = format!("{VARIABLE} does not say who is calling: {e}. Nothing was done");
            Exit(78, why).into()
        })
    }

    /// Who runs this command. Nothing on a Mac that never joined another one: then it is as it always was.
    pub fn find() -> Res<Option<Self>> {
        if let Some(c) = Self::given()? {
            return Ok(Some(c));
        }
        // An agent's connection can be older than the link between Macs, and then it gives no object. The Mac is
        // known all the same.
        Ok(records()?.map(|mac| {
            let var = |k| std::env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let (project, workspace) = std::env::current_dir().ok().and_then(|d| crate::store::workspace(&d)).unzip();
            Self {
                mac,
                here: true,
                project,
                workspace,
                session: var("ALLELE_SESSION_ID").or_else(|| var("CLAUDE_CODE_SESSION_ID")),
                agent: var("FLOOR_AGENT"),
                call: None,
                lost: vec![],
            }
        }))
    }
}

/// Which role this Mac has.
#[derive(Debug, PartialEq)]
enum Role {
    /// It never joined another one.
    Normal,
    Records(Mac),
    /// The name of the Mac with the records.
    Joined(String),
}

/// What `mac.json` says. What cannot be read is an error, and never taken for a Mac on its own.
fn role_in(home: &Path) -> Result<Role, String> {
    let path = home.join("mac.json");
    let text = match std::fs::read(&path) {
        Ok(t) => t,
        // A link that leads nowhere is not "no file".
        Err(e) if e.kind() == ErrorKind::NotFound && std::fs::symlink_metadata(&path).is_err() => {
            return Ok(Role::Normal)
        }
        Err(e) => return Err(e.to_string()),
    };
    let v: Value = serde_json::from_slice(&text).map_err(|_| "it is not JSON")?;
    if v["format"] != 1 {
        return Err(format!("its format is {}, and this Floor knows 1", v["format"]));
    }
    match v["role"].as_str() {
        Some("records") => Mac::read(&v).map(Role::Records),
        Some("joined") => Mac::read(&v["records"]).map(|m| Role::Joined(m.name)),
        _ => Err(format!("its role is {}", v["role"])),
    }
}

/// Ask this before a store is opened, each time anew: an agent's connection and a page live for days, and the Mac may
/// be joined to another one meanwhile. A joined Mac has no store in use, and making one there would split the records.
/// Gives this Mac if it is the one with the records.
pub fn records() -> Res<Option<Mac>> {
    // A copy on trial may run on any Mac, and belongs to none. `Store` checks that it is a copy.
    if update::safe_mode() {
        return Ok(None);
    }
    let role = update::home().ok_or("the home folder is not known".to_string()).and_then(|h| role_in(&h));
    match role {
        Ok(Role::Normal) => Ok(None),
        Ok(Role::Records(mac)) => Ok(Some(mac)),
        Ok(Role::Joined(other)) => Err(Exit(
            78,
            format!(
                "this Mac is joined to {other}, which has the records, so the Floor opens no store here. Nothing was \
                 done. Run `floor` as it is on your PATH, or open a new session, and Millryte passes the call on"
            ),
        )
        .into()),
        Err(e) => Err(Exit(
            78,
            format!(
                "~/.millryte/mac.json cannot be read, so it is not known whether this Mac has the records: {e}. \
                 Nothing was done. Tell the user"
            ),
        )
        .into()),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    pub const TOWER: &str = "c01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01dc01d";
    pub const LAPTOP: &str = "3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a3b6a";

    /// The agreement's own example.
    fn example() -> Value {
        json!({"format":1,"mac":LAPTOP,"mac_name":"Laptop","here":false,"project":"bakery","workspace":"9f2c1a7b",
            "session":"5f0e1d2c-0000-4000-8000-000000000001","agent":{"floor":null,"rulebook":null},"sign_off":false,
            "call":"7f3a9c0e5b1d4e2f8a6b0c9d1e2f3a4b","lost":[]})
    }

    #[test]
    fn the_agreements_example_is_read_and_what_is_wrong_is_never_a_guess() {
        let c = Caller::read(&example().to_string()).unwrap();
        assert_eq!((c.mac.name.as_str(), c.here, c.workspace.as_deref()), ("Laptop", false, Some("9f2c1a7b")));
        assert_eq!((c.agent, c.call.map(|n| n.len()), c.lost), (None, Some(32), vec![]));
        let with = |k: &str, v: Value| {
            let mut e = example();
            e[k] = v;
            Caller::read(&e.to_string())
        };
        for (k, v) in [
            ("format", json!(2)),
            ("format", Value::Null),
            ("mac", Value::Null),
            ("mac", json!("3B6A")),
            ("mac", json!(LAPTOP.to_uppercase())),
            ("here", Value::Null),
            ("workspace", json!(7)),
            ("lost", json!("x")),
            ("lost", json!([1])),
        ] {
            assert!(with(k, v.clone()).is_err(), "{k}: {v}");
        }
        assert!(Caller::read("").is_err() && Caller::read("[]").is_err());
        // Null is an honest answer, a new field is not looked at, and a name cannot press a key.
        assert_eq!(with("session", Value::Null).unwrap().session, None);
        assert!(with("new", json!(1)).is_ok());
        assert_eq!(with("mac_name", json!("My\u{1b}\n Mac")).unwrap().mac.name, "My Mac");
        assert_eq!(with("mac_name", Value::Null).unwrap().mac.name, "3b6a3b6a");
    }

    #[test]
    fn only_a_missing_file_is_normal_mode() {
        let d = tempfile::tempdir().unwrap();
        let at = d.path().join("mac.json");
        assert_eq!(role_in(d.path()), Ok(Role::Normal));
        assert_eq!(role_in(&d.path().join("no folder")), Ok(Role::Normal));
        let say = |v: &str| {
            std::fs::write(&at, v).unwrap();
            role_in(d.path())
        };
        let tower = Mac { id: TOWER.into(), name: "Tower".into() };
        let joined = json!({"format":1,"role":"joined","id":LAPTOP,"name":"Laptop","records":{"id":TOWER,"name":"Tower"},"macs":[],"new":1});
        assert_eq!(say(&joined.to_string()), Ok(Role::Joined("Tower".into())));
        let records = json!({"format":1,"role":"records","id":TOWER,"name":"Tower","macs":[]});
        assert_eq!(say(&records.to_string()), Ok(Role::Records(tower)));
        for bad in [
            "",
            "{",
            "null",
            "{\"format\":2,\"role\":\"records\"}",
            "{\"format\":1,\"role\":\"other\"}",
            "{\"format\":1,\"role\":\"joined\"}",
            "{\"format\":1,\"role\":\"records\"}",
        ] {
            assert!(say(bad).is_err(), "{bad}");
        }
        std::fs::remove_file(&at).unwrap();
        std::os::unix::fs::symlink(d.path().join("nowhere"), &at).unwrap();
        assert!(role_in(d.path()).is_err(), "a link that leads nowhere");
        std::fs::remove_file(&at).unwrap();
        std::fs::create_dir(&at).unwrap();
        assert!(role_in(d.path()).is_err(), "a folder");
    }
}
