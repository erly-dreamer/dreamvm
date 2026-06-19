//! Probe: OTP's `tftp` (RFC 1350) transfers a real file end-to-end on DREAM,
//! server *and* client both in-VM, over the `gen_udp` stack -- byte-identical
//! to OTP 29.0.1.
//!
//! ## What this proves
//!
//! `tftp` is the cleanest available end-to-end exercise of DREAM's UDP stack:
//! both the server and the client live in OTP (`lib/tftp/src/tftp_engine.erl`),
//! so a single in-VM driver spins up a loopback daemon and drives a client
//! against it, and the whole RRQ/WRQ/DATA/ACK/ERROR packet exchange happens
//! over `gen_udp` inside DREAM.
//!
//! The transfer exercises every UDP path that matters:
//!
//! - `gen_udp:open(0, [binary,{active,once},{ip,{127,0,0,1}},{reuseaddr,true}])`
//!   for the daemon listener and each per-transfer server/client socket
//!   (`tftp_engine.erl:157`, `:763`, `open_free_port`).
//! - `inet:port(Socket)` to recover the ephemeral bound port
//!   (`tftp_engine.erl:159`).
//! - active-mode `{udp, Socket, IP, Port, Bin}` delivery into the daemon and
//!   transfer loops, re-armed with `inet:setopts(Socket, [{active, once}])`
//!   after every datagram (`tftp_engine.erl:230`).
//! - `gen_udp:send(Socket, RemoteHost, RemotePort, IoList)` for each DATA /
//!   ACK / ERROR packet (`tftp_engine.erl:885`).
//! - `gen_udp:close/1` on teardown (`tftp_engine.erl:755`).
//!
//! ## The transfer matrix
//!
//! Four payloads chosen to pin the RFC 1350 block arithmetic:
//!
//! - `small` (16 bytes): one short DATA block; transfer ends because the block
//!   is < 512 bytes.
//! - `exact512` (512 bytes): one full DATA block then a *zero-length* DATA
//!   block to signal end-of-file -- the 512-byte boundary case where the final
//!   block is empty (RFC 1350 sec. 2).
//! - `multi` (1500 bytes): three DATA blocks (512 + 512 + 476), exercising
//!   block-number rollover 1->2->3 and ACK sequencing.
//! - `empty` (0 bytes): a single zero-length DATA block.
//!
//! For each, the driver `write_file`s the binary to the daemon (an absolute
//! path under a unique tmpdir, so the default `tftp_file` server callback
//! writes nothing into cwd), then `read_file`s it back as a `binary` and
//! asserts the round-tripped bytes are identical. It also probes the
//! file-not-found error: reading a never-written name returns
//! `{error,{client_open,enoent,"no such file or directory"}}`.
//!
//! The driver collapses every result into a single `~p`-rendered binary and
//! the test asserts it equals the OTP 29.0.1 reference (captured by running
//! the identical driver under `mise exec -- erl`). If it matches, DREAM's
//! `gen_udp` stack carries a real file-transfer protocol end-to-end,
//! server-and-client, byte-for-byte like C BEAM.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/tftp/src/tftp.erl:372-404` -- `read_file/3` / `write_file/3` ->
//!   `tftp_engine:client_start/4`.
//! - `lib/tftp/src/tftp.erl:435` -- `start/1` -> `tftp_engine:daemon_start/1`.
//! - `lib/tftp/src/tftp.erl:443` -- `info/1` (the `{port, _}` proplist).
//! - `lib/tftp/src/tftp_engine.erl:153-296` -- `daemon_init` / `daemon_loop`
//!   (the `gen_udp:open` + active-once `{udp,_}` receive loop).
//! - `lib/tftp/src/tftp_engine.erl:758-796` -- `open_free_port`
//!   (per-transfer ephemeral `gen_udp:open(0, _)`).
//! - `lib/tftp/src/tftp_engine.erl:885` -- `gen_udp:send/4` (every packet).
//! - `lib/tftp/src/tftp_binary.erl` -- the `binary` client callback (returns
//!   the read payload as one binary; takes the write payload as a binary).
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1 (which ships the tftp app). Without it
//! the test prints a "skip" line and exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// Serialize the socket-bearing probes. DREAM's inet layer keeps
/// process-global async-completion inboxes and a socket-delivery registry;
/// running two socket tests on parallel cargo threads lets one scheduler drain
/// the other's in-flight UDP deliveries. A process-wide guard makes the socket
/// tests deterministic (same rationale as `eldap_ber_encode_probe.rs`).
fn socket_test_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------
// The driver. `run/1` takes the tmpdir (a charlist) where the default
// `tftp_file` server callback should land its files, starts a loopback daemon,
// recovers its ephemeral port via tftp:info/1, then write/read round-trips four
// payloads plus a file-not-found read. Absolute remote filenames keep the
// transfer hermetic regardless of the VM's cwd.
// ---------------------------------------------------------------------------
const DRIVER_SRC: &str = r#"-module(tftp_xfer_probe).
-export([run/1]).

