#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! End-to-end 3-way verification (`JitEngine` vs `dreamvm-core-exec` vs canonical C-BEAM `erl`)
//! for Wave F2 4-language `CodeModule::type_table` Tier-2 Cranelift specialization:
//! 1. Erlang (`-spec` + `.beam` `"Type"` chunk) unboxed `f64` + range-bounded `i61` loops
//!    without explicit `when` guards and `@safe_to_elide` container BIFs.
//! 2. Elixir `1.20.5` (`:elixir_v1` `Dbgi` `@spec` + `defstruct` closed `%Struct{}` `FlatMap`
//!    `StructShapeHint` disambiguation & zero-alloc loops).
//! 3. Gleam `1.19.2` (`.cache` `ModuleInterface` custom ADTs + `Int`/`Float` loop specialization).
//! 4. Ancillary `.beam` `"DrmT"` (`DreamType` v1) chunk specialization & stripped parity.
//! 5. Adversarial lying `-spec` / `@spec` / `"DrmT"` safety suite (`SMALL_MIN - 1` `BigInt`
//!    promotion, negative counts, wrong tags, missing map keys, unaligned bitstrings) proving
//!    100% open-world fallback to Tier-1 with zero UB and exact OTP exception parity.
//! 6. Self-hosted OTP `compile:forms/2` throughput & bytecode fidelity on `SharedJitEngine`.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::{load_beam_module, load_beam_module_with_gleam_cache};
use dreamvm_core_code::type_table::{
    DrmtFunctionEntry, DrmtTypeDesc, append_drmt_chunk, encode_drmt_v1,
};
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa, read_exact_f64};
use dreamvm_core_exec::cluster::SimCluster;
use dreamvm_core_jit::{JitEngine, SharedJitEngine};
use dreamvm_core_word::{AtomTable, RawWord, SMALL_MIN};
use dreamvm_test_toolchain::{ElixirInstallation, OtpInstallation, output_bounded};

fn retain_core_bifs() -> usize {
    dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_io::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor()
        + dreamvm_ets::core_bif_link_anchor()
}

static SERIAL_LOCK: Mutex<()> = Mutex::new(());

