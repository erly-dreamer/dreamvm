//! Differential: the `heart` watchdog, against pinned OTP 29.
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
        dream, otp,
        "DREAM's heart watchdog must match OTP 29.\nDREAM: {dream:#?}\nOTP:   {otp:#?}"
    );
}

/// Start a node under `heart`, end it the requested way, and report whether
/// the watchdog ran `HEART_COMMAND` and whether the node survived.
fn observe(erl: &Path, case: &Path, ending: Ending) -> String {
    std::fs::create_dir_all(case).expect("create case directory");
    let marker = case.join("rebooted");
    let pid_file = case.join("ospid");
    let stderr_file = case.join("stderr.log");

    // Report the VM's own OS pid, then either end the node or idle long enough
    // for the harness to end it.
    let body = match ending {
        Ending::Eval(call) => format!(
            "{{ok, F}} = file:open(\"{}\", [write]), io:format(F, \"~s\", [os:getpid()]), \
             file:close(F), timer:sleep(400), {call}.",
            pid_file.display()
        ),
        Ending::Kill | Ending::Wedge => format!(
            "{{ok, F}} = file:open(\"{}\", [write]), io:format(F, \"~s\", [os:getpid()]), \
             file:close(F), timer:sleep(600000).",
            pid_file.display()
        ),
    };

    let mut node = Command::new(erl)
        .arg("-heart")
        .arg("-noshell")
        .arg("-eval")
        .arg(&body)
        .env("HEART_COMMAND", format!("touch {}", marker.display()))
        .env("HEART_BEAT_TIMEOUT", BEAT_TIMEOUT)
        .env("RUST_LOG", "off")
        .current_dir(case)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(&stderr_file).expect("create child stderr file"),
        ))
        .spawn()
        .unwrap_or_else(|error| panic!("start {} under heart: {error}", erl.display()));

    let os_pid = wait_for_pid(&pid_file)
        .unwrap_or_else(|| panic!("{} never reported its OS pid", erl.display()));

    let eval_terminated = match ending {
        // The node ends itself; the watchdog only acts once it is gone, so
        // the bound below starts from there rather than from the launch.
        Ending::Eval(_) => wait_until(SETTLE, || node.try_wait().ok().flatten().is_some()),
        Ending::Kill => {
            signal(os_pid, rustix::process::Signal::KILL);
            true
        }
        // A stopped VM is still alive but no longer beats. This is the wedge
        // the watchdog exists for, and the only case where the watchdog has
        // to kill the node itself.
        Ending::Wedge => {
            signal(os_pid, rustix::process::Signal::STOP);
            true
        }
    };

    let bound = if ending == Ending::Wedge {
        WEDGE_SETTLE
    } else {
        SETTLE
    };
    let rebooted = wait_until(bound, || marker.exists());
    // Sampled before the harness cleans up, so a wedged node that is already
    // gone can only have been killed by the watchdog.
    let node_gone = node.try_wait().ok().flatten().is_some();
    // Whatever is left of the node must be gone before the next case starts.
    signal(os_pid, rustix::process::Signal::KILL);
    drain(&mut node);
    // A missed beat and an unexpected port close both reboot the node. Retain
    // the watchdog's own reason so a failed comparison distinguishes them.
    let stderr = std::fs::read(&stderr_file).expect("read child stderr");
    if !stderr.is_empty() {
        eprintln!(
            "{} {ending:?}:\n{}",
            erl.display(),
            String::from_utf8_lossy(&stderr)
        );
    }

    // Check after cleanup so a failed deliberate stop leaves no child behind.
    // A later watchdog kill does not prove the eval ended the node itself.
    assert!(
        eval_terminated,
        "{} did not terminate for {ending:?} within {SETTLE:?}",
        erl.display()
    );

    let verdict = if rebooted { "rebooted" } else { "no-reboot" };
    match ending {
        // The wedged node was alive and stopped; only the watchdog can have
        // ended it, and it must have, or the replacement races the old node.
        Ending::Wedge => format!("{verdict} old-node-gone={node_gone}"),
        _ => verdict.to_owned(),
    }
}

fn signal(os_pid: u32, signal: rustix::process::Signal) {
    if let Some(pid) = i32::try_from(os_pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, signal);
    }
}

/// A stopped process never reaps, so make sure it is not left behind.
fn drain(node: &mut Child) {
    let _ = node.kill();
    let _ = node.wait();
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

fn command_round_trip(erl: &Path) -> (Vec<String>, Duration) {
    let started = Instant::now();
    let output = Command::new(erl)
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
        .env("RUST_LOG", "off")
        .output()
        .unwrap_or_else(|error| panic!("run {}: {error}", erl.display()));
    let lines = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("get"))
        .map(str::to_owned)
        .collect();
    (lines, started.elapsed())
}
