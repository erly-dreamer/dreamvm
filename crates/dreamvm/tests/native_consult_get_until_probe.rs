//! KA-3 proof: the `get_until` VM-apply trampoline through the bare-VM NATIVE
//! erly file device.
//!
//! ## The path under test
//!
//! `file:consult/1` / `file:path_consult/2` / `net_adm:host_file/0` read terms
//! from a file by opening it and driving `io:read(Fd, '')`, which sends one
//! `{get_until, unicode, Prompt, erl_scan, tokens, [1]}` io_request per term
//! (`lib/stdlib/src/io.erl:709`). The io-server applies a tokenizer over each
//! read chunk until it returns `{stop, Result, Buf}`.
//!
//! On the EXPLICITLY-INSTALLED native erly host (`install_file_server_2`, the
//! bare-VM path -- NOT the kernel-boot OTP `file_io_server.beam`) that apply is
//! the KA-3 VM-apply trampoline (Lane D1): the device yields `request_apply`,
//! DREAM's `HostOp::ApplyMfa` drain spawns a transient process to evaluate
//! `catch Mod:Func(Args)`, and the captured outcome is routed back into the
//! device, which resumes the loop and replies to the caller.
//!
//! ## The apply OTP's `file_io_server` makes (file_io_server.erl:362-364, 621)
//!
//! ```erlang
//! io_request({get_until,Enc,_Prompt,Mod,Func,XtraArgs}, State) ->
//!     get_chars(io_lib, get_until, {Mod, Func, XtraArgs}, Enc, State);
//! ...
//! get_chars_apply(Mod, Func, XtraArg, S0, Enc, ...) ->
//!     case catch Mod:Func(S0, Data1, Enc, XtraArg) of ...
//! ```
//!
//! i.e. the io-server applies `io_lib:get_until(S0, Data1, Enc, {Mod,Func,Xtra})`
//! -- NOT `Mod:Func(...)` directly. `io_lib:get_until` is the adapter that drives
//! the named tokenizer (`erl_scan:tokens`) and translates its `{done,...}` /
//! `{more,...}` protocol into the `{stop, Result, Buf}` / continuation protocol
//! the io-server loop (and erly's `resume_get_until`) expects. Pinned against
//! OTP 29.0.1:
//!
//! ```text
//! io_lib:get_until(start, "{alpha,1}.\n", unicode, {erl_scan,tokens,[1]})
//!   = {stop, {ok, [{'{',1},{atom,1,alpha},{',',1},{integer,1,1},{'}',1},{dot,1}], 2}, []}
//! erl_scan:tokens(start, "{alpha,1}.\n", unicode, [1])
//!   = {'EXIT', {function_clause, ...}}   %% wrong arity/args -- not a valid apply
//! ```
//!
//! ## Two tests, and why one is `#[ignore]`d
//!
//! - [`native_get_until_trampoline_roundtrips`] (GREEN): drives the get_until
//!   request whose `Mod:Func` is the `io_lib:get_until` apply OTP's io-server
//!   actually makes, and asserts the OTP-29 `{ok, Tokens, 2}` result. This is the
//!   D1 trampoline end-to-end: transient spawn, `io_lib` / `erl_scan` autoload,
//!   real bytecode execution, result routing, device resume. It guards the D1
//!   wiring in CI.
//!
//! - [`native_get_until_io_read_shape_matches_otp`] (`#[ignore]`d, the failing-
//!   first test for the full `file:consult` path): drives the EXACT shape
//!   `io:read/2` sends (`erl_scan` / `tokens`). It is RED today because the erly
//!   E1 device emits `Mod:Func` from the request VERBATIM (`erl_scan:tokens(S0,
//!   Data1, Enc, [1])`, which raises `function_clause`) instead of wrapping it as
//!   `io_lib:get_until(S0, Data1, Enc, {Mod,Func,Xtra})` per file_io_server.erl:364.
//!   So `resume_get_until` sees `{'EXIT', _}` and replies `{error, tokens}`. The
//!   fix is in erly's `parse_get_until` / `start_get_until` (an erly-pool change,
//!   not D1); un-ignore this test once that lands. The D1 trampoline this test
//!   drives is proven correct by the GREEN test above and by feeding it the
//!   wrapped apply directly.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! Needs OTP 29.0.1 (provisioned by `mise install`) on the code path so the
//! transient applier can autoload `io_lib` / `erl_scan`; without it the test
//! prints a skip line and exits clean.

