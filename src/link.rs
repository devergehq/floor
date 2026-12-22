//! Hands the sign-in link to the Millryte app, and to no other program (part 7 of its agreement).
//!
//! macOS checks the messages a program receives, not the ones it sends. So the link never goes out first: this
//! says hello, and gives the link only as the reply to a message that macOS has checked.

/// Built in. They must never come from the start line or the environment.
const SERVICE: &str = "au.com.deverge.millryte.links";
const APP: &str = "anchor apple generic and identifier \"au.com.deverge.millryte\" \
and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
and certificate leaf[subject.OU] = \"X5QKPRCC72\"";

/// Offers the app the link it asked for with this ticket. Returns at once. `failed` is called, once, if the
/// app did not take it, and never if it did.
pub fn offer(ticket: &str, link: String, failed: impl Fn(&str) + Send + Sync + 'static) {
    xpc::offer(SERVICE, APP, ticket, link, failed);
}

#[cfg(not(target_os = "macos"))]
mod xpc {
    pub fn offer(_: &str, _: &str, _: &str, _: String, failed: impl Fn(&str) + Send + Sync + 'static) {
        failed("the app runs on macOS only");
    }
}

#[cfg(target_os = "macos")]
mod xpc {
    use block2::{Block, RcBlock};
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::Arc;
    use std::time::Duration;

    pub type Obj = *mut c_void;

    extern "C" {
        pub static _xpc_type_dictionary: c_void;
        static _xpc_error_connection_interrupted: c_void;
        static _xpc_error_connection_invalid: c_void;
        static _xpc_error_peer_code_signing_requirement: c_void;
        pub fn xpc_connection_create_mach_service(name: *const c_char, queue: Obj, flags: u64) -> Obj;
        fn xpc_connection_set_peer_code_signing_requirement(c: Obj, requirement: *const c_char) -> c_int;
        pub fn xpc_connection_set_event_handler(c: Obj, handler: &Block<dyn Fn(Obj)>);
        pub fn xpc_connection_resume(c: Obj);
        fn xpc_connection_cancel(c: Obj);
        fn xpc_connection_send_message(c: Obj, message: Obj);
        pub fn xpc_get_type(o: Obj) -> *const c_void;
        fn xpc_release(o: Obj);
        fn xpc_dictionary_create(keys: *const c_void, values: *const c_void, n: usize) -> Obj;
        fn xpc_dictionary_create_reply(o: Obj) -> Obj;
        fn xpc_dictionary_set_string(o: Obj, key: *const c_char, value: *const c_char);
        fn xpc_dictionary_get_string(o: Obj, key: *const c_char) -> *const c_char;
    }

    pub fn is_message(o: Obj) -> bool {
        unsafe { std::ptr::eq(xpc_get_type(o), &raw const _xpc_type_dictionary) }
    }

    pub fn text(d: Obj, key: &CStr) -> Option<String> {
        let p = unsafe { xpc_dictionary_get_string(d, key.as_ptr()) };
        (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }

    pub fn message(pairs: &[(&CStr, &CStr)]) -> Obj {
        unsafe {
            let d = xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0);
            for (k, v) in pairs {
                xpc_dictionary_set_string(d, k.as_ptr(), v.as_ptr());
            }
            d
        }
    }

    /// One conversation. Whoever sets `over` first decides how it ended.
    struct Talk<F> {
        over: AtomicBool,
        failed: F,
    }

    impl<F: Fn(&str)> Talk<F> {
        fn fail(&self, why: &str) {
            if !self.over.swap(true, SeqCst) {
                (self.failed)(why);
            }
        }
    }

    pub fn offer(
        service: &str,
        requirement: &str,
        ticket: &str,
        link: String,
        failed: impl Fn(&str) + Send + Sync + 'static,
    ) {
        let c = |s: &str| CString::new(s);
        let (Ok(service), Ok(requirement), Ok(wanted), Ok(link)) = (c(service), c(requirement), c(ticket), c(&link))
        else {
            return failed("the ticket is not plain text");
        };
        unsafe {
            let connection = xpc_connection_create_mach_service(service.as_ptr(), std::ptr::null_mut(), 0);
            let talk = Arc::new(Talk { over: AtomicBool::new(false), failed });
            // Before anything is sent or received.
            let checked = xpc_connection_set_peer_code_signing_requirement(connection, requirement.as_ptr()) == 0;
            let (t, ticket) = (talk.clone(), wanted.clone());
            let heard = RcBlock::new(move |m: Obj| {
                if is_message(m) {
                    // Only messages from a program that meets the requirement get this far.
                    if text(m, c"want").is_none_or(|w| w.as_bytes() != ticket.as_bytes()) {
                        return;
                    }
                    let reply = xpc_dictionary_create_reply(m);
                    if reply.is_null() {
                        return t.fail("the app asked without waiting for the answer");
                    }
                    if !t.over.swap(true, SeqCst) {
                        xpc_dictionary_set_string(reply, c"link".as_ptr(), link.as_ptr());
                        xpc_connection_send_message(connection, reply);
                    }
                    xpc_release(reply);
                } else if std::ptr::eq(m, &raw const _xpc_error_peer_code_signing_requirement) {
                    t.fail("what answered is not the app");
                } else if std::ptr::eq(m, &raw const _xpc_error_connection_invalid) {
                    t.fail("the app is not there");
                } else if std::ptr::eq(m, &raw const _xpc_error_connection_interrupted) {
                    t.fail("the app ended");
                } else {
                    t.fail("the app could not be reached");
                }
            });
            xpc_connection_set_event_handler(connection, &heard);
            xpc_connection_resume(connection);
            if checked {
                let hello = message(&[(c"ticket", &wanted), (c"tool", c"floor")]);
                xpc_connection_send_message(connection, hello);
                xpc_release(hello);
            } else {
                talk.fail("macOS did not accept the check on the app");
            }
            // Closed here and nowhere else, also after the link was sent: the app can hear of a connection that
            // closed before it gets the reply, which is then lost.
            let connection = connection as usize;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5));
                talk.fail("the app did not answer");
                xpc_connection_cancel(connection as Obj);
                xpc_release(connection as Obj);
            });
        }
    }
}

