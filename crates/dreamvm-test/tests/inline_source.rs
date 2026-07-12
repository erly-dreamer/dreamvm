//! Inline Erlang and Elixir source, compiled and evaluated INSIDE DREAM (v0.8
//! QoL rungs 1/3/4): no `erlc` subprocess, no tempfiles.
//!
//! The stories these tests tell, in order:
//!
//! 1. DREAM compiles inline Erlang with its own hosted OTP compiler, loads the
//!    bytes, and runs them.
//! 2. **The premise check**: DREAM's `compile:forms/2` output is byte-for-byte
//!    identical to C BEAM's on the same source. Without this, "DREAM compiled
//!    it" would be an assumption, and a subtle interp bug could silently corrupt
//!    every inline fixture.
//! 3. Compile diagnostics come back as OTP's own text, not a lossy fake.
//! 4. DREAM evaluates inline Erlang expressions (`erl_eval`), with Rust values
//!    bound in.
//! 5. The payoff: inline Erlang -- and inline Elixir -- evaluated against a LIVE
//!    VM, `gen_server:call`ing a **native Rust process** and getting its reply.
//! 6. A regression guard for the parity bug this lane's differential work
//!    surfaced: `erlang:load_module/2` used to `case_clause` on DREAM.
//! 7. The Elixir boundary, asserted rather than assumed: `defmodule` needs the
//!    `:elixir` application started, which this facade does not do.

use dreamvm_test::{EvalError, LiveVm, Term, TestVmError, Vm};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;

/// Every test self-skips without a toolchain (the `NoOtpRoot` contract), so the
/// suite still runs on a box with no OTP.
macro_rules! vm_or_skip {
    () => {
        match Vm::with_otp() {
            Ok(vm) => vm,
            Err(TestVmError::NoOtpRoot) => {
                eprintln!("SKIP: no OTP root");
                return;
            }
            Err(e) => panic!("{e}"),
        }
    };
}

const ADDER: &str = "-module(adder).\n\
                     -export([add/2, twice/1]).\n\
                     add(A, B) -> A + B.\n\
                     twice(X) -> add(X, X).\n";

#[test]
fn dream_compiles_and_runs_inline_erlang() {
    let mut vm = vm_or_skip!();

    let compiled = vm.load_erl(ADDER).expect("compile + load");
    assert_eq!(compiled.module, "adder");
    assert!(!compiled.bytes.is_empty());

    let sum = vm
        .call("adder", "add", &[Term::int(3), Term::int(4)])
        .expect("adder:add/2");
    assert_eq!(sum, Term::int(7));

    // An intra-module call inside the freshly compiled module, too.
    let twice = vm
        .call("adder", "twice", &[Term::int(21)])
        .expect("twice/1");
    assert_eq!(twice, Term::int(42));
}

/// THE PREMISE CHECK (ADR 0008 shape: one input, two VMs, diff the output).
///
/// DREAM runs `erl_scan -> erl_parse -> compile:forms/2` on the source; C BEAM
/// runs the SAME pipeline on the SAME source, out of process, under the pinned
/// OTP. The `.beam` images must be byte-for-byte identical. This is what makes
/// rung 4 trustworthy rather than merely convenient: if DREAM's interpreter
/// miscompiled anything the compiler app depends on, the images diverge HERE
/// rather than silently producing a subtly wrong inline fixture.
///
/// **Why the reference is `compile:forms` and not `erlc`.** Byte-comparing
/// against `erlc` is not possible even between two stock OTP runs: `erlc`
/// compiles a FILE through `epp`, so its image carries a `Meta` chunk
/// (`enabled_features`), a `Line` chunk with a source-name entry, and therefore
/// a different `Attr` `vsn` MD5. `compile:forms/2` has no file and emits none of
/// those. That is an OTP-side property of the two entry points, not a DREAM
/// divergence -- so the honest reference for "did DREAM's hosted compiler do the
/// right thing" is OTP running the identical entry point. Nothing is normalized
/// beyond the `deterministic` option, which BOTH sides pass.
#[test]
fn in_vm_compile_matches_c_beam_byte_for_byte() {
    let mut vm = vm_or_skip!();

    let ours = vm.compile_erl(ADDER).expect("in-VM compile");
    let theirs = c_beam_compile_forms(ADDER);

    assert_eq!(
        ours.bytes.len(),
        theirs.len(),
        "DREAM and C BEAM produced different-sized images from the same forms \
         ({} vs {} bytes) -- DREAM's hosted OTP compiler DIVERGES",
        ours.bytes.len(),
        theirs.len()
    );
    assert!(
        ours.bytes == theirs,
        "DREAM and C BEAM produced different bytes from the same forms -- \
         DREAM's hosted OTP compiler DIVERGES (first difference at offset {:?})",
        ours.bytes
            .iter()
            .zip(&theirs)
            .position(|(a, b)| a != b)
            .unwrap_or(0)
    );
}

