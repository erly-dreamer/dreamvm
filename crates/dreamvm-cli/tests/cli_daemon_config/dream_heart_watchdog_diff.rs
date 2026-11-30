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

/// Wall bound on one scripted watchdog session.
const WIRE_WALL: Duration = Duration::from_secs(20);

/// Speak the port protocol to the watchdog program directly and report what
/// it answers: an oversize frame must be consumed and ignored, a frame of
/// exactly the accepted size must be honoured, a command too long to send back
/// must go unanswered, and the diagnostic after a reboot command must carry
/// the raw `system()` wait status.
fn wire_session(heart: &Path) -> Vec<String> {
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;

    const ACK: u8 = 1;
    const SET_CMD: u8 = 4;
    const CLEAR_CMD: u8 = 5;
    const GET_CMD: u8 = 6;

    fn frame(op: u8, body: &[u8]) -> Vec<u8> {
        let mut out = u16::try_from(1 + body.len())
            .expect("frame fits the wire")
            .to_be_bytes()
            .to_vec();
        out.push(op);
        out.extend_from_slice(body);
        out
    }

    fn spawn(heart: &Path, command: &str) -> Child {
        let child = Command::new(heart)
            .process_group(0)
            .env("HEART_COMMAND", command)
            .env("RUST_LOG", "off")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("start {}: {error}", heart.display()));
        // Bound the session: a watchdog that stops answering must fail here.
        let pid =
            rustix::process::Pid::from_raw(i32::try_from(child.id()).expect("pid")).expect("pid");
        std::thread::spawn(move || {
            std::thread::sleep(WIRE_WALL);
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        });
        child
    }

    fn read_frame(out: &mut impl Read) -> (u8, Vec<u8>) {
        let mut header = [0_u8; 2];
        out.read_exact(&mut header).expect("watchdog reply header");
        let mut payload = vec![0_u8; usize::from(u16::from_be_bytes(header))];
        out.read_exact(&mut payload).expect("watchdog reply body");
        (payload[0], payload.split_off(1))
    }

    let mut transcript = Vec::new();

    let mut child = spawn(heart, "env-cmd");
    let mut input = child.stdin.take().expect("stdin");
    let mut output = child.stdout.take().expect("stdout");
    assert_eq!(read_frame(&mut output).0, ACK, "initial acknowledgement");

    // A frame over the limit sets nothing, whatever its operation says.
    input.write_all(&frame(SET_CMD, &vec![b'x'; 2999])).unwrap();
    input.write_all(&frame(GET_CMD, &[])).unwrap();
    let (op, body) = read_frame(&mut output);
    transcript.push(format!(
        "oversize-set -> op {op} {}",
        String::from_utf8_lossy(&body)
    ));

    // The largest accepted frame is the operation byte plus 2047 bytes.
    input.write_all(&frame(SET_CMD, &vec![b'y'; 2047])).unwrap();
    let (op, _) = read_frame(&mut output);
    transcript.push(format!("max-set -> op {op}"));
    input.write_all(&frame(GET_CMD, &[])).unwrap();
    let (op, body) = read_frame(&mut output);
    transcript.push(format!("max-get -> op {op} len {}", body.len()));
    drop(input);
    child.wait().expect("watchdog exit");

    // A command of 2048 bytes cannot be sent back, so the next frame the VM
    // sees is the acknowledgement of the clear that follows.
    let mut child = spawn(heart, &"z".repeat(2048));
    let mut input = child.stdin.take().expect("stdin");
    let mut output = child.stdout.take().expect("stdout");
    read_frame(&mut output);
    input.write_all(&frame(GET_CMD, &[])).unwrap();
    input.write_all(&frame(CLEAR_CMD, &[])).unwrap();
    let (op, body) = read_frame(&mut output);
    transcript.push(format!("long-command -> op {op} len {}", body.len()));
    drop(input);
    child.wait().expect("watchdog exit");

    // The reboot diagnostic reports system()'s raw wait status: exit 3 is 768.
    let mut child = spawn(heart, "exit 3");
    let input = child.stdin.take().expect("stdin");
    drop(input);
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("watchdog diagnostics");
    child.wait().expect("watchdog exit");
    let executed = stderr
        .lines()
        .find(|line| line.contains("Executed"))
        .unwrap_or("no Executed line");
    transcript.push(format!(
        "reboot -> {}",
        executed
            .split_once(": Executed")
            .map_or(executed, |(_, rest)| rest.trim_start())
    ));
    transcript
}

#[test]
fn heart_wire_protocol_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let otp_heart = std::fs::read_dir(&otp_root)
        .expect("read OTP root")
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("bin").join("heart"))
        .find(|path| path.is_file())
        .expect("the pinned OTP ships a heart program");

    let work = support::tempdir("heart-wire");
    let dream_heart = work.join("heart");
    std::os::unix::fs::symlink(support::dream_bin(), &dream_heart)
        .expect("create DREAM heart entry");

    let otp = wire_session(&otp_heart);
    assert_eq!(
        otp,
        vec![
            "oversize-set -> op 7 env-cmd".to_owned(),
            "max-set -> op 1".to_owned(),
            format!("max-get -> op 7 len {}", 2047),
            "long-command -> op 1 len 0".to_owned(),
            "reboot -> \"exit 3\" -> 768. Terminating.".to_owned(),
        ],
        "the OTP oracle's wire behaviour changed shape"
    );
    assert_eq!(wire_session(&dream_heart), otp);
}
