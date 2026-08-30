//! K3 Gap B: size-proportional BIF reduction costs -- differential probe.
//!
//! The size-proportional BIFs (`length/1`, `++/2`, `binary_to_list/1`,
//! `list_to_binary/1`) charge reductions proportional to their input size --
//! some through the cost DSL `len(argN) / D`, `length/1` and
//! `binary_to_list/1` through their continuations. This pins the two
//! *observable* properties the
//! reduction-cost model decided matter -- and does so by SHAPE (growth slope +
//! yielding), not exact reduction integers, per
//! `docs/design/scheduler/reduction-cost-model.md` section 3.2:
//!
//!   1. SLOPE -- the `process_info(reductions)` delta for a fixed loop of BIF
//!      calls grows when the input size grows. Run over a 10x-larger input, the
//!      delta must be materially larger. With the old flat cost the delta was
//!      ~constant (slope ~0); the growth is the proof the charge is now
//!      proportional. The tolerance band follows the gc accounting oracle
//!      precedent (lower bound + monotonicity, never equality): we assert
//!      `large > small * MARGIN`, not `large == OTP_large`.
//!
//!   2. YIELDING -- a process running a proportional-BIF loop yields enough
//!      that a sibling makes progress: the sibling's `tick` markers reach the
//!      parent mailbox before the loop returns. This is the BEAM-compat
//!      must-fix (a process must not monopolise a scheduler unboundedly longer
//!      than C BEAM). Modelled on `ho_bif_preempt.rs::long_sort_interleaves`.
//!
//! OTP 29.0.5 reference shape (captured from the same fixture, for context --
//! NOT asserted as equality):
//!   length: small ~25204  large ~250204  (ratio ~9.9; n/16)
//!   append: small ~27606  large ~210183  (ratio ~7.6; n/32)
//!   b2l:    small ~5428   large ~20222   (ratio ~3.7; n/256)
//!   l2b:    small ~100025 large ~1000000 (ratio ~10.0; n/8)
//!   interleave markers: ~17M (plenty)
//!
//! ADR 0008: real `.beam` fixture compiled against OTP 29.0.5.

use dreamvm::Vm;
use dreamvm_term::ReprView;
use std::process::Command;

fn build_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("lists").expect("otp/lists fixture present"),
    )
    .expect("otp/lists must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("bif_reduction_cost"))
        .expect("bif_reduction_cost.beam must load");
    vm
}

fn run(vm: &mut Vm, fun: &str) -> dreamvm_term::Term {
    vm.run_scheduled("bif_reduction_cost", fun, &[])
        .unwrap_or_else(|e| panic!("bif_reduction_cost:{fun}/0 failed: {e:?}"))
}

fn tuple(t: &dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
    match t.view() {
        ReprView::Tuple(e) => e.to_vec(),
        other => panic!("expected tuple, got {other:?}"),
    }
}

fn int(t: &dreamvm_term::Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected int, got {other:?}"),
    }
}

fn bool_atom(t: &dreamvm_term::Term) -> bool {
    match t.view() {
        ReprView::Atom(atom) if atom.atom().as_str() == "true" => true,
        ReprView::Atom(atom) if atom.atom().as_str() == "false" => false,
        other => panic!("expected boolean atom, got {other:?}"),
    }
}

fn int_list(values: &[i64]) -> dreamvm_term::Term {
    values
        .iter()
        .rev()
        .fold(dreamvm_term::Term::nil(), |tail, value| {
            dreamvm_term::Term::cons(dreamvm_term::Term::int(*value), tail)
        })
}

fn repeated_list(
    count: usize,
    value: dreamvm_term::Term,
    tail: dreamvm_term::Term,
) -> dreamvm_term::Term {
    (0..count).fold(tail, |tail, _| {
        dreamvm_term::Term::cons(value.clone(), tail)
    })
}

fn term_list(values: impl IntoIterator<Item = dreamvm_term::Term>) -> dreamvm_term::Term {
    let values: Vec<_> = values.into_iter().collect();
    values
        .into_iter()
        .rev()
        .fold(dreamvm_term::Term::nil(), |tail, value| {
            dreamvm_term::Term::cons(value, tail)
        })
}

fn proper_list_len(term: &dreamvm_term::Term) -> usize {
    let mut current = term;
    let mut count = 0usize;
    loop {
        match current.view() {
            ReprView::Nil => return count,
            ReprView::Cons(_, tail) => {
                count += 1;
                current = tail;
            }
            other => panic!("expected proper list, got {other:?}"),
        }
    }
}

fn byte_list_edges(term: &dreamvm_term::Term) -> (usize, i64, i64) {
    let mut current = term;
    let mut count = 0usize;
    let mut first = None;
    let mut last = None;
    loop {
        match current.view() {
            ReprView::Nil => {
                return (
                    count,
                    first.expect("byte list must be non-empty"),
                    last.expect("byte list must be non-empty"),
                );
            }
            ReprView::Cons(head, tail) => {
                let value = int(head);
                first.get_or_insert(value);
                last = Some(value);
                count += 1;
                current = tail;
            }
            other => panic!("expected proper byte list, got {other:?}"),
        }
    }
}