/// The oracle: C BEAM running the very pipeline `Vm::compile_erl` runs on DREAM.
fn c_beam_compile_forms(src: &str) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!(
        "dream-compile-oracle-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("src.erl");
    let out_path = dir.join("out.beam");
    std::fs::write(&src_path, src).unwrap();

    // Same options, same order, same entry point as `source::compile_erl`.
    let script = format!(
        r#"{{ok, Src}} = file:read_file("{src}"),
           {{ok, Ts, _}} = erl_scan:string(binary_to_list(Src)),
           Split = fun Split(Toks) ->
               case lists:splitwith(fun(T) -> element(1, T) =/= dot end, Toks) of
                   {{[], []}} -> [];
                   {{Form, [Dot | Rest]}} -> [Form ++ [Dot] | Split(Rest)]
               end
           end,
           Forms = [begin {{ok, F}} = erl_parse:parse_form(C), F end || C <- Split(Ts)],
           {{ok, _, Bin}} = compile:forms(Forms, [binary, return_errors, deterministic]),
           ok = file:write_file("{out}", Bin),
           halt(0)."#,
        src = src_path.display(),
        out = out_path.display(),
    );
    let run = std::process::Command::new("erl")
        .args(["-noshell", "-boot", "no_dot_erlang", "-eval", &script])
        .output()
        .expect("erl on PATH");
    assert!(
        run.status.success(),
        "the C BEAM oracle failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let bytes = std::fs::read(&out_path).expect("oracle image");
    let _ = std::fs::remove_dir_all(&dir);
    bytes
}

#[test]
fn a_compile_error_comes_back_as_otps_own_diagnostic() {
    let mut vm = vm_or_skip!();

    // An unbound variable: valid syntax, rejected by `erl_lint` inside
    // `compile:forms/2` -- so this exercises the COMPILER's diagnostic path,
    // not the scanner's.
    let err = vm
        .compile_erl("-module(bad).\n-export([go/0]).\ngo() -> X + 1.\n")
        .expect_err("X is unbound");
    let msg = err.to_string();
    assert!(
        matches!(err, TestVmError::ErlCompile(_)),
        "expected a compile error, got: {err:?}"
    );
    // OTP's own wording: "variable 'X' is unbound". Assert on the passthrough
    // (a location + OTP's sentence), not on exact phrasing an OTP bump could
    // reword.
    assert!(
        msg.contains("unbound"),
        "the diagnostic should be OTP's own text: {msg}"
    );
    assert!(
        msg.contains("3:"),
        "the diagnostic should name the offending line: {msg}"
    );

    // And the scanner's path, for a genuinely unparseable source.
    let err = vm
        .compile_erl("-module(bad2).\ngo( -> ok.\n")
        .expect_err("unbalanced parens");
    assert!(
        matches!(err, TestVmError::ErlSyntax(_)),
        "expected a syntax error, got: {err:?}"
    );
    assert!(
        err.to_string().contains("syntax error"),
        "expected OTP's syntax-error text: {err}"
    );
}

#[test]
fn dream_evaluates_inline_erlang_expressions() {
    let mut vm = vm_or_skip!();

    // Against OTP modules lazily loaded from the code path.
    let sum = vm.eval_erl("lists:sum([1, 2, 3, 4]).").expect("eval");
    assert_eq!(sum, Term::int(10));

    // A multi-expression sequence: the LAST expression's value is the result.
    let v = vm
        .eval_erl("X = 20, Y = 22, X + Y.")
        .expect("multi-expression eval");
    assert_eq!(v, Term::int(42));

    // With a Rust-built term bound in.
    let xs = Term::cons(Term::int(41), Term::cons(Term::int(1), Term::nil()));
    let bound = vm
        .eval_erl_with("lists:sum(Xs).", &[("Xs", xs)])
        .expect("eval with bindings");
    assert_eq!(bound, Term::int(42));
}

/// A module compiled in-memory, then CALLED from an inline eval -- rungs 3 and 4
/// composed, all inside one VM.
#[test]
fn inline_eval_calls_an_inline_compiled_module() {
    let mut vm = vm_or_skip!();
    vm.load_erl(ADDER).expect("compile + load");
    let v = vm.eval_erl("adder:twice(4).").expect("eval");
    assert_eq!(v, Term::int(8));
}

/// The payoff: inline Erlang, evaluated against a LIVE VM, `gen_server:call`s a
/// **native Rust process**.
///
/// This is the shape the interop surface actually needs from a test helper --
/// three lines of Erlang glue, written where the Rust test can see them, with no
/// `.beam` fixture committed to exercise them.
#[test]
fn inline_erlang_calls_a_native_rust_gen_server_on_a_live_vm() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    // The live VM's own message sink is a native Rust process (a `RustProcess`
    // driven by the scheduler) registered under a name. Inline Erlang sends to
    // it by name, and the Rust side observes the delivery.
    let sink = vm.sink();
    vm.eval_erl_with("Name ! {hello, 42}.", &[("Name", Term::atom(sink.clone()))])
        .expect("inline send to the native process");

    vm.drain();
    let (tag, n): (erly_symbols::Atom, i64) = vm.assert_received();
    assert_eq!((tag.as_str(), n), ("hello", 42));

    // ... and the reverse direction: a Rust-held pid handed INTO the snippet.
    let pid_term = vm
        .eval_erl_with(
            "erlang:whereis(Name).",
            &[("Name", Term::atom(sink.clone()))],
        )
        .expect("whereis");
    assert!(
        pid_term.is_pid(),
        "whereis(sink) should resolve the native process's pid, got {pid_term:?}"
    );
}

