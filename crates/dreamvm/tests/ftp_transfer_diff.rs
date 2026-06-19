//! Probe: OTP's `ftp` client (RFC 959, passive mode) drives a full control +
//! PASV-data file transfer end-to-end on DREAM, against an in-VM minimal FTP
//! responder, over `gen_tcp` -- byte-identical to OTP 29.0.1.
//!
//! ## What this proves
//!
//! OTP ships only the FTP *client* (`lib/ftp/src/ftp.erl` +
//! `ftp_internal.erl`), so this driver stands up a minimal RFC 959 server over
//! `gen_tcp` in the same VM and drives `ftp:open/2` + `ftp:user/3` +
//! `ftp:type/2` + `ftp:send_bin/3` + `ftp:recv_bin/2` + `ftp:pwd/1` against it.
//! The exchange exercises:
//!
//! - the control connection: `gen_tcp:listen/accept` + `{packet, line}`
//!   command framing; the client's command pipeline (`USER`/`PASS` -> 331/230,
//!   `TYPE I` -> 200, `PASV` -> 227, `STOR`/`RETR` -> 150/226, `PWD` -> 257,
//!   `QUIT` -> 221).
//! - the PASV data connection: the server opens a second ephemeral listener and
//!   advertises it in the `227 ... (h1,h2,h3,h4,p1,p2)` reply; the client
//!   parses that reply (`ftp_internal.erl:1505-1531`) and `gen_tcp:connect`s a
//!   fresh socket to ship the file bytes.
//! - the actual file transfer: `send_bin` STORs a 1200-byte binary over the
//!   data connection; `recv_bin` RETRs it back; the round-tripped bytes are
//!   asserted equal.
//!
//! A 1200-byte payload spans more than one TCP segment's worth of writes,
//! exercising the data socket's send/recv loop in both directions.
//!
//! The driver collapses every client-visible result into a single
//! `~p`-rendered binary and the test asserts it equals the OTP 29.0.1 reference
//! (captured by running the identical driver under `mise exec -- erl`). A match
//! proves DREAM's `gen_tcp` carries a real two-connection file-transfer
//! protocol end-to-end, client-and-server, byte-for-byte like C BEAM.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/ftp/src/ftp.erl:311` -- `open/2`.
//! - `lib/ftp/src/ftp.erl:326` -- `user/3`.
//! - `lib/ftp/src/ftp.erl:539` -- `type/2`.
//! - `lib/ftp/src/ftp.erl:586` -- `recv_bin/2`.
//! - `lib/ftp/src/ftp.erl:663` -- `send_bin/3`.
//! - `lib/ftp/src/ftp.erl:367` -- `pwd/1`.
//! - `lib/ftp/src/ftp_internal.erl:1934-1939` -- passive/inet `PASV` (the
//!   default; `ftp_extension` defaults to `false`, so PASV not EPSV).
//! - `lib/ftp/src/ftp_internal.erl:1505-1531` -- the `227` reply parser ->
//!   `gen_tcp:connect` of the data socket.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1 (which ships the ftp app). Without it
//! the test prints a "skip" line and exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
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

/// Serialize the socket-bearing probes (same rationale as
/// `eldap_ber_encode_probe.rs`): DREAM's inet layer keeps process-global
/// socket-delivery state, so two socket tests on parallel cargo threads can
/// drain each other's in-flight completions.
fn socket_test_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------
// The driver. `run/0` spins up a minimal RFC 959 passive-mode FTP server over
// gen_tcp (control + one PASV data transfer, file stored in-memory), then
// drives OTP's ftp client through open / user / type / send_bin / recv_bin /
// pwd. Hermetic: nothing touches disk -- the server keeps the STORed file in a
// map and serves it back on RETR.
//
// The server's `parse/1` strips the trailing CRLF byte-by-byte rather than via
// `string:trim/3`: OTP's `string:trim(S, trailing, "\r\n")` treats "\r\n" as a
// grapheme to match, not a character set, so it does not strip a bare command
// line -- a sharp edge worth avoiding in the responder.
// ---------------------------------------------------------------------------
const DRIVER_SRC: &str = r#"-module(ftp_xfer_probe).
-export([run/0]).
-compile(nowarn_deprecated_catch).

run() ->
    {ok, _} = application:ensure_all_started(ftp),
    Parent = self(),
    Srv = spawn_link(fun() -> server(Parent) end),
    receive
        {Srv, {listening, Port}} ->
            R = (catch client(Port)),
            Srv ! {self(), stop},
            iolist_to_binary(io_lib:format("~p", [R]))
    after 10000 ->
        iolist_to_binary(io_lib:format("~p", [{error, server_never_listened}]))
    end.

client(Port) ->
    {ok, Pid} = ftp:open("127.0.0.1", [{port, Port}, {mode, passive}]),
    LoginRes = ftp:user(Pid, "anonymous", "test@test"),
    TypeRes  = ftp:type(Pid, binary),
    Payload  = list_to_binary([ (X rem 256) || X <- lists:seq(1, 1200) ]),
    SendRes  = ftp:send_bin(Pid, Payload, "data.bin"),
    {RecvRes, Match} =
        case ftp:recv_bin(Pid, "data.bin") of
            {ok, Got} -> {ok, Got =:= Payload};
            Other     -> {Other, false}
        end,
    PwdRes   = ftp:pwd(Pid),
    catch ftp:close(Pid),
    {LoginRes, TypeRes, SendRes, {recv, RecvRes, Match}, PwdRes}.

