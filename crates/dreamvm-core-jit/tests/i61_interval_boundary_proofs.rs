#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;

use dreamvm_core_code::{CodeModule, CodeServer, FunctionDesc, Insn, Op16, Opcode, Reg16};
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_heap::{Code, OriginAlloc};
use dreamvm_core_jit::JitEngine;
use dreamvm_core_word::{AtomTable, RawWord, SMALL_MAX, SMALL_MIN};

#[test]
fn unsigned_biased_i61_interval_matches_signed_small_min_to_max_across_extremes() {
    let span = (SMALL_MAX - SMALL_MIN) as u64;
    let check = |value: i64| {
        let translated = value.wrapping_sub(SMALL_MIN) as u64;
        let in_interval = translated <= span;
        let expected = (SMALL_MIN..=SMALL_MAX).contains(&value);
        assert_eq!(in_interval, expected, "interval mismatch for {value}");
        assert_eq!(RawWord::try_from_i64(value).is_some(), expected);
        if expected {
            assert_eq!(
                RawWord::try_from_i64(value).unwrap().as_small(),
                Some(value)
            );
        }
    };

    for base in [i64::MIN, i64::MAX, SMALL_MIN, SMALL_MAX, 0] {
        for delta in -2i64..=2 {
            check(base.wrapping_add(delta));
        }
    }
    for bit in 0..63u32 {
        let pow2 = 1i64 << bit;
        for base in [pow2, pow2.wrapping_neg()] {
            for delta in -2i64..=2 {
                check(base.wrapping_add(delta));
            }
        }
    }
}

#[test]
fn tag_shifted_overflow_checks_match_exact_i128_i61_bounds() {
    let boundary_vals = [
        SMALL_MIN,
        SMALL_MIN + 1,
        SMALL_MIN + 2,
        -(1i64 << 58),
        -(1i64 << 30) - 1,
        -(1i64 << 30),
        -(1i64 << 30) + 1,
        -2,
        -1,
        0,
        1,
        2,
        (1i64 << 30) - 1,
        1i64 << 30,
        (1i64 << 30) + 1,
        1i64 << 58,
        SMALL_MAX - 2,
        SMALL_MAX - 1,
        SMALL_MAX,
    ];

    let small_min_128 = i128::from(SMALL_MIN);
    let small_max_128 = i128::from(SMALL_MAX);

    // A tagged small is its value shifted left by three, so a 64-bit word holds 61 value
    // bits while OTP's small range is 60 bits. `compiler.rs` therefore combines the hardware
    // overflow flag with a range check: an in-range tagged word survives `(w << 1) >> 1`.
    let out_of_range = |res: i64, ovf: bool| ovf || (res << 1) >> 1 != res;

    for &a in &boundary_vals {
        let wa = RawWord::small(a).0 as i64;
        let a_unshifted = wa >> 3;
        assert_eq!(a_unshifted, a);

        for &b in &boundary_vals {
            let wb = RawWord::small(b).0 as i64;

            // `sadd_overflow(lhs, rhs)`
            let (add_raw, add_ovf) = wa.overflowing_add(wb);
            let add_ovf = out_of_range(add_raw, add_ovf);
            let add_i128 = i128::from(a) + i128::from(b);
            let add_in_range = (small_min_128..=small_max_128).contains(&add_i128);
            assert_eq!(
                !add_ovf, add_in_range,
                "add overflow mismatch for {a} + {b}"
            );
            if !add_ovf {
                assert_eq!(RawWord(add_raw as u64).as_small(), Some(add_i128 as i64));
            }

            // `ssub_overflow(lhs, rhs)`
            let (sub_raw, sub_ovf) = wa.overflowing_sub(wb);
            let sub_ovf = out_of_range(sub_raw, sub_ovf);
            let sub_i128 = i128::from(a) - i128::from(b);
            let sub_in_range = (small_min_128..=small_max_128).contains(&sub_i128);
            assert_eq!(
                !sub_ovf, sub_in_range,
                "sub overflow mismatch for {a} - {b}"
            );
            if !sub_ovf {
                assert_eq!(RawWord(sub_raw as u64).as_small(), Some(sub_i128 as i64));
            }

            // `smul_overflow(lhs >> 3, rhs)` as emitted in `compiler.rs`
            let (mul_raw, mul_ovf) = a_unshifted.overflowing_mul(wb);
            let mul_ovf = out_of_range(mul_raw, mul_ovf);
            let mul_i128 = i128::from(a) * i128::from(b);
            let mul_in_range = (small_min_128..=small_max_128).contains(&mul_i128);
            assert_eq!(
                !mul_ovf, mul_in_range,
                "mul overflow mismatch for {a} * {b}"
            );
            if !mul_ovf {
                assert_eq!(RawWord(mul_raw as u64).as_small(), Some(mul_i128 as i64));
            }
        }
    }
}

