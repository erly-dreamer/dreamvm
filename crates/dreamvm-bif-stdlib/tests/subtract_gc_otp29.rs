//! `lists:subtract/2` parked across turns keeps its boxed terms and its partial
//! result alive through collections, and returns what the pinned OTP does. Every
//! slice here is followed by a collection that moves each heap word the call
//! holds, as the scheduler's does between turns.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::{Command, Stdio};

use dreamvm_core_bif::yielding::{
    BifColdOutcome, CoreYieldStep, CoreYieldingBif, take_pending_cold_outcome,
};
use dreamvm_core_bif::{
    BIF_RAW, BifCtx, BifErr, BifVal, CoreBifEnv, CoreBifRegistry, RegionOwnerBifExt,
};
use dreamvm_core_heap::ProcWordVec;
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary_any_offset_in_heap};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord, TAG_BOXED, TAG_CONS};
use dreamvm_test_toolchain::OtpInstallation;

fn run_erl(eval: &str) -> String {
    let otp = OtpInstallation::discover().expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let out = Command::new(otp.executable("erl").expect("erl executable"))
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(Stdio::null())
        .args(["-noshell", "-eval", &format!("{eval}, halt().")])
        .output()
        .expect("failed to invoke erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn list(ctx: &mut BifCtx<'_>, items: &[RawWord]) -> RawWord {
    items
        .iter()
        .rev()
        .fold(RawWord::nil(), |acc, &item| ctx.heap.alloc_cons(item, acc))
}

/// A running `Lhs -- Rhs` parked in its continuation, with the roots the runtime keeps for it.
struct Parked {
    work: Box<dyn CoreYieldingBif>,
    roots: ProcWordVec,
}

struct Vm {
    owner: RegionOwner,
    atoms: AtomTable,
}

impl Vm {
    fn new() -> Self {
        assert_ne!(dreamvm_bif_stdlib::core_bif_link_anchor(), 0);
        Self {
            owner: RegionOwner::with_capacity(1 << 20, 1 << 12),
            atoms: AtomTable::with_bootstrap(),
        }
    }

    /// Runs `build` for the operands and calls `lists:subtract/2` on them. Either
    /// the result, or the parked call after the collection that follows it.
    fn start(
        &mut self,
        build: impl FnOnce(&mut BifCtx<'_>) -> (RawWord, RawWord),
    ) -> Result<RawWord, Parked> {
        self.start_as("lists", "subtract", build)
    }

    /// As [`Self::start`], calling the BIF `module:function/2`.
    fn start_as(
        &mut self,
        module: &str,
        function: &str,
        build: impl FnOnce(&mut BifCtx<'_>) -> (RawWord, RawWord),
    ) -> Result<RawWord, Parked> {
        let atoms = &self.atoms;
        let (outcome, overflow) = self
            .owner
            .with_bif_ctx(|ctx| {
                let (lhs, rhs) = build(ctx);
                let slot = CoreBifRegistry::resolve_by_names(module, function, 2).unwrap();
                let ets = EtsRegistry::new();
                let args = [lhs, rhs].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
                let ret = CoreBifRegistry::call(
                    slot,
                    &mut CoreBifEnv::with_defaults(ctx, RawWord::nil(), atoms, &ets),
                    &args,
                );
                if !ret.is_cold_outcome() {
                    return Ok(ret.into_result().expect("subtract").raw(BIF_RAW));
                }
                let Some(BifColdOutcome::Yield { work, roots }) =
                    take_pending_cold_outcome().map(|boxed| *boxed)
                else {
                    panic!("{module}:{function}/2 neither returned nor yielded");
                };
                Err(Parked { work, roots })
            })
            .expect("bif ctx");
        match outcome {
            Ok(result) => {
                assert!(overflow.is_none(), "the result is built on the heap");
                Ok(result)
            }
            Err(mut parked) => {
                self.collect(&mut parked, overflow.as_ref());
                Err(parked)
            }
        }
    }

    /// Moves every word `parked` holds, as a collection between turns does.
    fn collect(
        &mut self,
        parked: &mut Parked,
        overflow: Option<&dreamvm_core_heap::region::OverflowScratch>,
    ) {
        let young_words = self.owner.young.len();
        let Parked { work, roots } = parked;
        self.owner
            .collect_full_visit(overflow, young_words, false, |relocate| {
                roots.iter_mut().for_each(&mut *relocate);
                work.visit_roots(relocate);
            });
    }

    /// Steps `parked` with `budget` reductions a slice, collecting after each, until it
    /// completes. Returns the result, the slices taken and how many of them left a partial
    /// result in the roots.
    fn finish(&mut self, mut parked: Parked, budget: u32) -> (RawWord, usize, usize) {
        let (mut slices, mut partial) = (0, 0);
        let mut resources = ColdResourceTable::new();
        loop {
            slices += 1;
            let atoms = &self.atoms;
            let (step, overflow) = self
                .owner
                .with_bif_ctx(|ctx| {
                    let Parked { work, roots } = &mut parked;
                    work.step(ctx, atoms, &mut resources, roots, budget)
                })
                .expect("bif ctx");
            match step {
                CoreYieldStep::Complete { result, .. } => {
                    assert!(overflow.is_none(), "the result is built on the heap");
                    return (result, slices, partial);
                }
                CoreYieldStep::BudgetExhausted { .. } => {
                    if !parked.roots[2].is_nil() {
                        partial += 1;
                    }
                    self.collect(&mut parked, overflow.as_ref());
                }
                CoreYieldStep::Failed { err, .. } => panic!("subtract failed: {err:?}"),
                _ => panic!("unexpected yield step"),
            }
        }
    }

    fn read<R>(&mut self, f: impl FnOnce(&BifCtx<'_>) -> R) -> R {
        self.owner.with_bif_ctx(|ctx| f(ctx)).expect("bif ctx").0
    }
}

fn cells(ctx: &BifCtx<'_>, mut list: RawWord) -> Vec<RawWord> {
    let mut out = Vec::new();
    while let Some(&[head, tail]) = ctx
        .heap
        .object_tail(list, TAG_CONS)
        .and_then(|c| c.get(..2))
    {
        out.push(head);
        list = tail;
    }
    assert!(list.is_nil(), "a proper list");
    out
}

fn bytes(ctx: &BifCtx<'_>, bin: RawWord) -> Vec<u8> {
    read_binary_any_offset_in_heap(&ctx.heap, bin)
        .expect("binary")
        .into_vec()
}

/// `[float(I rem 97), <<(I rem 89)>>]`: boxed terms inside a list.
fn small_element(ctx: &mut BifCtx<'_>, i: i64) -> RawWord {
    let float = ctx.heap.alloc_float((i % 97) as f64);
    let bin = alloc_binary_raw(&mut ctx.heap, &[(i % 89) as u8]);
    list(ctx, &[float, bin])
}

/// A binary of `LARGE` bytes that differs from its peers only in its last two.
const LARGE: usize = 4096;

fn large_element(ctx: &mut BifCtx<'_>, i: i64) -> RawWord {
    let mut payload = vec![0u8; LARGE];
    payload[LARGE - 2..].copy_from_slice(&u16::try_from(i % 20).unwrap().to_be_bytes());
    alloc_binary_raw(&mut ctx.heap, &payload)
}

#[test]
fn boxed_terms_and_partial_result_survive_collections_while_parked() {
    let mut vm = Vm::new();
    // 3003 left and 1503 right elements, with repeats that remove only the first ones.
    let Err(parked) = vm.start(|ctx| {
        let lhs = (0..3000).chain([0, 0, 0]);
        let lhs: Vec<_> = lhs.map(|i| small_element(ctx, i)).collect();
        let rhs = (0..1500).map(|i| i * 7).chain([0, 0, 7]);
        let rhs: Vec<_> = rhs.map(|i| small_element(ctx, i)).collect();
        (list(ctx, &lhs), list(ctx, &rhs))
    }) else {
        panic!("this much work is not done inline");
    };
    let (result, slices, partial) = vm.finish(parked, 4);
    assert!(slices > 100, "{slices} slices");
    assert!(partial > 5, "{partial} slices ended with a partial result");

    let got = vm.read(|ctx| {
        cells(ctx, result)
            .into_iter()
            .map(|element| {
                let [float, bin] = cells(ctx, element)[..] else {
                    panic!("a two-element list");
                };
                let bits = ctx.heap.object_tail(float, TAG_BOXED).unwrap()[1].0;
                (f64::from_bits(bits) as i64, bytes(ctx, bin)[0])
            })
            .map(|(float, bin)| format!("{{{float},{bin}}}"))
            .collect::<Vec<_>>()
            .join(",")
    });
    let want = run_erl(
        "El = fun(I) -> [float(I rem 97), <<(I rem 89)>>] end, \
         Lhs = [El(I) || I <- lists:seq(0, 2999)] ++ [El(0), El(0), El(0)], \
         Rhs = [El(I * 7) || I <- lists:seq(0, 1499)] ++ [El(0), El(0), El(7)], \
         io:format(\"~s\", [lists:join(\",\", [io_lib:format(\"{~w,~w}\", [trunc(F), B]) \
                                              || [F, <<B>>] <- Lhs -- Rhs])])",
    );
    assert_eq!(got, want);
}

/// `Lhs -- Rhs` is the same bounded work as `lists:subtract/2`: a long operand parks the
/// call, whatever order the elements come in, and every removal takes exactly one equal
/// element, `1` and `1.0` being different terms.
#[test]
fn the_subtraction_operator_yields_across_turns_and_keeps_exact_multiplicity() {
    let mut vm = Vm::new();
    const N: i64 = 50_000;
    let Err(parked) = vm.start_as("erlang", "--", |ctx| {
        // Every integer twice, then the float `1.0`, which the integer `1` does not remove;
        // the right-hand side owes each integer once, in the opposite order, and `N`, which
        // the left-hand side lacks.
        let mut lhs: Vec<_> = (0..N).flat_map(|i| [i, i]).map(RawWord::small).collect();
        lhs.push(ctx.heap.alloc_float(1.0));
        let mut rhs: Vec<_> = (0..N).rev().map(RawWord::small).collect();
        rhs.push(RawWord::small(N));
        (list(ctx, &lhs), list(ctx, &rhs))
    }) else {
        panic!("this much work is not done inline");
    };
    let (result, slices, _) = vm.finish(parked, 4);
    assert!(slices > 100, "{slices} slices");
    let got = vm.read(|ctx| {
        cells(ctx, result)
            .into_iter()
            .map(|w| w.as_small())
            .collect::<Vec<_>>()
    });
    // Each integer's first copy is removed; the second copies stay in order, then the float.
    let mut want: Vec<_> = (0..N).map(Some).collect();
    want.push(None);
    assert_eq!(got, want);
}

#[test]
fn comparisons_of_large_binaries_resume_across_collections() {
    let mut vm = Vm::new();
    let Err(parked) = vm.start(|ctx| {
        let lhs: Vec<_> = (0..60).map(|i| large_element(ctx, i)).collect();
        let rhs: Vec<_> = (0..45).map(|i| large_element(ctx, i * 3)).collect();
        (list(ctx, &lhs), list(ctx, &rhs))
    }) else {
        panic!("this much comparison is not done inline");
    };
    // 256 bytes of a compare per reduction: a slice pays for a quarter of one compare.
    let (result, slices, _) = vm.finish(parked, 1);
    assert!(slices > 500, "{slices} slices");
    let got = vm.read(|ctx| {
        cells(ctx, result)
            .into_iter()
            .map(|bin| {
                let bytes = bytes(ctx, bin);
                assert_eq!(bytes.len(), LARGE);
                u16::from_be_bytes([bytes[LARGE - 2], bytes[LARGE - 1]]).to_string()
            })
            .collect::<Vec<_>>()
            .join(",")
    });
    let want = run_erl(
        "Bin = fun(I) -> <<0:(4094 * 8), (I rem 20):16>> end, \
         Lhs = [Bin(I) || I <- lists:seq(0, 59)], \
         Rhs = [Bin(I * 3) || I <- lists:seq(0, 44)], \
         io:format(\"~s\", [lists:join(\",\", [integer_to_list(I) \
                                              || <<_:4094/binary, I:16>> <- Lhs -- Rhs])])",
    );
    assert_eq!(got, want);
}

/// An empty operand is settled by the other list's spine, whatever its elements are.
#[test]
fn an_empty_operand_never_looks_at_the_other_lists_elements() {
    let mut vm = Vm::new();
    for lhs_empty in [true, false] {
        // Past the inline limit, so only the spine walk keeps the call short.
        let Err(parked) = vm.start(|ctx| {
            let huge = alloc_binary_raw(&mut ctx.heap, &vec![7u8; 1 << 22]);
            let elements = vec![huge; 20_000];
            let operand = list(ctx, &elements);
            if lhs_empty {
                (RawWord::nil(), operand)
            } else {
                (operand, RawWord::nil())
            }
        }) else {
            panic!("a list of 20000 cells is not walked inline");
        };
        let (result, slices, _) = vm.finish(parked, 1);
        assert!(slices > 1);
        if lhs_empty {
            assert!(result.is_nil());
        } else {
            assert_eq!(vm.read(|ctx| cells(ctx, result).len()), 20_000);
        }
    }
}

#[test]
fn an_improper_spine_is_badarg_next_to_an_empty_operand() {
    let mut vm = Vm::new();
    for lhs_empty in [true, false] {
        let Err(mut parked) = vm.start(|ctx| {
            let cells: Vec<_> = (0..20_000).map(RawWord::small).collect();
            let bad = cells
                .iter()
                .rev()
                .fold(RawWord::small(7), |acc, &n| ctx.heap.alloc_cons(n, acc));
            if lhs_empty {
                (RawWord::nil(), bad)
            } else {
                (bad, RawWord::nil())
            }
        }) else {
            panic!("a list of 20000 cells is not walked inline");
        };
        let mut resources = ColdResourceTable::new();
        let atoms = &vm.atoms;
        let failed = (0..1000).find_map(|_| {
            let (step, _) = vm
                .owner
                .with_bif_ctx(|ctx| {
                    let Parked { work, roots } = &mut parked;
                    work.step(ctx, atoms, &mut resources, roots, 4000)
                })
                .expect("bif ctx");
            match step {
                CoreYieldStep::Failed { err, .. } => Some(err),
                CoreYieldStep::BudgetExhausted { .. } => None,
                _ => panic!("an improper list does not complete"),
            }
        });
        assert_eq!(failed, Some(BifErr::BadArg));
    }
}
