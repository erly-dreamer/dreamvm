#![cfg(feature = "beam")]

//! Pinned-OTP differential: a `badsig` port exit must kill its non-trapping
//! owner even when that owner is blocked waiting for an io reply.
//!
//! The same real `.beam` module, compiled once by the `mise.toml`-pinned
//! `erlc`, runs on C BEAM (the oracle) and on DREAM's scheduler (the subject).
//! Both must answer `{badsig, no}`.
//!
//! `io:format(Device, Format, Args)` is the shared blocking construct: OTP's
//! `lib/stdlib/src/io.erl` `request/3` sends
//! `{io_request, From, ReplyAs, {put_chars, unicode, io_lib, format, [F, A]}}`
//! and waits for the reply, and DREAM's native `io:format/3` sends the same
//! envelope and parks on a trap future. Pointing it at a process that never
//! replies blocks the caller on both, which puts DREAM's owner in exactly the
//! `TrapWaiting` state `interrupt_trap_with_exit_signal` serves. The blackhole
//! announces the request it will never answer, so the badsig is sent only once
//! the owner is genuinely blocked -- no sleep, no race.
//!
//! OTP authority: `erts/emulator/beam/io.c` `badsig_received` -> `send_badsig`
//! routes the `badsig` exit to `ERTS_PORT_GET_CONNECTED(prt)` (the OWNER),
//! whoever sent the malformed bang-op message;
//! `erl_proc_sig_queue.c::handle_exit_signal` then makes the ordinary
//! receiver-owned trap_exit decision, which for a non-trapping owner is death.
//!
//! DREAM used to answer `{normal, yes}` here: the trap-interrupt drain popped
//! the queued `Signal::PortExit`, matched only `Signal::Exit`, dropped it, and
//! resumed the owner -- which ran the rest of its function and exited `normal`.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term;

const MODULE: &str = "port_badsig_parked_owner";

/// `run/0` answers `{DownReason, Resumed}`.
///
/// `Resumed` is read only after the DOWN has arrived. The owner's `resumed`
/// send and its exit come from the same process, so anything it sent is already
/// in the mailbox by then and `after 0` is exact rather than a timing guess.
const SOURCE: &str = "\
-module(port_badsig_parked_owner).
-export([run/0, victim/2, blackhole/1]).

run() ->
    Parent = self(),
    Black = spawn(?MODULE, blackhole, [Parent]),
    Victim = spawn(?MODULE, victim, [Parent, Black]),
    Port = receive {port, P} -> P after 10000 -> exit(no_port) end,
    MRef = erlang:monitor(process, Victim),
    receive io_request_seen -> ok after 10000 -> exit(no_io_request) end,
    erlang:send(Port, not_a_valid_port_message),
    Down = receive
               {'DOWN', MRef, process, Victim, R} -> R
           after 10000 -> no_down
           end,
    Resumed = receive resumed -> yes after 0 -> no end,
    {Down, Resumed}.

victim(Parent, Black) ->
    Port = erlang:open_port({spawn_executable, \"/bin/cat\"}, []),
    Parent ! {port, Port},
    io:format(Black, \"a reply that never comes~n\", []),
    Parent ! resumed.

blackhole(Parent) ->
    receive
        {io_request, _From, _ReplyAs, _Request} ->
            Parent ! io_request_seen,
            blackhole(Parent);
        _Other ->
            blackhole(Parent)
    end.
";

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-portbadsig-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock is after the epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

fn compile(erlc: &Path, dir: &Path) {
    let erl = dir.join(format!("{MODULE}.erl"));
    std::fs::write(&erl, SOURCE).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {MODULE}");
}

/// Run the compiled module on C BEAM and return its printed answer.
fn otp_oracle(erl: &Path, dir: &Path) -> String {
    let out = Command::new(erl)
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args([
            "-eval",
            &format!("io:format(\"~p\", [{MODULE}:run()]), halt()."),
        ])
        .output()
        .expect("spawn the pinned OTP oracle");
    assert!(
        out.status.success(),
        "OTP oracle failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Run the same `.beam` on DREAM's scheduler and return `run/0`'s value.
fn dream_subject(dir: &Path) -> Term {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = rt.enter();

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    for name in ["otp/erlang", "otp/io"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned I/O wrapper");
        let module = lower(&repr, &bifs).expect("lower pinned I/O wrapper");
        sched
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate pinned I/O wrapper");
    }
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{MODULE}.beam"))).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(&repr, &bifs).expect("lower .beam");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("project owned port result");
            }
            RunResult::Exception(pid, err) if pid == entry => panic!("entry raised: {err:?}"),
            // Every process is parked on the port reader task or a timer.
            RunResult::Drained => sched.park_for_io_public(5),
            _ => {}
        }
    }
    panic!("`{MODULE}:run/0` did not terminate within 60s")
}

/// Render a DREAM term the way `io:format(\"~p\", [T])` renders it, for the
/// two-atom tuple this differential produces.
fn render_pair(value: &Term) -> String {
    let Term::Tuple(fields) = value else {
        panic!("expected a 2-tuple, got {value:?}");
    };
    assert_eq!(fields.len(), 2, "expected a 2-tuple, got {value:?}");
    let atom = |t: &Term| match t {
        Term::Atom(a) => a.as_str().to_owned(),
        other => panic!("expected an atom, got {other:?}"),
    };
    format!("{{{},{}}}", atom(&fields[0]), atom(&fields[1]))
}

#[test]
fn a_port_badsig_kills_an_io_blocked_owner_exactly_as_c_beam_does() {
    let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("the differential oracle must be the pinned OTP");
    otp.require_canonical_beam()
        .expect("the differential oracle must be C BEAM");
    assert!(
        Path::new("/bin/cat").exists(),
        "this differential needs /bin/cat to own a port"
    );
    let erlc = otp.executable("erlc").expect("pinned erlc");
    let erl = otp.executable("erl").expect("pinned erl");

    let dir = unique_tmpdir("io-blocked-owner");
    compile(&erlc, &dir);

    let oracle = otp_oracle(&erl, &dir);
    assert_eq!(
        oracle, "{badsig,no}",
        "C BEAM must kill the io-blocked owner with the port's reason and run nothing after \
         the blocking call"
    );

    let observed = render_pair(&dream_subject(&dir));
    assert_eq!(
        observed, oracle,
        "DREAM must match C BEAM: `{observed}` means the queued port exit was dropped by the \
         trap-interrupt drain and the owner resumed into the code after `io:format/3`"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