use std::path::{Path, PathBuf};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_host_runtime::install_file_server_2;
use dreamvm_mailbox::RecvResult;
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef, ReprView, Term as DreamTerm};
use erly_file_host_core::{FileHostConfig, FileRoot};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

// ---------------------------------------------------------------------------
// Helpers (term builders + scheduler driving; mirror file_open_device_read_line)
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(otp_root.join("lib")) else {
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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> DreamTerm {
    DreamTerm::atom_indexed(AtomIndex::pack(atom(s), 0, 0))
}

/// A charlist term (cons of small ints, nil tail).
fn charlist(s: &str) -> DreamTerm {
    let mut term = DreamTerm::nil();
    for &b in s.as_bytes().iter().rev() {
        term = DreamTerm::cons(DreamTerm::int(i64::from(b)), term);
    }
    term
}

/// A proper list term `[read]`.
fn read_mode_list() -> DreamTerm {
    DreamTerm::cons(atom_term("read"), DreamTerm::nil())
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// Park `pid` (status `Waiting`) so the scheduler does not try to run it as
/// bytecode (it has none) while it waits for device replies.
fn park(sched: &mut Scheduler, pid: &ErlPid) {
    sched
        .process_table_mut()
        .get_mut(pid)
        .expect("process alive")
        .status = ProcessStatus::Waiting;
}

/// `{Mref, {ok, DevicePid}}` -> the device pid.
fn extract_open_ok_pid(reply: &DreamTerm, expect_mref: &ErlRef) -> ErlPid {
    let ReprView::Tuple(pair) = reply.view() else {
        panic!("open reply must be a 2-tuple {{Mref, Reply}}, got {reply:?}");
    };
    assert_eq!(pair.len(), 2, "open reply tuple arity: {pair:?}");
    match pair[0].view() {
        ReprView::Ref(r) => assert_eq!(r.inner(), expect_mref, "open reply tag must be the Mref"),
        other => panic!("open reply tag must be the Mref, got {other:?}"),
    }
    match pair[1].view() {
        ReprView::Tuple(ok) if ok.len() == 2 => {
            assert!(
                matches!(ok[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "open reply must be {{ok, Pid}}, got {:?}",
                ok[0]
            );
            match ok[1].view() {
                ReprView::Pid(p) => p.inner().clone(),
                other => panic!("open reply pid slot must be a Pid, got {other:?}"),
            }
        }
        other => panic!("open reply must be {{ok, DevicePid}}, got {other:?}"),
    }
}

/// Drive `run_one` until the caller's mailbox holds a message, returning it. A
/// short sleep between slots lets the concurrent tokio device-drive task make
/// progress; the budget covers the get_until apply round-trip (transient spawn +
/// run + result route + resume).
fn poll_for_reply(sched: &mut Scheduler, caller: &ErlPid, tries: usize) -> Option<DreamTerm> {
    for _ in 0..tries {
        let _ = sched.run_one();
        let has_msg = sched
            .process_table()
            .get(caller)
            .map(|p| !p.mailbox.is_empty())
            .unwrap_or(false);
        if has_msg {
            let proc = sched
                .process_table_mut()
                .get_mut(caller)
                .expect("caller alive");
            if let RecvResult::Consumed(msg) = proc.mailbox.try_receive(|_| true) {
                return Some(msg);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// `{io_reply, ReplyAs, Reply}` -> the `Reply` term.
fn io_reply_payload(reply: &DreamTerm, expect_reply_as: &ErlRef) -> DreamTerm {
    let ReprView::Tuple(t) = reply.view() else {
        panic!("io_reply must be a 3-tuple, got {reply:?}");
    };
    assert_eq!(t.len(), 3, "io_reply arity: {t:?}");
    assert!(
        matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_reply"),
        "io_reply tag mismatch: {:?}",
        t[0]
    );
    match t[1].view() {
        ReprView::Ref(r) => assert_eq!(
            r.inner(),
            expect_reply_as,
            "io_reply ReplyAs must echo the request tag"
        ),
        other => panic!("io_reply ReplyAs must be the ref, got {other:?}"),
    }
    t[2].clone()
}

/// Install the native file host (no kernel boot), seed `terms.consult`, open it
/// through the host, drive ONE `get_until` whose tokenizer step is
/// `mod:func(S, Data1, Enc, xtra)`, and return the io_reply `Reply` payload.
///
/// Returns `None` if the pinned OTP toolchain is absent (the caller skips).
fn drive_get_until(mod_a: &str, func_a: &str, xtra: DreamTerm) -> Option<DreamTerm> {
    let otp_root = mise_otp_root()?;
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        return None;
    }

    let rt = runtime();
    let dir = tempfile::TempDir::new().expect("tempdir");
    // A committed multi-term file. One io:read reads the first term.
    std::fs::write(dir.path().join("terms.consult"), b"{alpha,1}.\n{beta,2}.\n")
        .expect("seed terms.consult");

    let mut sched =
        Scheduler::with_node(AtomTable::default(), dreamvm::build_bif_table(), Some(NODE));
    // The transient get_until applier autoloads `io_lib` / `erl_scan` off the
    // code path; without the stdlib ebin the apply is `undef`.
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    let supervisor_pid = install_file_server_2(
        &mut sched,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
        rt.handle(),
    );
    let _ = sched.run_one(); // drain HostOp::Register so file_server_2 resolves
    assert_eq!(
        sched
            .process_table()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0)),
        Some(RegName::Pid(supervisor_pid.clone())),
        "file_server_2 must register to the native supervisor pid"
    );

    // The caller process: parks on the open reply and the io_reply.
    let caller_pid = sched.process_table_mut().spawn(SpawnOpts::default());
    park(&mut sched, &caller_pid);

    // ---- Open the file through the native host -> a device pid -------------
    let open_mref = ErlRef::new(atom(NODE), 0, &[1, 0, 0]).expect("3-word ref");
    let open_envelope = DreamTerm::tuple(vec![
        atom_term("$gen_call"),
        DreamTerm::tuple(vec![
            DreamTerm::pid(DreamPid::new(caller_pid.clone())),
            DreamTerm::reference(DreamRef::new(open_mref.clone())),
        ]),
        DreamTerm::tuple(vec![
            atom_term("open"),
            charlist("terms.consult"),
            read_mode_list(),
        ]),
    ]);
    assert!(
        sched
            .process_table_mut()
            .send(&supervisor_pid, open_envelope),
        "open envelope must enqueue into file_server_2's mailbox"
    );
    let open_reply =
        poll_for_reply(&mut sched, &caller_pid, 400).expect("open reply must reach the caller");
    let device_pid = extract_open_ok_pid(&open_reply, &open_mref);
    assert!(
        sched.process_table().owns(&device_pid),
        "the device pid must have a live ProcessTable mailbox slot"
    );

    // ---- Drive one get_until ----------------------------------------------
    park(&mut sched, &caller_pid);
    let reply_as = ErlRef::new(atom(NODE), 0, &[2, 0, 0]).expect("3-word ref");
    // {io_request, From, ReplyAs, {get_until, unicode, '', Mod, Func, Xtra}}
    let get_until_req = DreamTerm::tuple(vec![
        atom_term("io_request"),
        DreamTerm::pid(DreamPid::new(caller_pid.clone())),
        DreamTerm::reference(DreamRef::new(reply_as.clone())),
        DreamTerm::tuple(vec![
            atom_term("get_until"),
            atom_term("unicode"),
            DreamTerm::atom_indexed(AtomIndex::pack(atom(""), 0, 0)), // Prompt ''
            atom_term(mod_a),
            atom_term(func_a),
            xtra,
        ]),
    ]);
    assert!(
        sched.process_table_mut().send(&device_pid, get_until_req),
        "get_until io_request must enqueue into the device pid's mailbox"
    );

    let reply = poll_for_reply(&mut sched, &caller_pid, 2000)
        .expect("get_until io_reply must reach the caller (the VM-apply trampoline must resume)");
    Some(io_reply_payload(&reply, &reply_as))
}

/// Assert `payload` is the OTP-29 `io_lib:get_until/4` result for the first term
/// of `terms.consult`: `{ok, Tokens, 2}` with a non-empty token list.
fn assert_first_term_tokens(payload: &DreamTerm) {
    let ReprView::Tuple(t) = payload.view() else {
        panic!("get_until reply must be {{ok, Tokens, EndLine}}, got {payload:?}");
    };
    assert!(
        t.len() == 3
            && matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")
            && matches!(t[1].view(), ReprView::Cons(_, _))
            && matches!(t[2].view(), ReprView::Int(2)),
        "get_until must yield OTP-29 io_lib:get_until's {{ok, Tokens, 2}} for the first \
         term; got {payload:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The D1 trampoline round-trips the `io_lib:get_until` apply OTP's io-server
/// makes (`get_chars(io_lib, get_until, {erl_scan, tokens, [1]}, ...)`).
///
/// Drives `io_lib:get_until(S, Data1, unicode, {erl_scan, tokens, [1]})` through
/// the native device and asserts the OTP-29 `{ok, Tokens, 2}` result. Proves the
/// full D1 path end-to-end: `request_apply` -> `HostOp::ApplyMfa` -> transient
/// spawn -> `io_lib` / `erl_scan` autoload -> real bytecode execution ->
/// `{stop, ...}` return captured -> routed to the device -> `resume_get_until`
/// -> io_reply.
#[test]
fn native_get_until_trampoline_roundtrips() {
    // Xtra = {erl_scan, tokens, [1]} -- the tokenizer io_lib:get_until drives.
    let xtra = DreamTerm::tuple(vec![
        atom_term("erl_scan"),
        atom_term("tokens"),
        DreamTerm::cons(DreamTerm::int(1), DreamTerm::nil()),
    ]);
    let Some(payload) = drive_get_until("io_lib", "get_until", xtra) else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    assert_first_term_tokens(&payload);
}

/// The exact shape `io:read/2` sends (`{get_until, unicode, '', erl_scan, tokens,
/// [1]}`) through the native device must yield OTP-29's `{ok, Tokens, 2}`.
///
/// This is the failing-first test for the full `file:consult` path. It is RED
/// today: the erly E1 device emits `Mod:Func` from the request verbatim
/// (`erl_scan:tokens(S0, Data1, Enc, [1])`, a `function_clause` raise) instead of
/// wrapping it as `io_lib:get_until(S0, Data1, Enc, {Mod,Func,Xtra})` per
/// `file_io_server.erl:364`, so `resume_get_until` replies `{error, tokens}`.
///
/// The fix is in erly's `parse_get_until` / `start_get_until` (an erly-pool
/// change, NOT D1): set `module = io_lib`, `function = get_until`, and
/// `xtra = {Mod, Func, Xtra}`. Un-ignore this test once that lands -- the D1
/// trampoline it drives is already proven correct by
/// [`native_get_until_trampoline_roundtrips`].
#[test]
#[ignore = "blocked on erly E1: device emits erl_scan:tokens directly instead of \
            io_lib:get_until({Mod,Func,Xtra}); fix in erly parse_get_until, then un-ignore"]
fn native_get_until_io_read_shape_matches_otp() {
    // Xtra = [1] -- the io:read start-location, passed as the bare 4th arg.
    let xtra = DreamTerm::cons(DreamTerm::int(1), DreamTerm::nil());
    let Some(payload) = drive_get_until("erl_scan", "tokens", xtra) else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    assert_first_term_tokens(&payload);
}
