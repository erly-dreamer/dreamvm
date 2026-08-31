//! Runtime-backed tests for compiling Erlang source inside an embedded DREAM.
//!
//! The tests boot a VM with an installed OTP code path. OTP's scanner, parser,
//! and compiler modules run inside DREAM; no `erlc` process is started. The
//! loaded modules then call a Rust gen_server through the public facade.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use dreamvm_host_runtime::raw_gen_server::{
    Call, CallReply, CastReply, GenServer, InfoReply, ReplyTo,
};
use dreamvm_host_runtime::{
    CompileError, EvalError, Node, ServiceSpec, ShutdownOutcome, Vm, VmConfig,
};
use dreamvm_nif::{ExceptionClass, ImportError, OwnedTerm, beam_module};
use dreamvm_term::Term;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Mfa};

#[beam_module("strict_config_import_probe")]
mod strict_import {
    #[import]
    pub(super) fn value() -> i64;
}

fn exclusive_vm() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn assert_send<T: Send>(_: &T) {}

/// Answers `{add, A, B}` with `A + B`. Registered as `adder`; BEAM code reaches
/// it with an ordinary `gen_server:call/2`.
struct Adder;

impl GenServer for Adder {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        match &call.request {
            EtfTerm::Tuple(els)
                if els.len() == 3 && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "add") =>
            {
                let n = |t: &EtfTerm| match t {
                    EtfTerm::SmallInteger(n) => i64::from(*n),
                    EtfTerm::Integer(n) => i64::from(*n),
                    other => panic!("not an integer: {other:?}"),
                };
                let reply = EtfTerm::Integer((n(&els[1]) + n(&els[2])) as i32);
                call.reply(reply, state)
            }
            _ => call.reply(EtfTerm::Atom("bad_request".parse().unwrap()), state),
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

static DEFERRED_REPLY: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::mpsc::Sender<ReplyTo>>>,
> = std::sync::OnceLock::new();

struct DeferredAdder;

impl GenServer for DeferredAdder {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        DEFERRED_REPLY
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .expect("deferred reply sender lock")
            .as_ref()
            .expect("test installed deferred reply sender")
            .send(call.reply_to)
            .expect("test worker receives reply capability");
        CallReply::Defer { state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

fn atom(s: &str) -> Term {
    Term::atom(Atom::known(s))
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

/// An Erlang string (a list of codepoints), as expected by `erl_scan:string/1`.
fn erl_string(s: &str) -> Term {
    list(s.chars().map(|c| Term::int(c as i64)).collect())
}

fn to_vec(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        let next = match cur.view() {
            dreamvm_term::ReprView::Cons(h, tl) => {
                out.push(h.clone());
                tl.clone()
            }
            _ => return out,
        };
        cur = next;
    }
}

fn is_atom(t: &Term, s: &str) -> bool {
    matches!(t.view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == s)
}

/// `{Tag, ..}` -> its elements.
fn expect_tagged(t: &Term, tag: &str) -> Vec<Term> {
    let elems = t
        .as_tuple()
        .unwrap_or_else(|| panic!("expected a {{{tag}, ..}} tuple, got {t:?}"));
    assert!(is_atom(&elems[0], tag), "expected {tag}, got {t:?}");
    elems.to_vec()
}

fn eval_terms(node: &Node, module: &str, function: &str, args: Vec<Term>) -> Term {
    node.eval_terms_blocking(
        module,
        function,
        args.iter().map(OwnedTerm::from_raw).collect(),
        Duration::from_secs(10),
    )
    .map(OwnedTerm::into_raw)
    .unwrap_or_else(|error| panic!("{module}:{function} failed: {error}"))
}

/// `erl_scan` -> `erl_parse:parse_form` per form -> `compile:forms/2` ->
/// `erlang:load_module/2`, all running inside the embedded VM.
fn define_erlang_module(node: &Node, src: &str) -> String {
    let scanned = eval_terms(node, "erl_scan", "string", vec![erl_string(src)]);
    let tokens = to_vec(&expect_tagged(&scanned, "ok")[1]);

    let mut forms = Vec::new();
    let mut chunk = Vec::new();
    for t in tokens {
        let is_dot = t
            .as_tuple()
            .and_then(|e| e.first())
            .map(|h| is_atom(h, "dot"))
            .unwrap_or(false);
        chunk.push(t);
        if is_dot {
            let parsed = eval_terms(
                node,
                "erl_parse",
                "parse_form",
                vec![list(std::mem::take(&mut chunk))],
            );
            forms.push(expect_tagged(&parsed, "ok")[1].clone());
        }
    }

    let opts = list(vec![atom("binary"), atom("return_errors")]);
    let compiled = eval_terms(node, "compile", "forms", vec![list(forms), opts]);
    let ok = expect_tagged(&compiled, "ok");
    let module = match ok[1].view() {
        dreamvm_term::ReprView::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("compile:forms/2 module name was not an atom: {other:?}"),
    };
    let beam = ok[2].clone();
    assert!(
        beam.is_binary(),
        "compile:forms/2 must return a binary image"
    );

    // OTP represents prepared code as a reference, so DREAM's loader does too.
    let loaded = eval_terms(node, "erlang", "load_module", vec![ok[1].clone(), beam]);
    let m = expect_tagged(&loaded, "module");
    assert!(is_atom(&m[1], &module));
    module
}

/// Resolve the pinned OTP root through the one sanctioned resolver.
fn otp_root() -> Option<PathBuf> {
    match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => Some(otp.root().to_path_buf()),
        Err(error) if error.is_absent() => None,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn a_rust_binary_writes_erlang_into_its_embedded_vm_and_the_erlang_calls_rust_back() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root (set DREAM_OTP_ROOT or put `erl` on PATH)");
        return;
    };
    let _vm = exclusive_vm();

    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.join("lib")))
        .expect("embedded DREAM boots");
    let node = vm.node();

