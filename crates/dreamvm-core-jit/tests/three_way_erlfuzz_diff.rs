#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Continuous 3-Way Differential Fuzzing Suite & AST Delta-Minimizer (`Batch REL-1`):
//!
//! Generates deterministic multi-module Erlang programs (`erlfuzz`) exercising:
//! - `i61` (`SMALL_MAX` / `SMALL_MIN`) overflow boundaries, bitwise/shifts, `BigInt` Karatsuba
//!   (`>= 45` limbs), `big_to_double` (`float/1`), and XMM float SSA chains,
//! - Multi-segment unaligned `BsConstruct` & `BsMatch`, UTF-8/16/32 codepoints, and `/bits` tails,
//! - `FlatMap` (`<= 32` keys) <-> `HAMT` (`33..72` keys) transitions, `BGetMapElements`,
//!   `0` vs `0.0` vs `-0.0` map keys, and OTP 29 local & cross-module native records,
//! - Intra-module & cross-module `CallConv::Tail` `FastFunc` calls, `MakeFun3` closures,
//!   `try`/`catch`/`after` stacktraces, compound guard failure edges, and selective `receive` + timeouts.
//!
//! Executes every `(program, input)` pair in 3-way lockstep across:
//! 1. `dreamvm-core-exec` pure interpreter (`jit_enabled = false`, asserting `module_rx_entry_ptr == 0`),
//! 2. `dreamvm-core-jit` Cranelift native code (explicitly asserting `FuncJitSlot::rx_entry_ptr != 0`,
//!    `func_fast_rx_ptrs != 0`, and `CompiledModule` code emission), and
//! 3. Live `OtpOraclePool` (`OTP 29.1.2`).
//!
//! Override campaign size via `ERLFUZZ_MODULES=<N>` and `ERLFUZZ_BASE_SEED=<U64>`.

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

mod erlfuzz;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_jit::JitEngine;
use dreamvm_core_word::{ATOM_ERROR, AtomTable};
use dreamvm_test::toolchain::{OtpOracleOutcome, OtpOraclePool};
use erly_etf::{BigInt, EtfFloat, Sign, Term};
use erly_symbols::Atom;

use erlfuzz::{BinOp, Expr, FuzzProgram, SplitMix64, minimize_program};
use micro_oracle_harness::{
    DualExecOutcome, detached_to_etf_with_code, etf_to_detached, shared_fixture_bytes,
};

const ORACLE_TIMEOUT: Duration = Duration::from_secs(10);

fn retain_all_core_bifs() -> usize {
    dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_logging::core_bif_link_anchor()
        + dreamvm_bif_os_mon::core_bif_link_anchor()
        + dreamvm_bif_lists::core_bif_link_anchor()
        + dreamvm_bif_maps::core_bif_link_anchor()
        + dreamvm_bif_asn1::core_bif_link_anchor()
        + dreamvm_bif_password::core_bif_link_anchor()
        + dreamvm_bif_zstd::core_bif_link_anchor()
        + dreamvm_bif_jiffy::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_erlang::core_bif_link_anchor()
}

struct ThreeWayEngine {
    atoms: Arc<AtomTable>,
    interp_base_modules: Vec<Vec<u8>>,
    jit: JitEngine,
}

impl ThreeWayEngine {
    fn new() -> Self {
        let _ = retain_all_core_bifs();
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut interp_base_modules = Vec::new();
        for baseline in [
            "otp/erlang",
            "otp/erts_internal",
            "otp/lists",
            "otp/maps",
            "otp/ets",
        ] {
            interp_base_modules.push(shared_fixture_bytes(baseline));
        }
        let jit = JitEngine::new(false).expect("Cranelift JitEngine");
        Self {
            atoms,
            interp_base_modules,
            jit,
        }
    }

    fn fresh_code_server(&self, extra_beams: &[(&str, &[u8])]) -> Arc<CodeServer> {
        let mut cs = CodeServer::new();
        for bytes in &self.interp_base_modules {
            let module = load_beam_module(bytes, &self.atoms).expect("load baseline .beam");
            cs.register_module(module);
        }
        for (name, bytes) in extra_beams {
            let module = load_beam_module(bytes, &self.atoms)
                .unwrap_or_else(|e| panic!("load generated {name}.beam failed: {e:?}"));
            cs.register_module(module);
        }
        Arc::new(cs)
    }

