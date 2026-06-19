//! Probe: `eldap`'s LDAP request PDUs BER-encode byte-identically on DREAM vs
//! C BEAM (OTP 29.0.1), exercising the asn1 BER encoder over the full LDAP
//! ASN.1 spec end-to-end through the real `ELDAPv3` codec `.beam`.
//!
//! ## What this proves
//!
//! `eldap` (OTP's LDAP client, `lib/eldap/src/eldap.erl`) speaks LDAP over
//! `gen_tcp` (+ `ssl` for ldaps). Every outbound request -- bind, search,
//! add, delete, modify -- funnels through a single choke point:
//!
//! ```erlang
//! send_the_LDAPMessage(S, Data, LDAPMessage) ->
//!     {ok,Bytes} = 'ELDAPv3':encode('LDAPMessage', LDAPMessage),
//!     ... gen_tcp:send(S, Bytes) ...
//! ```
//! (`lib/eldap/src/eldap.erl:1515-1520`).
//!
//! `'ELDAPv3'` is the asn1-compiler-generated BER codec bundled in the eldap
//! application (`lib/eldap-1.3/ebin/ELDAPv3.beam`). It bottoms out in DREAM's
//! `dreamvm-bif-asn1` BER primitives. The LDAPMessage ASN.1 grammar is a
//! dense exercise of the encoder: tagged CHOICE (`protocolOp`,
//! `authentication`, the `Filter` recursion), IMPLICIT/EXPLICIT context tags
//! (`[0]` simple-auth, `[a3]` equalityMatch, `[87]` present, `[a4]`
//! substrings, `[a0]`/`[a1]`/`[a2]` and/or/not), `SEQUENCE OF`, and the
//! enumerated `scope`/`derefAliases`.
//!
//! This probe builds the same `LDAPMessage` records `eldap.erl` builds (the
//! record constructors are copied verbatim from the bind/search/add/del code
//! paths), runs `'ELDAPv3':encode('LDAPMessage', _)` *on DREAM* through the
//! real codec `.beam`, and asserts the `iolist_to_binary`'d output is
//! byte-for-byte equal to the bytes OTP 29.0.1 produces for the identical
//! records. If the bytes match, the asn1-over-the-LDAP-spec encode path is
//! sound and `eldap`'s wire output is BEAM-faithful.
//!
//! The expected hex strings are the OTP 29.0.1 reference, produced by driving
//! `'ELDAPv3':encode('LDAPMessage', _)` under `mise exec -- escript` against
//! the same records (see the module docstring's `OTP reference` section).
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/eldap/src/eldap.erl:1515-1520` -- `send_the_LDAPMessage` /
//!   `'ELDAPv3':encode('LDAPMessage', _)` (the single encode choke point).
//! - `lib/eldap/src/eldap.erl:1200-1207` -- `exec_simple_bind` builds the
//!   `#'BindRequest'{authentication={simple,Passwd}}`.
//! - `lib/eldap/src/eldap.erl:1258-1269` -- `do_search_0` builds the
//!   `#'SearchRequest'{}` (scope/deref/filter/attributes).
//! - `lib/eldap/src/eldap.erl:469-477` -- `add_attrs/1` builds the
//!   `{'AddRequest_attributes', Type, Vals}` tuples.
//! - `lib/eldap-1.3/ebin/ELDAPv3.{beam,hrl}` -- the asn1-generated codec +
//!   record definitions.
//!
//! ## OTP reference (how the expected hex was generated)
//!
//! `mise exec -- escript` over a driver that builds the identical records and
//! prints `[io_lib:format("~2.16.0b",[B]) || B <- binary_to_list(Bytes)]`.
//! The same record source is embedded in `DRIVER_SRC` below so the DREAM and
//! OTP encodes share one definition.
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1 (which ships the eldap app). CI
//! provisions mise; locally a developer without it sees a "skip" line and the
//! test exits clean.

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