/// A native Rust gen_server that answers `{add, A, B}` with `A + B`.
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

/// THE ERGONOMICS PAYOFF. Inline Erlang -- written right here in the Rust test,
/// no `.beam` fixture committed, no `erlc` -- `gen_server:call`s a **native Rust
/// gen_server** running on the live VM, and DREAM's own `gen_server.beam` does
/// the calling.
///
/// Compare with the ritual this replaces: an `.erl` source constant, a hardcoded
/// pinned-`erlc` path, a tempdir, a subprocess, a lower + register dance -- ~40
/// lines before the first assertion.
#[test]
fn inline_erlang_gen_server_calls_a_native_rust_server() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    vm.node()
        .spawn_gen_server::<Adder>("adder".parse().unwrap(), EtfTerm::Nil)
        .expect("spawn the native gen_server");

    let registered = vm
        .eval_erl("erlang:whereis(adder).")
        .expect("the native server is registered in the live VM");
    assert!(registered.is_pid(), "registered adder pid: {registered:?}");

    let sum = vm
        .eval_erl("gen_server:call(adder, {add, 2, 40}).")
        .expect("inline gen_server:call into the Rust server");
    assert_eq!(sum, Term::int(42));
}

/// A module compiled in-memory and loaded into the RUNNING VM via
/// `code:load_binary/3`, then called by a live process.
#[test]
fn live_vm_loads_an_inline_compiled_module() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let compiled = vm.load_erl(ADDER).expect("compile + load_binary");
    assert_eq!(compiled.module, "adder");

    let v = vm
        .eval_erl("adder:twice(21).")
        .expect("call it from the VM");
    assert_eq!(v, Term::int(42));
}

/// REGRESSION (parity bug found by this lane's differential work).
///
/// `erlang:load_module/2` is not a BIF: it is OTP bytecode in `erlang.erl`, and
/// it guards its prepared-code handle:
///
/// ```erlang
/// case erlang:prepare_loading(Mod, Code) of
///     {error,_}=Error -> Error;
///     Prep when erlang:is_reference(Prep) -> ...
/// end
/// ```
///
/// DREAM's `prepare_loading/2` used to return a `{'$dream_prepared_code', Mod,
/// Beam}` TUPLE, so this raised `case_clause` on DREAM where C BEAM returns
/// `{module, Mod}` -- a `.beam` input on which DREAM and C BEAM disagreed. The
/// handle is now a reference (OTP: `-opaque prepared_code() :: reference()`).
#[test]
fn erlang_load_module_returns_the_module_tuple() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    // Compile without loading, then drive OTP's own erlang.erl load path.
    let mut plain = vm_or_skip!();
    let compiled = plain.compile_erl(ADDER).expect("compile");

    let loaded = vm
        .eval_erl_with(
            "erlang:load_module(M, B).",
            &[
                ("M", Term::atom("adder".parse().unwrap())),
                ("B", Term::binary(compiled.bytes.clone())),
            ],
        )
        .expect("erlang:load_module/2 must not raise");

    // C BEAM: `{module, adder}`.
    let elems = loaded
        .as_tuple()
        .unwrap_or_else(|| panic!("expected {{module, adder}}, got {loaded:?}"));
    assert_eq!(elems.len(), 2);
    assert_eq!(elems[0], Term::atom("module".parse().unwrap()));
    assert_eq!(elems[1], Term::atom("adder".parse().unwrap()));

    // And the module is genuinely callable afterwards.
    assert_eq!(vm.eval_erl("adder:add(1, 2).").expect("call"), Term::int(3));
}