    fn eval_pure_interp(
        &self,
        cs: &Arc<CodeServer>,
        main_mod: &str,
        callee_mod: Option<&str>,
        arg: &Term,
    ) -> DualExecOutcome {
        let mut cluster = SimCluster::with_code_and_atoms(
            2,
            0xE21F_0229,
            Arc::clone(cs),
            Arc::clone(&self.atoms),
        );
        let det_arg = etf_to_detached(&self.atoms, &cs.global_literals(), arg);
        let pid = cluster.spawn_beam_mfa(main_mod, "entry", &[det_arg]);
        let max_turns = 25_000usize;
        let turns = cluster.run_until_quiescent(1_000, max_turns);
        assert!(
            turns < max_turns,
            "pure interpreter exceeded {max_turns} turns on {main_mod}:entry/1"
        );

        // Verify pure-interpreter isolation: zero native RX pointers were ever published on `cs`!
        let main_id = cs
            .active_id_of(self.atoms.intern(main_mod))
            .expect("main module registered");
        let main_cm = cs.get_by_id(main_id).expect("main CodeModule");
        assert_eq!(
            main_cm.module_rx_entry_ptr.load(Ordering::Acquire),
            0,
            "pure interpreter CodeServer must never publish native RX pointers"
        );
        if let Some(cmod) = callee_mod {
            let cid = cs
                .active_id_of(self.atoms.intern(cmod))
                .expect("callee module registered");
            let ccm = cs.get_by_id(cid).expect("callee CodeModule");
            assert_eq!(ccm.module_rx_entry_ptr.load(Ordering::Acquire), 0);
        }

        project_cluster_outcome(&cluster, pid, cs, &self.atoms)
    }

    fn eval_native_jit(
        &mut self,
        cs: &Arc<CodeServer>,
        main_mod: &str,
        callee_mod: Option<&str>,
        arg: &Term,
    ) -> DualExecOutcome {
        // Pre-compile both generated modules eagerly so every single turn executes natively
        // in Cranelift RX machine code (never silently falling back to the interpreter!).
        let main_id = cs
            .active_id_of(self.atoms.intern(main_mod))
            .expect("main module registered");
        self.jit
            .get_or_compile(cs, main_id)
            .unwrap_or_else(|e| panic!("Cranelift failed to compile {main_mod}: {e}"));
        if let Some(cmod) = callee_mod {
            let cid = cs
                .active_id_of(self.atoms.intern(cmod))
                .expect("callee module registered");
            self.jit
                .get_or_compile(cs, cid)
                .unwrap_or_else(|e| panic!("Cranelift failed to compile {cmod}: {e}"));
        }

        let mut cluster = SimCluster::with_code_and_atoms(
            2,
            0xE21F_0229,
            Arc::clone(cs),
            Arc::clone(&self.atoms),
        );
        let det_arg = etf_to_detached(&self.atoms, &cs.global_literals(), arg);
        let pid = cluster.spawn_beam_mfa(main_mod, "entry", &[det_arg]);
        let max_turns = 25_000usize;
        let turns = self
            .jit
            .run_sim_cluster_until_quiescent(&mut cluster, 1_000, max_turns)
            .unwrap_or_else(|e| panic!("JIT SimCluster failed on {main_mod}:entry/1: {e}"));
        assert!(
            turns < max_turns,
            "Cranelift JIT exceeded {max_turns} turns on {main_mod}:entry/1"
        );

        // Explicitly assert Cranelift native compilation & `FuncJitSlot` + `CallConv::Tail` `FastFunc` RX pointers!
        assert_module_compiled_natively(&self.jit, cs, &self.atoms, main_mod);
        if let Some(cmod) = callee_mod {
            assert_module_compiled_natively(&self.jit, cs, &self.atoms, cmod);
        }

        project_cluster_outcome(&cluster, pid, cs, &self.atoms)
    }
}