server(Parent) ->
    {ok, LSock} = gen_tcp:listen(0, [binary, {packet, line}, {active, false},
                                     {reuseaddr, true}, {ip, {127,0,0,1}}]),
    {ok, Port} = inet:port(LSock),
    Parent ! {self(), {listening, Port}},
    {ok, Ctrl} = gen_tcp:accept(LSock, 5000),
    ok = gen_tcp:send(Ctrl, "220 hello\r\n"),
    loop(Ctrl, LSock, #{store => #{}}),
    catch gen_tcp:close(LSock),
    receive {Parent, stop} -> ok after 0 -> ok end.

loop(Ctrl, LSock, St) ->
    case gen_tcp:recv(Ctrl, 0, 8000) of
        {ok, Line} ->
            {Cmd, Arg} = parse(Line),
            St2 = handle(Cmd, Arg, Ctrl, LSock, St),
            case Cmd of
                "QUIT" -> ok;
                _ -> loop(Ctrl, LSock, St2)
            end;
        {error, _} -> ok
    end.

parse(Line) ->
    S = strip(binary_to_list(Line)),
    case string:split(S, " ") of
        [C] -> {string:uppercase(C), ""};
        [C, A] -> {string:uppercase(C), A}
    end.

strip(L) -> lists:reverse(strip_lead(lists:reverse(L))).
strip_lead([$\n | T]) -> strip_lead(T);
strip_lead([$\r | T]) -> strip_lead(T);
strip_lead(L) -> L.

handle("USER", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "331 need pass\r\n"), St;
handle("PASS", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "230 logged in\r\n"), St;
handle("TYPE", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "200 type set\r\n"), St;
handle("PWD",  _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "257 \"/\" is cwd\r\n"), St;
handle("CWD",  _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "250 ok\r\n"), St;
handle("FEAT", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "500 no feat\r\n"), St;
handle("PASV", _, Ctrl, _, St) ->
    {ok, DLSock} = gen_tcp:listen(0, [binary, {packet, raw}, {active, false},
                                      {reuseaddr, true}, {ip, {127,0,0,1}}]),
    {ok, DPort} = inet:port(DLSock),
    P1 = DPort div 256, P2 = DPort rem 256,
    Msg = lists:flatten(io_lib:format("227 Entering Passive Mode (127,0,0,1,~p,~p)\r\n",
                                      [P1, P2])),
    gen_tcp:send(Ctrl, Msg),
    St#{dlsock => DLSock};
handle("STOR", File, Ctrl, _, #{dlsock := DLSock, store := Store} = St) ->
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    {ok, DSock} = gen_tcp:accept(DLSock, 5000),
    Data = recv_all(DSock, []),
    catch gen_tcp:close(DSock),
    catch gen_tcp:close(DLSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    St#{store => Store#{File => Data}, dlsock => undefined};
handle("RETR", File, Ctrl, _, #{dlsock := DLSock, store := Store} = St) ->
    case maps:get(File, Store, undefined) of
        undefined ->
            catch gen_tcp:close(DLSock),
            gen_tcp:send(Ctrl, "550 no such file\r\n"),
            St#{dlsock => undefined};
        Data ->
            gen_tcp:send(Ctrl, "150 opening data\r\n"),
            {ok, DSock} = gen_tcp:accept(DLSock, 5000),
            gen_tcp:send(DSock, Data),
            catch gen_tcp:close(DSock),
            catch gen_tcp:close(DLSock),
            gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
            St#{dlsock => undefined}
    end;
handle("QUIT", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "221 bye\r\n"), St;
handle(_, _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "502 not implemented\r\n"), St.

recv_all(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0, 5000) of
        {ok, Bin} -> recv_all(Sock, [Bin | Acc]);
        {error, _} -> list_to_binary(lists:reverse(Acc))
    end.
"#;

// OTP 29.0.1 reference: the `~p` rendering of `ftp_xfer_probe:run/0`. Captured
// by running the identical driver under `mise exec -- erl` (see module
// docstring). user/type/send_bin return `ok`; recv_bin round-trips
// byte-for-byte (`{recv,ok,true}`); pwd returns `{ok,"/"}`.
const REFERENCE: &str = "{ok,ok,ok,{recv,ok,true},{ok,\"/\"}}";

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
        name: "ftp_xfer_probe_kernel_boot".into(),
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
/// TCP completions land promptly; generous wall-clock bound so a genuine hang
/// surfaces as a failure.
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
            return Err("ftp transfer probe did not exit within 60s".into());
        }
    }
}

/// `ftp` drives a full passive-mode control + PASV-data file transfer over
/// `gen_tcp` end-to-end, byte-identical to OTP 29.0.1.
#[test]
fn ftp_passive_transfer_over_gen_tcp_byte_identical_to_otp() {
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

    let dir = unique_tmpdir("ftp-xfer");
    compile(&erlc, &dir, "ftp_xfer_probe", DRIVER_SRC);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    // A live tokio reactor so the gen_tcp listen/accept/connect/recv completions
    // are pumped.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _rt_guard = runtime.handle().enter();

    // Boot the kernel: the driver itself starts the ftp app (which leans on
    // gen_tcp + inet + the autoloader).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before ftp transfer probe");

    let probe_bytes =
        std::fs::read(dir.join("ftp_xfer_probe.beam")).expect("read ftp driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse ftp driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower ftp driver module");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit_timed(&mut sched, &entry).expect("ftp transfer probe must complete");
    let rendered = match result.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => panic!("ftp_xfer_probe:run/0 must return a binary; got {other:?}"),
    };

    assert_eq!(
        rendered, REFERENCE,
        "ftp passive-mode transfer over gen_tcp diverged from OTP 29.0.1"
    );
}