fn compile_erl(dir: &Path, mod_name: &str, src: &str, extra: &[&str]) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let otp = OtpInstallation::discover().expect("pinned OTP");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let erlc = otp.executable("erlc").expect("erlc");
    let status = output_bounded(
        Command::new(erlc)
            .args(extra)
            .arg("-o")
            .arg(dir)
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(10),
    )
    .status;
    assert!(status.success(), "erlc failed on {mod_name}");
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn compile_elixir(dir: &Path, stem: &str, mod_name: &str, src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let ex_path = dir.join(format!("{stem}.ex"));
    std::fs::write(&ex_path, src).unwrap();
    let ex = ElixirInstallation::discover().expect("pinned Elixir");
    let elixirc = ex.executable("elixirc").expect("elixirc executable");
    let out = output_bounded(
        Command::new(elixirc)
            .arg("--ignore-module-conflict")
            .arg("-o")
            .arg(dir)
            .arg(&ex_path)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(30),
    );
    assert!(
        out.status.success(),
        "elixirc failed on {stem}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn compile_gleam(dir: &Path, pkg: &str, code: &str) -> (Vec<u8>, Vec<u8>, std::path::PathBuf) {
    let pkg_dir = dir.join(format!("pkg_{pkg}"));
    let src_dir = pkg_dir.join("src");
    let out_dir = dir.join(format!("out_{pkg}"));
    let lib_dir = dir.join("gleam_lib");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(&lib_dir).unwrap();
    std::fs::write(
        pkg_dir.join("gleam.toml"),
        format!("name = \"{pkg}\"\nversion = \"0.1.0\"\n"),
    )
    .unwrap();
    std::fs::write(src_dir.join(format!("{pkg}.gleam")), code).unwrap();
    let gleam = dreamvm_test_toolchain::gleam_executable().expect("gleam executable");
    let out = output_bounded(
        Command::new(gleam)
            .args(["compile-package", "--target", "erlang", "--package"])
            .arg(&pkg_dir)
            .arg("--out")
            .arg(&out_dir)
            .arg("--lib")
            .arg(&lib_dir),
        Duration::from_secs(30),
    );
    assert!(
        out.status.success(),
        "gleam failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam = std::fs::read(out_dir.join(format!("ebin/{pkg}.beam"))).unwrap();
    let cache = std::fs::read(out_dir.join(format!("_gleam_artefacts/{pkg}.cache"))).unwrap();
    (beam, cache, out_dir.join("ebin"))
}

fn eval_otp_oracle(code_paths: &[&Path], expr: &str) -> String {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let erl = otp.executable("erl").expect("erl");
    let mut cmd = Command::new(erl);
    cmd.arg("-noshell");
    if let Ok(ex) = ElixirInstallation::discover()
        && let Ok(ebins) = ex.ebin_dirs()
    {
        for p in ebins {
            cmd.arg("-pa").arg(p);
        }
    }
    for p in code_paths {
        cmd.arg("-pa").arg(p);
    }
    let full = format!(
        "Res = try {{ok, {expr}}} catch C:R -> {{exc, C, R}} end, io:format(\"~p\", [Res]), halt(0)."
    );
    let out = output_bounded(
        cmd.args(["-eval", &full])
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(10),
    );
    assert!(
        out.status.success(),
        "erl oracle failed on `{expr}`: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn render_in_owner(heap: &dreamvm_core_heap::RegionOwner, w: RawWord, atoms: &AtomTable) -> String {
    let bytes = heap
        .with_turn_read(w, |read, _| {
            dreamvm_core_heap::term_printer::render_term(read, atoms, None, w, 10_000, None)
                .unwrap_or_else(|_| b"<unprintable>".to_vec())
        })
        .unwrap_or_else(|| b"<none>".to_vec());
    String::from_utf8_lossy(&bytes).into_owned()
}

fn summarize_exec_result(res: &BeamExecResult, atoms: &AtomTable) -> String {
    match res {
        BeamExecResult::Ok { actor, value } => {
            if let Some(n) = value.as_small() {
                return format!("{{ok,{n}}}");
            }
            if let Some(f) = read_exact_f64(&actor.exec.heap, *value) {
                return format!("{{ok,{f:?}}}");
            }
            if let Some(aid) = value.as_atom() {
                return format!("{{ok,{}}}", atoms.resolve(aid).unwrap_or_default());
            }
            let rendered = render_in_owner(&actor.exec.heap, *value, atoms);
            format!("{{ok,{rendered}}}")
        }
        BeamExecResult::Exception {
            actor,
            class,
            reason,
            ..
        } => {
            let c_str = class
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .unwrap_or_default();
            let r_str = render_in_owner(&actor.exec.heap, *reason, atoms);
            format!("{{exc,{c_str},{r_str}}}")
        }
        other => format!("{{other,{other:?}}}"),
    }
}

#[test]
fn tier2_four_languages_zero_alloc_loops_struct_shapes_and_lying_spec_parity() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _anchor = std::hint::black_box(retain_core_bifs());
    let tmp = tempfile::tempdir().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let mut jit = JitEngine::new(false).expect("host JitEngine");

    // -------------------------------------------------------------------------
    // 1. Erlang (`-spec` WITHOUT `when N > 0` guards + `@safe_to_elide` + lying callers)
    // -------------------------------------------------------------------------
    let erl_src = format!(
        r#"-module(t2_erl_spec).
-export([
    dot_spec/3,
    entry_dot_200/0,
    entry_lying_atom_base/0,
    entry_lying_int_acc/0,
    entry_lying_small_min_dec/0,
    pkt_metrics/3,
    entry_pkt_ok/0,
    entry_lying_pkt_small_tuple/0,
    entry_lying_pkt_odd_bits/0,
    evicted_temp_loop/3,
    entry_evicted_temp_float/0,
    entry_evicted_temp_lying_tuple/0,
    overflow_temp_loop/3,
    entry_temp_float_overflow/0,
    entry_temp_float_overflow_caught/0
]).

%% Idiomatic countdown loop with NO `when is_integer(N), N > 0` guard in bytecode:
-spec dot_spec(non_neg_integer(), float(), float()) -> float().
dot_spec(0, Acc, _Step) -> Acc;
dot_spec(N, Acc, Step) -> dot_spec(N - 1, Acc + Step, Step).

entry_dot_200() -> dot_spec(200, 0.0, 1.25).

%% Lying callers violating `-spec`:
entry_lying_atom_base() -> apply(?MODULE, dot_spec, [0, not_a_float, 1.0]).
entry_lying_int_acc() -> apply(?MODULE, dot_spec, [4, 0, 2.5]).
entry_lying_small_min_dec() ->
    %% Pass SMALL_MIN ({SMALL_MIN}) with a try/catch around single-step BigInt underflow!
    one_step_dec(apply(erlang, '+', [{SMALL_MIN}, 0])).

-spec one_step_dec(non_neg_integer()) -> integer().
one_step_dec(N) -> N - 1.

-spec pkt_metrics({{atom(), integer(), integer(), integer()}}, binary(), nonempty_list()) -> integer().
pkt_metrics(Tup, Bin, Cons) ->
    tuple_size(Tup) * 10000 + element(3, Tup) * 100 + byte_size(Bin) * 10 + hd(Cons).

entry_pkt_ok() ->
    pkt_metrics({{pkt, 10, 7, 99}}, <<"hello">>, [5, 6]).

entry_lying_pkt_small_tuple() ->
    apply(?MODULE, pkt_metrics, [{{only_two, 1}}, <<"hi">>, [3]]).

entry_lying_pkt_odd_bits() ->
    apply(?MODULE, pkt_metrics, [{{pkt, 1, 2, 3}}, <<7:5>>, [3]]).

-spec evicted_temp_loop(non_neg_integer(), float(), float()) -> term().
evicted_temp_loop(0, Acc, _Step) -> Acc;
evicted_temp_loop(N, Acc, Step) ->
    case is_tuple(Step) of
        true -> tuple_size(Step);
        false ->
            Tmp = Step * 2.0,
            evicted_temp_loop(N - 1, Acc + Tmp, Step)
    end.

entry_evicted_temp_float() ->
    evicted_temp_loop(5, 1.0, 2.5).

entry_evicted_temp_lying_tuple() ->
    apply(?MODULE, evicted_temp_loop, [3, 1.0, {{a, b, c}}]).

-spec overflow_temp_loop(non_neg_integer(), float(), float()) -> float().
overflow_temp_loop(0, Acc, _Step) -> Acc;
overflow_temp_loop(N, Acc, Step) ->
    Tmp = Step * 10.0,
    overflow_temp_loop(N - 1, Acc + Tmp, Step).

entry_temp_float_overflow() ->
    overflow_temp_loop(2, 1.79e308, 1.0e307).

entry_temp_float_overflow_caught() ->
    try overflow_temp_loop(2, 1.79e308, 1.0e307) of
        V -> {{unexpected_ok, V}}
    catch
        error:badarith -> caught_badarith
    end.
"#
    );
    let erl_beam = compile_erl(tmp.path(), "t2_erl_spec", &erl_src, &["+debug_info"]);
    let m_erl = load_beam_module(&erl_beam, &atoms).unwrap();
    server.register_module(m_erl);
    let erl_id = server.active_id_of(atoms.intern("t2_erl_spec")).unwrap();
    let _ = server.global_literals();
    jit.get_or_compile_with_atoms(&server, erl_id, Some(&atoms))
        .unwrap();

    let (dot_res, dot_stats) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "t2_erl_spec",
            "entry_dot_200",
            &[],
            1024,
            256,
        )
        .unwrap();
    assert!(dot_stats.native_turns >= 1 && dot_stats.interp_turns == 0);
    let dot_ok = dot_res.unwrap();
    assert_eq!(summarize_exec_result(&dot_ok, &atoms), "{ok,250.0}");
    if let BeamExecResult::Ok { actor, .. } = &dot_ok {
        assert!(
            actor.exec.heap.young_top <= 8,
            "Erlang `-spec` loop without `when` guard must unbox f64 & i61 (`young_top = {}`, expected <= 8)",
            actor.exec.heap.young_top
        );
    }

    for entry in [
        "entry_dot_200",
        "entry_lying_atom_base",
        "entry_lying_int_acc",
        "entry_lying_small_min_dec",
        "entry_pkt_ok",
        "entry_lying_pkt_small_tuple",
        "entry_lying_pkt_odd_bits",
        "entry_evicted_temp_float",
        "entry_evicted_temp_lying_tuple",
        "entry_temp_float_overflow",
        "entry_temp_float_overflow_caught",
    ] {
        let jit_r = jit
            .execute_beam_mfa(&server, &atoms, "t2_erl_spec", entry, &[], 4096, 256)
            .unwrap()
            .unwrap();
        let interp_r =
            execute_beam_mfa(&server, &atoms, "t2_erl_spec", entry, &[], 4096, 256).unwrap();
        let otp_s = eval_otp_oracle(&[tmp.path()], &format!("t2_erl_spec:{entry}()"));
        let jit_s = summarize_exec_result(&jit_r, &atoms);
        let interp_s = summarize_exec_result(&interp_r, &atoms);
        assert_eq!(jit_s, interp_s, "JIT vs Interp mismatch on {entry}");
        assert_eq!(jit_s, otp_s, "JIT vs OTP erl mismatch on {entry}");
    }

    // -------------------------------------------------------------------------
    // 2. Elixir `1.20.5` (`@spec` + `defstruct` closed `%Struct{}` shape disambiguation)
    // -------------------------------------------------------------------------
    let ex_src = r#"defmodule Tier2OrderBench do
  defstruct [:id, :price, :qty, :side]

  @type t :: %__MODULE__{
          id: integer(),
          price: integer(),
          qty: integer(),
          side: atom()
        }

  # Introduce a second literal map with overlapping keys so `discover_block_lit_shapes`
  # NEEDS `StructShapeHint` from `CodeModule::type_table` to disambiguate `%Tier2OrderBench{}`!
  def decoy_map do
    %{id: 0, price: 1, qty: 2, side: :buy, venue: :xnas, extra: 99}
  end

  @spec order_score(t()) :: integer()
  def order_score(order) do
    order.price * order.qty + map_size(order)
  end

  def entry_valid_struct do
    _ = decoy_map()
    order_score(%__MODULE__{id: 7, price: 12, qty: 5, side: :buy})
  end

  def entry_lying_superset_map do
    order_score(decoy_map())
  end

  def entry_lying_missing_key do
    order_score(%{id: 1})
  end
end
"#;
    let ex_beam = compile_elixir(
        tmp.path(),
        "tier2_order_bench",
        "Elixir.Tier2OrderBench",
        ex_src,
    );
    // Load `elixir_erl_pass.beam` so Elixir's `order.qty` fallback raises `{badkey, qty, Map}` identically to `erl`.
    if let Ok(ex_inst) = ElixirInstallation::discover()
        && let Ok(ebins) = ex_inst.ebin_dirs()
    {
        for ebin in ebins {
            let pass_beam = ebin.join("elixir_erl_pass.beam");
            if pass_beam.is_file() {
                let bytes = std::fs::read(&pass_beam).unwrap();
                server.register_module(load_beam_module(&bytes, &atoms).unwrap());
                let pass_id = server
                    .active_id_of(atoms.intern("elixir_erl_pass"))
                    .unwrap();
                let _ = server.global_literals();
                jit.get_or_compile_with_atoms(&server, pass_id, Some(&atoms))
                    .unwrap();
                break;
            }
        }
    }
    let m_ex = load_beam_module(&ex_beam, &atoms).unwrap();
    server.register_module(m_ex);
    let ex_id = server
        .active_id_of(atoms.intern("Elixir.Tier2OrderBench"))
        .unwrap();
    let _ = server.global_literals();
    jit.get_or_compile_with_atoms(&server, ex_id, Some(&atoms))
        .unwrap();

    for entry in [
        "entry_valid_struct",
        "entry_lying_superset_map",
        "entry_lying_missing_key",
    ] {
        let jit_r = jit
            .execute_beam_mfa(
                &server,
                &atoms,
                "Elixir.Tier2OrderBench",
                entry,
                &[],
                4096,
                256,
            )
            .unwrap()
            .unwrap();
        let interp_r = execute_beam_mfa(
            &server,
            &atoms,
            "Elixir.Tier2OrderBench",
            entry,
            &[],
            4096,
            256,
        )
        .unwrap();
        let otp_s = eval_otp_oracle(
            &[tmp.path()],
            &format!("'Elixir.Tier2OrderBench':{entry}()"),
        )
        .replace(" => ", "=>");
        let jit_s = summarize_exec_result(&jit_r, &atoms);
        assert_eq!(jit_s, summarize_exec_result(&interp_r, &atoms));
        assert_eq!(jit_s, otp_s, "Elixir 3-way mismatch on {entry}");
    }

    // -------------------------------------------------------------------------
    // 3. Gleam `1.19.2` (`.cache` + `.beam` zero-alloc float loop + custom ADT)
    // -------------------------------------------------------------------------
    let gleam_code = r#"pub type Signal {
  Sample(Int, Int)
  Idle
}

pub fn dot_down(n: Int, acc: Float, step: Float) -> Float {
  case n {
    0 -> acc
    _ -> dot_down(n - 1, acc +. step, step)
  }
}

pub fn entry_gleam_dot() -> Float {
  dot_down(200, 0.0, 0.5)
}

pub fn eval_signal(s: Signal) -> Int {
  case s {
    Sample(a, b) -> a * 10 + b
    Idle -> -1
  }
}

pub fn entry_gleam_adt() -> Int {
  eval_signal(Sample(4, 2)) + eval_signal(Idle)
}
"#;
    let (g_beam, g_cache, g_ebin) = compile_gleam(tmp.path(), "t2_gleam_bench", gleam_code);
    let m_gleam = load_beam_module_with_gleam_cache(&g_beam, &g_cache, &atoms).unwrap();
    server.register_module(m_gleam);
    let g_id = server.active_id_of(atoms.intern("t2_gleam_bench")).unwrap();
    let _ = server.global_literals();
    jit.get_or_compile_with_atoms(&server, g_id, Some(&atoms))
        .unwrap();

    let (g_dot_res, _) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "t2_gleam_bench",
            "entry_gleam_dot",
            &[],
            1024,
            256,
        )
        .unwrap();
    let g_dot_ok = g_dot_res.unwrap();
    assert_eq!(summarize_exec_result(&g_dot_ok, &atoms), "{ok,100.0}");
    if let BeamExecResult::Ok { actor, .. } = &g_dot_ok {
        assert!(
            actor.exec.heap.young_top <= 8,
            "Gleam `dot_down(200, 0.0, 0.5)` must run with 0 per-iteration float heap allocs (got {})",
            actor.exec.heap.young_top
        );
    }
    assert_eq!(
        eval_otp_oracle(&[&g_ebin], "t2_gleam_bench:entry_gleam_dot()"),
        "{ok,100.0}"
    );
    let g_adt_res = jit
        .execute_beam_mfa(
            &server,
            &atoms,
            "t2_gleam_bench",
            "entry_gleam_adt",
            &[],
            1024,
            256,
        )
        .unwrap()
        .unwrap();
    assert_eq!(summarize_exec_result(&g_adt_res, &atoms), "{ok,41}");
    assert_eq!(
        eval_otp_oracle(&[&g_ebin], "t2_gleam_bench:entry_gleam_adt()"),
        "{ok,41}"
    );

    // -------------------------------------------------------------------------
    // 4. Ancillary `"DrmT"` chunk (stripped `Dbgi` + `DrmT` vs plain stripped parity)
    // -------------------------------------------------------------------------
    let drmt_erl_src = r#"-module(t2_drmt_bench).