fn assert_module_compiled_natively(
    jit: &JitEngine,
    cs: &CodeServer,
    atoms: &AtomTable,
    mod_name: &str,
) {
    let mod_id = cs
        .active_id_of(atoms.intern(mod_name))
        .unwrap_or_else(|| panic!("{mod_name} missing in CodeServer"));
    let compiled = jit
        .compiled_module(mod_id)
        .unwrap_or_else(|| panic!("{mod_name} missing from JitEngine::compiled_module"));
    assert!(
        compiled.artifact.code_len() > 0,
        "{mod_name} native artifact is empty"
    );
    let cm = cs.get_by_id(mod_id).expect("CodeModule present");
    assert_ne!(
        cm.module_rx_entry_ptr.load(Ordering::Acquire),
        0,
        "{mod_name} module_rx_entry_ptr was not published"
    );
    let compiled_slots = cm
        .func_jit_slots
        .iter()
        .filter(|s| s.rx_entry_ptr.load(Ordering::Acquire) != 0)
        .count();
    assert!(
        compiled_slots >= 1,
        "{mod_name} published 0 FuncJitSlot rx_entry_ptrs"
    );
    let fast_tail_slots = cm
        .func_fast_rx_ptrs
        .iter()
        .filter(|p| p.load(Ordering::Acquire) != 0)
        .count();
    assert!(
        fast_tail_slots >= 1,
        "{mod_name} published 0 CallConv::Tail FastFunc rx_entry_ptrs"
    );
}

fn project_cluster_outcome(
    cluster: &SimCluster,
    pid: dreamvm_core_word::RawWord,
    cs: &CodeServer,
    atoms: &AtomTable,
) -> DualExecOutcome {
    let rec = cluster
        .completed_record(pid)
        .expect("scheduled actor completed");
    let lits = &cs.global_literals();
    if let Some(ret) = &rec.normal_return {
        DualExecOutcome::Value(normalize_etf_term(&detached_to_etf_with_code(
            ret,
            atoms,
            lits,
            Some(cs),
        )))
    } else if let Some((cls_atom, rsn_det)) = &rec.uncaught_exception {
        let class = atoms
            .resolve(*cls_atom)
            .unwrap_or_else(|| "error".to_owned());
        let reason = normalize_etf_term(&detached_to_etf_with_code(rsn_det, atoms, lits, Some(cs)));
        DualExecOutcome::Exception { class, reason }
    } else {
        let reason = normalize_etf_term(&detached_to_etf_with_code(
            &rec.exit_reason,
            atoms,
            lits,
            Some(cs),
        ));
        DualExecOutcome::Exception {
            class: atoms
                .resolve(ATOM_ERROR)
                .unwrap_or_else(|| "error".to_owned()),
            reason,
        }
    }
}

fn decode_otp_outcome(outcome: OtpOracleOutcome) -> DualExecOutcome {
    match outcome {
        OtpOracleOutcome::Value(bytes) => {
            let term = erly_etf::decode_with_prefix(&bytes).expect("decode OTP value ETF");
            DualExecOutcome::Value(normalize_etf_term(&term))
        }
        OtpOracleOutcome::Raised { class, reason_etf } => {
            let reason = erly_etf::decode_with_prefix(&reason_etf).expect("decode OTP reason ETF");
            DualExecOutcome::Exception {
                class,
                reason: normalize_etf_term(&reason),
            }
        }
    }
}

/// Canonicalizes integer ETF encodings (`SmallInteger(u8)` vs `Integer(i32)` vs `BigInt` fitting in `i32`)
/// so `erly_etf::Term` `PartialEq` compares exact mathematical Erlang values.
fn normalize_etf_term(term: &Term) -> Term {
    match term {
        Term::SmallInteger(u) => Term::Integer(i32::from(*u)),
        Term::BigInt(b) => {
            if b.digits.is_empty() {
                return Term::Integer(0);
            }
            if b.digits.len() <= 4 {
                let mut mag = 0u32;
                for (i, &byte) in b.digits.iter().enumerate() {
                    mag |= u32::from(byte) << (i * 8);
                }
                match b.sign {
                    Sign::Positive if mag <= i32::MAX as u32 => return Term::Integer(mag as i32),
                    Sign::Negative if mag <= (i32::MAX as u32) + 1 => {
                        return Term::Integer((mag as i64).wrapping_neg() as i32);
                    }
                    _ => {}
                }
            }
            Term::BigInt(b.clone())
        }
        Term::Tuple(xs) => Term::Tuple(xs.iter().map(normalize_etf_term).collect()),
        Term::List { elements, tail } => Term::List {
            elements: elements.iter().map(normalize_etf_term).collect(),
            tail: Box::new(normalize_etf_term(tail)),
        },
        Term::Map(pairs) => {
            let mut norm_pairs: Vec<(Term, Term)> = pairs
                .iter()
                .map(|(k, v)| (normalize_etf_term(k), normalize_etf_term(v)))
                .collect();
            norm_pairs.sort_by(|a, b| format!("{:?}", a.0).cmp(&format!("{:?}", b.0)));
            Term::Map(norm_pairs)
        }
        other => other.clone(),
    }
}

