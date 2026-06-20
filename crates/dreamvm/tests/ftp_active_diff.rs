//! Differential probe: OTP's `ftp` client in *active* mode (the PORT command),
//! driven against a controlled RFC 959 responder in the same VM over `gen_tcp`
//! -- byte-identical to OTP 29.0.1.
//!
//! ## What this proves (the inverse of `ftp_transfer_diff.rs`)
//!
//! The baseline + deep probes both run *passive* mode: the server opens the
//! data listener (PASV) and the client connects to it. Active mode reverses the
//! data-connection roles -- the *client* opens a `gen_tcp:listen/2` data socket,
//! advertises it in a `PORT h1,h2,h3,h4,p1,p2` command, and the server
//! `gen_tcp:connect`s back to ship the file. That exercises a genuinely
//! different inet path in the ftp client: it must bind its own listener, derive
//! the (h1..h4,p1,p2) from the bound address/port, accept the inbound data
//! connection, and run the transfer over it.
//!
//! The driver stands up a minimal responder that parses the client's `PORT`
//! command and connects back, then drives `ftp:open/2` (`{mode, active}`) +
//! `user` + `type` + `send_bin` (STOR) + `recv_bin` (RETR) and asserts the
//! 1200-byte payload round-trips. A match proves DREAM's `gen_tcp`
//! listen/accept-from-a-BEAM-process path carries the active-mode data
//! connection byte-for-byte like C BEAM.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/ftp/src/ftp_internal.erl:1895-1920` -- the active-mode data listener
//!   (`gen_tcp:listen(0, ...)`) + `PORT`/`EPRT` command encoding.
//! - `lib/ftp/src/ftp_internal.erl:2016-2027` -- `accept_data_connection/1`
//!   (active branch: `gen_tcp:accept` of the inbound data connection).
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

/// Serialize the socket-bearing probes (same rationale as the other ftp
/// probes): DREAM's inet layer keeps process-global socket-delivery state.
fn socket_test_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

const DRIVER_SRC: &str = r#"-module(ftp_active_probe).
-export([run/0]).
-compile(nowarn_deprecated_catch).
-compile(nowarn_deprecated_function).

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
    {ok, Pid} = ftp:open("127.0.0.1", [{port, Port}, {mode, active}]),
    Login = ftp:user(Pid, "anonymous", "test@test"),
    Type  = ftp:type(Pid, binary),
    Payload = list_to_binary([ (X rem 256) || X <- lists:seq(1, 1200) ]),
    Send  = ftp:send_bin(Pid, Payload, "data.bin"),
    {Recv, Match} =
        case ftp:recv_bin(Pid, "data.bin") of
            {ok, Got} -> {ok, Got =:= Payload};
            Other -> {Other, false}
        end,
    catch ftp:close(Pid),
    [{login, Login}, {type, Type}, {send, Send}, {recv, Recv, Match}].

server(Parent) ->
    {ok, LSock} = gen_tcp:listen(0, [binary, {packet, line}, {active, false},
                                     {reuseaddr, true}, {ip, {127,0,0,1}}]),
    {ok, Port} = inet:port(LSock),
    Parent ! {self(), {listening, Port}},
    {ok, Ctrl} = gen_tcp:accept(LSock, 5000),
    ok = gen_tcp:send(Ctrl, "220 hello\r\n"),
    loop(Ctrl, #{store => #{}, dport => undefined}),
    catch gen_tcp:close(LSock),
    receive {Parent, stop} -> ok after 0 -> ok end.

loop(Ctrl, St) ->
    case gen_tcp:recv(Ctrl, 0, 8000) of
        {ok, Line} ->
            {Cmd, Arg} = parse(Line),
            St2 = handle(Cmd, Arg, Ctrl, St),
            case Cmd of
                "QUIT" -> ok;
                _ -> loop(Ctrl, St2)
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

connect_data(#{dport := {IP, DPort}}) ->
    {ok, DSock} = gen_tcp:connect(IP, DPort, [binary, {packet, raw}, {active, false}], 5000),
    DSock.

handle("USER", _, Ctrl, St) -> gen_tcp:send(Ctrl, "331 need pass\r\n"), St;
handle("PASS", _, Ctrl, St) -> gen_tcp:send(Ctrl, "230 logged in\r\n"), St;
handle("TYPE", _, Ctrl, St) -> gen_tcp:send(Ctrl, "200 type set\r\n"), St;
handle("PORT", Arg, Ctrl, St) ->
    Nums = [ list_to_integer(T) || T <- string:split(Arg, ",", all) ],
    [H1,H2,H3,H4,P1,P2] = Nums,
    IP = {H1,H2,H3,H4},
    DPort = P1 * 256 + P2,
    gen_tcp:send(Ctrl, "200 PORT ok\r\n"),
    St#{dport => {IP, DPort}};
handle("STOR", File, Ctrl, #{store := Store} = St) ->
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    DSock = connect_data(St),
    Data = recv_all(DSock, []),
    catch gen_tcp:close(DSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    St#{store => Store#{File => Data}, dport => undefined};
handle("RETR", File, Ctrl, #{store := Store} = St) ->
    Data = maps:get(File, Store, <<>>),
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    DSock = connect_data(St),
    gen_tcp:send(DSock, Data),
    catch gen_tcp:close(DSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    St#{dport => undefined};
handle("QUIT", _, Ctrl, St) -> gen_tcp:send(Ctrl, "221 bye\r\n"), St;
handle(_, _, Ctrl, St) -> gen_tcp:send(Ctrl, "502 not implemented\r\n"), St.

recv_all(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0, 5000) of
        {ok, Bin} -> recv_all(Sock, [Bin | Acc]);
        {error, _} -> list_to_binary(lists:reverse(Acc))
    end.
"#;

// OTP 29.0.1 reference: the `~p` rendering of `ftp_active_probe:run/0`. Captured
// by running the identical driver under `mise exec -- erl`. login/type/send
// return `ok`; recv_bin round-trips byte-for-byte (`{recv,ok,true}`).
const REFERENCE: &str = "[{login,ok},{type,ok},{send,ok},{recv,ok,true}]";

// ---------------------------------------------------------------------------
// Harness helpers (same shape as ftp_transfer_diff.rs).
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
        name: "ftp_active_probe_kernel_boot".into(),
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
            return Err("ftp active probe did not exit within 60s".into());
        }
    }
}

/// `ftp` drives an active-mode (PORT) data transfer over `gen_tcp` end-to-end,
/// byte-identical to OTP 29.0.1.
#[test]
fn ftp_active_mode_transfer_over_gen_tcp_byte_identical_to_otp() {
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

    let dir = unique_tmpdir("ftp-active");
    compile(&erlc, &dir, "ftp_active_probe", DRIVER_SRC);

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

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before ftp active probe");

    let probe_bytes =
        std::fs::read(dir.join("ftp_active_probe.beam")).expect("read ftp driver .beam");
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

    let result = drive_to_exit_timed(&mut sched, &entry).expect("ftp active probe must complete");
    let rendered = match result.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => panic!("ftp_active_probe:run/0 must return a binary; got {other:?}"),
    };

    assert_eq!(
        rendered, REFERENCE,
        "ftp active-mode transfer over gen_tcp diverged from OTP 29.0.1"
    );
}