/// The reduction-count delta over a 10x-larger input must grow by a clear
/// margin for every converted BIF. A flat cost would make the deltas roughly
/// equal (the loop's own baseline reductions are identical); the proportional
/// charge is what pulls the LARGE delta above the SMALL one.
///
/// The margin is deliberately loose (1.5x) -- the exact slope depends on the
/// divisor and the loop's per-iteration baseline, which is internal latitude.
/// What is load-bearing is *monotone growth with input size*, the signal that
/// distinguishes a proportional charge from a flat one. (A flat-cost build
/// produces a ratio of ~1.0 and fails this assertion -- the failing-test-first
/// proof.)
#[test]
fn reductions_grow_with_input_size_for_proportional_bifs() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "slope"));
    // {LenS, LenL, AppS, AppL, B2lS, B2lL, L2bS, L2bL}
    let pairs = [
        ("length/1", int(&e[0]), int(&e[1])),
        ("++/2", int(&e[2]), int(&e[3])),
        ("binary_to_list/1", int(&e[4]), int(&e[5])),
        ("list_to_binary/1", int(&e[6]), int(&e[7])),
    ];
    const MARGIN_NUM: i64 = 3; // require large >= small * 1.5
    const MARGIN_DEN: i64 = 2;
    for (name, small, large) in pairs {
        assert!(
            small > 0 && large > 0,
            "{name}: both deltas must be positive (small={small}, large={large}); \
             a zero delta means reductions are not being charged at all"
        );
        assert!(
            large * MARGIN_DEN > small * MARGIN_NUM,
            "{name}: reduction delta must GROW with input size -- 10x input \
             must charge >= 1.5x reductions (small={small}, large={large}, \
             ratio={:.2}). A ratio near 1.0 means the cost is still FLAT, not \
             size-proportional (pre-Gap-B behaviour).",
            large as f64 / small as f64
        );
    }
}

/// A process running a proportional-BIF loop must yield enough that a sibling
/// interleaves: the sibling's `tick` markers are present in the parent mailbox
/// by the time the loop returns. With a flat cost the loop monopolised the slot
/// far longer. Mirrors `ho_bif_preempt.rs::long_sort_interleaves_with_sibling`.
#[test]
fn proportional_bif_loop_yields_to_sibling() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "interleave"));
    // {Result, MarkersSeen}
    assert!(
        int(&e[0]) > 0,
        "the driver loop must compute a positive checksum (it ran real work)"
    );
    assert!(
        int(&e[1]) > 0,
        "the sibling must have interleaved at least one marker before the \
         proportional-BIF loop returned (got {}); a value of 0 means the loop \
         monopolised the scheduler (pre-Gap-B flat-cost behaviour)",
        int(&e[1])
    );
}

/// The direct continuation contract pins OTP's exact 1,024,256-byte first
/// chunk. This real-bytecode probe verifies scheduler resumption and sibling
/// progress before `binary_to_list/1` returns to its BEAM caller.
#[test]
fn yielding_binary_to_list_interleaves_and_completes() {
    const SIZE: usize = (4_000 + 1) * 256 + 17;
    let vm = build_vm();
    let binary = dreamvm_term::Term::binary((0..SIZE).map(|i| i as u8).collect());
    let result = vm
        .run_scheduled("bif_reduction_cost", "binary_to_list_interleave", &[binary])
        .expect("multi-slice binary_to_list completes");
    let values = tuple(&result);
    assert_eq!(int(&values[0]), 0);
    assert_eq!(int(&values[1]), (SIZE - 1) as u8 as i64);
    assert!(
        int(&values[2]) > 0,
        "the installed binary_to_list continuation must permit sibling progress"
    );
}

#[test]
fn yielding_binary_to_list_preserves_tail_return_and_upfront_badarg() {
    const SIZE: usize = (4_000 + 1) * 256 + 17;
    let vm = build_vm();
    let binary = dreamvm_term::Term::binary((0..SIZE).map(|i| i as u8).collect());
    let result = vm
        .run_scheduled("bif_reduction_cost", "binary_to_list_tail", &[binary])
        .expect("multi-slice binary_to_list completes through tail position");
    assert_eq!(byte_list_edges(&result), (SIZE, 0, (SIZE - 1) as u8 as i64));

    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "binary_to_list_catch",
            &[dreamvm_term::Term::int(9)],
        )
        .expect("non-bitstring badarg re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// OTP's common-prefix loop spends ten bit-work units per reduction and traps
/// when a scheduler slice is exhausted. This real-bytecode probe verifies
/// installed continuation resumption for both comparison directions.
#[test]
fn yielding_longest_common_binary_interleaves_and_preserves_direction() {
    let vm = build_vm();
    let common = vec![b'x'; 5_001];
    let prefix_bins = dreamvm_term::Term::cons(
        dreamvm_term::Term::binary(common.clone()),
        dreamvm_term::Term::cons(
            dreamvm_term::Term::binary(common.clone()),
            dreamvm_term::Term::nil(),
        ),
    );
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "common_prefix_interleave",
            &[prefix_bins],
        )
        .expect("multi-slice common prefix completes");
    let values = tuple(&result);
    assert_eq!(int(&values[0]), 5_001);
    assert!(
        int(&values[1]) > 0,
        "the installed common-prefix continuation must permit sibling progress"
    );

    let mut first = vec![b'a'];
    first.extend_from_slice(&common);
    let mut second = vec![b'b'];
    second.extend_from_slice(&common);
    let suffix_bins = dreamvm_term::Term::cons(
        dreamvm_term::Term::binary(first),
        dreamvm_term::Term::cons(
            dreamvm_term::Term::binary(second),
            dreamvm_term::Term::nil(),
        ),
    );
    let result = vm
        .run_scheduled("bif_reduction_cost", "common_suffix_tail", &[suffix_bins])
        .expect("multi-slice common suffix completes through tail position");
    assert_eq!(int(&result), 5_001);
}