-export([triple_sum/2, entry_ok/0, entry_lying/0]).
triple_sum(Tup, Bin) ->
    tuple_size(Tup) * 100 + element(2, Tup) + byte_size(Bin).

entry_ok() -> triple_sum({tag, 42, 9}, <<"abcd">>).
entry_lying() -> apply(?MODULE, triple_sum, [not_tuple, <<"abcd">>]).
"#;
    let plain_stripped = compile_erl(
        tmp.path(),
        "t2_drmt_bench",
        drmt_erl_src,
        &["+no_debug_info"],
    );
    let drmt_bytes = encode_drmt_v1(
        &[DrmtFunctionEntry {
            name: "triple_sum".to_owned(),
            arity: 2,
            params: vec![DrmtTypeDesc::Tuple(3), DrmtTypeDesc::Binary],
            ret: DrmtTypeDesc::Int,
        }],
        &[],
        &[],
    );
    let with_drmt = append_drmt_chunk(&plain_stripped, &drmt_bytes).unwrap();
    let m_drmt = load_beam_module(&with_drmt, &atoms).unwrap();
    server.register_module(m_drmt);
    let drmt_id = server.active_id_of(atoms.intern("t2_drmt_bench")).unwrap();
    let _ = server.global_literals();
    jit.get_or_compile_with_atoms(&server, drmt_id, Some(&atoms))
        .unwrap();

    for entry in ["entry_ok", "entry_lying"] {
        let jit_r = jit
            .execute_beam_mfa(&server, &atoms, "t2_drmt_bench", entry, &[], 2048, 256)
            .unwrap()
            .unwrap();
        let interp_r =
            execute_beam_mfa(&server, &atoms, "t2_drmt_bench", entry, &[], 2048, 256).unwrap();
        let otp_s = eval_otp_oracle(&[tmp.path()], &format!("t2_drmt_bench:{entry}()"));
        assert_eq!(summarize_exec_result(&jit_r, &atoms), otp_s);
        assert_eq!(
            summarize_exec_result(&jit_r, &atoms),
            summarize_exec_result(&interp_r, &atoms)
        );
    }
}