#[test]
fn constant_arithmetic_boundary_check_necessity_over_i61() {
    fn checks_needed(constant: Option<i64>, subtract: bool, reverse: bool) -> (bool, bool) {
        let Some(c) = constant else {
            return (true, true);
        };
        let (min_res, max_res) = match (subtract, reverse) {
            (false, _) => (
                i128::from(SMALL_MIN) + i128::from(c),
                i128::from(SMALL_MAX) + i128::from(c),
            ),
            (true, false) => (
                i128::from(SMALL_MIN) - i128::from(c),
                i128::from(SMALL_MAX) - i128::from(c),
            ),
            (true, true) => (
                i128::from(c) - i128::from(SMALL_MAX),
                i128::from(c) - i128::from(SMALL_MIN),
            ),
        };
        (
            min_res < i128::from(SMALL_MIN),
            max_res > i128::from(SMALL_MAX),
        )
    }

    assert_eq!(checks_needed(None, false, false), (true, true));
    assert_eq!(checks_needed(Some(1), false, false), (false, true));
    assert_eq!(checks_needed(Some(1), true, false), (true, false));
    assert_eq!(checks_needed(Some(-1), false, false), (true, false));
    assert_eq!(checks_needed(Some(-1), true, false), (false, true));
    assert_eq!(checks_needed(Some(0), false, false), (false, false));
    // Notice `0 - SMALL_MIN = +2^59 > SMALL_MAX`!
    assert_eq!(checks_needed(Some(0), true, true), (false, true));

    for c in [SMALL_MIN, -1, 0, 1, SMALL_MAX] {
        for subtract in [false, true] {
            for reverse in [false, true] {
                let (need_lo, need_hi) = checks_needed(Some(c), subtract, reverse);
                for x in [SMALL_MIN, -1, 0, 1, SMALL_MAX] {
                    let (lhs, rhs) = if reverse { (c, x) } else { (x, c) };
                    let res = if subtract {
                        i128::from(lhs) - i128::from(rhs)
                    } else {
                        i128::from(lhs) + i128::from(rhs)
                    };
                    assert!(need_lo || res >= i128::from(SMALL_MIN));
                    assert!(need_hi || res <= i128::from(SMALL_MAX));
                }
            }
        }
    }
}

