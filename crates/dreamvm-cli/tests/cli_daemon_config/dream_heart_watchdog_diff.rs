//! Differential: the `heart` watchdog, against the pinned OTP.
//!
//! ## What this lane pins
//!
//! `-heart` asks OTP's `heart.erl` to start an external watchdog program and
//! beat it. If the beats stop, the watchdog kills whatever is left of the VM
//! and runs `HEART_COMMAND`, which conventionally starts the node again.
//! DREAM previously withheld `-heart` from `init_args` so `heart.erl` took its
//! "not configured" path; it now ships the watchdog program as a
//! compatibility entry and forwards the flag.
//!
//! A watchdog that does not watch is worse than no watchdog, and one that
//! reboots a node the operator deliberately stopped is worse still. Both
//! halves are measured here, on the pinned OTP `erl` and on DREAM's `erl`
//! entry, and the results must match. OTP is the oracle (ADR 0008).
//!
//! | case                    | reboots? | why                                |
//! |-------------------------|----------|------------------------------------|
//! | `init:stop/0`           | no       | a deliberate stop                   |
//! | `init:stop/1`           | no       | a deliberate stop with a status     |
//! | `halt/0`                | yes      | abrupt; the watchdog cannot tell    |
//! | `init:reboot/0`         | yes      | the reboot is the point             |
//! | `SIGKILL` the VM        | yes      | the node died                       |
//! | `SIGSTOP` the VM        | yes      | the node wedged; beats stopped      |
//!
//! The last two are the ones that prove the watchdog works: a test that only
//! checks `heart:set_cmd/1` returns `ok` proves nothing at all. The wedged
//! case additionally checks that the watchdog killed the stopped VM before
//! running the command, so the replacement node does not race the old one.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// `heart.erl` turns `HEART_BEAT_TIMEOUT` into the watchdog's `-ht` option.
/// heart.c accepts 11 and above, so this is the shortest wedge detection the
/// protocol allows.
const BEAT_TIMEOUT: &str = "11";

/// Bound on how long a case that ends the node itself waits for the watchdog.
/// heart's closed-port path gives the node five seconds to finish first, so
/// this is that plus slack. A case that does not reboot spends the whole
/// bound, which is why it is not larger.
const SETTLE: Duration = Duration::from_secs(12);

/// Bound for the wedged case, which cannot resolve until the beat timeout
/// expires and the watchdog's own kill retries finish.
const WEDGE_SETTLE: Duration = Duration::from_secs(60);

/// How the node under test goes away.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ending {
    /// Erlang code ends the node itself.
    Eval(&'static str),
    /// The node is killed outright.
    Kill,
    /// The node is stopped, so its beats stop without it dying.
    Wedge,
}

#[test]
fn heart_watchdog_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let otp_erl = support::tool_bin(&otp_root, "erl");

    let work = support::tempdir("heart-watchdog");
    let entries = work.join("dream-bin");
    std::fs::create_dir(&entries).expect("create DREAM entry directory");
    // The compatibility directory must carry both names: `erl` is the node,
    // and `heart` is what `heart.erl` resolves from the VM-owned PATH.
    for name in ["erl", "heart"] {
        std::os::unix::fs::symlink(support::dream_bin(), entries.join(name))
            .unwrap_or_else(|error| panic!("create DREAM {name} entry: {error}"));
    }

    let cases: &[(&str, Ending)] = &[
        ("init-stop", Ending::Eval("init:stop()")),
        ("init-stop-status", Ending::Eval("init:stop(3)")),
        ("halt", Ending::Eval("halt()")),
        ("init-reboot", Ending::Eval("init:reboot()")),
        ("killed", Ending::Kill),
        ("wedged", Ending::Wedge),
    ];

    let mut otp = BTreeMap::new();
    let mut dream = BTreeMap::new();
    for (label, ending) in cases {
        otp.insert(
            (*label).to_owned(),
            observe(&otp_erl, &work.join("otp").join(label), *ending),
        );
        dream.insert(
            (*label).to_owned(),
            observe(
                &entries.join("erl"),
                &work.join("dream").join(label),
                *ending,
            ),
        );
    }

    // The oracle has to show both answers, or the comparison is vacuous.
    assert!(
        otp.values().any(|row| row.starts_with("rebooted")),
        "the OTP oracle never rebooted; the probe is broken: {otp:#?}"
    );
    assert!(
        otp.values().any(|row| row.starts_with("no-reboot")),
        "the OTP oracle always rebooted; the probe is broken: {otp:#?}"
    );
    assert_eq!(
        otp["wedged"], "rebooted old-node-gone=true",
        "the OTP oracle must kill a wedged node before it runs the command"
    );
    assert_eq!(
        dream, otp,
        "DREAM's heart watchdog must match the pinned OTP.\nDREAM: {dream:#?}\nOTP:   {otp:#?}"
    );
}