/// Serialize the socket-bearing probes. Each test builds its own `Scheduler`,
/// and the pid-keyed async-completion *routing* is now per-VM: the
/// `inet_async_inbox` (`{inet_async, ...}` accept completions) and the
/// `socket_delivery` registry both live on `Environment` and route by the
/// owning VM, so one scheduler can no longer drain the other's completions
/// (that pid-collision mis-route was the original intermittent `{error,closed}`
/// -- closed by the per-VM lift; see
/// `dreamvm-sched::tests::per_vm_socket_isolation`).
///
/// The guard stays for the OS-resource axis: DREAM's inet layer still keeps
/// *process-global* `static` resource tables (`tcp::SOCKET_TABLE` /
/// `LISTENER_TABLE`, `udp::UDP_TABLE`). They are keyed by globally-unique
/// resource ids (no cross-VM mis-route), but two full-VM socket probes running
/// in parallel still contend on real OS sockets and ports. Serialising keeps
/// the probes deterministic without depending on OS-level timing. This is a
/// harness concern, not an eldap / asn1 / gen_tcp correctness issue (each test
/// passes 100% in isolation).
fn socket_test_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------
// The driver source. Each `enc_*/0` builds the LDAPMessage record `eldap.erl`
// builds for that request and returns the BER bytes as a flat binary
// (`iolist_to_binary` collapses the asn1 codec's deep iolist).
//
// The records are copied verbatim from the cited eldap.erl code paths so the
// DREAM-side and OTP-side encodes share one definition. The `ELDAPv3.hrl`
// records are included from the eldap app's ebin (the asn1 compiler emits the
// .hrl there).
// ---------------------------------------------------------------------------
const DRIVER_SRC: &str = r#"-module(eldap_enc_probe).
-export([run/1]).
-include_lib("eldap/ebin/ELDAPv3.hrl").

run(bind)              -> iolist_to_binary(enc(bind()));
run(search_eq)         -> iolist_to_binary(enc(search(eq_filter())));
run(search_present)    -> iolist_to_binary(enc(search({present,"objectClass"})));
run(search_substr)     -> iolist_to_binary(enc(search(substr_filter())));
run(search_composite)  -> iolist_to_binary(enc(search(composite_filter())));
run(add)               -> iolist_to_binary(enc(add()));
run(del)               -> iolist_to_binary(enc(del())).

enc(Msg) -> {ok,Bytes} = 'ELDAPv3':encode('LDAPMessage', Msg), Bytes.

%% eldap.erl:1200-1207 exec_simple_bind
bind() ->
    #'LDAPMessage'{messageID=1,
                   protocolOp={bindRequest,
                               #'BindRequest'{version=3,
                                              name="cn=admin,dc=example,dc=com",
                                              authentication={simple,"secret"}}}}.

%% eldap.erl:1258-1269 do_search_0 (scope=wholeSubtree, deref=neverDerefAliases)
search(Filter) ->
    #'LDAPMessage'{messageID=2,
        protocolOp={searchRequest,
            #'SearchRequest'{baseObject="dc=example,dc=com",
                             scope=wholeSubtree,
                             derefAliases=neverDerefAliases,
                             sizeLimit=0, timeLimit=0, typesOnly=false,
                             filter=Filter,
                             attributes=["cn","mail"]}}}.

eq_filter() ->
    {equalityMatch,
     #'AttributeValueAssertion'{attributeDesc="cn",assertionValue="jdoe"}}.

substr_filter() ->
    {substrings,
     #'SubstringFilter'{type="cn",
                        substrings=[{initial,"To"},{any,"kv"},{final,"st"}]}}.

composite_filter() ->
    F1 = {equalityMatch,
          #'AttributeValueAssertion'{attributeDesc="objectClass",
                                     assertionValue="person"}},
    F2 = {present,"mail"},
    {'and',[F1,{'or',[F2,{'not',{present,"telephoneNumber"}}]}]}.

%% eldap.erl:469-477 add_attrs builds {'AddRequest_attributes',Type,Vals}
add() ->
    #'LDAPMessage'{messageID=6,
        protocolOp={addRequest,
            #'AddRequest'{entry="cn=jdoe,dc=example,dc=com",
                          attributes=[{'AddRequest_attributes',"objectClass",["person"]},
                                      {'AddRequest_attributes',"cn",["jdoe"]}]}}}.

del() ->
    #'LDAPMessage'{messageID=7, protocolOp={delRequest,"cn=jdoe,dc=example,dc=com"}}.
"#;

// OTP 29.0.1 reference bytes (lowercase hex), generated as described in the
// module docstring. Keyed by the `run/1` selector atom.
const REFERENCE: &[(&str, &str)] = &[
    (
        "bind",
        "302c0201016027020103041a636e3d61646d696e2c64633d6578616d706c652c64633d636f6d8006736563726574",
    ),
    (
        "search_eq",
        "303f020102633a041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a30a0402636e04046a646f65300a0402636e04046d61696c",
    ),
    (
        "search_present",
        "3040020102633b041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100870b6f626a656374436c617373300a0402636e04046d61696c",
    ),
    (
        "search_substr",
        "30470201026342041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a4120402636e300c8002546f81026b7682027374300a0402636e04046d61696c",
    ),
    (
        "search_composite",
        "30670201026362041164633d6578616d706c652c64633d636f6d0a01020a0100020100020100010100a032a315040b6f626a656374436c6173730406706572736f6ea11987046d61696ca211870f74656c6570686f6e654e756d626572300a0402636e04046d61696c",
    ),
    (
        "add",
        "304902010668440419636e3d6a646f652c64633d6578616d706c652c64633d636f6d30273017040b6f626a656374436c61737331080406706572736f6e300c0402636e310604046a646f65",
    ),
    (
        "del",
        "301e0201074a19636e3d6a646f652c64633d6578616d706c652c64633d636f6d",
    ),
];