#[test]
fn yielding_binary_join_interleaves_and_reports_late_badarg() {
    const JOIN_SLICE_BYTES: usize = 256 * 4_000;

    let vm = build_vm();
    let large = dreamvm_term::Term::binary(vec![b'a'; JOIN_SLICE_BYTES + 1]);
    let parts = term_list([large.clone(), dreamvm_term::Term::binary(vec![b'b'])]);
    let separator = dreamvm_term::Term::binary(vec![b',']);
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "binary_join_interleave",
            &[parts, separator.clone()],
        )
        .expect("multi-slice binary join completes");
    let values = tuple(&result);
    let ReprView::Binary(bytes) = values[0].view() else {
        panic!("expected joined binary");
    };
    assert_eq!(bytes.len(), JOIN_SLICE_BYTES + 3);
    assert_eq!(bytes[JOIN_SLICE_BYTES], b'a');
    assert_eq!(&bytes[JOIN_SLICE_BYTES + 1..], b",b");
    assert!(
        int(&values[1]) > 0,
        "the installed join continuation must permit sibling progress"
    );

    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "binary_join_tail",
            &[
                term_list([
                    dreamvm_term::Term::binary(vec![b'a']),
                    dreamvm_term::Term::binary(vec![b'b']),
                ]),
                separator.clone(),
            ],
        )
        .expect("tail-position binary join completes");
    let ReprView::Binary(bytes) = result.view() else {
        panic!("expected joined binary");
    };
    assert_eq!(bytes, b"a,b");

    let improper = dreamvm_term::Term::cons(large, dreamvm_term::Term::int(9));
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "binary_join_catch",
            &[improper, separator],
        )
        .expect("late binary join badarg re-enters catch");
    let ReprView::Atom(atom) = result.view() else {
        panic!("expected caught atom");
    };
    assert_eq!(atom.atom().as_str(), "caught");
}

/// The native suffix override reverses owned list spines in bounded chunks,
/// preserving element ownership without temporary host vectors.
#[test]
fn yielding_suffix_interleaves_and_reports_late_badarg() {
    let vm = build_vm();
    let suffix = int_list(&[2, 3]);
    let list = repeated_list(64_001, dreamvm_term::Term::int(1), int_list(&[2, 3]));
    let result = vm
        .run_scheduled("bif_reduction_cost", "suffix_interleave", &[suffix, list])
        .expect("multi-slice suffix check completes");
    let values = tuple(&result);
    assert!(bool_atom(&values[0]));
    assert!(
        int(&values[1]) > 0,
        "the installed suffix continuation must permit sibling progress"
    );

    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "suffix_tail",
            &[int_list(&[1]), int_list(&[1, 2, 3])],
        )
        .expect("tail-position suffix check completes");
    assert!(!bool_atom(&result));

    let improper = repeated_list(
        64_001,
        dreamvm_term::Term::int(1),
        dreamvm_term::Term::int(9),
    );
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "suffix_catch",
            &[dreamvm_term::Term::nil(), improper],
        )
        .expect("late suffix badarg re-enters catch");
    let ReprView::Atom(atom) = result.view() else {
        panic!("expected caught atom");
    };
    assert_eq!(atom.atom().as_str(), "caught");
}

/// OTP processes at most 40,000 CRC32 bytes per scheduler turn. This fixture
/// proves DREAM resumes the checksum through the ordinary call-form
/// continuation and lets a continuously runnable sibling make progress.
#[test]
fn yielding_crc32_interleaves_and_completes() {
    const SIZE: usize = 40_000 + 17;
    let vm = build_vm();
    let binary = dreamvm_term::Term::binary(vec![b'x'; SIZE]);
    let expected = vm
        .run_scheduled(
            "bif_reduction_cost",
            "crc32_tail",
            std::slice::from_ref(&binary),
        )
        .expect("multi-slice CRC32 completes through tail position");
    let result = vm
        .run_scheduled("bif_reduction_cost", "crc32_interleave", &[binary])
        .expect("multi-slice CRC32 completes");
    let values = tuple(&result);
    assert_eq!(values[0], expected);
    assert!(
        int(&values[1]) > 0,
        "the installed CRC32 continuation must permit sibling progress"
    );
}