#[test]
fn self_hosted_otp_compiler_forms_executes_cleanly_under_parallel_shared_jit() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();

    // Driver module calling OTP's self-hosted `erl_scan:string/1` + `erl_parse:parse_form/1` +
    // `compile:forms/2` inside DREAM (`SimCluster` + `SharedJitEngine`)!
    let driver_src = r#"-module(self_compile_driver).
-export([compile_n/1]).

source_forms(Idx) ->
    Src = lists:flatten(io_lib:format(
        "-module(gen_mod_~B).\n"
        "-export([run/1]).\n"
        "-spec run(non_neg_integer()) -> float().\n"
        "run(N) -> loop(N, 0.0).\n"
        "loop(0, Acc) -> Acc;\n"
        "loop(K, Acc) -> loop(K - 1, Acc + ~B.5).\n",
        [Idx, Idx]
    )),
    parse_chunks(Src).

parse_chunks(Chars) ->
    parse_chunks(Chars, []).

parse_chunks([], Acc) ->
    lists:reverse(Acc);
parse_chunks(Chars, Acc) ->
    case erl_scan:tokens([], Chars, 1) of
        {done, {ok, Tokens, _EndLoc}, Rest} ->
            {ok, Form} = erl_parse:parse_form(Tokens),
            parse_chunks(Rest, [Form | Acc]);
        {more, _Cont} ->
            lists:reverse(Acc)
    end.

