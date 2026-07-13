//! Embedded mode, the full round trip: **a Rust binary hosts DREAM, writes
//! Erlang into it at runtime, calls it, and the Erlang calls back into Rust.**
//!
//! No files. No `erlc`. No toolchain invocation. One process. Everything below
//! goes through the PUBLIC embedding surface (`Dream::start` / `DreamConfig` /
//! `Dream::node`), which is what a `main()` that links DREAM would write:
//!
//! 1. Boot an embedded DREAM with an OTP code path (`DreamConfig::erl_libs`).
//! 2. Register a native Rust gen_server on it, by name.
//! 3. DEFINE an Erlang module at runtime -- `erl_scan` -> `erl_parse` ->
//!    `compile:forms/2` -> `erlang:load_module/2`, the OTP compiler executing
//!    *inside DREAM* -- whose body `gen_server:call`s that Rust server.
//! 4. Call the freshly defined module.
//! 5. Get the Rust server's answer back.
//!
//! The Elixir seam, for the record: DREAM runs Elixir's EVALUATOR fine
//! (`Code.eval_string`, incl. `GenServer.call` into a native Rust server), but
//! `defmodule` / `Code.compile_string` additionally needs the `:elixir`
//! APPLICATION started -- it reads an `elixir_config` ETS table the application
//! creates -- and no profile here boots an application controller. So step 3 is
//! written in Erlang.

#![cfg(feature = "beam")]

use std::path::PathBuf;

use dreamvm_host_runtime::{Dream, DreamConfig, Node};
use dreamvm_nif::{ImportError, OwnedTerm, beam_module};
use dreamvm_term::Term;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::Atom;

#[beam_module("strict_config_import_probe")]
mod strict_import {
    #[import]
    pub(super) fn value() -> i64;
}

fn exclusive_vm() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// 2. The embedded business logic: a native Rust gen_server.
// ---------------------------------------------------------------------------

/// Answers `{add, A, B}` with `A + B`. Registered as `adder`; BEAM code reaches
/// it with an ordinary `gen_server:call/2`.
struct Adder;

impl GenServer for Adder {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        match &envelope.request {
            EtfTerm::Tuple(els)
                if els.len() == 3 && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "add") =>
            {
                let n = |t: &EtfTerm| match t {
                    EtfTerm::SmallInteger(n) => i64::from(*n),
                    EtfTerm::Integer(n) => i64::from(*n),
                    other => panic!("not an integer: {other:?}"),
                };
                CallReply::Reply {
                    reply_term: EtfTerm::Integer((n(&els[1]) + n(&els[2])) as i32),
                    state,
                }
            }
            _ => CallReply::Reply {
                reply_term: EtfTerm::Atom("bad_request".parse().unwrap()),
                state,
            },
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// Term helpers (the `Node::eval_blocking_terms` argument shapes).
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(Atom::known(s))
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

/// An Erlang STRING (a list of codepoints) -- what `erl_scan:string/1` takes.
/// Not a binary.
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
    node.eval_blocking_terms(
        module,
        function,
        args.iter().map(OwnedTerm::from_raw).collect(),
    )
    .map(OwnedTerm::into_raw)
    .unwrap_or_else(|error| panic!("{module}:{function} failed: {error}"))
}

// ---------------------------------------------------------------------------
// 3. Define an Erlang module at runtime, with DREAM's own hosted OTP compiler.
// ---------------------------------------------------------------------------

/// `erl_scan` -> `erl_parse:parse_form` per form -> `compile:forms/2` ->
/// `erlang:load_module/2`. Every step is OTP code, executed BY DREAM.
fn define_erlang_module(node: &Node, src: &str) -> String {
    // Scan.
    let scanned = eval_terms(node, "erl_scan", "string", vec![erl_string(src)]);
    let tokens = to_vec(&expect_tagged(&scanned, "ok")[1]);

    // Split on `dot` tokens; parse each form.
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

    // Compile, in memory.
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

    // Load it into the running VM. `erlang:load_module/2` is OTP bytecode that
    // guards `Prep when erlang:is_reference(Prep)` on the prepared-code handle
    // (erlang.erl:7513) -- DREAM's handle is a reference, per OTP's
    // `-opaque prepared_code() :: reference()` (erlang.erl:394).
    let loaded = eval_terms(node, "erlang", "load_module", vec![ok[1].clone(), beam]);
    let m = expect_tagged(&loaded, "module");
    assert!(is_atom(&m[1], &module));
    module
}

/// Locate an OTP install: `DREAM_OTP_ROOT`, else the `erl` on `PATH`.
fn otp_root() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("DREAM_OTP_ROOT") {
        let path = PathBuf::from(root);
        if path.is_dir() {
            return Some(path);
        }
    }
    let out = std::process::Command::new("erl")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8(out.stdout).expect("utf8 root_dir").trim()))
}

// ---------------------------------------------------------------------------
// The round trip.
// ---------------------------------------------------------------------------