// ---------------------------------------------------------------------------
// Harness helpers (same shape as beam_lib_chunks_probe.rs).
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

fn eldap_ebin(otp_root: &Path) -> Option<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let read = std::fs::read_dir(&lib_dir).ok()?;
    read.filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("eldap-"))
        })
        .map(|p| p.join("ebin"))
        .filter(|p| p.is_dir())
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

/// Compile `name.erl` (`src`) with the pinned `erlc`. `extra_args` carries
/// the `-I` include path the driver's `-include_lib` needs.
fn compile(erlc: &Path, dir: &Path, name: &str, src: &str, extra_args: &[&Path]) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let mut cmd = Command::new(erlc);
    cmd.arg("-o").arg(dir);
    for a in extra_args {
        cmd.arg("-I").arg(a);
    }
    cmd.arg(&erl);
    let status = cmd.status().expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "eldap_enc_probe_kernel_boot".into(),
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

/// Drive the scheduler until `entry` exits, returning its result Term.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly; encode did not complete".into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 2000000 slots".into())
}

/// Spawn `eldap_enc_probe:run/1` with the selector atom, drive to exit, and
/// return the resulting binary's bytes.
fn encode_pdu(
    sched: &mut Scheduler,
    module: &DreamModule,
    selector: &str,
) -> Result<Vec<u8>, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let sel_atom = sched
        .atom_table()
        .intern(selector)
        .expect("intern selector");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![Term::atom_indexed(sel_atom)],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(sched, &entry)?;
    match result.view() {
        ReprView::Binary(bytes) => Ok(bytes.to_vec()),
        other => Err(format!(
            "eldap_enc_probe:run({selector}) must return a binary; got {other:?}"
        )),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Every probed eldap request PDU BER-encodes byte-identically to OTP 29.0.1
/// through the real `ELDAPv3` codec running on DREAM.
#[test]
fn eldap_request_pdus_ber_encode_byte_identical_to_otp() {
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
    let Some(eldap_ebin) = eldap_ebin(&otp_root) else {
        eprintln!("SKIP: eldap app ebin (with ELDAPv3.beam) not found");
        return;
    };

    let dir = unique_tmpdir("eldap-ber");

    // The driver's `-include_lib("eldap/ebin/ELDAPv3.hrl")` resolves against
    // the OTP lib root; pass it as a `-I` include path.
    let lib_root = otp_root.join("lib");
    compile(
        &erlc,
        &dir,
        "eldap_enc_probe",
        DRIVER_SRC,
        &[lib_root.as_path()],
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // eldap's ebin carries ELDAPv3.beam (the codec the driver calls).
    sched.code_path_mut().add_pathz(eldap_ebin.clone());
    sched.code_path_mut().add_pathz(dir.clone());

    // Boot the kernel for a faithful environment (autoload + code path live).
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before eldap probe");

    // Load the driver module onto DREAM.
    let probe_bytes = std::fs::read(dir.join("eldap_enc_probe.beam")).expect("read driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower driver module");
    sched.register_module(Arc::new(module.clone()));

    let mut failures = Vec::new();
    for (selector, expected_hex) in REFERENCE {
        match encode_pdu(&mut sched, &module, selector) {
            Ok(bytes) => {
                let got = hex(&bytes);
                if &got.as_str() != expected_hex {
                    failures.push(format!(
                        "  {selector}:\n    DREAM: {got}\n    OTP:   {expected_hex}"
                    ));
                }
            }
            Err(e) => failures.push(format!("  {selector}: encode failed: {e}")),
        }
    }

    assert!(
        failures.is_empty(),
        "eldap LDAPMessage BER encode diverged from OTP 29.0.1:\n{}",
        failures.join("\n")
    );
}

// ===========================================================================
// Connection probe: eldap:open/2 over gen_tcp.
//
// `eldap:open(Hosts, Opts)` spawns a worker (`init/3`) that runs
// `try_connect/2` -> `gen_tcp:connect(Host, Port, [{packet,asn1},{active,false}
// | TcpOpts], Timeout)` for each host (`eldap.erl:930-1009`). When every host
// refuses (`econnrefused` to a closed port), `try_connect/2` bottoms out at
// `try_connect([],_) -> {error,"connect failed"}` (`eldap.erl:1004-1005`); the
// worker sends that to the caller and exits, so `eldap:open/2` returns
// `{error,"connect failed"}` (`eldap.erl:208-239`, `recv/1` at 1638).
//
// This probe drives the real eldap worker on DREAM against a closed loopback
// port and asserts the `~p`-rendered result equals OTP 29.0.1's
// `{error,"connect failed"}` -- proving eldap's gen_tcp connect path (with the
// `{packet, asn1}` option) reaches the refusal and reports it BEAM-faithfully.
// ===========================================================================

const OPEN_DRIVER_SRC: &str = r#"-module(eldap_open_probe).
-export([run/1]).

%% run(Port) -> the ~p rendering of eldap:open/2's result, as a flat binary.
run(Port) when is_integer(Port) ->
    R = eldap:open(["127.0.0.1"], [{port, Port}, {timeout, 500}]),
    iolist_to_binary(io_lib:format("~p", [R])).
"#;

/// Drive the scheduler until `entry` exits, polling on a tight cadence so the
/// async gen_tcp connect result (refusal) is delivered promptly. Generous
/// wall-clock bound so a genuine hang still surfaces.
fn drive_to_exit_timed(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let deadline = Instant::now() + Duration::from_secs(30);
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
            return Err("eldap:open/2 probe did not exit within 30s".into());
        }
    }
}