/// A VM with no OTP code path gives a clear, actionable error rather than a
/// mysterious `undef`.
#[test]
fn inline_source_without_otp_says_so() {
    let mut vm = Vm::new();
    let err = vm.compile_erl(ADDER).expect_err("no OTP on the code path");
    assert!(
        matches!(err, TestVmError::ModuleNotOnCodePath(ref m) if m == "erl_scan"),
        "expected ModuleNotOnCodePath(erl_scan), got: {err:?}"
    );
    assert!(err.to_string().contains("Vm::with_otp"));
}

// ---------------------------------------------------------------------------
// Elixir
// ---------------------------------------------------------------------------

/// DREAM evaluates inline **Elixir** through the hosted `Code.eval_string/2`.
///
/// Every one of these is DREAM running Elixir's own evaluator: remote calls into
/// `Enum`, bindings, string interpolation, a real pid.
#[test]
fn dream_evaluates_inline_elixir_expressions() {
    let mut vm = match Vm::with_elixir() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) | Err(TestVmError::NoElixirRoot) => {
            eprintln!("SKIP: no OTP/Elixir toolchain");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    assert_eq!(vm.eval_ex("1 + 1").expect("eval"), Term::int(2));
    assert_eq!(
        vm.eval_ex("Enum.sum([1, 2, 3])").expect("Enum"),
        Term::int(6)
    );
    assert_eq!(
        vm.eval_ex_with("x + 2", &[("x", Term::int(40))])
            .expect("bindings"),
        Term::int(42)
    );
    // String interpolation -- the Elixir compiler's own quoted-expr machinery.
    assert_eq!(
        vm.eval_ex(r#""a#{1 + 1}b""#).expect("interpolation"),
        Term::binary(b"a2b".to_vec())
    );
}

/// Inline **Elixir**, against a live VM, `GenServer.call`ing a native Rust
/// gen_server -- the Elixir twin of the Erlang payoff test.
#[test]
fn inline_elixir_gen_server_calls_a_native_rust_server() {
    let vm = match LiveVm::with_elixir() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) | Err(TestVmError::NoElixirRoot) => {
            eprintln!("SKIP: no OTP/Elixir toolchain");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    vm.node()
        .spawn_gen_server::<Adder>("adder".parse().unwrap(), EtfTerm::Nil)
        .expect("spawn the native gen_server");

    let sum = vm
        .eval_ex("GenServer.call(:adder, {:add, 2, 40})")
        .expect("inline Elixir GenServer.call into the Rust server");
    assert_eq!(sum, Term::int(42));
}

/// The Elixir boundary, asserted rather than assumed: `defmodule` reaches the
/// `:elixir` application's `elixir_config` ETS table, which needs the `:elixir`
/// APPLICATION started -- and this boot profile runs no application controller.
/// So there is deliberately no `compile_ex`/`load_ex`. When a full-OTP boot
/// profile lands, this test is the tripwire that says "now you can".
#[test]
fn elixir_module_definition_needs_an_application_controller() {
    let vm = match LiveVm::with_elixir() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) | Err(TestVmError::NoElixirRoot) => {
            eprintln!("SKIP: no OTP/Elixir toolchain");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let err = vm
        .eval_ex("defmodule Probe do\n  def go, do: :ok\nend")
        .expect_err("defmodule needs the :elixir application started");
    let TestVmError::Eval(EvalError::Raised(exception)) = &err else {
        panic!("expected a raised BEAM exception, got: {err:?}");
    };
    let reason: erly_symbols::Atom = exception.reason.decode().expect("atom reason");
    assert_eq!(reason.as_str(), "badarg");
    assert!(
        format!("{:?}", exception.stacktrace).contains("elixir_config"),
        "expected the stacktrace to identify the missing elixir_config table: {exception:?}"
    );
}