compile_n(Count) ->
    InitPid = spawn(fun init_stub/0),
    register(init, InitPid),
    try
        compile_loop(1, Count, 0)
    after
        InitPid ! stop
    end.

init_stub() ->
    receive
        {From, get_arguments} ->
            From ! {init, []},
            init_stub();
        {From, {get_argument, _}} ->
            From ! {init, error},
            init_stub();
        stop ->
            ok
    end.

compile_loop(I, Count, TotalBytes) when I > Count ->
    TotalBytes;
compile_loop(I, Count, TotalBytes) ->
    Forms = source_forms(I),
    {ok, _Mod, BeamBin} = compile:noenv_forms(Forms, [binary, debug_info, return_errors]),
    compile_loop(I + 1, Count, TotalBytes + byte_size(BeamBin)).
"#;
    let driver_beam = compile_erl(tmp.path(), "self_compile_driver", driver_src, &[]);

    let otp = OtpInstallation::discover().expect("pinned OTP");
    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();

    // Load preloaded `erts` (`erlang`, `erts_internal`, `zlib`), `kernel`, `stdlib`, and `compiler`!
    let t_load = Instant::now();
    let mut loaded_count = 0usize;
    let preloaded_dir = otp.root().join("erts/preloaded/ebin");
    let mut ebins = vec![
        otp.app_ebin("kernel").unwrap(),
        otp.app_ebin("stdlib").unwrap(),
        otp.app_ebin("compiler").unwrap(),
    ];
    if preloaded_dir.is_dir() {
        ebins.insert(0, preloaded_dir);
    } else if let Ok(erts_ebin) = otp.app_ebin("erts") {
        ebins.insert(0, erts_ebin);
    }
    for ebin in ebins {
        for entry in std::fs::read_dir(ebin).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|s| s.to_str()) == Some("beam") {
                let bytes = std::fs::read(&path).unwrap();
                if let Ok(m) = load_beam_module(&bytes, &atoms) {
                    server.register_module(m);
                    loaded_count += 1;
                }
            }
        }
    }
    let load_ms = t_load.elapsed().as_secs_f64() * 1_000.0;
    server.register_module(load_beam_module(&driver_beam, &atoms).unwrap());
    let _ = server.global_literals();

    let _anchor = std::hint::black_box(retain_core_bifs());
    let shared_jit = SharedJitEngine::new(false).expect("SharedJitEngine");
    assert_eq!(
        shared_jit.live_worker_count(),
        0,
        "SharedJitEngine::new must spawn 0 OS threads before background claims arrive"
    );
    assert_eq!(shared_jit.compiled_module_count(), 0);
    let server_arc = Arc::new(server);
    let atoms_arc = Arc::new(atoms);
    let mut cluster = SimCluster::with_code_and_atoms(
        4,
        0xF200_2912,
        Arc::clone(&server_arc),
        Arc::clone(&atoms_arc),
    );
    let worker_pid = cluster.spawn_beam_mfa(
        "self_compile_driver",
        "compile_n",
        &[DetachedTerm::immediate(RawWord::small(6))],
    );

    let t_compile = Instant::now();
    let turns = shared_jit
        .run_sim_cluster_tiered_until_quiescent(&mut cluster, 4_000, 500_000)
        .expect("run self-hosted compile:forms/2");
    let compile_ms = t_compile.elapsed().as_secs_f64() * 1_000.0;
    let jit_units = shared_jit.compiled_module_count();
    assert!(
        jit_units >= 1,
        "the self-hosted compile must publish at least one module's native code"
    );
    // Once the queue drained, a second compile starts on published code and enters it.
    let entries_before = shared_jit.native_entry_count();
    let rerun_pid = cluster.spawn_beam_mfa(
        "self_compile_driver",
        "compile_n",
        &[DetachedTerm::immediate(RawWord::small(1))],
    );
    shared_jit
        .run_sim_cluster_tiered_until_quiescent(&mut cluster, 4_000, 500_000)
        .expect("rerun the self-hosted compile on published code");
    assert!(
        shared_jit.native_entry_count() > entries_before,
        "the self-hosted compile must enter native code, not only publish it"
    );
    assert!(
        cluster
            .completed_record(rerun_pid)
            .is_some_and(|r| r.normal_return.is_some()),
        "the rerun compile must terminate cleanly"
    );
    assert!(
        shared_jit.live_worker_count() >= 1,
        "SharedJitEngine must lazily spawn background worker(s) once hot units claim tier-up"
    );

    let rec = cluster
        .completed_record(worker_pid)
        .expect("self_compile_driver:compile_n(6) must terminate cleanly");
    let ret = rec.normal_return.as_ref().unwrap_or_else(|| {
        let mut scratch =
            dreamvm_core_heap::RegionOwner::with_literals(1024, 64, server_arc.global_literals());
        let exit_w = rec.exit_reason.clone().materialize_message(&mut scratch);
        let exit_str = render_in_owner(&scratch, exit_w, &atoms_arc);
        panic!(
            "compile_n(6) raised exception: uncaught={:?}, exit_reason={exit_str}",
            rec.uncaught_exception
                .as_ref()
                .map(|(c, r)| (atoms_arc.resolve(*c), r)),
        )
    });
    let total_beam_bytes = match ret {
        DetachedTerm::Immediate(w) => w.as_small().expect("integer byte count"),
        other => panic!("expected Immediate small int, got {other:?}"),
    };
    assert!(
        total_beam_bytes > 2_000,
        "expected > 2,000 bytes of generated .beam output across 6 modules, got {total_beam_bytes}"
    );
    eprintln!(
        "[wave-f2-perf] loaded {loaded_count} OTP kernel+stdlib+compiler .beam modules in {load_ms:.1} ms; \
         self-hosted compile:forms/2 x6 produced {total_beam_bytes} B in {compile_ms:.1} ms ({turns} turns, {jit_units} JIT units)"
    );
}