/// Bind a loopback TCP listener, capture its port, then drop it so the port is
/// guaranteed closed (refusing) for the duration of the probe. Returns the
/// now-closed port number.
fn closed_loopback_port() -> u16 {
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
    let port = listener.local_addr().expect("local_addr").port();
    drop(listener);
    port
}

/// `eldap:open/2` to a closed loopback port returns `{error,"connect failed"}`
/// on DREAM, byte-identical to OTP 29.0.1 -- exercising eldap's gen_tcp connect
/// path (with `{packet, asn1}`) end-to-end.
#[test]
fn eldap_open_to_closed_port_matches_otp() {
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
    let Some(eldap_ebin) = eldap_ebin(&otp_root) else {
        eprintln!("SKIP: eldap app ebin not found");
        return;
    };

    let dir = unique_tmpdir("eldap-open");
    compile(&erlc, &dir, "eldap_open_probe", OPEN_DRIVER_SRC, &[]);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(eldap_ebin);
    sched.code_path_mut().add_pathz(dir.clone());

    // A live tokio reactor so gen_tcp:connect's async refusal is delivered.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    // Boot the kernel: eldap leans on gen_tcp + error_logger + the autoloader.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before eldap open probe");

    let probe_bytes =
        std::fs::read(dir.join("eldap_open_probe.beam")).expect("read open driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse open driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower open driver module");
    sched.register_module(Arc::new(module.clone()));

    let port = closed_loopback_port();
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![Term::from(i64::from(port))],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit_timed(&mut sched, &entry)
        .expect("eldap:open/2 to a closed port must complete");
    let rendered = match result.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => panic!("eldap_open_probe:run/1 must return a binary; got {other:?}"),
    };

    // OTP 29.0.1: eldap:open(["127.0.0.1"], [{port,Closed},{timeout,500}])
    // -> {error,"connect failed"} (eldap.erl:1004-1005).
    assert_eq!(
        rendered, "{error,\"connect failed\"}",
        "eldap:open/2 to a closed loopback port diverged from OTP 29.0.1"
    );
}

// ===========================================================================
// Live round-trip probe: eldap:simple_bind/3 against an in-VM LDAP responder.
//
// This is the strongest end-to-end result: it exercises asn1 + gen_tcp
// *together*, in both directions, through the real eldap client:
//
//   1. An in-VM responder process binds a loopback listener with
//      `{packet, asn1}` (the same BER TLV framing eldap uses), accepts, and
//      `gen_tcp:recv`s one framed LDAPMessage -- which is the BindRequest
//      eldap encoded and sent. The responder asserts the first request byte is
//      0x30 (SEQUENCE), proving a well-formed BER PDU arrived intact.
//   2. The responder sends back a canned BindResponse(success) BER PDU
//      (`300c02010161070a010004000400`, the OTP 29.0.1 reference for
//      messageID=1).
//   3. `eldap:simple_bind/3` `recv_response`s the reply, asn1-*decodes* it
//      (`'ELDAPv3':decode('LDAPMessage', _)`, eldap.erl:1535), maps
//      `resultCode=success` to `ok` (eldap.erl:1209-1219), and returns `ok`.
//
// A returned `ok` proves: the request was BER-encoded, gen_tcp-framed
// (`{packet,asn1}`), delivered, deframed on the responder, the canned response
// was framed back, deframed by eldap's client socket, and asn1-decoded -- the
// full asn1-over-gen_tcp stack, end to end.
// ===========================================================================

