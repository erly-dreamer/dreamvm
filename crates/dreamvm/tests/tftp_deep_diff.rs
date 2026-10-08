//! Deep differential probe: OTP's `tftp` (RFC 1350) sustained multi-block
//! transfers, server *and* client both in-VM over `gen_udp`, byte-identical to
//! OTP 29.0.5.
//!
//! ## What this proves (beyond `tftp_transfer_diff.rs`)
//!
//! The baseline probe round-trips four small payloads (<= 1500 bytes, <= 3
//! DATA blocks). This one drives the block-number protocol *hard*:
//!
//! - `big` (700000 bytes): 1367 full 512-byte DATA blocks + a 656-byte final
//!   block -- sustained block sequencing 1..1368, every ACK matched, no
//!   dropped / duplicated / reordered block. The payload is
//!   `crypto:strong_rand_bytes/1`, but the result is collapsed to an md5
//!   self-check (`md5(read) =:= md5(written)`) so the rendered golden is stable
//!   regardless of the random content -- it is `true` iff the 1368-block
//!   transfer is byte-exact.
//! - `exactmulti` (8192 bytes = 16 * 512): an exact multiple of the block size,
//!   so the transfer ends with a *terminating zero-length* DATA block after a
//!   whole number of full blocks (RFC 1350 sec. 2) -- the boundary the baseline
//!   only hit at one block (`exact512`), here at sixteen.
//! - `ascii` (netascii mode): the `tftp_binary` callback rejects `netascii`
//!   unless the host reports native-ASCII line endings, and on a unix host
//!   `os:type()` is `{unix, _}` so `is_native_ascii()` is `false`. The probe
//!   asserts DREAM reproduces the exact rejection
//!   (`{error,{client_prepare,error,{badop,"Illegal mode netascii"}}}`) -- i.e.
//!   DREAM's `os:type()` returns the unix shape the callback keys off.
//! - file-not-found: reading a never-written name returns
//!   `{error,{client_open,enoent,"no such file or directory"}}`.
//!
//! A match proves DREAM's `gen_udp` stack carries a large, sustained RFC 1350
//! transfer end-to-end -- server and client -- with the block arithmetic
//! byte-for-byte like C BEAM.
//!
//! ## OTP source (pinned 29.0.5)
//!
//! - `lib/tftp/src/tftp_engine.erl:652,700` -- `NextBlockNo = (BlockNo + 1) rem
//!   65536` (the block-number sequencing).
//! - `lib/tftp/src/tftp_binary.erl:175-180,224-238` -- `handle_mode/2` +
//!   `is_native_ascii/0` (the netascii rejection on a unix host).
//!
//! ## Skips when OTP is unavailable
//!
//! OTP discovery uses `DREAM_OTP_ROOT` or `erl` on `PATH`.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::{
    BootExecutor, RunResult, Scheduler, SchedulerExitReason, SpawnOpts,
    kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const DRIVER_SRC: &str = r#"-module(tftp_deep_probe).
-export([run/1]).

run(Dir) ->
    {ok, Daemon} = tftp:start([{port, 0},
                               {udp, [{ip, {127,0,0,1}}]},
                               {debug, none}]),
    {ok, Info} = tftp:info(Daemon),
    Port = proplists:get_value(port, Info),
    COpts = [{host, "127.0.0.1"}, {port, Port}],

    Big = crypto:strong_rand_bytes(700000),
    ExactMulti = list_to_binary(lists:duplicate(8192, $Z)),
    Ascii = <<"line one and line two and some more ascii text here padded out">>,

    RBig = rt(Dir, "big", Big, binary, COpts),
    RExact = rt(Dir, "exactmulti", ExactMulti, binary, COpts),
    RAscii = rt(Dir, "ascii", Ascii, netascii, COpts),

    ErrPath = Dir ++ "/nope_never",
    ErrRes = tftp:read_file(ErrPath, binary, COpts),

    iolist_to_binary(io_lib:format("~p", [{RBig, RExact, RAscii, {err, ErrRes}}])).