#[test]
fn a_rust_binary_writes_erlang_into_its_embedded_vm_and_the_erlang_calls_rust_back() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root (set DREAM_OTP_ROOT or put `erl` on PATH)");
        return;
    };
    let _vm = exclusive_vm();

    // 1. Boot the embedded VM WITH a code path. Without `erl_libs` the module
    //    set is empty and not even `lists` resolves -- native processes only.
    let dream =
        Dream::start(DreamConfig::new().erl_libs(otp.join("lib").to_string_lossy().into_owned()))
            .expect("embedded DREAM boots");
    let node = dream.node();

    // 2. The Rust service, registered under a name BEAM code can reach.
    node.spawn_gen_server::<Adder>("adder".parse().unwrap(), EtfTerm::Nil)
        .expect("spawn the native gen_server");

    // 3. Write Erlang, at runtime, from Rust. Its body calls the Rust server.
    let module = define_erlang_module(
        node,
        "-module(bridge).\n\
         -export([add/2]).\n\
         add(A, B) -> gen_server:call(adder, {add, A, B}).\n",
    );
    assert_eq!(module, "bridge");

    // 4. + 5. Call the freshly defined Erlang, which calls back into Rust.
    let sum: i64 = node
        .eval_blocking("bridge", "add", &[2i64, 40i64])
        .expect("bridge:add/2 -> gen_server:call(adder, ..) -> the Rust server");
    assert_eq!(sum, 42);

    dream.stop();
}

/// The floor this makes explicit: a bare `DreamConfig::new()` (no
/// `erl_libs`) can reach NO BEAM module at all -- not `lists`, not `erl_scan`.
/// Native processes only. That is the intended "Lua mode", but it is a surprise
/// if you do not know it, so it is pinned here.
#[test]
fn default_config_without_erl_libs_reaches_no_beam_module() {
    let _vm = exclusive_vm();
    let dream = Dream::start(DreamConfig::new()).expect("embedded DREAM boots");
    let node = dream.node();

    let outcome: Result<i64, _> = node.eval_blocking("lists", "sum", &[vec![1i64, 2, 3]]);
    assert!(
        outcome.is_err(),
        "a embedded VM with no erl_libs must not resolve `lists` (got {outcome:?})"
    );

    dream.stop();
}

/// The same round trip, through the PROMOTED one-liner: `Node::compile_and_load`.
///
/// The scan / parse / compile / load pipeline is a capability an embedder wants,
/// not a test convenience, so it lives on `Node`. This is the exact shape the
/// README shows: a Rust binary compiles Erlang into its own embedded VM, and
/// that Erlang calls straight back into a supervised Rust gen_server.
#[test]
fn compile_and_load_is_the_whole_round_trip_in_one_call() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let _vm = exclusive_vm();

    let dream =
        Dream::start(DreamConfig::new().erl_libs(otp.join("lib").to_string_lossy().into_owned()))
            .expect("embedded DREAM boots with a code path");
    let node = dream.node();

    node.spawn_gen_server::<Adder>("adder".parse().unwrap(), EtfTerm::Nil)
        .expect("the native Rust gen_server starts");

    let module = node
        .compile_and_load(
            "-module(bridge).\n\
             -export([add/2]).\n\
             add(A, B) -> gen_server:call(adder, {add, A, B}).\n",
        )
        .expect("DREAM compiles and loads Erlang it was handed at runtime");
    assert_eq!(module, "bridge");

    let sum: i64 = node
        .eval_blocking("bridge", "add", &[2i64, 40i64])
        .expect("the freshly-compiled Erlang calls the Rust server");
    assert_eq!(
        sum, 42,
        "2 + 40, via Erlang DREAM compiled, answered by Rust"
    );

    dream.stop();
}

/// A compile error comes back as an `Err` carrying the compiler's own
/// diagnostics -- not a panic, and not a silently-empty module.
#[test]
fn compile_and_load_surfaces_compiler_errors() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let _vm = exclusive_vm();

    let dream =
        Dream::start(DreamConfig::new().erl_libs(otp.join("lib").to_string_lossy().into_owned()))
            .expect("embedded DREAM boots");
    let node = dream.node();

    let err = node
        .compile_and_load("-module(broken).\n-export([f/0]).\nf() -> undefined_fun().\n")
        .expect_err("a call to an undefined local function must not compile");
    let rendered = format!("{err:?}");
    assert!(
        rendered.contains("compile:forms/2 failed"),
        "the compiler's own diagnostics should survive: {rendered}"
    );

    dream.stop();
}

#[test]
fn dream_config_controls_breaking_import_reloads() {
    let Some(otp) = otp_root() else {
        eprintln!("SKIP: no OTP root");
        return;
    };
    let _vm = exclusive_vm();
    let erl_libs = otp.join("lib").to_string_lossy().into_owned();
    let good = "-module(strict_config_import_probe).\n\
                -export([value/0]).\n\
                value() -> 1.\n";
    let breaking = "-module(strict_config_import_probe).\n\
                    -export([other/0]).\n\
                    other() -> 2.\n";

    let strict = Dream::start(
        DreamConfig::new()
            .erl_libs(erl_libs.clone())
            .strict_imports(true),
    )
    .expect("strict embedded DREAM boots");
    strict
        .node()
        .compile_and_load(good)
        .expect("initial import target loads");
    assert_eq!(
        strict_import::value(strict.node()).expect("initial import works"),
        1
    );
    let rejection = strict
        .node()
        .compile_and_load(breaking)
        .expect_err("strict mode rejects a breaking reload");
    assert!(
        rejection.to_string().contains("native_imports"),
        "the rejection should name the import policy: {rejection}"
    );
    assert_eq!(
        strict_import::value(strict.node()).expect("the previous generation stays active"),
        1
    );
    strict.stop();

    let permissive = Dream::start(DreamConfig::new().erl_libs(erl_libs).strict_imports(false))
        .expect("permissive embedded DREAM boots");
    permissive
        .node()
        .compile_and_load(good)
        .expect("initial import target loads");
    permissive
        .node()
        .compile_and_load(breaking)
        .expect("permissive mode accepts a breaking reload");
    assert!(matches!(
        strict_import::value(permissive.node()),
        Err(ImportError::Undef { .. })
    ));
    permissive.stop();
}