const ROUNDTRIP_DRIVER_SRC: &str = r#"-module(eldap_bind_probe).
-export([run/0]).
-compile(nowarn_deprecated_catch).

%% Canned BindResponse(success), messageID=1 (OTP 29.0.1 reference).
-define(BIND_RESP, <<16#30,16#0c,16#02,16#01,16#01,16#61,16#07,
                     16#0a,16#01,16#00,16#04,16#00,16#04,16#00>>).

run() ->
    Parent = self(),
    Responder = spawn_link(fun() -> responder(Parent) end),
    receive
        {Responder, {listening, Port}} ->
            BindRes = (catch do_bind(Port)),
            %% Collect the responder's request observation (sent before it
            %% replied), then release it so it closes its sockets. Both are
            %% explicit handshakes -- no fixed-sleep timing assumptions.
            ReqOk = receive
                        {Responder, {got_request, FirstByte}} -> FirstByte =:= 16#30
                    after 5000 -> req_timeout
                    end,
            Responder ! {self(), done},
            iolist_to_binary(io_lib:format("~p", [{BindRes, ReqOk}]))
    after 5000 ->
        iolist_to_binary(io_lib:format("~p", [{error, responder_never_listened}]))
    end.

do_bind(Port) ->
    case eldap:open(["127.0.0.1"], [{port, Port}, {timeout, 2000}]) of
        {ok, H} ->
            R = eldap:simple_bind(H, "cn=admin,dc=example,dc=com", "secret"),
            catch eldap:close(H),
            R;
        Err ->
            Err
    end.

responder(Parent) ->
    {ok, LSock} = gen_tcp:listen(0, [binary, {packet, asn1},
                                     {active, false}, {reuseaddr, true},
                                     {ip, {127,0,0,1}}]),
    {ok, Port} = inet:port(LSock),
    Parent ! {self(), {listening, Port}},
    {ok, Sock} = gen_tcp:accept(LSock, 5000),
    %% One framed LDAPMessage = the BindRequest eldap sent.
    {ok, Req} = gen_tcp:recv(Sock, 0, 5000),
    <<First, _/binary>> = Req,
    Parent ! {self(), {got_request, First}},
    ok = gen_tcp:send(Sock, ?BIND_RESP),
    %% Stay open until the parent confirms the bind round-trip is done, so the
    %% socket is never closed out from under eldap's reply read (no race).
    receive
        {Parent, done} -> ok
    after 5000 -> ok
    end,
    catch gen_tcp:close(Sock),
    catch gen_tcp:close(LSock),
    ok.
"#;

/// `eldap:simple_bind/3` against an in-VM `{packet,asn1}` LDAP responder
/// completes a full bind round-trip on DREAM: the BindRequest is BER-encoded +
/// gen_tcp-framed, the canned BindResponse is asn1-decoded, and the bind
/// returns `ok` -- the asn1-over-gen_tcp stack end to end.
#[test]
fn eldap_simple_bind_roundtrip_over_gen_tcp() {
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
    let Some(eldap_ebin) = eldap_ebin(&otp_root) else {
        eprintln!("SKIP: eldap app ebin not found");
        return;
    };

    let dir = unique_tmpdir("eldap-bind");
    compile(&erlc, &dir, "eldap_bind_probe", ROUNDTRIP_DRIVER_SRC, &[]);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(eldap_ebin);
    sched.code_path_mut().add_pathz(dir.clone());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _guard = runtime.handle().enter();

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before eldap bind probe");

    let probe_bytes =
        std::fs::read(dir.join("eldap_bind_probe.beam")).expect("read bind driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse bind driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower bind driver module");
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

    let result =
        drive_to_exit_timed(&mut sched, &entry).expect("eldap bind round-trip must complete");
    let rendered = match result.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => panic!("eldap_bind_probe:run/0 must return a binary; got {other:?}"),
    };

    // `ok` = bind succeeded; `true` = the responder saw a 0x30-led BER PDU.
    assert_eq!(
        rendered, "{ok,true}",
        "eldap:simple_bind/3 round-trip over gen_tcp did not complete cleanly \
         (expected {{ok,true}}; got {rendered})"
    );
}
