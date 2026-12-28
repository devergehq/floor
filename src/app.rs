//! Run by the Millryte app: `floor serve --from-app`. The app holds the ports and the only write end of this
//! program's standard input. See "The start line" and parts 1 and 2 of its agreement.
use crate::serve::Event;
use crate::{caller::Mac, serve, update, Exit, Res};
use serde_json::Value;
use std::io::{BufRead, Write};
use std::net::TcpListener;
use std::os::fd::{FromRawFd, IntoRawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};
use std::sync::{mpsc::Sender, Arc};
use std::time::Duration;

pub struct Start {
    pub listeners: Vec<TcpListener>,
    pub address: String,
    pub hostname: Option<String>,
    pub changes: bool,
    /// This Mac, if it keeps the records for others too.
    pub mac: Option<Mac>,
}

/// Standard output is not used, and this may be a pipe that nobody reads any more, so a failure is ignored.
pub fn note(line: &str) {
    let _ = writeln!(std::io::stderr(), "floor: {line}");
}

/// Where the signal handler writes once there is a request to finish. Before that it ends the program.
static WAKE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_term(_: libc::c_int) {
    // Only calls that are allowed in a signal handler.
    unsafe {
        match WAKE.load(SeqCst) {
            -1 => libc::_exit(0),
            fd => libc::write(fd, c"x".as_ptr().cast(), 1),
        };
    }
}

/// SIGTERM means the same as the end of standard input.
pub fn catch_term() {
    unsafe {
        let mut a: libc::sigaction = std::mem::zeroed();
        a.sa_sigaction = on_term as extern "C" fn(libc::c_int) as usize;
        a.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGTERM, &a, std::ptr::null_mut());
    }
}

/// The next whole line, or nothing once the input has ended. Half a line means the app went while writing it.
fn line() -> Option<Value> {
    let mut l = Vec::new();
    std::io::stdin().lock().read_until(b'\n', &mut l).ok()?;
    // What is not JSON becomes null, which has no field anyone looks for.
    l.ends_with(b"\n").then(|| serde_json::from_slice(&l).unwrap_or_default())
}

/// Waits for the start line. Nothing if the app went before it said anything.
pub fn start() -> Res<Option<Start>> {
    let Some(v) = line() else { return Ok(None) };
    read(&v).map(Some).map_err(|e| Exit(64, format!("the start line is wrong: {e}")).into())
}

fn read(v: &Value) -> Result<Start, String> {
    if v["agreement"] != 1 {
        return Err("this Floor knows agreement 1 only".into());
    }
    let changes = v["changes"].as_bool().ok_or("`changes` must be true or false")?;
    if !matches!(v["end_sign_ins"], Value::Null | Value::Bool(_)) {
        return Err("`end_sign_ins` must be true or false".into());
    }
    let hostname = match &v["hostname"] {
        Value::Null => None,
        h => Some(serve::hostname(h.as_str().unwrap_or("")).map_err(|e| format!("`hostname`: {e}"))?),
    };
    let mac = match &v["mac"] {
        Value::Null => None,
        m => Some(Mac::read(m).map_err(|e| format!("`mac`: {e}"))?),
    };
    let address = v["address"].as_str().unwrap_or("");
    if hostname.is_some() && update::safe_mode() {
        return Err("safe mode: `hostname` must be null".into());
    }
    let (name, port) = address
        .strip_prefix("http://")
        .and_then(|a| a.split_once(".localhost:"))
        .and_then(|(name, p)| Some((name, p.parse::<u16>().ok().filter(|n| n.to_string() == p)?)))
        .ok_or("`address` must be http://floor.localhost and a port")?;
    if !accepts(name, update::safe_mode(), changes) {
        return Err(format!("this Floor does not answer at {address} here"));
    }
    let fds: Option<Vec<i32>> = v["ports"]
        .as_array()
        .and_then(|p| p.iter().map(|n| n.as_i64().and_then(|n| i32::try_from(n).ok()).filter(|n| *n > 2)).collect());
    let fds = fds.filter(|f| f.len() == 2 && f[0] != f[1]).ok_or("`ports` must be two file numbers")?;
    let listeners = fds.into_iter().map(|fd| take(fd, port)).collect::<Result<_, _>>()?;
    Ok(Start { listeners, address: address.into(), hostname, changes, mac })
}

const OWN: &str = "floor";

/// Whether this is a name for a copy: one label that none of the four tools has.
///
/// Browsers do not keep cookies apart by port. A copy at a real tool's name would overwrite its sign-in.
pub fn copy_name(name: &str) -> bool {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    (1..=63).contains(&name.len())
        && name.chars().all(plain)
        && !name.starts_with('-')
        && !name.ends_with('-')
        && ![OWN, "drafting-desk", "review-desk", "rulebook"].contains(&name)
}

/// The table in part 1, "Which address a tool accepts".
fn accepts(name: &str, safe_mode: bool, changes: bool) -> bool {
    if name == OWN {
        !(safe_mode && changes)
    } else {
        safe_mode && copy_name(name)
    }
}

/// A trial during an update: a copy that has the tool's own name. It never takes changes.
pub fn is_trial(address: &str) -> bool {
    update::safe_mode() && address.starts_with(&format!("http://{OWN}.localhost:"))
}

/// Takes a listener that was handed over, or says why it is not one.
fn take(fd: i32, port: u16) -> Result<TcpListener, String> {
    // macOS cannot be asked whether a socket is listening. Listening again is harmless on one that is, and
    // fails on anything else.
    if unsafe { libc::listen(fd, 128) } != 0 {
        return Err(format!("{fd} is not a listening socket"));
    }
    let l = unsafe { TcpListener::from_raw_fd(fd) };
    match l.local_addr() {
        Ok(a) if a.ip().is_loopback() && a.port() == port => {}
        other => {
            let _ = l.into_raw_fd();
            return Err(match other {
                Ok(a) => format!("{fd} listens on {a}, not on this Mac only at port {port}"),
                Err(e) => format!("{fd} is not a network socket: {e}"),
            });
        }
    }
    update::close_on_exec(fd);
    // The app and this program share the socket, and so its mode.
    l.set_nonblocking(false).map_err(|e| e.to_string())?;
    Ok(l)
}

/// Passes on what the app says, and ends the program when it goes or asks. `ending` is set first, so that no
/// new request is taken while one is being finished.
pub fn listen_to_the_app(tx: &Sender<Event>, ending: &Arc<AtomicBool>) -> Res<()> {
    let mut pipe = [0i32; 2];
    if unsafe { libc::pipe(pipe.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    pipe.iter().for_each(|fd| update::close_on_exec(*fd));
    let end = |tx: &Sender<Event>, ending: &AtomicBool| {
        ending.store(true, SeqCst);
        let _ = tx.send(Event::End);
        // The answer being given may take this long. SQLite undoes what was not finished.
        std::thread::sleep(Duration::from_secs(3));
        std::process::exit(0)
    };
    let (t, e) = (tx.clone(), ending.clone());
    std::thread::spawn(move || {
        while let Some(v) = line() {
            let _ = t.send(Event::Line(v));
        }
        end(&t, &e)
    });
    let (t, e) = (tx.clone(), ending.clone());
    std::thread::spawn(move || {
        let mut b = 0u8;
        while unsafe { libc::read(pipe[0], (&raw mut b).cast(), 1) } < 1 {}
        end(&t, &e)
    });
    WAKE.store(pipe[1], SeqCst);
    Ok(())
}