fn big_int_from_i128(val: i128) -> Term {
    if let Ok(i) = i32::try_from(val) {
        return Term::Integer(i);
    }
    let sign = if val < 0 {
        Sign::Negative
    } else {
        Sign::Positive
    };
    let mut mag = val.unsigned_abs();
    let mut digits = Vec::new();
    while mag > 0 {
        digits.push((mag & 0xFF) as u8);
        mag >>= 8;
    }
    Term::BigInt(BigInt { sign, digits })
}

fn fuzz_inputs_for_seed(seed: u64) -> Vec<Term> {
    let mut rng = SplitMix64::new(seed ^ 0xA5A5_5A5A_F00D_CAFE);
    vec![
        Term::Integer(0),
        Term::Integer(rng.range_i64(-1024, 1024) as i32),
        big_int_from_i128((1i128 << 60) - 1), // SMALL_MAX (`i61` upper boundary)
        big_int_from_i128(-(1i128 << 60)),    // SMALL_MIN (`i61` lower boundary)
        big_int_from_i128(1i128 << 60),       // SMALL_MAX + 1 (`BigInt` boundary)
        Term::Float(EtfFloat::try_from((rng.range_i64(-999, 999) as f64) / 8.0).expect("finite")),
        Term::Atom(Atom::known(if rng.gen_bool(1, 2) {
            "alpha"
        } else {
            "beta"
        })),
        Term::Tuple(vec![
            Term::Atom(Atom::known("pair")),
            Term::Integer(rng.range_i64(-50, 50) as i32),
        ]),
        Term::List {
            elements: vec![
                Term::Atom(Atom::known("ok")),
                Term::Integer(rng.range_i64(1, 99) as i32),
            ],
            tail: Box::new(Term::Nil),
        },
        Term::Map(vec![
            (Term::Atom(Atom::known("k")), Term::Integer(42)),
            (Term::Integer(1), Term::Binary(vec![1, 2, 3, 4])),
        ]),
    ]
}

#[derive(Debug)]
struct ThreeWayMismatch {
    otp: DualExecOutcome,
    interp: DualExecOutcome,
    jit: DualExecOutcome,
}

fn check_program_on_input(
    pool: &OtpOraclePool,
    engine: &mut ThreeWayEngine,
    prog: &FuzzProgram,
    input: &Term,
) -> Result<(), Box<ThreeWayMismatch>> {
    let (callee_src, (main_name, main_src)) = prog.render_sources();
    let mut compiled_beams: Vec<(String, Vec<u8>)> = Vec::with_capacity(2);
    if let Some((cname, csrc)) = &callee_src {
        let cmod = pool
            .compile_erl(csrc, ORACLE_TIMEOUT)
            .unwrap_or_else(|e| panic!("OTP failed to compile {cname}:\n{csrc}\nerror: {e}"));
        compiled_beams.push((cname.clone(), cmod.bytes));
    }
    let mmod = pool
        .compile_erl(&main_src, ORACLE_TIMEOUT)
        .unwrap_or_else(|e| panic!("OTP failed to compile {main_name}:\n{main_src}\nerror: {e}"));
    compiled_beams.push((main_name.clone(), mmod.bytes));

    let beam_refs: Vec<(&str, &[u8])> = compiled_beams
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    let arg_etf = erly_etf::encode_with_prefix(input);

    let otp_raw = pool
        .apply_etf(&beam_refs, &main_name, "entry", &[arg_etf], ORACLE_TIMEOUT)
        .unwrap_or_else(|e| panic!("OTP apply_etf failed on {main_name}: {e}"));
    let otp = decode_otp_outcome(otp_raw);

    let callee_name = callee_src.as_ref().map(|(n, _)| n.as_str());
    let interp_cs = engine.fresh_code_server(&beam_refs);
    let interp = engine.eval_pure_interp(&interp_cs, &main_name, callee_name, input);

    let jit_cs = engine.fresh_code_server(&beam_refs);
    let jit = engine.eval_native_jit(&jit_cs, &main_name, callee_name, input);

    if interp == otp && jit == otp {
        Ok(())
    } else {
        Err(Box::new(ThreeWayMismatch { otp, interp, jit }))
    }
}