rt(Dir, Name, Bin, Mode, COpts0) ->
    COpts = case Mode of
                netascii -> [{"mode", "netascii"} | COpts0];
                _ -> COpts0
            end,
    Path = Dir ++ "/" ++ Name,
    W = tftp:write_file(Path, Bin, COpts),
    R = case tftp:read_file(Path, binary, COpts) of
            {ok, Got} -> {read_md5_match, erlang:md5(Got) =:= erlang:md5(Bin), byte_size(Got)};
            Other -> Other
        end,
    {Name, W, R}.
"#;

// OTP 29.0.5 reference: the `~p` rendering of `tftp_deep_probe:run/1`. Captured
// by running the identical driver under `mise exec -- erl`. The big transfer
// round-trips byte-exact (`{read_md5_match,true,700000}`); the exact-multiple
// transfer terminates with a zero-length block (`{read_md5_match,true,8192}`);
// netascii is rejected by the binary callback on a unix host; the missing-file
// read surfaces enoent. The `,\n ` / `,\n  ` soft-wraps are part of the OTP
// reference -- the `~p` pretty-printer breaks the nested tuples at the same
// columns C BEAM does.
const REFERENCE: &str = "{{\"big\",{ok,700000},{read_md5_match,true,700000}},\n \
{\"exactmulti\",{ok,8192},{read_md5_match,true,8192}},\n \
{\"ascii\",\n  \
{error,{client_prepare,error,{badop,\"Illegal mode netascii\"}}},\n  \
{error,{client_prepare,error,{badop,\"Illegal mode netascii\"}}}},\n \
{err,{error,{client_open,enoent,\"no such file or directory\"}}}}";

// ---------------------------------------------------------------------------
// Harness helpers (same shape as tftp_transfer_diff.rs).
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    support::otp_executable(otp_root, "erlc")
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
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
        name: "tftp_deep_probe_kernel_boot".into(),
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
/// UDP completions land promptly; generous wall-clock bound (the 1368-block
/// transfer is large) so a genuine hang still surfaces as a failure rather than
/// spinning forever.
fn drive_to_exit_timed(
    sched: &mut Scheduler,
    entry: &dreamvm_term::Pid,
) -> Result<dreamvm_term::OwnedTerm, String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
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
            return Err("tftp deep probe did not exit within 120s".into());
        }
    }
}

/// Build a portable charlist (Erlang string) from a path, for passing the tmpdir
/// into `run/1`.
fn charlist(s: &str) -> EtfTerm {
    EtfTerm::List {
        elements: s.chars().map(|ch| EtfTerm::Integer(ch as i32)).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

/// `tftp` transfers a 1368-block file (plus an exact-multiple and the netascii
/// rejection and a file-not-found) end-to-end over `gen_udp`, server and client
/// in-VM, byte-identical to OTP 29.0.5.
#[test]
fn tftp_sustained_multiblock_transfer_byte_identical_to_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let erlc = erlc_path(&otp_root);
    let ebins = otp_ebin_dirs(&otp_root);

    let dir = unique_tmpdir("tftp-deep");
    compile(&erlc, &dir, "tftp_deep_probe", DRIVER_SRC);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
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

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("kernel application descriptor admits its authored atoms");
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before tftp deep probe");

    let probe_bytes =
        std::fs::read(dir.join("tftp_deep_probe.beam")).expect("read tftp driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse tftp driver .beam");
    let module: DreamModule =
        lower(&repr, &dreamvm::build_bif_table()).expect("lower tftp driver module");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("portable test module activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let dir_arg = charlist(&dir.to_string_lossy());
    let entry_point = sched
        .prepare_selected_direct_entry(run_fn, &[dir_arg])
        .expect("portable tmpdir entry argument");
    let entry = sched.spawn_activated_module(module.clone(), entry_point, SpawnOpts::default());

    let result = drive_to_exit_timed(&mut sched, &entry).expect("tftp deep probe must complete");
    let result = dreamvm_etf::owned_to_etf(result).expect("result has portable ETF projection");
    let rendered = match &result {
        EtfTerm::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => panic!("tftp_deep_probe:run/1 must return a binary; got {other:?}"),
    };

    assert_eq!(
        rendered, REFERENCE,
        "tftp sustained multi-block transfer over gen_udp diverged from OTP 29.0.5"
    );
}