#[test]
fn yielding_crc32_preserves_late_badarg() {
    let vm = build_vm();
    let invalid = dreamvm_term::Term::cons(
        dreamvm_term::Term::binary(vec![b'x'; 40_000]),
        dreamvm_term::Term::atom("bad".parse().expect("test atom")),
    );
    let result = vm
        .run_scheduled("bif_reduction_cost", "crc32_catch", &[invalid])
        .expect("late CRC32 badarg re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// Run the same real `.beam` fixture under pinned C BEAM and DREAM. The
/// projection covers flat, nested, and seeded CRC results, a malformed tail
/// reached after the first 40,000-byte slice, and sibling progress before a
/// checksum larger than 40,000 bytes returns. C BEAM is forced to one scheduler
/// so the progress observation exercises its checksum trap rather than
/// parallelism.
#[test]
fn crc32_observable_contract_matches_pinned_otp() {
    let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) => {
            eprintln!("skipping CRC32 live differential: {error}");
            return;
        }
    };
    let erl = otp.executable("erl").expect("pinned OTP supplies erl");
    let fixture_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let eval = "Bin = term_to_binary(bif_reduction_cost:crc32_oracle()), \
                io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().";
    let output = Command::new(erl)
        // Append rather than prepend: the shared fixture directory contains
        // probes named after OTP modules and must not shadow kernel boot code.
        .args(["+S", "1:1", "-noshell", "-pz"])
        .arg(&fixture_dir)
        .args(["-eval", eval])
        .output()
        .expect("spawn pinned C BEAM CRC32 oracle");
    assert!(
        output.status.success(),
        "pinned C BEAM CRC32 oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .last()
        .expect("OTP CRC32 oracle emitted ETF hex")
        .trim();
    assert!(hex.len().is_multiple_of(2), "OTP emitted even-length hex");
    let etf = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP emitted valid hex"))
        .collect::<Vec<_>>();
    let expected =
        dreamvm_etf::binary_to_term(&etf).expect("decode pinned C BEAM CRC32 oracle ETF");

    let mut vm = build_vm();
    let actual = run(&mut vm, "crc32_oracle");
    assert_eq!(actual, expected);
}

/// Direct tests establish the stage boundary and exact root enumeration; this
/// real-bytecode probe verifies resumption across validation, removal-set
/// construction, and result sweep while a sibling remains runnable.
#[test]
fn yielding_subtract_interleaves_and_completes() {
    let vm = build_vm();
    let lhs = (0..200_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(dreamvm_term::Term::int(1), tail)
    });
    let rhs = dreamvm_term::Term::cons(dreamvm_term::Term::int(2), dreamvm_term::Term::nil());
    let result = vm
        .run_scheduled("bif_reduction_cost", "subtract_interleave", &[lhs, rhs])
        .expect("multi-stage subtract completes");
    let values = tuple(&result);
    assert_eq!(int(&values[0]), 1);
    assert!(
        int(&values[1]) > 0,
        "the installed subtract continuation must permit sibling progress"
    );
}

