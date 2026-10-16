//! ADR 0018 Move-elimination assessment over the real corpus.

use dreamvm_ir::{Instruction, InstructionFlow, Operand, lower};
use dreamvm_loader::{Operand as DisasmOperand, parse_beam};
use erly_symbols::Atom;
use support::{instr, opcode};

mod support;
use support::lowering::{make_bif_table, one_function_module};

// ---------------------------------------------------------------------------
// IR-instruction-count lever (ADR 0018) -- Move-elimination assessment
// ---------------------------------------------------------------------------
//
// ADR 0018 names "IR instruction count (register allocation / Move
// elimination)" as a shovel-ready, stable-Rust, no-new-unsafe interpreter-side
// dispatch lever for the v0.6 Gate-2 perf path: fewer instructions lowered ==
// strictly fewer dispatches, independent of per-dispatch cost.
//
// The assessment finding (this test is its committed, executable form): the
// `.beam` bytecode DREAM lowers carries NO redundant moves for the IR layer to
// eliminate. erlc's own SSA pipeline already does aggressive move/copy
// elimination before bytecode emission -- `beam_ssa_opt` runs `ssa_opt_live`
// (liveness-driven dead-assignment removal) MULTIPLE times (it is even
// re-run "one more time to clean up after the previous"), plus `ssa_opt_cse`
// (common-subexpression) and `ssa_opt_dead`, and the register allocator
// `beam_ssa_pre_codegen` + `beam_trim` downstream. By the time a `move`
// reaches the BEAM bytecode stream it is live: its destination is read before
// being overwritten. OTP source:
// `~/github/erlang/otp/lib/compiler/src/beam_ssa_opt.erl` (the `ssa_opt_live`
// / `ssa_opt_cse` / `ssa_opt_dead` pass list) and `beam_trim.erl`.
//
// Two safety subtleties this test pins, because a future contributor tempted
// to add an elimination pass MUST respect them:
//
//   1. Self-moves (`move X, X`) never appear -- erlc never emits them.
//   2. A "dead destination" (dst re-set before any read) cannot be detected
//      by inspecting an instruction's *named* operand fields alone. Many
//      instructions read X registers IMPLICITLY by BEAM calling/runtime
//      convention without naming them in their typed fields: `Send` reads
//      X(0)/X(1), while apply and fun calls read X argument extents. A naive
//      "does this instruction mention the register?" liveness check reports
//      those reads as absent and flags a LIVE move as dead -- a correctness
//      bug (it would drop a value the next `Send` consumes). The production
//      instruction-facts API is the authority for these reads and writes.
//
// Conclusion: there is no safe Move-elimination work for `dreamvm-ir` to do on
// the real corpus. This test locks that in -- if a loader/erlc change ever
// reintroduces redundant moves, `safe_move_elimination_opportunities` will go
// non-zero and the lever reactivates. The companion
// `detector_fires_on_a_constructed_self_move` proves the detector is not
// vacuous: a genuine `move X, X` IS counted.

/// A block boundary that ends the conservative forward dead-dst scan: a label
/// (a branch target -- the dst may be read on an incoming edge), or an
/// instruction with non-linear semantic flow. Frame-shape changes remain
/// boundaries because the same Y index names a different logical slot across
/// them.
fn ends_dead_dst_scan(ins: &Instruction) -> bool {
    !matches!(ins.flow(), InstructionFlow::FallThrough)
        || matches!(
            ins,
            Instruction::Label { .. }
                | Instruction::Allocate { .. }
                | Instruction::AllocateHeap { .. }
                | Instruction::Deallocate { .. }
                | Instruction::Trim { .. }
        )
}

/// Count provably-safe Move-elimination opportunities in a lowered stream:
///   - self-moves (`move R, R`), and
///   - dead-destination moves: `move _, D` where, before D is read, D is
///     re-assigned by a later `move _, D` whose source does not read D --
///     scanned only within a straight-line window and bailing conservatively
///     at any block boundary.
fn safe_move_elim_opportunities(instrs: &[Instruction]) -> usize {
    let mut count = 0usize;
    for (i, ins) in instrs.iter().enumerate() {
        let Instruction::Move { src, dst } = ins else {
            continue;
        };
        // self-move
        if matches!(src, Operand::Register(r) if r == dst) {
            count += 1;
            continue;
        }
        for next in &instrs[i + 1..] {
            if ends_dead_dst_scan(next) {
                break;
            }
            let mut used = false;
            next.visit_term_register_uses(&mut |register| used |= register == *dst);
            if used {
                break;
            }
            let mut defined = false;
            next.visit_term_register_defs(&mut |register| defined |= register == *dst);
            if defined {
                count += 1;
                break;
            }
        }
    }
    count
}

#[test]
fn safe_move_elimination_opportunities_are_zero_on_the_real_corpus() {
    // Walk every committed `.beam` fixture, lower it, and assert the lowered
    // stream contains zero provably-safe Move-elimination opportunities. This
    // is the executable form of the ADR-0018 assessment: erlc has already
    // eliminated the redundant moves upstream, so the IR layer has no safe
    // instruction-count win here. A non-zero count means a loader/erlc change
    // reintroduced redundant moves and the lever is worth revisiting.
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixtures dir must exist")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "beam").unwrap_or(false))
        .collect();
    entries.sort();
    assert!(
        entries.len() >= 100,
        "expected the full fixture corpus (>=100 .beam files), got {}",
        entries.len()
    );

    let mut total_moves = 0usize;
    let mut total_opportunities = 0usize;
    let mut offenders: Vec<String> = Vec::new();
    for path in &entries {
        let bytes = std::fs::read(path).unwrap();
        let Ok(module) = parse_beam(&bytes) else {
            continue; // a non-module .beam (corpus seed); skip
        };
        let Ok(dm) = lower(&module, &make_bif_table()) else {
            continue;
        };
        total_moves += dm
            .instructions
            .iter()
            .filter(|i| matches!(i, Instruction::Move { .. }))
            .count();
        let n = safe_move_elim_opportunities(&dm.instructions);
        if n > 0 {
            offenders.push(format!(
                "{}: {n}",
                path.file_name().unwrap().to_string_lossy()
            ));
        }
        total_opportunities += n;
    }

    assert!(
        total_moves > 1000,
        "sanity: the corpus must carry a substantial Move population; got {total_moves}"
    );
    assert_eq!(
        total_opportunities, 0,
        "ADR-0018 IR-instruction-count assessment regressed: found safe \
         Move-elimination opportunities in {total_moves} corpus moves \
         (offenders: {offenders:?}). erlc normally eliminates these upstream; \
         a non-zero count means redundant moves reappeared and the lever is \
         worth a (carefully safe) elimination pass. See the module-level note."
    );
}

#[test]
fn detector_fires_on_a_constructed_self_move() {
    use std::str::FromStr;
    // Prove the assessment test is not vacuous: lower a function that ends in
    // a genuine self-move (`move X(0), X(0)`) -- which erlc never emits but we
    // can construct -- and confirm the detector counts exactly one
    // opportunity. If this ever stops firing, the corpus test above is
    // silently passing for the wrong reason.
    let module = one_function_module(
        "m",
        "f",
        0,
        1,
        vec![
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            // The self-move: move X(0) -> X(0).
            instr(
                opcode("move", 64, 2),
                vec![DisasmOperand::XReg(0), DisasmOperand::XReg(0)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );
    let dm = lower(&module, &make_bif_table()).unwrap();
    assert_eq!(
        safe_move_elim_opportunities(&dm.instructions),
        1,
        "the detector must count the constructed self-move; if it does not, \
         the corpus assessment is vacuous"
    );
}