    node.spawn_service_blocking(
        ServiceSpec::gen_server::<Adder>(EtfTerm::Nil).registered("adder".parse().unwrap()),
    )
    .expect("spawn the native gen_server");
    node.spawn_service_blocking(
        ServiceSpec::gen_server::<DeferredAdder>(EtfTerm::Nil)
            .registered("deferred_adder".parse().unwrap()),
    )
    .expect("spawn the deferred native gen_server");

    let module = define_erlang_module(
        node,
        "-module(bridge).\n\
         -export([add/2, multi_add/0, multi_deferred/0]).\n\
         add(A, B) -> gen_server:call(adder, {add, A, B}).\n\
         multi_add() -> gen_server:multi_call([node()], adder, {add, 20, 22}).\n\
         multi_deferred() -> gen_server:multi_call([node()], deferred_adder, go).\n",
    );
    assert_eq!(module, "bridge");

    let sum: i64 = node
        .eval_blocking("bridge", "add", &[2i64, 40i64], Duration::from_secs(2))
        .expect("bridge:add/2 -> gen_server:call(adder, ..) -> the Rust server");
    assert_eq!(sum, 42);

    let (replies, bad_nodes): (Vec<(Atom, i64)>, Vec<Atom>) = node
        .eval_blocking("bridge", "multi_add", &[] as &[i64], Duration::from_secs(2))
        .expect("multi_call preserves its nested reply tag");
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].1, 42);
    assert!(bad_nodes.is_empty());

    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    *DEFERRED_REPLY
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("deferred reply sender lock") = Some(reply_tx);
    let worker = std::thread::spawn(move || {
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("receive deferred multi_call capability")
            .reply(EtfTerm::Integer(42))
            .expect("queue deferred multi_call reply");
    });
    let (replies, bad_nodes): (Vec<(Atom, i64)>, Vec<Atom>) = node
        .eval_blocking(
            "bridge",
            "multi_deferred",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .expect("deferred multi_call preserves its nested reply tag");
    worker.join().expect("deferred reply worker");
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].1, 42);
    assert!(bad_nodes.is_empty());
    *DEFERRED_REPLY
        .get()
        .expect("deferred sender initialized")
        .lock()
        .expect("deferred reply sender lock") = None;

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A bare `VmConfig::new()` has no filesystem or bundled BEAM modules.
#[test]
fn default_config_without_library_dirs_reaches_no_beam_module() {
    let _vm = exclusive_vm();
    let vm = Vm::start_blocking(VmConfig::new()).expect("embedded DREAM boots");
    let node = vm.node();

    // Use an OTP function without a native interception. Native BIFs remain
    // callable without a code source, so `lists:sum/1` does not prove that the
    // stdlib BEAM module was loaded.
    let outcome: Result<bool, _> = node.eval_blocking(
        "ordsets",
        "is_set",
        &[Vec::<i64>::new()],
        Duration::from_secs(2),
    );
    assert!(
        outcome.is_err(),
        "an embedded VM with no code source must not resolve `ordsets` (got {outcome:?})"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The async facade compiles, loads, and calls a module on one running VM.
#[test]
fn compile_and_load_async_runs_the_complete_pipeline() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let _vm = exclusive_vm();

    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.join("lib")))
        .expect("embedded DREAM boots with a code path");
    let node = vm.node();

    node.spawn_service_blocking(
        ServiceSpec::gen_server::<Adder>(EtfTerm::Nil).registered("adder".parse().unwrap()),
    )
    .expect("the native Rust gen_server starts");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("Tokio runtime builds");
    let compile = node.compile_and_load(
        "-module(bridge).\n\
         -export([add/2]).\n\
         add(A, B) -> gen_server:call(adder, {add, A, B}).\n",
        std::time::Duration::from_secs(10),
    );
    assert_send(&compile);
    let module = runtime
        .block_on(compile)
        .expect("DREAM compiles and loads Erlang it was handed at runtime");
    assert_eq!(module.as_str(), "bridge");

    let target = Mfa::new(module, Atom::known("add"), 2);
    let sum: i64 = node
        .eval_mfa_blocking(&target, &[2i64, 40i64], Duration::from_secs(2))
        .expect("the freshly-compiled Erlang calls the Rust server");
    assert_eq!(sum, 42);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(
        target.module.as_str(),
        "bridge",
        "the canonical module identity is independent of VM lifetime"
    );
}