#[test]
fn yielding_subtract_preserves_tail_return_and_late_badarg() {
    let vm = build_vm();
    let lhs = (0..200_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(dreamvm_term::Term::int(1), tail)
    });
    let rhs = dreamvm_term::Term::cons(dreamvm_term::Term::int(1), dreamvm_term::Term::nil());
    let result = vm
        .run_scheduled("bif_reduction_cost", "subtract_tail", &[lhs, rhs])
        .expect("multi-slice subtract completes through tail position");
    assert_eq!(proper_list_len(&result), 199_999);

    let improper_rhs = (0..200_000).fold(dreamvm_term::Term::int(9), |tail, _| {
        dreamvm_term::Term::cons(dreamvm_term::Term::int(2), tail)
    });
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "subtract_catch",
            &[dreamvm_term::Term::nil(), improper_rhs],
        )
        .expect("late improper-tail exception re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// The direct boundary test establishes that `lists:reverse/1` yields in-call;
/// this real-bytecode probe verifies scheduler resumption of its retained input
/// and accumulator while a sibling remains runnable.
#[test]
fn yielding_reverse_interleaves_and_completes() {
    let vm = build_vm();
    let element = dreamvm_term::Term::int(1);
    let list = (0..200_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(element.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "reverse_interleave", &[list])
        .expect("large reverse/1 completes");
    let values = tuple(&result);
    assert_eq!(int(&values[0]), 1);
    assert!(
        int(&values[1]) > 0,
        "the installed reverse continuation must permit sibling progress"
    );
}

#[test]
fn yielding_reverse_preserves_tail_return_and_late_badarg() {
    let vm = build_vm();
    let element = dreamvm_term::Term::int(1);
    let proper = (0..200_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(element.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "reverse_tail", &[proper])
        .expect("multi-slice reverse completes through tail position");
    assert_eq!(proper_list_len(&result), 200_000);

    let improper = (0..200_000).fold(dreamvm_term::Term::int(9), |tail, _| {
        dreamvm_term::Term::cons(element.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "reverse_catch", &[improper])
        .expect("late improper-tail exception re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// The real fixture reaches one selected stateless-BIF exception and one
/// selected process-BIF exception. Both scheduler terminals rebuild the
/// synthetic frame after the native body returns, so the complete original
/// argument list must remain available through the lexical pin callbacks.
#[test]
fn native_exception_argument_frames_match_pinned_otp() {
    let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) => {
            eprintln!("skipping native argument-frame differential: {error}");
            return;
        }
    };
    let erl = otp.executable("erl").expect("pinned OTP supplies erl");
    let fixture_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let output = Command::new(erl)
        .args(["+S", "1:1", "-noshell", "-pz"])
        .arg(&fixture_dir)
        .args([
            "-eval",
            "Bin = term_to_binary(bif_reduction_cost:argument_pin_oracle()), \
             io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        ])
        .output()
        .expect("spawn pinned C BEAM argument-frame oracle");
    assert!(
        output.status.success(),
        "pinned C BEAM argument-frame oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .last()
        .expect("OTP argument-frame oracle emitted ETF hex")
        .trim();
    assert!(hex.len().is_multiple_of(2), "OTP emitted even-length hex");
    let etf = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid OTP hex"))
        .collect::<Vec<_>>();
    let expected =
        dreamvm_etf::binary_to_term(&etf).expect("decode pinned C BEAM argument-frame oracle ETF");

    let mut vm = build_vm();
    let actual = run(&mut vm, "argument_pin_oracle");
    assert_eq!(actual, expected);
}

/// OTP's pure-Erlang sequence loop consumes four elements per recursive call.
/// This real-bytecode probe verifies the native replacement resumes equivalent
/// bounded work and permits a runnable sibling to progress before returning.
#[test]
fn yielding_seq_interleaves_and_preserves_result() {
    let vm = build_vm();
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "seq_interleave",
            &[
                dreamvm_term::Term::int(40_000),
                dreamvm_term::Term::int(0),
                dreamvm_term::Term::int(-2),
            ],
        )
        .expect("multi-slice lists:seq/3 completes");
    let values = tuple(&result);
    assert_eq!(int(&values[0]), 40_000);
    assert_eq!(int(&values[1]), 0);
    assert_eq!(int(&values[2]), 20_001);
    assert!(
        int(&values[3]) > 0,
        "the installed sequence continuation must permit sibling progress"
    );

    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "seq_tail",
            &[
                dreamvm_term::Term::int(1),
                dreamvm_term::Term::int(16_001),
                dreamvm_term::Term::int(1),
            ],
        )
        .expect("multi-slice lists:seq/3 completes through tail position");
    assert_eq!(proper_list_len(&result), 16_001);
}

/// Once the direct continuation contract has established that a large miss
/// yields in-call, this real-bytecode probe verifies that the scheduler
/// re-enqueues the process, resumes the retained key/tail state, and permits
/// sibling progress before the caller continues past `lists:keyfind/3`.
#[test]
fn yielding_keyfind_interleaves_and_completes() {
    let vm = build_vm();
    let missing = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"missing_keyfind").expect("valid atom"),
    );
    let present = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"present_keyfind").expect("valid atom"),
    );
    let row = dreamvm_term::Term::tuple(vec![present, dreamvm_term::Term::int(1)]);
    let list = (0..100_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(row.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "keyfind_interleave", &[missing, list])
        .expect("large keyfind/3 miss completes");
    let values = tuple(&result);
    assert!(!bool_atom(&values[0]));
    assert!(
        int(&values[1]) > 0,
        "the installed keyfind continuation must permit sibling progress"
    );
}

#[test]
fn yielding_keyfind_preserves_tail_return_and_late_badarg() {
    let vm = build_vm();
    let target = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"keyfind_target").expect("valid atom"),
    );
    let ordinary =
        dreamvm_term::Term::tuple(vec![dreamvm_term::Term::int(1), dreamvm_term::Term::int(2)]);
    let target_row = dreamvm_term::Term::tuple(vec![target.clone(), dreamvm_term::Term::int(3)]);
    let proper = (0..100_000).fold(
        dreamvm_term::Term::cons(target_row, dreamvm_term::Term::nil()),
        |tail, _| dreamvm_term::Term::cons(ordinary.clone(), tail),
    );
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "keyfind_tail",
            &[target.clone(), proper],
        )
        .expect("late keyfind match completes through tail position");
    let result_tuple = tuple(&result);
    assert_eq!(result_tuple[0], target);

    let improper = (0..100_000).fold(dreamvm_term::Term::int(9), |tail, _| {
        dreamvm_term::Term::cons(ordinary.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "keyfind_catch", &[target, improper])
        .expect("late improper-tail exception re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// The direct continuation contract pins the OTP slice boundary; this
/// real-bytecode probe verifies installed `keymember/3` state is resumed by the
/// scheduler and permits a sibling process to make progress before returning.
#[test]
fn yielding_keymember_interleaves_and_completes() {
    let vm = build_vm();
    let missing = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"missing_keymember").expect("valid atom"),
    );
    let present = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"present_keymember").expect("valid atom"),
    );
    let row = dreamvm_term::Term::tuple(vec![present, dreamvm_term::Term::int(1)]);
    let list = (0..100_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(row.clone(), tail)
    });
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "keymember_interleave",
            &[missing, list],
        )
        .expect("large keymember/3 miss completes");
    let values = tuple(&result);
    assert!(!bool_atom(&values[0]));
    assert!(
        int(&values[1]) > 0,
        "the installed keymember continuation must permit sibling progress"
    );
}