#[test]
fn jit_engine_cross_codeserver_mod_id_and_keepalive_regression() {
    // Minimized regression discovered by `three_way_erlfuzz_diff`:
    // 1. Reusing a single `JitEngine` across distinct `CodeServer` instances where `mod_id`s
    //    collide previously published `CodeServer` A's native RX entry onto `CodeServer` B's
    //    `CodeModule` (failing with `FAULT_BAD_PC = 101`).
    // 2. Calling `get_or_compile` (whole-module) followed by `get_or_compile_for_pc` on a
    //    `> 512`-insn module with cross-module `CallConv::Tail` `FastFunc` `ExportIC` calls
    //    across multiple runs previously evicted the keepalive `Arc<CompiledModule>` while
    //    leaving `func_fast_rx_ptrs` pointing at an unmapped RX region (`SIGSEGV`).
    let pool = match OtpOraclePool::global() {
        Ok(pool) => pool,
        Err(err) if err.is_absent() => return,
        Err(err) => panic!("OTP oracle pool discovery failed: {err}"),
    };

    let mod_a_erl = "\
-module(erlfuzz_reg_a).
-export([entry/1]).
entry(X) when is_integer(X) -> {from_a, (X * 7) + 3, lists:seq(1, 5)};
entry(X) -> {from_a_other, X}.
";
    let mod_b_erl = "\
-module(erlfuzz_reg_b).
-export([entry/1]).
-record #r_local{a = 1, b = <<>>}.
entry(Input) ->
    _ = Input,
    R = #r_local{a = Input, b = <<42>>},
    [{5, {val, R#r_local.a, R#r_local.b}}].
";

    let mod_a = pool
        .compile_erl(mod_a_erl, ORACLE_TIMEOUT)
        .expect("compile mod_a");
    let mod_b = pool
        .compile_erl(mod_b_erl, ORACLE_TIMEOUT)
        .expect("compile mod_b");

    let mut engine = ThreeWayEngine::new();
    let cs_a = engine.fresh_code_server(&[("erlfuzz_reg_a", &mod_a.bytes)]);
    let cs_b = engine.fresh_code_server(&[("erlfuzz_reg_b", &mod_b.bytes)]);

    let id_a = cs_a
        .active_id_of(engine.atoms.intern("erlfuzz_reg_a"))
        .unwrap();
    let id_b = cs_b
        .active_id_of(engine.atoms.intern("erlfuzz_reg_b"))
        .unwrap();
    assert_eq!(
        id_a, id_b,
        "distinct CodeServers assign colliding mod_id slots"
    );

    let inp = Term::Integer(19);
    let arg_etf = erly_etf::encode_with_prefix(&inp);

    let otp_a = decode_otp_outcome(
        pool.apply_etf(
            &[("erlfuzz_reg_a", &mod_a.bytes)],
            "erlfuzz_reg_a",
            "entry",
            std::slice::from_ref(&arg_etf),
            ORACLE_TIMEOUT,
        )
        .unwrap(),
    );
    let otp_b = decode_otp_outcome(
        pool.apply_etf(
            &[("erlfuzz_reg_b", &mod_b.bytes)],
            "erlfuzz_reg_b",
            "entry",
            std::slice::from_ref(&arg_etf),
            ORACLE_TIMEOUT,
        )
        .unwrap(),
    );

    // Alternate execution between `cs_a` and `cs_b` on the same `JitEngine`!
    for _ in 0..3 {
        assert_eq!(
            engine.eval_native_jit(&cs_a, "erlfuzz_reg_a", None, &inp),
            otp_a
        );
        assert_eq!(
            engine.eval_native_jit(&cs_b, "erlfuzz_reg_b", None, &inp),
            otp_b
        );
    }
}

#[test]
fn erlang_round_ieee754_double_rounding_regression() {
    // Minimized `.erl` reproducer discovered by `three_way_erlfuzz_diff` (`seed = 20260280`):
    // Naive `(f + 0.5).floor()` / `(f - 0.5).ceil()` double-rounded odd exact integers in
    // `[2^52, 2^53)` (where `1 ULP == 1.0`, so `odd + 0.5` rounds ties-to-even up to `odd + 1`)
    // as well as `0.5 - 2^-54` (`16#3FDFFFFFFFFFFFFF`)!
    let pool = match OtpOraclePool::global() {
        Ok(pool) => pool,
        Err(err) if err.is_absent() => return,
        Err(err) => panic!("OTP oracle pool discovery failed: {err}"),
    };

    let repro_erl = "\
-module(erlfuzz_round_reg).
-export([entry/1]).

entry(Input) ->
    <<HalfPredPos:64/float>> = <<16#3FDFFFFFFFFFFFFF:64>>,
    <<HalfPredNeg:64/float>> = <<16#BFDFFFFFFFFFFFFF:64>>,
    F = ((erlang:float(((erlang:float(Input)) - (erlang:float(-575.3125))))) / (erlang:float(138.5))),
    [erlang:round(F),
     erlang:round(-F),
     erlang:round(HalfPredPos),
     erlang:round(HalfPredNeg),
     erlang:round(2.5),
     erlang:round(-2.5)].
";
    let compiled = pool
        .compile_erl(repro_erl, ORACLE_TIMEOUT)
        .expect("compile erlfuzz_round_reg");
    let mut engine = ThreeWayEngine::new();
    let interp_cs = engine.fresh_code_server(&[("erlfuzz_round_reg", &compiled.bytes)]);
    let jit_cs = engine.fresh_code_server(&[("erlfuzz_round_reg", &compiled.bytes)]);

    let input = big_int_from_i128((1i128 << 60) - 1);
    let arg_etf = erly_etf::encode_with_prefix(&input);
    let otp = decode_otp_outcome(
        pool.apply_etf(
            &[("erlfuzz_round_reg", &compiled.bytes)],
            "erlfuzz_round_reg",
            "entry",
            &[arg_etf],
            ORACLE_TIMEOUT,
        )
        .unwrap(),
    );
    let interp = engine.eval_pure_interp(&interp_cs, "erlfuzz_round_reg", None, &input);
    let jit = engine.eval_native_jit(&jit_cs, "erlfuzz_round_reg", None, &input);
    assert_eq!(interp, otp, "Interp erlang:round/1 must match OTP 29.1.2");
    assert_eq!(
        jit, otp,
        "Cranelift JIT erlang:round/1 must match OTP 29.1.2"
    );
}

#[test]
fn delta_minimizer_shrinks_multi_module_ast_to_minimal_standalone_erl() {
    let pool = match OtpOraclePool::global() {
        Ok(pool) => pool,
        Err(err) if err.is_absent() => return,
        Err(err) => panic!("OTP oracle pool discovery failed: {err}"),
    };

    let mut initial = FuzzProgram::generate(77_777);
    assert_eq!(initial.probes.len(), 9);
    assert!(initial.needs_callee_mod());

    // Inject a synthetic target pattern deep inside Probe 6 so we can verify that `minimize_program`
    // eliminates the companion module, drops the other 8 probes, and shrinks the AST to the exact
    // leaf binary expression while preserving valid OTP 29 `.erl` compilation at every step!
    initial.probes[6].expr = Expr::Tuple(vec![
        Expr::ExtCall {
            func: "ext_step",
            args: vec![Expr::Int(10), Expr::Int(20)],
        },
        Expr::List(vec![
            Expr::Atom("noise"),
            Expr::Bin(
                Box::new(Expr::Int(1_152_921_504_606_846_975)),
                BinOp::Add,
                Box::new(Expr::Tuple(vec![Expr::Int(999_001), Expr::Atom("extra")])),
            ),
        ]),
    ]);

    let shrunk = minimize_program(&initial, |cand| {
        let (callee_opt, (_, main_src)) = cand.render_sources();
        if let Some((_, csrc)) = &callee_opt
            && pool.compile_erl(csrc, ORACLE_TIMEOUT).is_err()
        {
            return false;
        }
        if pool.compile_erl(&main_src, ORACLE_TIMEOUT).is_err() {
            return false;
        }
        main_src.contains("1152921504606846975") && main_src.contains("999001")
    });

    assert_eq!(
        shrunk.probes.len(),
        1,
        "minimizer must isolate the single diverging probe"
    );
    assert!(
        !shrunk.needs_callee_mod(),
        "minimizer must drop companion module when cross-module call is unrelated"
    );
    assert!(
        !shrunk.probes[0].catch_exceptions,
        "minimizer must strip outer try/catch wrapper when unnecessary"
    );
    let (callee_after, (_, min_erl)) = shrunk.render_sources();
    assert!(callee_after.is_none());
    assert!(
        !min_erl.contains("noise") && !min_erl.contains("extra"),
        "minimizer must prune unrelated tuple/list siblings:\n{min_erl}"
    );
}

#[test]
fn three_way_erlfuzz_lockstep_campaign_matches_otp29_across_interp_and_cranelift_jit() {
    let pool = match OtpOraclePool::global() {
        Ok(pool) => pool,
        Err(err) if err.is_absent() => return,
        Err(err) => panic!("OTP oracle pool discovery failed: {err}"),
    };

    let module_count: usize = std::env::var("ERLFUZZ_MODULES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(32);
    let base_seed: u64 = std::env::var("ERLFUZZ_BASE_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2026_0100);

    let mut engine = ThreeWayEngine::new();
    let mut total_evaluations = 0usize;

    for offset in 0..module_count {
        let seed = base_seed + (offset as u64);
        let prog = FuzzProgram::generate(seed);
        let inputs = fuzz_inputs_for_seed(seed);

        let (callee_src, (main_name, main_src)) = prog.render_sources();
        let mut compiled_beams: Vec<(String, Vec<u8>)> = Vec::with_capacity(2);
        if let Some((cname, csrc)) = &callee_src {
            let cmod = pool
                .compile_erl(csrc, ORACLE_TIMEOUT)
                .unwrap_or_else(|e| panic!("OTP failed to compile {cname}:\n{csrc}\nerror: {e}"));
            compiled_beams.push((cname.clone(), cmod.bytes));
        }
        let mmod = pool
            .compile_erl(&main_src, ORACLE_TIMEOUT)
            .unwrap_or_else(|e| {
                panic!("OTP failed to compile {main_name}:\n{main_src}\nerror: {e}")
            });
        compiled_beams.push((main_name.clone(), mmod.bytes));

        let beam_refs: Vec<(&str, &[u8])> = compiled_beams
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice()))
            .collect();
        let callee_name = callee_src.as_ref().map(|(n, _)| n.as_str());

        // Build one pure-interpreter CodeServer and one JIT CodeServer per generated module pair.
        let interp_cs = engine.fresh_code_server(&beam_refs);
        let jit_cs = engine.fresh_code_server(&beam_refs);

        for (inp_idx, input) in inputs.iter().enumerate() {
            if std::env::var_os("ERLFUZZ_TRACE").is_some() {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "[erlfuzz-trace] seed={seed} inp_idx={inp_idx} input={input:?}"
                );
                let _ = std::io::stderr().flush();
            }
            total_evaluations += 1;
            let arg_etf = erly_etf::encode_with_prefix(input);
            let otp_raw = pool
                .apply_etf(&beam_refs, &main_name, "entry", &[arg_etf], ORACLE_TIMEOUT)
                .unwrap_or_else(|e| panic!("OTP apply_etf failed on {main_name}: {e}"));
            let otp_out = decode_otp_outcome(otp_raw);
            let interp_out = engine.eval_pure_interp(&interp_cs, &main_name, callee_name, input);
            let jit_out = engine.eval_native_jit(&jit_cs, &main_name, callee_name, input);

            if interp_out != otp_out || jit_out != otp_out {
                // Automatically delta-minimize the diverging program!
                let mut min_engine = ThreeWayEngine::new();
                let minimized = minimize_program(&prog, |cand| {
                    check_program_on_input(pool, &mut min_engine, cand, input).is_err()
                });
                let min_mismatch = check_program_on_input(pool, &mut min_engine, &minimized, input)
                    .expect_err("minimized program still diverges");
                let (min_callee, (_, min_main_src)) = minimized.render_sources();
                let callee_dump = min_callee
                    .map(|(_, s)| format!("\n--- Minimized Callee .erl ---\n{s}"))
                    .unwrap_or_default();
                panic!(
                    "3-Way Differential Fuzzing Divergence on seed={seed}, input={input:?}!\n\
                     OTP 29.1.2 = {:?}\n\
                     Interp     = {:?}\n\
                     JIT        = {:?}\n\
                     --- Minimized Standalone .erl ---\n\
                     {min_main_src}{callee_dump}",
                    min_mismatch.otp, min_mismatch.interp, min_mismatch.jit
                );
            }
        }
    }

    eprintln!(
        "[erlfuzz] 3-way lockstep campaign green: {module_count} module pairs, {total_evaluations} (Interp == Cranelift JIT == OTP 29.1.2) evaluations"
    );
}