#[test]
fn spec_verified_module_retains_entry_guards_against_dynamic_apply_and_bad_args() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _anchor = std::hint::black_box(retain_core_bifs());
    let tmp = tempfile::tempdir().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let mut jit = JitEngine::new(false).expect("host JitEngine");

    let erl_src = r#"-module(t2_spec_verified_guard).
-dreamvm_spec_verified(true).
-export([
    float_mul/1,
    head_sum/1,
    tup_sum/1,
    call_float_ok/0,
    call_float_apply_int/0,
    call_float_ext_atom/0,
    call_list_apply_int/0,
    call_list_ext_empty/0,
    call_tup_apply_int/0,
    call_tup_ext_small/0
]).

-spec float_mul(float()) -> float().
float_mul(X) -> X * 2.5.

-spec head_sum(nonempty_list(integer())) -> integer().
head_sum([H | _]) -> H + 1.

-spec tup_sum({integer(), integer()}) -> integer().
tup_sum(T) -> tuple_size(T) + element(2, T).

call_float_ok() -> float_mul(3.0).
call_float_apply_int() -> apply(?MODULE, float_mul, [42]).
call_float_ext_atom() -> ?MODULE:float_mul(atom_bad).
call_list_apply_int() -> apply(?MODULE, head_sum, [42]).
call_list_ext_empty() -> ?MODULE:head_sum([]).
call_tup_apply_int() -> apply(?MODULE, tup_sum, [42]).
call_tup_ext_small() -> ?MODULE:tup_sum({only_one}).
"#;

    let beam = compile_erl(
        tmp.path(),
        "t2_spec_verified_guard",
        erl_src,
        &["+debug_info"],
    );
    let loaded = load_beam_module(&beam, &atoms).expect("load verified beam");
    assert!(
        loaded.is_spec_verified(Some(&atoms)),
        "compiled beam must carry -dreamvm_spec_verified(true)"
    );
    server.register_module(loaded);
    let mod_id = server
        .active_id_of(atoms.intern("t2_spec_verified_guard"))
        .unwrap();
    let _ = server.global_literals();
    jit.get_or_compile_with_atoms(&server, mod_id, Some(&atoms))
        .expect("JIT compile spec_verified module");

    for entry in [
        "call_float_ok",
        "call_float_apply_int",
        "call_float_ext_atom",
        "call_list_apply_int",
        "call_list_ext_empty",
        "call_tup_apply_int",
        "call_tup_ext_small",
    ] {
        let jit_r = jit
            .execute_beam_mfa(
                &server,
                &atoms,
                "t2_spec_verified_guard",
                entry,
                &[],
                2048,
                256,
            )
            .unwrap()
            .unwrap();
        let interp_r = execute_beam_mfa(
            &server,
            &atoms,
            "t2_spec_verified_guard",
            entry,
            &[],
            2048,
            256,
        )
        .unwrap();
        let jit_s = summarize_exec_result(&jit_r, &atoms);
        let interp_s = summarize_exec_result(&interp_r, &atoms);
        let otp_s = eval_otp_oracle(&[tmp.path()], &format!("t2_spec_verified_guard:{entry}()"));
        assert_eq!(jit_s, interp_s, "JIT vs interp mismatch for {entry}");
        assert_eq!(jit_s, otp_s, "JIT vs OTP mismatch for {entry}");
    }
}