/// Compiler diagnostics retain OTP's structured error and warning terms.
#[test]
fn compile_and_load_async_surfaces_compiler_errors() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let _vm = exclusive_vm();

    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.join("lib")))
        .expect("embedded DREAM boots");
    let node = vm.node();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("Tokio runtime builds");
    let err = runtime
        .block_on(node.compile_and_load(
            "-module(broken).\n-export([f/0]).\nf() -> undefined_fun().\n",
            std::time::Duration::from_secs(10),
        ))
        .expect_err("a call to an undefined local function must not compile");
    assert!(
        matches!(err, CompileError::Compiler { .. }),
        "expected compiler diagnostics, got {err:?}"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A complete prefix must not hide an unterminated trailing form. OTP's
/// scanner accepts the token stream and its parser supplies the diagnostic.
#[test]
fn compile_and_load_rejects_trailing_tokens_in_both_tiers() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let _vm = exclusive_vm();

    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.join("lib")))
        .expect("embedded DREAM boots");
    let node = vm.node();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("Tokio runtime builds");
    let async_error = runtime
        .block_on(node.compile_and_load(
            "-module(trailing_async).\n-export([ok/0]).\nok() -> ok.\ngarbage",
            Duration::from_secs(10),
        ))
        .expect_err("an unterminated trailing form must not be discarded");
    assert!(
        matches!(async_error, CompileError::Parse { .. }),
        "the async path must retain the parser diagnostic: {async_error:?}"
    );

    let blocking_error = node
        .compile_and_load_blocking(
            "-module(trailing_blocking).\n-export([ok/0]).\nok() -> ok.\ngarbage",
            Duration::from_secs(10),
        )
        .expect_err("the blocking path must reject the same trailing form");
    assert!(
        matches!(blocking_error, CompileError::Parse { .. }),
        "the blocking path must retain the parser diagnostic: {blocking_error:?}"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The public compile/eval terminal agrees with the mise-pinned C-BEAM on the
/// same source, normal return, and raised exception.
#[test]
fn node_eval_and_compile_match_pinned_otp_terminal_shapes() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let source = "-module(eval_import_diff).\n\
                  -export([add/2, boom/0]).\n\
                  add(A, B) -> A + B.\n\
                  boom() -> erlang:error(byebye).\n";
    let oracle_dir = tempfile::tempdir().expect("OTP oracle directory");
    let oracle_source = oracle_dir.path().join("eval_import_diff.erl");
    std::fs::write(&oracle_source, source).expect("write OTP oracle source");
    let script = format!(
        "File=\"eval_import_diff.erl\", {{ok,M}}=compile:file(File), \
         {{module,M}}=code:load_abs(filename:rootname(File)), \
         Value=M:add(7,35), \
         try M:boom() of _ -> halt(2) \
         catch Class:Reason -> io:format(\"~p~n\", [{{Value,Class,Reason}}]) end, \
         halt()."
    );
    let otp_output = Command::new(otp.join("bin/erl"))
        .current_dir(oracle_dir.path())
        .args(["-noshell", "-eval", &script])
        .output()
        .expect("run the mise-pinned OTP eval oracle");
    assert!(
        otp_output.status.success(),
        "OTP eval oracle failed: {}",
        String::from_utf8_lossy(&otp_output.stderr)
    );
    let otp_shape = String::from_utf8(otp_output.stdout).expect("OTP output is UTF-8");

    let _vm = exclusive_vm();
    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.join("lib")))
        .expect("embedded DREAM boots");
    let module = vm
        .node()
        .compile_and_load_blocking(source, Duration::from_secs(10))
        .expect("DREAM compiles the differential source");
    assert_eq!(module.as_str(), "eval_import_diff");
    let value: i64 = vm
        .node()
        .eval_blocking(
            "eval_import_diff",
            "add",
            &[7_i64, 35],
            Duration::from_secs(2),
        )
        .expect("DREAM evaluates add/2");
    let raised: Result<i64, EvalError> = vm.node().eval_blocking(
        "eval_import_diff",
        "boom",
        &[] as &[i64],
        Duration::from_secs(2),
    );
    let EvalError::Raised(exception) = raised.expect_err("boom/0 must raise") else {
        panic!("boom/0 must preserve its typed exception")
    };
    assert_eq!(exception.class, ExceptionClass::Error);
    let reason: Atom = exception.reason.decode().expect("decode raised atom");
    let dream_shape = format!("{{{value},error,{}}}\n", reason.as_str());
    assert_eq!(dream_shape, otp_shape);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn vm_config_controls_breaking_import_reloads() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let _vm = exclusive_vm();
    let otp_lib = otp.join("lib");
    let good = "-module(strict_config_import_probe).\n\
                -export([value/0]).\n\
                value() -> 1.\n";
    let breaking = "-module(strict_config_import_probe).\n\
                    -export([other/0]).\n\
                    other() -> 2.\n";

    let strict = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp_lib.clone())
            .strict_imports(true),
    )
    .expect("strict embedded DREAM boots");
    let strict_module = strict
        .node()
        .compile_and_load_blocking(good, Duration::from_secs(10))
        .expect("initial import target loads");
    assert_eq!(strict_module.as_str(), "strict_config_import_probe");
    assert_eq!(
        strict_import::value_blocking(strict.node(), Duration::from_secs(2))
            .expect("initial import works"),
        1
    );
    let rejection = strict
        .node()
        .compile_and_load_blocking(breaking, Duration::from_secs(10))
        .expect_err("strict mode rejects a breaking reload");
    assert!(
        rejection.to_string().contains("native_imports"),
        "the rejection should name the import policy: {rejection}"
    );
    assert_eq!(
        strict_import::value_blocking(strict.node(), Duration::from_secs(2))
            .expect("the previous generation stays active"),
        1
    );
    assert_eq!(strict.stop_blocking(), ShutdownOutcome::Drained);

    let permissive = Vm::start_blocking(VmConfig::new().library_dir(otp_lib).strict_imports(false))
        .expect("permissive embedded DREAM boots");
    permissive
        .node()
        .compile_and_load_blocking(good, Duration::from_secs(10))
        .expect("initial import target loads");
    permissive
        .node()
        .compile_and_load_blocking(breaking, Duration::from_secs(10))
        .expect("permissive mode accepts a breaking reload");
    assert!(matches!(
        strict_import::value_blocking(permissive.node(), Duration::from_secs(2)),
        Err(ImportError::Undef { .. })
    ));
    assert_eq!(permissive.stop_blocking(), ShutdownOutcome::Drained);
}