#[test]
fn yielding_keymember_preserves_first_match_and_late_badarg() {
    let vm = build_vm();
    let target = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"keymember_target").expect("valid atom"),
    );
    let ordinary =
        dreamvm_term::Term::tuple(vec![dreamvm_term::Term::int(1), dreamvm_term::Term::int(2)]);
    let target_row = dreamvm_term::Term::tuple(vec![target.clone(), dreamvm_term::Term::int(3)]);
    let proper = (0..100_000).fold(
        dreamvm_term::Term::cons(target_row, dreamvm_term::Term::int(9)),
        |tail, _| dreamvm_term::Term::cons(ordinary.clone(), tail),
    );
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "keymember_tail",
            &[target.clone(), proper],
        )
        .expect("late keymember match must return before inspecting an improper suffix");
    assert!(bool_atom(&result));

    let improper = (0..100_000).fold(dreamvm_term::Term::int(9), |tail, _| {
        dreamvm_term::Term::cons(ordinary.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "keymember_catch", &[target, improper])
        .expect("late improper-tail exception re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// The direct continuation contract pins the shared OTP key-loop boundary;
/// this real-bytecode probe verifies installed `keysearch/3` state is resumed
/// by the scheduler and permits sibling progress before returning.
#[test]
fn yielding_keysearch_interleaves_and_completes() {
    let vm = build_vm();
    let missing = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"missing_keysearch").expect("valid atom"),
    );
    let present = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"present_keysearch").expect("valid atom"),
    );
    let row = dreamvm_term::Term::tuple(vec![present, dreamvm_term::Term::int(1)]);
    let list = (0..100_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(row.clone(), tail)
    });
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "keysearch_interleave",
            &[missing, list],
        )
        .expect("large keysearch/3 miss completes");
    let values = tuple(&result);
    assert!(!bool_atom(&values[0]));
    assert!(
        int(&values[1]) > 0,
        "the installed keysearch continuation must permit sibling progress"
    );
}