#[test]
fn jit_and_interp_agree_on_exact_i61_boundary_arithmetic_and_never_silently_wrap() {
    let atoms = AtomTable::with_bootstrap();
    let mod_atom = atoms.intern("i61_bounds_probe");
    let fn_add = atoms.intern("do_add");
    let fn_sub = atoms.intern("do_sub");
    let fn_mul = atoms.intern("do_mul");
    let fn_neg = atoms.intern("do_neg");

    // 4 small functions over `BAdd`/`BSub`/`BMul`/`BNeg` + `BReturn`
    let insns = [
        Insn::pack_rrr(
            Opcode::BAdd,
            2,
            Reg16::x(0).0,
            Op16::x_reg(0).0,
            Op16::x_reg(1).0,
        ),
        Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0),
        Insn::pack_rrr(
            Opcode::BSub,
            2,
            Reg16::x(0).0,
            Op16::x_reg(0).0,
            Op16::x_reg(1).0,
        ),
        Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0),
        Insn::pack_rrr(
            Opcode::BMul,
            2,
            Reg16::x(0).0,
            Op16::x_reg(0).0,
            Op16::x_reg(1).0,
        ),
        Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0),
        Insn::pack_rrr(Opcode::BNeg, 1, Reg16::x(0).0, Op16::x_reg(0).0, 0),
        Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0),
    ];

    let mut module = CodeModule::new(mod_atom, &insns, Arc::from([RawWord::nil()]), &[], 0);
    let mut fns: Vec<FunctionDesc, OriginAlloc<Code>> =
        Vec::with_capacity_in(4, OriginAlloc::new());
    fns.extend_from_slice(&[
        FunctionDesc {
            fun_atom: fn_add,
            arity: 2,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 0,
        },
        FunctionDesc {
            fun_atom: fn_sub,
            arity: 2,
            is_exported: true,
            func_info_pc: 2,
            entry_pc: 2,
        },
        FunctionDesc {
            fun_atom: fn_mul,
            arity: 2,
            is_exported: true,
            func_info_pc: 4,
            entry_pc: 4,
        },
        FunctionDesc {
            fun_atom: fn_neg,
            arity: 1,
            is_exported: true,
            func_info_pc: 6,
            entry_pc: 6,
        },
    ]);
    module.functions = fns.into_boxed_slice();
    module.exports.insert((fn_add, 2), 0);
    module.exports.insert((fn_sub, 2), 2);
    module.exports.insert((fn_mul, 2), 4);
    module.exports.insert((fn_neg, 1), 6);

    let mut server = CodeServer::new();
    server.register_module(module);
    let mut jit = JitEngine::new(true).unwrap();

    let run_pair = |jit: &mut JitEngine, fname: &str, args: &[RawWord]| {
        let ir =
            execute_beam_mfa(&server, &atoms, "i61_bounds_probe", fname, args, 24, 64).unwrap();
        let jr = jit
            .execute_beam_mfa(&server, &atoms, "i61_bounds_probe", fname, args, 24, 64)
            .unwrap()
            .unwrap();
        (ir, jr)
    };

    // In-range boundary hits must return exact `RawWord::small(...)`
    for &(fname, args, expected) in &[
        (
            "do_add",
            [RawWord::small(SMALL_MAX - 1), RawWord::small(1)].as_slice(),
            SMALL_MAX,
        ),
        (
            "do_add",
            [RawWord::small(SMALL_MIN), RawWord::small(0)].as_slice(),
            SMALL_MIN,
        ),
        (
            "do_sub",
            [RawWord::small(SMALL_MIN + 1), RawWord::small(1)].as_slice(),
            SMALL_MIN,
        ),
        (
            "do_sub",
            [RawWord::small(0), RawWord::small(-SMALL_MAX)].as_slice(),
            SMALL_MAX,
        ),
        (
            "do_mul",
            [RawWord::small(1 << 30), RawWord::small((1 << 29) - 1)].as_slice(),
            (1i64 << 30) * ((1i64 << 29) - 1),
        ),
        (
            "do_mul",
            [RawWord::small(-(1 << 30)), RawWord::small(1 << 29)].as_slice(),
            SMALL_MIN,
        ),
        ("do_neg", [RawWord::small(SMALL_MAX)].as_slice(), -SMALL_MAX),
        ("do_neg", [RawWord::small(-SMALL_MAX)].as_slice(), SMALL_MAX),
    ] {
        match run_pair(&mut jit, fname, args) {
            (BeamExecResult::Ok { value: iv, .. }, BeamExecResult::Ok { value: jv, .. }) => {
                assert_eq!(iv, RawWord::small(expected), "interp {fname} {args:?}");
                assert_eq!(jv, RawWord::small(expected), "jit {fname} {args:?}");
            }
            other => panic!("unexpected boundary outcome on {fname} {args:?}: {other:?}"),
        }
    }

    // Overflowing small-integer boundaries must NEVER silently wrap in either Interp or JIT
    for &(fname, args) in &[
        (
            "do_add",
            [RawWord::small(SMALL_MAX), RawWord::small(1)].as_slice(),
        ),
        (
            "do_sub",
            [RawWord::small(SMALL_MIN), RawWord::small(1)].as_slice(),
        ),
        (
            "do_mul",
            [RawWord::small(1 << 30), RawWord::small(1 << 29)].as_slice(),
        ),
        (
            "do_mul",
            [RawWord::small(1 << 30), RawWord::small(1 << 30)].as_slice(),
        ),
        ("do_neg", [RawWord::small(SMALL_MIN)].as_slice()),
    ] {
        let (ir, jr) = run_pair(&mut jit, fname, args);
        assert!(
            !matches!(ir, BeamExecResult::Ok { value, .. } if value.as_small().is_some()),
            "interp must not silently wrap {fname} {args:?}"
        );
        assert!(
            !matches!(jr, BeamExecResult::Ok { value, .. } if value.as_small().is_some()),
            "JIT must not silently wrap {fname} {args:?}"
        );
        assert_eq!(
            core::mem::discriminant(&ir),
            core::mem::discriminant(&jr),
            "JIT and Interp outcome kind mismatch on overflow {fname} {args:?}"
        );
    }

    // Verify Cranelift emitted `seto`/`jo` overflow checks for our module
    let mod_id = server.active_id_of(mod_atom).unwrap();
    let compiled = jit.compiled_module(mod_id).unwrap();
    assert!(
        compiled.disasm.contains("seto") || compiled.disasm.contains("jo"),
        "expected hardware signed overflow checks in Cranelift vcode:\n{}",
        compiled.disasm
    );
}