/// These sign copies of the test program and give each a temporary launchd job with a name of its own, so they
/// are run on request: `cargo test -- --ignored`. They need a "Developer ID Application" identity.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::xpc::{self, Obj};
    use block2::{Block, RcBlock};
    use std::ffi::{c_void, CString};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    extern "C" {
        static _xpc_type_connection: c_void;
        fn xpc_retain(o: Obj) -> Obj;
        fn xpc_connection_send_message_with_reply(c: Obj, m: Obj, queue: Obj, handler: &Block<dyn Fn(Obj)>);
    }
    const LISTENER: u64 = 1;
    const LINK: &str = "http://floor.localhost:4777/#sign-in=THE-SECRET";

    fn run(program: &str, args: &[&str]) -> (bool, String) {
        let o = Command::new(program).args(args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).into_owned())
    }

    /// Not a test: what the signed copies run. It holds the service, asks whoever says hello for the link, and
    /// writes down everything it is sent.
    #[test]
    #[ignore = "started by launchd, for the test below"]
    fn receiver() {
        let (Ok(service), Ok(log)) = (std::env::var("RECEIVER_SERVICE"), std::env::var("RECEIVER_LOG")) else { return };
        let note = move |s: &str| {
            let mut f = std::fs::OpenOptions::new().append(true).create(true).open(&log).unwrap();
            writeln!(f, "{s}").unwrap();
        };
        let service = CString::new(service).unwrap();
        let ready = note.clone();
        unsafe {
            let l = xpc::xpc_connection_create_mach_service(service.as_ptr(), std::ptr::null_mut(), LISTENER);
            let accept = RcBlock::new(move |peer: Obj| {
                if !std::ptr::eq(xpc::xpc_get_type(peer), &raw const _xpc_type_connection) {
                    return;
                }
                let (peer, note) = (xpc_retain(peer) as usize, note.clone());
                let hello = std::cell::RefCell::new(None);
                let heard = RcBlock::new(move |m: Obj| {
                    if !xpc::is_message(m) {
                        if let Some((ticket, at)) = hello.take() {
                            let at: Instant = at;
                            note(&format!("closed {ticket} after {} ms", at.elapsed().as_millis()));
                        }
                        return;
                    }
                    let ticket = xpc::text(m, c"ticket").unwrap_or_default();
                    hello.replace(Some((ticket.clone(), Instant::now())));
                    note(&format!("hello {ticket} from {}", xpc::text(m, c"tool").unwrap_or_default()));
                    if let Some(link) = xpc::text(m, c"link") {
                        note(&format!("told {link}"));
                    }
                    // T2 stands for a ticket the app did not give out.
                    let want = CString::new(if ticket == "T2" { "other" } else { &ticket }).unwrap();
                    let note = note.clone();
                    let answer = RcBlock::new(move |r: Obj| {
                        if xpc::is_message(r) {
                            note(&format!("got {}", xpc::text(r, c"link").unwrap_or_default()));
                        }
                    });
                    let ask = xpc::message(&[(c"want", &want)]);
                    xpc_connection_send_message_with_reply(peer as Obj, ask, std::ptr::null_mut(), &answer);
                });
                xpc::xpc_connection_set_event_handler(peer as Obj, &heard);
                xpc::xpc_connection_resume(peer as Obj);
            });
            xpc::xpc_connection_set_event_handler(l, &accept);
            xpc::xpc_connection_resume(l);
            ready("ready");
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    fn domain() -> String {
        format!("gui/{}", unsafe { libc::getuid() })
    }

    /// A temporary launchd job that owns the service. Gone when this is dropped, also after a failed check.
    struct Job {
        label: String,
        log: PathBuf,
    }

    impl Job {
        fn new(dir: &Path, name: &str, identity: &str, identifier: &str) -> Self {
            let program = dir.join(name);
            std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
            let sign = ["--force", "--sign", identity, "--identifier", identifier, "--options", "runtime"];
            let (ok, out) =
                run("/usr/bin/codesign", &[&sign[..], &["--timestamp=none", program.to_str().unwrap()]].concat());
            assert!(ok, "codesign: {out}");
            let label = format!("test.floor.{}.{name}", std::process::id());
            let (log, plist) = (dir.join(format!("{name}.log")), dir.join(format!("{name}.plist")));
            let text = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{}</string><string>--exact</string><string>link::tests::receiver</string><string>--ignored</string></array>
<key>EnvironmentVariables</key><dict><key>RECEIVER_SERVICE</key><string>{label}</string><key>RECEIVER_LOG</key><string>{}</string></dict>
<key>RunAtLoad</key><true/><key>MachServices</key><dict><key>{label}</key><true/></dict></dict></plist>"#,
                program.display(),
                log.display()
            );
            std::fs::write(&plist, text).unwrap();
            let (ok, out) = run("/bin/launchctl", &["bootstrap", &domain(), plist.to_str().unwrap()]);
            assert!(ok, "launchctl bootstrap: {out}");
            let job = Job { label, log };
            // The first run of a newly signed program can take macOS longer than the app would be given.
            for _ in 0..200 {
                if job.heard().contains("ready") {
                    return job;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            panic!("{name} did not start");
        }
        fn heard(&self) -> String {
            std::fs::read_to_string(&self.log).unwrap_or_default()
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            run("/bin/launchctl", &["bootout", &format!("{}/{}", domain(), self.label)]);
        }
    }

    /// macOS may say so while the hello is still being sent.
    #[test]
    fn no_app_is_an_answer_every_time() {
        let (tx, rx) = mpsc::channel();
        let nobody = format!("test.floor.{}.nobody", std::process::id());
        // In rounds, so that it does not ask macOS for everything at once.
        for i in 0..5 {
            for j in 0..40 {
                let tx = tx.clone();
                xpc::offer(&nobody, super::APP, &format!("T{i}.{j}"), LINK.into(), move |why| {
                    tx.send(why.to_string()).unwrap()
                });
            }
            for _ in 0..40 {
                assert_eq!(rx.recv_timeout(Duration::from_secs(4)).unwrap(), "the app is not there");
            }
        }
        assert!(rx.try_recv().is_err(), "each says so once");
    }

    #[test]
    #[ignore = "signs programs and makes temporary launchd jobs"]
    fn only_the_signed_app_gets_the_link_and_only_for_its_own_ticket() {
        let (_, all) = run("/usr/bin/security", &["find-identity", "-v", "-p", "codesigning"]);
        let identity = |kind: &str| {
            all.lines().find(|l| l.contains(kind)).and_then(|l| l.split_whitespace().nth(1)).map(str::to_string)
        };
        let company = identity("Developer ID Application").expect("a Developer ID Application identity");
        let dir = tempfile::tempdir().unwrap();
        // The real requirement, with only the program's name changed, so nothing here can pass for the app.
        let requirement = super::APP.replace("au.com.deverge.millryte", "test.floor.app");
        assert_ne!(requirement, super::APP);
        let offer = |job: &Job, ticket: &str| {
            let (tx, rx) = mpsc::channel();
            xpc::offer(&job.label, &requirement, ticket, LINK.into(), move |why| tx.send(why.to_string()).unwrap());
            rx.recv_timeout(Duration::from_secs(7)).ok()
        };

        let app = Job::new(dir.path(), "app", &company, "test.floor.app");
        assert_eq!(offer(&app, "T1"), None, "the app takes it");
        assert!(app.heard().contains(&format!("got {LINK}")), "{}", app.heard());
        assert_eq!(app.heard().matches("hello T1 from floor").count(), 1);
        assert!(!app.heard().contains("told"), "the hello holds no link");
        // Closed too early, a link can get lost. The app's own clock shows it with one tool, and needs no crowd.
        let heard = (0..20)
            .map(|_| {
                std::thread::sleep(Duration::from_millis(100));
                app.heard()
            })
            .find(|h| h.contains("closed T1"))
            .unwrap_or_else(|| app.heard());
        let open = heard.split("closed T1 after ").nth(1).and_then(|s| s.split(' ').next()?.parse::<u64>().ok());
        assert!(open >= Some(3000), "it stays open after the reply: {heard}");
        let before = app.heard().matches("THE-SECRET").count();
        assert_eq!(offer(&app, "T2").as_deref(), Some("the app did not answer"));
        assert_eq!(app.heard().matches("THE-SECRET").count(), before, "it asked with another ticket");
        drop(app);

        let mut others = vec![
            ("adhoc", "-".to_string(), "test.floor.app"),
            ("launcher", company.clone(), "test.floor.launcher"),
            ("mcp", company.clone(), "test.floor.mcp"),
            ("dev", company, "test.floor.cli"),
        ];
        if let Some(d) = identity("Apple Development") {
            others.push(("development", d, "test.floor.app"));
        }
        for (name, id, identifier) in others {
            let job = Job::new(dir.path(), name, &id, identifier);
            assert_eq!(offer(&job, "T1").as_deref(), Some("what answered is not the app"), "{name}");
            assert!(job.heard().contains("hello T1") && !job.heard().contains("THE-SECRET"), "{name}: {}", job.heard());
        }
    }
}