run(Dir) ->
    {ok, Daemon} = tftp:start([{port, 0},
                               {udp, [{ip, {127,0,0,1}}]},
                               {debug, none}]),
    {ok, Info} = tftp:info(Daemon),
    Port = proplists:get_value(port, Info),
    COpts = [{host, "127.0.0.1"}, {port, Port}],

    Small = <<"hello tftp world">>,
    Exact = list_to_binary(lists:duplicate(512, $A)),
    Multi = list_to_binary([ (X rem 256) || X <- lists:seq(1, 1500) ]),
    Empty = <<>>,

    R1 = rt(Dir, "small",    Small, COpts),
    R2 = rt(Dir, "exact512", Exact, COpts),
    R3 = rt(Dir, "multi",    Multi, COpts),
    R4 = rt(Dir, "empty",    Empty, COpts),

    %% Read a name that was never written -> file-not-found error.
    ErrPath = Dir ++ "/nope_never",
    ErrRes = tftp:read_file(ErrPath, binary, COpts),

    iolist_to_binary(io_lib:format("~p", [{R1, R2, R3, R4, {err, ErrRes}}])).

%% Write the payload, read it back as a binary, and report (write-result,
%% does-the-read-binary-match-the-payload). Collapsing to a bool keeps the
%% golden string independent of payload size while still proving byte-equality.
rt(Dir, Name, Bin, COpts) ->
    Path = Dir ++ "/" ++ Name,
    W = tftp:write_file(Path, Bin, COpts),
    R = case tftp:read_file(Path, binary, COpts) of
            {ok, Got} -> {read_ok, Got =:= Bin};
            Other     -> Other
        end,
    {Name, W, R}.
"#;

// OTP 29.0.1 reference: the `~p` rendering of `tftp_xfer_probe:run/1`. Captured
// by running the identical driver under `mise exec -- erl` (see module
// docstring). write_file returns `{ok, ByteCount}`; the read round-trips
// byte-for-byte (`{read_ok, true}`); the missing-file read surfaces
// `{error,{client_open,enoent,"no such file or directory"}}`.
//
// The `,\n ` soft-wraps are part of the OTP reference: the `~p` pretty-printer
// breaks the outer tuple across lines at the same columns C BEAM does, so the
// golden string carries the exact wrapped bytes (`,10,32` in the OTP output).
// DREAM reproducing them verbatim is itself corroboration that DREAM's `~p`
// line-breaking matches C BEAM.
const REFERENCE: &str = "{{\"small\",{ok,16},{read_ok,true}},\n \
{\"exact512\",{ok,512},{read_ok,true}},\n \
{\"multi\",{ok,1500},{read_ok,true}},\n \
{\"empty\",{ok,0},{read_ok,true}},\n \
{err,{error,{client_open,enoent,\"no such file or directory\"}}}}";

// ---------------------------------------------------------------------------
// Harness helpers (same shape as eldap_ber_encode_probe.rs).
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "tftp_xfer_probe_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

/// Drive the scheduler until `entry` exits. Polls on a tight cadence so async
/// UDP completions land promptly; generous wall-clock bound so a genuine hang
/// still surfaces as a failure rather than spinning forever.
fn drive_to_exit_timed(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("probe exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("probe raised: {exc:?}"));
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err("tftp transfer probe did not exit within 60s".into());
        }
    }
}

/// Build a charlist Term (Erlang string) from a path, for passing the tmpdir
/// into `run/1`.
fn charlist(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

/// `tftp` transfers all four payloads end-to-end (server + client in-VM, over
/// `gen_udp`) and reports the file-not-found error byte-identically to OTP
/// 29.0.1.
#[test]
fn tftp_transfers_files_over_gen_udp_byte_identical_to_otp() {
    let _guard = socket_test_guard();
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    let dir = unique_tmpdir("tftp-xfer");
    compile(&erlc, &dir, "tftp_xfer_probe", DRIVER_SRC);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    // A live tokio reactor so the gen_udp open/send/active-recv completions are
    // pumped.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _rt_guard = runtime.handle().enter();

    // Boot the kernel: tftp leans on gen_udp + inet + the autoloader.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before tftp transfer probe");

    let probe_bytes =
        std::fs::read(dir.join("tftp_xfer_probe.beam")).expect("read tftp driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse tftp driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower tftp driver module");
    sched.register_module(std::sync::Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let dir_arg = charlist(&dir.to_string_lossy());
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![dir_arg],
        },
        SpawnOpts::default(),
    );

    let result =
        drive_to_exit_timed(&mut sched, &entry).expect("tftp transfer probe must complete");
    let rendered = match result.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => panic!("tftp_xfer_probe:run/1 must return a binary; got {other:?}"),
    };

    assert_eq!(
        rendered, REFERENCE,
        "tftp file transfer over gen_udp diverged from OTP 29.0.1"
    );
}