/// An owned node under `heart`, in its own process group so that dropping it
/// on any path, including a panic, reaps the node and whatever it left behind.
struct Node {
    child: Child,
}

impl Node {
    fn start(erl: &Path, case: &Path, command: &mut Command) -> Self {
        use std::os::unix::process::CommandExt;
        let child = command
            .process_group(0)
            .current_dir(case)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(
                std::fs::File::create(case.join("stderr.log")).expect("create child stderr file"),
            ))
            .spawn()
            .unwrap_or_else(|error| panic!("start {} under heart: {error}", erl.display()));
        Self { child }
    }

    fn group(&self) -> rustix::process::Pid {
        rustix::process::Pid::from_raw(i32::try_from(self.child.id()).expect("pid fits i32"))
            .expect("a spawned child has a positive pid")
    }

    /// The VM's own OS pid as the guest reported it, accepted only when it is
    /// the owned child or one of its group, so a stale or foreign pid file can
    /// never become a signal target.
    fn vm_pid(&self, pid_file: &Path) -> rustix::process::Pid {
        let reported = wait_for_pid(pid_file).expect("the node never reported its OS pid");
        let pid = i32::try_from(reported)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .expect("the reported OS pid is a valid pid");
        let group = rustix::process::getpgid(Some(pid))
            .unwrap_or_else(|error| panic!("process group of reported pid {reported}: {error}"));
        assert_eq!(
            group,
            self.group(),
            "the reported OS pid {reported} is not in the owned node's process group"
        );
        pid
    }

    fn exit(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().expect("poll the node")
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // A stopped process never reaps itself; the group kill ends it too.
        let _ = rustix::process::kill_process_group(self.group(), rustix::process::Signal::KILL);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The wedge case runs this instead of a bare `touch`: it records the old node's state at the
/// moment the replacement starts. `ps` exits 0 with the state (`T` is still stopped, `Z` is
/// killed and awaiting reaping) or 1 with no row, which means the process is gone. Any other
/// outcome, such as no `ps` at all, publishes nothing, so the case reports no reboot rather than
/// proof the node was gone.
const WEDGE_COMMAND: &str = "pid=$(cat ospid); state=$(ps -o stat= -p \"$pid\"); rc=$?; \
     if [ $rc -eq 0 ]; then echo \"$state\" > rebooted.tmp; \
     elif [ $rc -eq 1 ]; then echo gone > rebooted.tmp; \
     else exit $rc; fi; mv rebooted.tmp rebooted";

/// Start a node under `heart`, end it the requested way, and report whether
/// the watchdog ran `HEART_COMMAND`, how the node ended, and, for the wedge,
/// whether the old node was gone when the replacement started.
///
/// Everything the guest and the watchdog command touch is a relative name in
/// the case directory, which is the node's working directory, so no native
/// path is ever spliced into Erlang source or a shell command.
fn observe(erl: &Path, case: &Path, ending: Ending) -> String {
    std::fs::create_dir_all(case).expect("create case directory");
    let marker = case.join("rebooted");
    let pid_file = case.join("ospid");

    // Report the VM's own OS pid, then either end the node or idle long enough
    // for the harness to end it.
    let report = "{ok, F} = file:open(\"ospid.tmp\", [write]), \
                  io:format(F, \"~s\", [os:getpid()]), file:close(F), \
                  ok = file:rename(\"ospid.tmp\", \"ospid\")";
    let body = match ending {
        Ending::Eval(call) => format!("{report}, timer:sleep(400), {call}."),
        Ending::Kill | Ending::Wedge => format!("{report}, timer:sleep(600000)."),
    };
    let heart_command = if ending == Ending::Wedge {
        WEDGE_COMMAND
    } else {
        "touch rebooted"
    };

    let mut node = Node::start(
        erl,
        case,
        Command::new(erl)
            .arg("-heart")
            .arg("-noshell")
            .arg("-eval")
            .arg(&body)
            .env("HEART_COMMAND", heart_command)
            .env("HEART_BEAT_TIMEOUT", BEAT_TIMEOUT)
            .env("RUST_LOG", "off"),
    );
    let vm = node.vm_pid(&pid_file);

    // The status a self-ending node left with, when it did.
    let mut exit = None;
    match ending {
        // The node ends itself; the watchdog only acts once it is gone, so
        // the bound below starts from there rather than from the launch.
        Ending::Eval(_) => {
            wait_until(SETTLE, || {
                exit = node.exit();
                exit.is_some()
            });
        }
        Ending::Kill => signal(vm, rustix::process::Signal::KILL),
        // A stopped VM is still alive but no longer beats. This is the wedge
        // the watchdog exists for, and the only case where the watchdog has
        // to kill the node itself.
        Ending::Wedge => signal(vm, rustix::process::Signal::STOP),
    }

    let bound = if ending == Ending::Wedge {
        WEDGE_SETTLE
    } else {
        SETTLE
    };
    let rebooted = wait_until(bound, || marker.exists());
    let replaced_over = std::fs::read_to_string(&marker).unwrap_or_default();

    // A missed beat and an unexpected port close both reboot the node. Retain
    // the watchdog's own reason so a failed comparison distinguishes them.
    let stderr = std::fs::read(case.join("stderr.log")).expect("read child stderr");
    if !stderr.is_empty() {
        eprintln!(
            "{} {ending:?}:\n{}",
            erl.display(),
            String::from_utf8_lossy(&stderr)
        );
    }

    let verdict = if rebooted { "rebooted" } else { "no-reboot" };
    match ending {
        Ending::Eval(_) => {
            let exit = exit.unwrap_or_else(|| {
                panic!(
                    "{} did not end itself for {ending:?} within {SETTLE:?}",
                    erl.display()
                )
            });
            format!("{verdict} exit={:?}", exit.code())
        }
        // The wedged node was alive and stopped; only the watchdog can have
        // ended it, and it must have before the replacement started, or the
        // two nodes race.
        Ending::Wedge => {
            let state = replaced_over.trim();
            let old_node_gone = rebooted && (state == "gone" || state.starts_with('Z'));
            format!("{verdict} old-node-gone={old_node_gone}")
        }
        Ending::Kill => verdict.to_owned(),
    }
}

/// Deliver `signal` to the owned VM, which must still be alive.
fn signal(vm: rustix::process::Pid, signal: rustix::process::Signal) {
    rustix::process::kill_process(vm, signal)
        .unwrap_or_else(|error| panic!("signal {signal:?} to the node: {error}"));
}

fn wait_for_pid(pid_file: &Path) -> Option<u32> {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if let Ok(contents) = std::fs::read_to_string(pid_file)
            && let Ok(pid) = contents.trim().parse::<u32>()
        {
            return Some(pid);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

fn wait_until(bound: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + bound;
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// `heart:set_cmd/1`, `get_cmd/0`, and `clear_cmd/0` address the running
/// watchdog, not a stub.
///
/// DREAM answers these three in the interpreter for a node with no heart at
/// all, because `release_handler` calls them on the way to a restart and the
/// unregistered `heart` name would otherwise raise `badarg`. With `-heart`
/// they must reach the real process instead: answering `ok` while the watchdog
/// kept its old command is exactly the silent-stub failure this program is
/// meant not to have. The round trip below also covers the `HEART_COMMAND`
/// fallback that `clear_cmd/0` restores.
///
/// The cycle is repeated because these three calls are the only ones that put
/// two port messages in flight close together. A watchdog that read its input
/// through a buffered reader while polling the raw descriptor would swallow
/// the second message of a coalesced pair and never answer it; `get_cmd/0`
/// blocks on its reply, so the node would hang until the watchdog's own beat
/// timeout killed it. The elapsed bound below is what catches that: the
/// answers are still right, they just never arrive.
#[test]
fn heart_command_round_trip_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let otp_erl = support::tool_bin(&otp_root, "erl");

    let work = support::tempdir("heart-command-round-trip");
    let entries = work.join("dream-bin");
    std::fs::create_dir(&entries).expect("create DREAM entry directory");
    for name in ["erl", "heart"] {
        std::os::unix::fs::symlink(support::dream_bin(), entries.join(name))
            .unwrap_or_else(|error| panic!("create DREAM {name} entry: {error}"));
    }

    let (otp, otp_elapsed) = command_round_trip(&otp_erl);
    let (dream, dream_elapsed) = command_round_trip(&entries.join("erl"));
    assert_eq!(
        otp,
        vec![
            "get0={ok,\"env-cmd\"}".to_owned(),
            "get1={ok,\"my-cmd\"}".to_owned(),
            "get2={ok,\"env-cmd\"}".to_owned(),
        ],
        "the OTP oracle's own round trip changed shape"
    );
    assert_eq!(
        dream, otp,
        "heart's command round trip must reach the running watchdog"
    );
    // This measures the complete child lifetime, including init:stop after
    // the replies above. Bound that lifetime against the watchdog's default
    // 60-second beat timeout without attributing a late exit to get_cmd.
    let bound = (otp_elapsed * 4).max(Duration::from_secs(25));
    assert!(
        dream_elapsed < bound,
        "the command-and-shutdown probe took {dream_elapsed:?} against OTP's \
         {otp_elapsed:?}; watchdog replies match, so inspect command timing \
         and init:stop completion"
    );
}

/// How many set/clear/get cycles one node performs. Enough that a coalesced
/// pair of port messages is reached in practice, cheap enough to stay a
/// two-second test.
const ROUND_TRIPS: usize = 25;

/// Wall bound on one node's whole round-trip run, under the nextest cap and
/// above heart's default 60-second beat timeout so a hung reply is reported
/// here rather than as an anonymous test timeout.
const ROUND_TRIP_WALL: Duration = Duration::from_secs(70);

fn command_round_trip(erl: &Path) -> (Vec<String>, Duration) {
    let started = Instant::now();
    let mut command = Command::new(erl);
    command
        .arg("-heart")
        .arg("-noshell")
        .arg("-eval")
        .arg(format!(
            "lists:foreach(fun(_) -> \
                 ok = heart:set_cmd(\"cycle-cmd\"), \
                 {{ok, _}} = heart:get_cmd(), \
                 ok = heart:clear_cmd(), \
                 {{ok, _}} = heart:get_cmd() \
             end, lists:seq(1, {ROUND_TRIPS})), \
             io:format(\"get0=~p~n\", [heart:get_cmd()]), \
             ok = heart:set_cmd(\"my-cmd\"), \
             io:format(\"get1=~p~n\", [heart:get_cmd()]), \
             ok = heart:clear_cmd(), \
             io:format(\"get2=~p~n\", [heart:get_cmd()]), \
             init:stop()."
        ))
        .env("HEART_COMMAND", "env-cmd")
        .env("RUST_LOG", "off");
    let output = support::output_bounded(&mut command, ROUND_TRIP_WALL);
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "{} did not stop cleanly: {:?}\nstdout={}\nstderr={}",
        erl.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let lines = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("get"))
        .map(str::to_owned)
        .collect();
    (lines, elapsed)
}

/// Wall bound on one scripted watchdog session. The slowest case waits out
/// heart's five-second closed-port grace period.
const WIRE_WALL: Duration = Duration::from_secs(30);

const ACK: u8 = 1;
const SHUT_DOWN: u8 = 3;
const SET_CMD: u8 = 4;
const CLEAR_CMD: u8 = 5;
const GET_CMD: u8 = 6;
const HEART_CMD: u8 = 7;
const PREPARING_CRASH: u8 = 8;
const HEART_BEAT: u8 = 2;

/// One `{packet, 2}` frame: length, operation, body.
fn frame(op: u8, body: &[u8]) -> Vec<u8> {
    let mut out = u16::try_from(1 + body.len())
        .expect("frame fits the wire")
        .to_be_bytes()
        .to_vec();
    out.push(op);
    out.extend_from_slice(body);
    out
}

/// Run a watchdog program with `input` as its entire standard input, and
/// return its raw replies and diagnostics. A framing session ends with
/// `SHUT_DOWN`, so no shell is ever started.
fn watchdog_replies(
    heart: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    input: &[u8],
) -> std::process::Output {
    let work = support::tempdir("heart-wire-input");
    let stdin = work.join("stdin");
    std::fs::write(&stdin, input).expect("write watchdog input");
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg("exec \"$0\" \"$@\" < \"$HEART_WIRE_INPUT\"")
        .arg(heart)
        .args(args)
        .env("HEART_WIRE_INPUT", &stdin)
        .env("RUST_LOG", "off");
    for (name, value) in env {
        command.env(name, value);
    }
    support::output_bounded(&mut command, WIRE_WALL)
}

/// The pinned OTP's `heart` program and a DREAM entry named `heart`, or
/// `None` when no pinned OTP is available.
fn heart_programs(
    label: &str,
) -> Option<(std::path::PathBuf, std::path::PathBuf, support::TempDir)> {
    let otp_root = support::otp_root()?;
    let otp_heart = std::fs::read_dir(&otp_root)
        .expect("read OTP root")
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("bin").join("heart"))
        .find(|path| path.is_file())
        .expect("the pinned OTP ships a heart program");
    let work = support::tempdir(label);
    let dream_heart = work.join("heart");
    std::os::unix::fs::symlink(support::dream_bin(), &dream_heart)
        .expect("create DREAM heart entry");
    Some((otp_heart, dream_heart, work))
}

/// Drop each diagnostic's `program: ctime: ` prefix, which names the program
/// path and the clock.
fn diagnostics(stderr: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(|line| {
            line.splitn(3, ": ")
                .nth(2)
                .unwrap_or(line)
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// The port protocol, spoken to the watchdog program directly: an oversize
/// frame is consumed and ignored, the largest accepted frame is honoured, a
/// command is an OS byte string that ends at its first NUL, and a command too
/// long to send back goes unanswered.
#[test]
fn heart_wire_protocol_matches_otp() {
    let Some((otp_heart, dream_heart, _work)) = heart_programs("heart-wire") else {
        return;
    };

    let latin1 = vec![0xE9_u8; 1024];
    let largest = vec![b'y'; 2047];
    let mut input = Vec::new();
    let mut expected = frame(ACK, &[]);
    for (set, reply) in [
        (vec![b'x'; 2999], b"env-cmd".to_vec()), // over the limit: ignored
        (largest.clone(), largest),
        (latin1.clone(), latin1),
        (b"ab\0cd".to_vec(), b"ab".to_vec()),
    ] {
        input.extend(frame(SET_CMD, &set));
        input.extend(frame(GET_CMD, &[]));
        if set.len() <= 2047 {
            expected.extend(frame(ACK, &[]));
        }
        expected.extend(frame(HEART_CMD, &reply));
    }
    input.extend(frame(CLEAR_CMD, &[]));
    input.extend(frame(GET_CMD, &[]));
    input.extend(frame(SHUT_DOWN, &[]));
    expected.extend(frame(ACK, &[]));
    expected.extend(frame(HEART_CMD, b"env-cmd"));

    let env = [("HEART_COMMAND", "env-cmd")];
    for heart in [&otp_heart, &dream_heart] {
        let out = watchdog_replies(heart, &[], &env, &input);
        assert_eq!(
            out.stdout,
            expected,
            "{} replied differently from the pinned OTP stream",
            heart.display()
        );
    }

    // A command of 2048 bytes cannot be sent back, so the first reply after
    // the initial acknowledgement is the one for the clear that follows.
    let long = "z".repeat(2048);
    let mut input = frame(GET_CMD, &[]);
    input.extend(frame(CLEAR_CMD, &[]));
    input.extend(frame(SHUT_DOWN, &[]));
    let expected = [frame(ACK, &[]), frame(ACK, &[])].concat();
    for heart in [&otp_heart, &dream_heart] {
        let out = watchdog_replies(heart, &[], &[("HEART_COMMAND", &long)], &input);
        assert_eq!(out.stdout, expected, "{}", heart.display());
    }
}

/// The restart path: the diagnostic carries `system()`'s raw wait status, and
/// a VM whose liveness cannot be established (`EPERM`) is not treated as gone.
#[test]
fn heart_restart_diagnostics_match_otp() {
    let Some((otp_heart, dream_heart, work)) = heart_programs("heart-restart") else {
        return;
    };

    let env = [("HEART_COMMAND", "exit 3")];
    let otp = diagnostics(&watchdog_replies(&otp_heart, &[], &env, b"").stderr);
    assert!(
        otp.contains(&"Executed \"exit 3\" -> 768. Terminating.".to_owned()),
        "the OTP oracle changed shape: {otp:?}"
    );
    // The restart must not wait on a helper program: a `date` that never
    // answers, first on PATH, must not delay the diagnostic or the command.
    let shims = work.join("shims");
    std::fs::create_dir(&shims).expect("create shim directory");
    let date = shims.join("date");
    std::fs::write(&date, "#!/bin/sh\nexec sleep 600\n").expect("write date shim");
    std::fs::set_permissions(&date, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("make the shim executable");
    let path = format!(
        "{}:{}",
        shims.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let stuck_date = [("HEART_COMMAND", "exit 3"), ("PATH", path.as_str())];
    let dream = diagnostics(&watchdog_replies(&dream_heart, &[], &stuck_date, b"").stderr);
    assert_eq!(dream, otp);

    // Pid 1 exists but is not ours to signal, unless this runs as root, in
    // which case there is no EPERM to observe and no safe pid to name.
    let init = rustix::process::Pid::from_raw(1).expect("pid 1");
    if rustix::process::test_kill_process(init) != Err(rustix::io::Errno::PERM) {
        eprintln!("SKIP: pid 1 is signalable here; no EPERM target");
        return;
    }
    let otp = diagnostics(&watchdog_replies(&otp_heart, &["-pid", "1"], &env, b"").stderr);
    assert!(
        otp.contains(&"Erlang still alive, kill it".to_owned()),
        "EPERM must not end the wait: {otp:?}"
    );
    let dream = diagnostics(&watchdog_replies(&dream_heart, &["-pid", "1"], &env, b"").stderr);
    assert_eq!(dream, otp);
}

/// While waiting for a crash dump with no time limit, any activity on the
/// port ends the wait, a heartbeat included, and the restart command runs.
#[test]
fn heart_crash_wait_ends_on_any_port_activity() {
    let Some((otp_heart, dream_heart, _work)) = heart_programs("heart-crash-wait") else {
        return;
    };

    let mut input = frame(PREPARING_CRASH, &[]);
    input.extend(frame(HEART_BEAT, &[]));
    for heart in [&otp_heart, &dream_heart] {
        let mut command = Command::new(heart);
        command
            .env("HEART_COMMAND", "exit 3")
            .env("ERL_CRASH_DUMP_SECONDS", "-1")
            .env("RUST_LOG", "off");
        // Standard input stays open, so only the heartbeat can end the wait.
        let run = support::spawn_bounded_with_input(&mut command, &input).wait(WIRE_WALL);
        assert!(!run.timed_out, "{}: {}", heart.display(), run.combined());
        assert!(
            run.stderr.contains("Executed \"exit 3\" -> 768."),
            "{}: {}",
            heart.display(),
            run.combined()
        );
    }
}