#[test]
fn yielding_keysearch_preserves_wrapped_first_match_and_late_badarg() {
    let vm = build_vm();
    let target = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"keysearch_target").expect("valid atom"),
    );
    let ordinary =
        dreamvm_term::Term::tuple(vec![dreamvm_term::Term::int(1), dreamvm_term::Term::int(2)]);
    let target_row = dreamvm_term::Term::tuple(vec![target.clone(), dreamvm_term::Term::int(3)]);
    let proper = (0..100_000).fold(
        dreamvm_term::Term::cons(target_row, dreamvm_term::Term::int(9)),
        |tail, _| dreamvm_term::Term::cons(ordinary.clone(), tail),
    );
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "keysearch_tail",
            &[target.clone(), proper],
        )
        .expect("late keysearch match must return before inspecting an improper suffix");
    let wrapped = tuple(&result);
    match wrapped[0].view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "value"),
        other => panic!("expected value atom, got {other:?}"),
    }
    let matched = tuple(&wrapped[1]);
    assert_eq!(matched[0], target);

    let improper = (0..100_000).fold(dreamvm_term::Term::int(9), |tail, _| {
        dreamvm_term::Term::cons(ordinary.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "keysearch_catch", &[target, improper])
        .expect("late improper-tail exception re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// Once the direct continuation contract has established that a large miss
/// yields in-call, this real-bytecode probe verifies that the scheduler
/// re-enqueues the process, resumes the retained tail, and permits sibling
/// progress before the caller continues past the BIF.
///
/// The marker observation alone would not distinguish an in-call continuation
/// from post-return reduction debt; `member_continuation.rs` supplies that
/// necessary bound regression.
#[test]
fn yielding_lists_member_interleaves_and_completes() {
    let vm = build_vm();
    let element = dreamvm_term::Term::int(1);
    let list = (0..200_000).fold(dreamvm_term::Term::nil(), |tail, _| {
        dreamvm_term::Term::cons(element.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "member_interleave", &[list])
        .expect("large lists:member/2 miss completes");
    let values = tuple(&result);
    assert!(!bool_atom(&values[0]), "the absent member remains a miss");
    assert!(
        int(&values[1]) > 0,
        "the installed member continuation must permit sibling progress"
    );
}

#[test]
fn yielding_lists_member_preserves_tail_return_and_late_badarg() {
    let vm = build_vm();
    let target = dreamvm_term::Term::atom(
        erly_symbols::Atom::from_utf8(b"member_target").expect("valid atom"),
    );
    let ordinary = dreamvm_term::Term::int(1);
    let proper = (0..200_000).fold(
        dreamvm_term::Term::cons(target.clone(), dreamvm_term::Term::nil()),
        |tail, _| dreamvm_term::Term::cons(ordinary.clone(), tail),
    );
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "member_tail",
            &[target.clone(), proper],
        )
        .expect("late member hit completes through tail position");
    assert!(bool_atom(&result), "the late target is found");

    let improper = (0..200_000).fold(dreamvm_term::Term::int(9), |tail, _| {
        dreamvm_term::Term::cons(ordinary.clone(), tail)
    });
    let result = vm
        .run_scheduled("bif_reduction_cost", "member_catch", &[target, improper])
        .expect("late improper-tail exception re-enters catch");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

/// A single jiffy activation must yield while its result is still being built.
/// Charging the completed encode after it returns cannot make the sibling run
/// soon enough to place a marker in the mailbox before the stop handshake.
#[test]
fn jiffy_encode_slices_interleave_before_the_bif_returns() {
    let vm = build_vm();
    // Build the argument outside the scheduled process. If the fixture built
    // it itself, that work could exhaust a slot and let the sibling run before
    // encode starts, allowing post-return charging to pass this oracle.
    let item = dreamvm_term::Term::binary(b"x".to_vec());
    let mut document = dreamvm_term::Term::nil();
    for _ in 0..50_000 {
        document = dreamvm_term::Term::cons(item.clone(), document);
    }
    let result = vm
        .run_scheduled("bif_reduction_cost", "jiffy_encode_interleave", &[document])
        .unwrap_or_else(|e| panic!("bif_reduction_cost:jiffy_encode_interleave/1 failed: {e:?}"));
    let e = tuple(&result);
    assert_eq!(
        int(&e[0]),
        200_001,
        "the sliced encoder preserves its value"
    );
    assert!(
        int(&e[1]) > 0,
        "the sibling must run before one large jiffy:encode/2 returns; post-return \
         charging alone leaves this at zero"
    );
}

fn repeated_binary_list(count: usize, tail: dreamvm_term::Term) -> dreamvm_term::Term {
    let item = dreamvm_term::Term::binary(b"x".to_vec());
    (0..count).fold(tail, |tail, _| dreamvm_term::Term::cons(item.clone(), tail))
}

#[test]
fn yielding_jiffy_encode_preserves_top_level_tail_return() {
    let vm = build_vm();
    let document = repeated_binary_list(50_000, dreamvm_term::Term::nil());
    let result = vm
        .run_scheduled("bif_reduction_cost", "jiffy_encode_tail", &[document])
        .expect("top-level tail encode completes");
    match result.view() {
        ReprView::Binary(bytes) => assert_eq!(bytes.len(), 200_001),
        other => panic!("expected encoded binary, got {other:?}"),
    }
}

#[test]
fn late_yielding_jiffy_exception_reenters_try_catch() {
    let vm = build_vm();
    let invalid =
        dreamvm_term::Term::tuple(vec![dreamvm_term::Term::int(1), dreamvm_term::Term::int(2)]);
    let document = repeated_binary_list(
        50_000,
        dreamvm_term::Term::cons(invalid, dreamvm_term::Term::nil()),
    );
    let result = vm
        .run_scheduled("bif_reduction_cost", "jiffy_encode_catch", &[document])
        .expect("late encode exception is caught");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

#[test]
fn spawned_yielding_jiffy_bif_runs_to_its_late_exception() {
    let vm = build_vm();
    let invalid =
        dreamvm_term::Term::tuple(vec![dreamvm_term::Term::int(1), dreamvm_term::Term::int(2)]);
    let document = repeated_binary_list(
        50_000,
        dreamvm_term::Term::cons(invalid, dreamvm_term::Term::nil()),
    );
    let result = vm
        .run_scheduled(
            "bif_reduction_cost",
            "jiffy_encode_spawn_catch",
            &[document],
        )
        .expect("spawned yielding BIF reports its late exception");
    match result.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
        other => panic!("expected caught atom, got {other:?}"),
    }
}

fn repeated_json_numbers(count: usize, valid: bool) -> dreamvm_term::Term {
    let mut bytes = Vec::with_capacity(count * 2 + 8);
    bytes.push(b'[');
    for index in 0..count {
        if index != 0 {
            bytes.push(b',');
        }
        bytes.push(b'0');
    }
    if valid {
        bytes.push(b']');
    } else {
        bytes.extend_from_slice(b",tru]");
    }
    dreamvm_term::Term::binary(bytes)
}

#[test]
fn jiffy_decode_slices_interleave_before_the_bif_returns() {
    let vm = build_vm();
    let document = repeated_json_numbers(50_000, true);
    let result = vm
        .run_scheduled("bif_reduction_cost", "jiffy_decode_interleave", &[document])
        .expect("large decode completes");
    let values = tuple(&result);
    assert_eq!(
        int(&values[0]),
        50_000,
        "the sliced decoder preserves its value"
    );
    assert!(
        int(&values[1]) > 0,
        "the sibling must run before one large jiffy:decode/2 returns"
    );
}

#[test]
fn yielding_jiffy_decode_preserves_tail_catch_and_spawn_control_flow() {
    let vm = build_vm();
    let valid = repeated_json_numbers(50_000, true);
    let result = vm
        .run_scheduled("bif_reduction_cost", "jiffy_decode_tail", &[valid])
        .expect("top-level tail decode completes");
    match result.view() {
        ReprView::Cons(_, _) => {}
        other => panic!("expected decoded list, got {other:?}"),
    }

    let invalid = repeated_json_numbers(50_000, false);
    for function in ["jiffy_decode_catch", "jiffy_decode_spawn_catch"] {
        let result = vm
            .run_scheduled(
                "bif_reduction_cost",
                function,
                std::slice::from_ref(&invalid),
            )
            .unwrap_or_else(|error| panic!("{function}/1 failed: {error:?}"));
        match result.view() {
            ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "caught"),
            other => panic!("expected caught atom from {function}, got {other:?}"),
        }
    }
}

/// The same slope contract for classically trapping BIFs: `lists:reverse/1`,
/// `lists:member/2`, `--`/2, `maps:from_list/1`,
/// `maps:keys/1`, and `maps:values/1`. OTP 29 charges these in proportion to
/// input size and may trap (`erl_bif_lists.c` and `erl_map.c`). The fixture
/// measures each size in a fresh process so one sample's heap growth cannot
/// distort the next sample. We require clear monotone growth rather than exact
/// counter equality; see `docs/design/scheduler/reduction-cost-model.md`.
#[test]
fn reductions_grow_with_input_size_for_trapping_bifs() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "slope_trapping"));
    // {RevS,RevL, MemS,MemL, SubS,SubL, FromS,FromL, KeysS,KeysL, ValsS,ValsL}
    let pairs = [
        ("lists:reverse/1", int(&e[0]), int(&e[1])),
        ("lists:member/2", int(&e[2]), int(&e[3])),
        ("--/2", int(&e[4]), int(&e[5])),
        ("maps:from_list/1", int(&e[6]), int(&e[7])),
        ("maps:keys/1", int(&e[8]), int(&e[9])),
        ("maps:values/1", int(&e[10]), int(&e[11])),
    ];
    const MARGIN_NUM: i64 = 3; // require large >= small * 1.5
    const MARGIN_DEN: i64 = 2;
    for (name, small, large) in pairs {
        assert!(
            small > 0 && large > 0,
            "{name}: both deltas must be positive (small={small}, large={large}); \
             a zero delta means reductions are not being charged at all"
        );
        assert!(
            large * MARGIN_DEN > small * MARGIN_NUM,
            "{name}: reduction delta must GROW with input size -- 10x input \
             must charge >= 1.5x reductions (small={small}, large={large}, \
             ratio={:.2}). A ratio near 1.0 means the cost is still flat, not \
             size-proportional.",
            large as f64 / small as f64
        );
    }
}

/// The whole-term-WALK BIFs whose cost is proportional to the DEEP node count,
/// not a top-level length (K3 Gap B residual): `phash2/1` and
/// `binary_to_term/1`. The `len(argN)` cost DSL could not size these -- it
/// measures only the outermost shape, charging flat (1) for a deeply-nested
/// term -- so they are charged post-hoc from the work the BIF body already
/// does (its hash / decode walk), with no second pre-dispatch walk.
///
/// Two contracts, asserted by SHAPE (reduction-cost-model 3.2):
///
///   1. SLOPE -- `phash2`/`binary_to_term` over a DEEPLY-NESTED term 10x larger
///      charge materially more reductions (proportional to node count). With
///      the pre-fix flat cost the deltas were ~equal (ratio ~1.0). The
///      DEEP-term input is the load-bearing part: its top-level length is a
///      constant 2 (a 2-tuple), so a `len(argN)` charge would NOT grow -- only
///      a deep-walk-derived charge does.
///
///   2. FLAT-GUARD -- `term_to_binary/1` stays FLAT even on a 10x-larger deep
///      term, matching OTP 29.0.5 (measured: small=34, large=34, ratio 1.0).
///      OTP charges `term_to_binary` ~1 reduction regardless of term size;
///      charging it proportionally would DIVERGE from C BEAM (BEAM-compat is
///      non-negotiable). This guard fails if a future change wrongly makes
///      `term_to_binary` size-proportional.
///
/// OTP 29.0.5 reference (same fixture, NOT asserted equal):
///   phash2:         small ~1444  large ~14105 (ratio ~9.8)
///   binary_to_term: small ~6551  large ~14608 (ratio ~2.2)
///   term_to_binary: small ~34    large ~34    (ratio ~1.0  -- FLAT)
#[test]
fn reductions_grow_with_deep_term_size_for_walk_bifs() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "slope_deep"));
    // {HashS,HashL, B2tS,B2tL, T2bS,T2bL}
    let proportional = [
        ("phash2/1", int(&e[0]), int(&e[1])),
        ("binary_to_term/1", int(&e[2]), int(&e[3])),
    ];
    const MARGIN_NUM: i64 = 3; // require large >= small * 1.5
    const MARGIN_DEN: i64 = 2;
    for (name, small, large) in proportional {
        assert!(
            small > 0 && large > 0,
            "{name}: both deltas must be positive (small={small}, large={large}); \
             a zero delta means reductions are not being charged at all"
        );
        assert!(
            large * MARGIN_DEN > small * MARGIN_NUM,
            "{name}: reduction delta must GROW with DEEP term size -- a 10x-larger \
             nested term must charge >= 1.5x reductions (small={small}, \
             large={large}, ratio={:.2}). A ratio near 1.0 means the cost is \
             still FLAT: the top-level `len(argN)` DSL cannot size a deep term, \
             so the post-hoc node-count charge is what makes this grow.",
            large as f64 / small as f64
        );
    }

    // FLAT-GUARD: term_to_binary must stay flat (OTP charges ~1 reduction
    // regardless of size). The deltas across a 10x-larger deep term must stay
    // within a tight band of each other -- a clear growth would mean DREAM has
    // wrongly made term_to_binary size-proportional, diverging from C BEAM.
    let (t2b_small, t2b_large) = (int(&e[4]), int(&e[5]));
    assert!(
        t2b_large < t2b_small * 3 / 2 + 4,
        "term_to_binary/1 must stay FLAT across a 10x-larger deep term to match \
         OTP 29.0.5 (small={t2b_small}, large={t2b_large}, ratio={:.2}). A \
         materially larger LARGE delta means it was wrongly made \
         size-proportional -- OTP charges ~1 reduction regardless of term size, \
         so a proportional charge here DIVERGES from C BEAM.",
        t2b_large as f64 / t2b_small.max(1) as f64
    );
}
