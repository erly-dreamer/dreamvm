//! `binary:` module BIFs.
//!
//! OTP's `binary.beam` exposes a set of NIF-backed primitives for binary
//! manipulation: `split`, `match`, `replace`, `copy`, `bin_to_list`, etc.
//! DREAM cannot autoload most of these (NIF stubs raise undef when their
//! Erlang body runs); native BIFs are required.
//!
//! ## Compiled patterns (`cp()`)
//!
//! OTP represents compiled patterns as `{Tag, MagicRef}` where `Tag` is
//! `bm` (Boyer-Moore, single-pattern) or `ac` (Aho-Corasick, multi-pattern):
//! a single binary uses BM; a list with more than one element uses AC.
//!
//! DREAM uses the `aho-corasick` crate for both arms (the AC automaton
//! degenerates correctly to a single-pattern scan and the code is simpler).
//! The compiled AC state is carried as the opaque program of a MAGIC
//! reference (so `is_reference/1` is true for it, matching OTP), and the outer
//! tuple keeps the OTP shape: `{bm, Ref}` for single-pattern, `{ac, Ref}` for
//! multi.
//!
//! Callers that send a raw binary or list of binaries (no pre-compilation) are
//! handled inline by building a throw-away automaton on each call, the same
//! cost as the naive scan but with correct multi-pattern semantics.

use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use aho_corasick::Anchored;
use aho_corasick::{MatchKind, automaton::Automaton, nfa::noncontiguous::NFA};
use num_bigint::{BigInt as NumBigInt, Sign};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_traits::EnvOps;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeCall, TermIntegerSignMagnitude, TermRef, TermRefListItem,
    TermRefListVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::extra_reductions::charge_extra_reductions;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_error::{YieldingBifContinuation, YieldingBifStep};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::MagicPayload;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprOwned, ReprView, Term};

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_longest_common_tests {
    use core::num::NonZeroU64;

    use super::{COMMON_REDUCTIONS_PER_SLICE, CommonDirection, LongestCommonContinuation};
    use dreamvm_error::{
        YieldingBifContinuation, YieldingBifStep, YieldingBinaryWindowPairVisitor,
        YieldingBuildTarget, YieldingEquality, YieldingListCell, YieldingMapSnapshotId,
        YieldingMapSnapshotStep, YieldingResumeContext, YieldingResumeDestination,
        YieldingResumeFailure, YieldingResumeTerminal, YieldingRootId,
    };

    fn root(slot: usize) -> YieldingRootId {
        YieldingRootId::from_resident_parts(NonZeroU64::MIN, slot, NonZeroU64::MIN)
    }

    struct Destination {
        binaries: Vec<Vec<u8>>,
        visits: usize,
        returned: bool,
        available: bool,
    }

    impl YieldingResumeDestination for Destination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            unreachable!()
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            unreachable!()
        }

        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("selected longest-common must use the paired visitor")
        }

        fn visit_binary_window_pair(
            &mut self,
            left: YieldingRootId,
            left_start: usize,
            right: YieldingRootId,
            right_start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowPairVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            if !self.available {
                return Ok(false);
            }
            let (_, left_index, _) = left.resident_parts();
            let (_, right_index, _) = right.resident_parts();
            let left_end = left_start
                .checked_add(len)
                .ok_or(YieldingResumeFailure::Projection)?;
            let right_end = right_start
                .checked_add(len)
                .ok_or(YieldingResumeFailure::Projection)?;
            let Some(left) = self
                .binaries
                .get(left_index)
                .and_then(|bytes| bytes.get(left_start..left_end))
            else {
                return Ok(false);
            };
            let Some(right) = self
                .binaries
                .get(right_index)
                .and_then(|bytes| bytes.get(right_start..right_end))
            else {
                return Ok(false);
            };
            self.visits += 1;
            visitor.visit(left, right);
            Ok(true)
        }

        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(roots.is_empty());
            assert_eq!(target, YieldingBuildTarget::Return);
            assert!(!self.returned);
            self.returned = true;
            Ok(())
        }

        fn install_return_root(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    fn continuation(direction: CommonDirection, lengths: &[usize]) -> LongestCommonContinuation {
        LongestCommonContinuation {
            direction,
            list: root(lengths.len()),
            binaries: lengths
                .iter()
                .enumerate()
                .map(|(index, length)| (root(index), *length))
                .collect(),
            min_len: lengths.iter().copied().min().unwrap(),
            setup_complete: true,
            position: 0,
            binary_index: 1,
        }
    }

    #[test]
    fn paired_prefix_preserves_mismatch_charging_and_same_root() {
        let mut first = vec![b'x'; 64];
        let mut second = first.clone();
        second[63] = b'y';
        let mut destination = Destination {
            binaries: vec![first.clone(), second],
            visits: 0,
            returned: false,
            available: true,
        };
        let mut continuation = continuation(CommonDirection::Prefix, &[64, 64]);
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 50 }
        ));
        assert_eq!(continuation.position, 63);
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);

        destination.binaries = vec![std::mem::take(&mut first)];
        destination.returned = false;
        destination.visits = 0;
        let mut continuation = LongestCommonContinuation {
            direction: CommonDirection::Prefix,
            list: root(1),
            binaries: vec![(root(0), 64), (root(0), 64)],
            min_len: 64,
            setup_complete: true,
            position: 0,
            binary_index: 1,
        };
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 51 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.position, 64);
        assert_eq!(destination.visits, 1);
    }

    #[test]
    fn paired_suffix_and_mixed_inline_leased_shapes_keep_direction() {
        let first = [vec![b'a'], vec![b'x'; 64]].concat();
        let second = [vec![b'b'], vec![b'x'; 64]].concat();
        let mut destination = Destination {
            binaries: vec![first, second],
            visits: 0,
            returned: false,
            available: true,
        };
        let mut continuation = continuation(CommonDirection::Suffix, &[65, 65]);
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 51 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.position, 64);

        destination.binaries = vec![vec![b'x'; 64], vec![b'x'; 65]];
        destination.returned = false;
        destination.visits = 0;
        let mut continuation = continuation(CommonDirection::Prefix, &[64, 65]);
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 51 }
        ));
        assert_eq!(continuation.position, 64);
    }

    #[test]
    fn paired_windows_keep_the_otp_budget_and_reject_without_advancing() {
        let bytes = vec![b'x'; 5_057];
        let mut destination = Destination {
            binaries: vec![bytes.clone(), bytes],
            visits: 0,
            returned: false,
            available: true,
        };
        let mut continuation = continuation(CommonDirection::Prefix, &[5_057, 5_057]);
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { reductions }
                if reductions == COMMON_REDUCTIONS_PER_SLICE as u32
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(continuation.position, 5_056);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 0 }
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Returned);
        assert_eq!(continuation.position, 5_057);

        let mut destination = Destination {
            binaries: vec![vec![b'x'; 64], vec![b'x'; 64]],
            visits: 0,
            returned: false,
            available: false,
        };
        let mut continuation = continuation(CommonDirection::Prefix, &[64, 64]);
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context),
            Err(YieldingResumeFailure::Projection)
        ));
        assert_eq!(continuation.position, 0);
        assert_eq!(continuation.binary_index, 1);
        assert_eq!(destination.visits, 0);
    }
}

// ---------------------------------------------------------------------------
// CompiledPattern resource
// ---------------------------------------------------------------------------

/// An Aho-Corasick automaton compiled from one or more byte patterns.
///
/// Carried as the opaque program of the MAGIC reference inside the `{bm, Ref}` /
/// `{ac, Ref}` tuple that `binary:compile_pattern/1` returns (matching OTP,
/// where `element(2, cp())` is a magic ref -- `is_reference/1`-true).  Both the
/// single- and multi-pattern arms use the same type; the AC automaton handles
/// 1-pattern input correctly.
///
/// The OTP magic binary (a `Binary *` wrapping a `BMData` or `ACTrie`) is never
/// serialisable; the [`MagicPayload`] is likewise opaque to ETF.
///
/// OTP reference: `erts/emulator/beam/erl_bif_binary.c` `create_bmdata`
/// (~line 879) and `create_acdata` (~line 700).
#[derive(Clone)]
struct CompiledPattern {
    /// Compiled automaton.  `MatchKind::LeftmostLongest` matches OTP's
    /// `binary:match`/`matches` tie-break: at a given start position the
    /// LONGEST pattern wins, independent of declaration order (POSIX leftmost-
    /// longest). `LeftmostFirst` instead prefers the earliest-declared pattern,
    /// which diverges from OTP -- e.g. `matches(<<"xaby">>, [<<"a">>, <<"ab">>])`
    /// is `[{1,2}]` in OTP (longest), not `[{1,1}]`.
    ///
    /// OTP docs (`binary:matches/2`): on overlapping matches "the first and
    /// longest" match is returned. Both the C Boyer-Moore and Aho-Corasick
    /// backends report the longest match starting at the leftmost position.
    automaton: Arc<NFA>,
    /// The tag `compile_pattern/1` paired this automaton with: `"bm"` for one
    /// pattern, `"ac"` for two or more.
    ///
    /// DREAM runs both through the same Aho-Corasick engine, so the tag has no
    /// effect on matching -- but it is still part of the VALUE, and OTP checks
    /// it. `erl_bif_binary.c`'s `get_binary_match_data` rejects the pair when
    /// the tag disagrees with the magic binary's destructor (`cleanup_my_data_bm`
    /// vs `cleanup_my_data_ac`), so `binary:match(Subject, {bm, AcRef})` is
    /// `badarg` on C BEAM even though the referenced automaton is perfectly
    /// usable. Recording which tag was minted is what lets `parse_pattern` make
    /// the same call.
    tag: &'static str,
}

impl CompiledPattern {
    /// Build from one or more non-empty byte patterns.
    ///
    /// Returns `None` only when the AC builder itself errors (pathological
    /// input; callers have already validated non-emptiness).
    ///
    /// `tag` is the `bm`/`ac` label the resulting `cp()` will wear, derived by
    /// the caller from the pattern count exactly as OTP's
    /// `do_binary_match_compile` does (`words == 1` -> `am_bm`).
    fn build(patterns: &[&[u8]], tag: &'static str) -> Option<Arc<Self>> {
        let mut builder = NFA::builder();
        builder.match_kind(MatchKind::LeftmostLongest);
        let automaton = Arc::new(builder.build(patterns).ok()?);
        Some(Arc::new(Self { automaton, tag }))
    }

    /// Find matches in `haystack`, returning `(start, length)` pairs.
    ///
    /// When `global` is `false`, stops after the first match.
    fn find_matches(&self, haystack: &[u8], global: bool) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let matches = self
            .automaton
            .try_find_iter(haystack)
            .expect("the unanchored NFA accepts borrowed binary windows");
        for m in matches {
            let len = m.len();
            out.push((m.start(), len));
            if !global {
                break;
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// PatternArg -- parsed pattern argument
// ---------------------------------------------------------------------------

/// A parsed pattern argument: either raw byte vecs or an `Arc` to a pre-compiled
/// `CompiledPattern` recovered from a magic ref's payload.
///
/// The `Arc` clone (a refcount bump) keeps the compiled automaton alive for the
/// duration of the BIF call, independent of the magic-ref term it came from.
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum PatternArg {
    Raw(Vec<Vec<u8>>),
    Compiled(Arc<CompiledPattern>),
}

/// Parse a `pattern` BIF argument into a `PatternArg`.
///
/// Accepts:
/// - A single `binary()`.
/// - A proper list of `binary()` elements.
/// - A `{bm, Ref}` or `{ac, Ref}` compiled-pattern tuple whose second element is
///   a magic ref carrying a [`CompiledPattern`].
///
/// Returns `None` on any shape mismatch (callers raise `badarg`).
///
/// OTP source: `erl_bif_binary.c` inline unwrap at ~line 1253.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_pattern(pattern: &Term) -> Option<PatternArg> {
    match pattern.view() {
        ReprView::Binary(b) => Some(PatternArg::Raw(vec![b.to_vec()])),
        ReprView::Nil => Some(PatternArg::Raw(Vec::new())),
        ReprView::Cons(_, _) => Some(PatternArg::Raw(extract_raw_pattern_list(pattern)?)),
        ReprView::Tuple(items) if items.len() == 2 => {
            let tag = match items[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                _ => return None,
            };
            if tag != "bm" && tag != "ac" {
                return None;
            }
            // The second element is a magic ref whose payload is the compiled
            // automaton (OTP: `is_reference(element(2, cp()))` is true).
            let cp = items[1]
                .magic_payload()?
                .downcast_arc::<CompiledPattern>()?;
            // The tag has to be the one this automaton was minted with. OTP
            // compares the tag against the magic binary's destructor, so
            // `{bm, AcRef}` and `{ac, BmRef}` are `badarg` there even though
            // each half is individually valid; accepting them was a divergence
            // DREAM could afford only because both tags share one engine here.
            if tag != cp.tag {
                return None;
            }
            Some(PatternArg::Compiled(cp))
        }
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn extract_raw_pattern_list(list: &Term) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut cur = list.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Some(out),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Binary(b) => out.push(b.to_vec()),
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Raise `badarg` when a `PatternArg::Raw` list is empty or contains an empty
/// binary.  Pre-compiled patterns already validated at compile_pattern time.
///
/// OTP: `do_binary_match_compile` returns -1 when `characters == 0`.
/// `erl_bif_binary.c` ~line 1049.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn validate_non_empty(arg: &PatternArg) -> Result<(), Exception> {
    if let PatternArg::Raw(pats) = arg {
        if pats.is_empty() {
            return Err(Exception::badarg_no_interner());
        }
        for p in pats {
            if p.is_empty() {
                return Err(Exception::badarg_no_interner());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Core search dispatch
// ---------------------------------------------------------------------------

/// Find matches, dispatching to the pre-compiled automaton or building a
/// throw-away AC for raw patterns.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn find_matches(haystack: &[u8], arg: &PatternArg, global: bool) -> Vec<(usize, usize)> {
    match arg {
        PatternArg::Raw(pats) => {
            if pats.is_empty() {
                return Vec::new();
            }
            let slices: Vec<&[u8]> = pats.iter().map(|p| p.as_slice()).collect();
            // A throw-away automaton is never handed back to Erlang, so its tag
            // is unobservable; label it the way `compile_pattern/1` would.
            let tag = if slices.len() == 1 { "bm" } else { "ac" };
            match CompiledPattern::build(&slices, tag) {
                Some(cp) => cp.find_matches(haystack, global),
                None => Vec::new(),
            }
        }
        PatternArg::Compiled(cp) => cp.find_matches(haystack, global),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_list(parts: Vec<Term>) -> Term {
    parts
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

// ---------------------------------------------------------------------------
// binary:compile_pattern/1
// ---------------------------------------------------------------------------
//
// OTP `do_binary_match_compile` (erl_bif_binary.c ~1004):
//   - Single binary (non-empty)       -> `{bm, MagicRef}`.
//   - List of 1 non-empty binary      -> `{bm, MagicRef}` (same BM path).
//   - List of N>=2 non-empty binaries -> `{ac, MagicRef}`.
//   - Empty binary / empty list / list with empty-binary element -> badarg.
//
// DREAM unifies BM and AC onto a single `CompiledPattern` (Aho-Corasick).
// The outer tag (`bm` vs `ac`) preserves OTP-observable shape identity.

/// `binary:compile_pattern(Pattern) -> cp()`.
///
/// Returns `{bm, Ref}` for a single binary (or single-element list) or
/// `{ac, Ref}` for a multi-element list, matching OTP's `cp()` shape -- where
/// the second element is a MAGIC reference (`is_reference/1`-true) carrying the
/// compiled automaton.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_compile_pattern_1` (~line 1103) + `do_binary_match_compile`
/// (~line 1004).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "binary",
    name = "compile_pattern",
    arity = 1,
    cost = 1,
    wants_env = true
)]
pub fn bif_binary_compile_pattern_1(
    env: &mut dyn EnvOps,
    pattern: Term,
) -> Result<Term, Exception> {
    let (tag, raw_pats) = normalise_compile_pattern_arg(&pattern)?;
    let slices: Vec<&[u8]> = raw_pats.iter().map(|p| p.as_slice()).collect();
    let cp = CompiledPattern::build(&slices, tag).ok_or_else(Exception::badarg_no_interner)?;
    Ok(Term::tuple(vec![
        atom_named(tag),
        crate::magic_ref::mint_magic_ref(env, MagicPayload::new(cp)),
    ]))
}

/// Compile an OTP-shaped pattern under the current VM's magic-reference
/// identity and install the tagged pair in one resident return transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "compile_pattern", arity = 1, cost = 1)]
pub fn bif_binary_compile_pattern_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let compiled = args
        .with_term_ref(0, |pattern| {
            // A compiled pair is valid input to match/matches, but OTP's
            // compile_pattern accepts only a raw bitstring or list.
            if pattern
                .tuple_arity()
                .map_err(crate::arith::selected_projection_exception)?
                .is_some()
            {
                return Err(ExceptionSpec::Badarg);
            }
            selected_match_pattern(pattern)
        })
        .map_err(crate::arith::selected_access_exception)
        .and_then(core::convert::identity);
    let compiled = match compiled {
        Ok(compiled) => compiled,
        Err(error) => {
            return call
                .raise(error)
                .expect("rejected compile pattern leaves the terminal available");
        }
    };
    let tag = compiled.tag;
    let identity = crate::vm_registries::with_current_or_fallback(|vm| vm.mint_magic_ref());
    match call.return_built(args, &[], move |builder| {
        let tag = builder.atom(erly_symbols::Atom::known(tag))?;
        let reference = builder.magic_reference(identity, MagicPayload::new(compiled))?;
        let pair = builder.tuple(&[tag, reference])?;
        builder.select(pair)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected compile pattern return leaves the terminal available"),
    }
}

/// Decompose the compile_pattern argument into a tag and raw byte patterns.
///
/// Single binary -> `("bm", [bytes])`.
/// List of 1     -> `("bm", [bytes])`.
/// List of N>=2  -> `("ac", [bytes, ...])`.
/// Any empty or malformed input -> `Err(badarg)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn normalise_compile_pattern_arg(
    pattern: &Term,
) -> Result<(&'static str, Vec<Vec<u8>>), Exception> {
    match pattern.view() {
        ReprView::Binary(b) => {
            if b.is_empty() {
                return Err(Exception::badarg_no_interner());
            }
            Ok(("bm", vec![b.to_vec()]))
        }
        ReprView::Cons(_, _) => {
            let pats =
                extract_raw_pattern_list(pattern).ok_or_else(Exception::badarg_no_interner)?;
            if pats.is_empty() {
                return Err(Exception::badarg_no_interner());
            }
            for p in &pats {
                if p.is_empty() {
                    return Err(Exception::badarg_no_interner());
                }
            }
            let tag = if pats.len() == 1 { "bm" } else { "ac" };
            Ok((tag, pats))
        }
        // Nil [] and everything else are badarg.
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// binary:split/{2,3}
// ---------------------------------------------------------------------------

/// `binary:split(Subject, Pattern) -> Parts`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 2, cost = 1)]
pub fn bif_binary_split_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &Term::nil())
}

/// `binary:split(Subject, Pattern, Options) -> Parts`.
///
/// Options: `global`, `trim`, `trim_all`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 3, cost = 1)]
pub fn bif_binary_split_3(subject: Term, pattern: Term, options: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &options)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn split_inner(subject: &Term, pattern: &Term, options: &Term) -> Result<Term, Exception> {
    let bytes = match subject.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;
    let (global, trim, trim_all, scope) = parse_split_opts(options)?;

    // `{scope, {Pos, Len}}` restricts where split points are searched; the
    // surrounding bytes still appear in the output parts (matches are offset
    // back into the full subject, which is then split).
    let (lo, hi) = match scope {
        Some((pos, len)) => resolve_scope(pos, len, bytes.len())?,
        None => (0, bytes.len()),
    };
    let ms: Vec<(usize, usize)> = find_matches(&bytes[lo..hi], &arg, global)
        .into_iter()
        .map(|(s, l)| (s + lo, l))
        .collect();
    let mut parts: Vec<Term> = Vec::new();
    let mut last = 0usize;
    for (s, l) in &ms {
        parts.push(Term::binary(bytes[last..*s].to_vec()));
        last = s + l;
    }
    parts.push(Term::binary(bytes[last..].to_vec()));

    if trim_all {
        parts.retain(|p| !matches!(p.view(), ReprView::Binary(b) if b.is_empty()));
    } else if trim {
        while let Some(last_part) = parts.last() {
            if matches!(last_part.view(), ReprView::Binary(b) if b.is_empty()) {
                parts.pop();
            } else {
                break;
            }
        }
    }

    Ok(build_list(parts))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[allow(clippy::type_complexity)]
fn parse_split_opts(options: &Term) -> Result<(bool, bool, bool, Option<(i64, i64)>), Exception> {
    let mut global = false;
    let mut trim = false;
    let mut trim_all = false;
    let mut scope: Option<(i64, i64)> = None;
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Ok((global, trim, trim_all, scope)),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "global" => global = true,
                        "trim" => trim = true,
                        "trim_all" => trim_all = true,
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    ReprView::Tuple(elems)
                        if elems.len() == 2
                            && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "scope") =>
                    {
                        let ReprView::Tuple(sc) = elems[1].view() else {
                            return Err(Exception::badarg_no_interner());
                        };
                        if sc.len() != 2 {
                            return Err(Exception::badarg_no_interner());
                        }
                        let (ReprView::Int(pos), ReprView::Int(len)) = (sc[0].view(), sc[1].view())
                        else {
                            return Err(Exception::badarg_no_interner());
                        };
                        scope = Some((pos, len));
                    }
                    // Any other tuple, and any non-atom non-tuple element,
                    // falls through `get_opts_replace`'s clauses to its
                    // `throw(badopt)` catch-all.
                    ReprView::Tuple(_) => return Err(badopt()),
                    _ => return Err(badopt()),
                }
                cur = tail;
            }
            // An improper list: also no matching clause.
            _ => return Err(badopt()),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSplitOptions {
    lo: usize,
    hi: usize,
    global: bool,
    trim: bool,
    trim_all: bool,
}

/// OTP checks each scope when it appears, before inspecting later options or
/// compiling the pattern. An improper tail after a nonempty option spine is
/// accepted by `parse_split_opts_list` in erl_bif_binary.c.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_split_options(
    options: TermRef<'_>,
    size: usize,
) -> Result<SelectedSplitOptions, ExceptionSpec> {
    let mut parsed = SelectedSplitOptions {
        lo: 0,
        hi: size,
        global: false,
        trim: false,
        trim_all: false,
    };
    if options.is_nil() {
        return Ok(parsed);
    }
    let mut failure = None;
    let visit = options
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(option) => {
                let result = (|| {
                    let atom = option
                        .as_atom()
                        .map_err(crate::arith::selected_projection_exception)?;
                    match atom.as_ref().map(|atom| atom.as_str()) {
                        Some("global") => parsed.global = true,
                        Some("trim") => parsed.trim = true,
                        Some("trim_all") => parsed.trim_all = true,
                        Some(_) => return Err(ExceptionSpec::Badarg),
                        None => {
                            let (start, length) = selected_match_scope_item(option)?;
                            let start =
                                usize::try_from(start).map_err(|_| ExceptionSpec::Badarg)?;
                            let (lo, hi) = if length < 0 {
                                let count = usize::try_from(length.unsigned_abs())
                                    .map_err(|_| ExceptionSpec::Badarg)?;
                                (
                                    start.checked_sub(count).ok_or(ExceptionSpec::Badarg)?,
                                    start,
                                )
                            } else {
                                let count =
                                    usize::try_from(length).map_err(|_| ExceptionSpec::Badarg)?;
                                (
                                    start,
                                    start.checked_add(count).ok_or(ExceptionSpec::Badarg)?,
                                )
                            };
                            if hi > size {
                                return Err(ExceptionSpec::Badarg);
                            }
                            parsed.lo = lo;
                            parsed.hi = hi;
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    failure = Some(error);
                    false
                } else {
                    true
                }
            }
            TermRefListItem::ImproperTail(_) => true,
        })
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(error) = failure {
        return Err(error);
    }
    match visit {
        TermRefListVisit::Proper { .. } => Ok(parsed),
        TermRefListVisit::Improper { elements } if elements > 0 => Ok(parsed),
        _ => Err(ExceptionSpec::Badarg),
    }
}

/// A split owns only scalar match offsets while the subject and result list
/// stay in the process's complete root inventory.
#[cfg(feature = "term-heap-kernel-migration")]
struct SplitSeed {
    size: usize,
    options: SelectedSplitOptions,
    compiled: Arc<CompiledPattern>,
    scanner: Box<dyn FnMut(&[u8], usize, bool) -> MatchWindow>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SplitSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [subject, result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let SplitSeed {
            size,
            options,
            compiled,
            scanner,
        } = *self;
        Ok(Box::new(SplitContinuation {
            subject: *subject,
            result: *result,
            size,
            cursor: options.lo,
            options,
            compiled,
            scanner,
            found: Vec::new(),
            building: false,
            remaining: 0,
            end: size,
            trim_trailing: false,
            prefix_done: false,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SplitContinuation {
    subject: YieldingRootId,
    result: YieldingRootId,
    size: usize,
    cursor: usize,
    options: SelectedSplitOptions,
    compiled: Arc<CompiledPattern>,
    scanner: Box<dyn FnMut(&[u8], usize, bool) -> MatchWindow>,
    found: Vec<(usize, usize)>,
    building: bool,
    remaining: usize,
    end: usize,
    trim_trailing: bool,
    prefix_done: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SplitContinuation {
    fn finish_search(&mut self) {
        self.building = true;
        self.remaining = self.found.len();
        self.trim_trailing = self.options.trim && !self.options.trim_all;
    }

    fn prepend_part(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        start: usize,
        len: usize,
    ) -> Result<(), YieldingResumeFailure> {
        if len == 0 && (self.options.trim_all || self.trim_trailing) {
            return Ok(());
        }
        context.prepend_binary_part(
            self.subject,
            self.result,
            u64::try_from(start).map_err(|_| YieldingResumeFailure::Projection)?,
            u64::try_from(len).map_err(|_| YieldingResumeFailure::Projection)?,
        )?;
        self.trim_trailing = false;
        Ok(())
    }

    fn build_slice(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // Each installed part joins the complete resident root inventory.
        // Keep the count small until a purpose-bound batch owner is needed.
        const PARTS_PER_BUILD_SLICE: usize = 64;
        if self.found.is_empty() {
            if !self.prefix_done {
                if self.size != 0 || !(self.options.trim || self.options.trim_all) {
                    context.replace_root(self.result, &[self.subject], |builder, roots| {
                        let subject = builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let nil = builder.nil()?;
                        let list = builder.cons(subject, nil)?;
                        builder.select_result(list)
                    })?;
                }
                self.prefix_done = true;
            }
            context.return_root(self.result)?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }

        let mut processed = 0_usize;
        while self.remaining > 0 && processed < PARTS_PER_BUILD_SLICE {
            let (position, length) = self.found[self.remaining - 1];
            let start = position + length;
            self.prepend_part(context, start, self.end - start)?;
            self.end = position;
            self.remaining -= 1;
            processed += 1;
        }
        if self.remaining == 0 && !self.prefix_done && processed < PARTS_PER_BUILD_SLICE {
            self.prepend_part(context, 0, self.end)?;
            self.prefix_done = true;
            processed += 1;
        }
        let reductions = u32::try_from(processed).expect("bounded split build slice");
        if self.prefix_done {
            context.return_root(self.result)?;
            Ok(YieldingBifStep::Complete { reductions })
        } else {
            Ok(YieldingBifStep::Yielded { reductions })
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SplitContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.building {
            return self.build_slice(context);
        }
        if self.cursor == self.options.hi {
            self.finish_search();
            return self.build_slice(context);
        }
        // Reserve before advancing the scanner. After it finds a match there
        // is no fallible step between consuming bytes and saving its offsets.
        self.found
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let count = (self.options.hi - self.cursor).min(MATCH_BYTES_PER_SLICE);
        let final_window = self.cursor + count == self.options.hi;
        let progress = context
            .with_binary_window(self.subject, self.cursor, count, |bytes| {
                (self.scanner)(bytes, self.cursor, final_window)
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        let consumed = match &progress {
            MatchWindow::Continue { consumed } | MatchWindow::Done { consumed, .. } => *consumed,
        };
        self.cursor += consumed;
        let reductions = consumed.div_ceil(MATCH_BYTES_PER_REDUCTION) as u32;
        match progress {
            MatchWindow::Continue { .. } => Ok(YieldingBifStep::Yielded { reductions }),
            MatchWindow::Done {
                found: Some((position, length)),
                ..
            } => {
                self.found.push((position, length));
                if !self.options.global {
                    self.finish_search();
                } else {
                    // The matcher may consume one lookahead byte when
                    // settling a longest candidate. Search it again after
                    // the nonoverlapping match.
                    self.cursor = position + length;
                    self.scanner = selected_match_scanner(Arc::clone(&self.compiled))
                        .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                    if self.cursor == self.options.hi {
                        self.finish_search();
                    }
                }
                Ok(YieldingBifStep::Yielded { reductions })
            }
            MatchWindow::Done { found: None, .. } => {
                self.finish_search();
                Ok(YieldingBifStep::Yielded { reductions })
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_split_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    with_options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let prepared = (|| {
        let bit_len = args
            .with_term_ref(0, |subject| subject.bitstring_bit_len())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        if bit_len % 8 != 0 {
            return Err(ExceptionSpec::Badarg);
        }
        let size = usize::try_from(bit_len / 8).map_err(|_| ExceptionSpec::SystemLimit)?;
        i64::try_from(size).map_err(|_| ExceptionSpec::SystemLimit)?;
        let options = if with_options {
            args.with_term_ref(2, |options| selected_split_options(options, size))
                .map_err(crate::arith::selected_access_exception)??
        } else {
            SelectedSplitOptions {
                lo: 0,
                hi: size,
                global: false,
                trim: false,
                trim_all: false,
            }
        };
        let compiled = args
            .with_term_ref(1, selected_match_pattern)
            .map_err(crate::arith::selected_access_exception)??;
        let scanner = selected_match_scanner(Arc::clone(&compiled))?;
        Ok::<_, ExceptionSpec>(SplitSeed {
            size,
            options,
            compiled,
            scanner,
        })
    })();
    match prepared {
        Ok(seed) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
        }
        Err(error) => call.raise(error).expect("split failure terminal available"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 2, cost = 1)]
pub fn bif_binary_split_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_split_body(call, args, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 3, cost = 1)]
pub fn bif_binary_split_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_split_body(call, args, true)
}

// ---------------------------------------------------------------------------
// binary:match/{2,3}
// ---------------------------------------------------------------------------

/// `binary:match(Subject, Pattern) -> {Start, Length} | nomatch`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 2, cost = 1)]
pub fn bif_binary_match_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    match_inner(&subject, &pattern, &Term::nil())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 3, cost = 1)]
pub fn bif_binary_match_3(subject: Term, pattern: Term, options: Term) -> Result<Term, Exception> {
    match_inner(&subject, &pattern, &options)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn match_inner(subject: &Term, pattern: &Term, options: &Term) -> Result<Term, Exception> {
    let bytes = match subject.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;
    let (lo, hi) = match parse_match_scope(options)? {
        Some((pos, len)) => resolve_scope(pos, len, bytes.len())?,
        None => (0, bytes.len()),
    };
    match find_matches(&bytes[lo..hi], &arg, false).first() {
        Some(&(s, l)) => Ok(Term::tuple(vec![
            Term::int((s + lo) as i64),
            Term::int(l as i64),
        ])),
        None => Ok(atom_named("nomatch")),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_match_scope_item(option: TermRef<'_>) -> Result<(u64, i64), ExceptionSpec> {
    if option
        .tuple_arity()
        .map_err(crate::arith::selected_projection_exception)?
        != Some(2)
    {
        return Err(ExceptionSpec::Badarg);
    }
    let named_scope = option
        .with_tuple_element(0, |name| {
            name.as_atom()
                .map(|atom| atom.is_some_and(|atom| atom.as_str() == "scope"))
        })
        .map_err(crate::arith::selected_projection_exception)?
        .ok_or(ExceptionSpec::Badarg)?
        .map_err(crate::arith::selected_projection_exception)?;
    if !named_scope {
        return Err(ExceptionSpec::Badarg);
    }
    option
        .with_tuple_element(1, |pair| {
            if pair.tuple_arity()? != Some(2) {
                return Ok(None);
            }
            let start = pair
                .with_tuple_element(0, |value| value.integer_sign_magnitude())?
                .ok_or(dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)??;
            let length = pair
                .with_tuple_element(1, |value| value.integer_sign_magnitude())?
                .ok_or(dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)??;
            Ok(Some((start, length)))
        })
        .map_err(crate::arith::selected_projection_exception)?
        .ok_or(ExceptionSpec::Badarg)?
        .map_err(crate::arith::selected_projection_exception)?
        .ok_or(ExceptionSpec::Badarg)
        .and_then(|(start, length)| {
            let TermIntegerSignMagnitude::Nonnegative(start) = start else {
                return Err(ExceptionSpec::Badarg);
            };
            let length = match length {
                TermIntegerSignMagnitude::Nonnegative(value) => {
                    i64::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
                }
                TermIntegerSignMagnitude::Negative(value) => {
                    -i64::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
                }
                _ => return Err(ExceptionSpec::Badarg),
            };
            Ok((start, length))
        })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_match_scope(
    options: TermRef<'_>,
    size: usize,
) -> Result<(usize, usize), ExceptionSpec> {
    if options.is_nil() {
        return Ok((0, size));
    }
    let mut scope = None;
    let mut failure = None;
    let visit = options
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(option) => match selected_match_scope_item(option) {
                Ok(value) => {
                    scope = Some(value);
                    true
                }
                Err(error) => {
                    failure = Some(error);
                    false
                }
            },
            // OTP parse_match_opts_list stops when the cons spine ends,
            // including an improper tail after at least one option.
            TermRefListItem::ImproperTail(_) => true,
        })
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(error) = failure {
        return Err(error);
    }
    match visit {
        TermRefListVisit::Proper { .. } => {}
        TermRefListVisit::Improper { elements } if elements > 0 => {}
        _ => return Err(ExceptionSpec::Badarg),
    }
    let Some((start, length)) = scope else {
        return Ok((0, size));
    };
    let start = usize::try_from(start).map_err(|_| ExceptionSpec::Badarg)?;
    let (lo, hi) = if length < 0 {
        let count = usize::try_from(length.unsigned_abs()).map_err(|_| ExceptionSpec::Badarg)?;
        (
            start.checked_sub(count).ok_or(ExceptionSpec::Badarg)?,
            start,
        )
    } else {
        let count = usize::try_from(length).map_err(|_| ExceptionSpec::Badarg)?;
        (
            start,
            start.checked_add(count).ok_or(ExceptionSpec::Badarg)?,
        )
    };
    if hi > size {
        return Err(ExceptionSpec::Badarg);
    }
    Ok((lo, hi))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_match_pattern(pattern: TermRef<'_>) -> Result<Arc<CompiledPattern>, ExceptionSpec> {
    if pattern
        .bitstring_bit_len()
        .map_err(crate::arith::selected_projection_exception)?
        .is_some()
    {
        return pattern
            .with_binary_bytes(|bytes| {
                if bytes.is_empty() {
                    return Err(ExceptionSpec::Badarg);
                }
                let compiled =
                    CompiledPattern::build(&[bytes], "bm").ok_or(ExceptionSpec::SystemLimit)?;
                Ok(compiled)
            })
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
    }
    if pattern
        .tuple_arity()
        .map_err(crate::arith::selected_projection_exception)?
        .is_some()
    {
        if pattern
            .tuple_arity()
            .map_err(crate::arith::selected_projection_exception)?
            != Some(2)
        {
            return Err(ExceptionSpec::Badarg);
        }
        let tag = pattern
            .with_tuple_element(0, |value| {
                let tag = value.as_atom()?;
                if tag.as_ref().is_some_and(|atom| atom.as_str() == "bm") {
                    Ok(Some("bm"))
                } else if tag.as_ref().is_some_and(|atom| atom.as_str() == "ac") {
                    Ok(Some("ac"))
                } else {
                    Ok(None)
                }
            })
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        return pattern
            .with_tuple_element(1, |value| {
                value.with_magic_ref(|magic| {
                    magic.with_downcast::<CompiledPattern, _>(|compiled| {
                        (compiled.tag == tag).then(|| Arc::new(compiled.clone()))
                    })
                })
            })
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?
            .map_err(crate::arith::selected_projection_exception)?
            .flatten()
            .ok_or(ExceptionSpec::Badarg);
    }
    let mut patterns = Vec::new();
    let mut failure = None;
    let visit = pattern
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(value) => {
                match value
                    .as_binary_bytes()
                    .map_err(crate::arith::selected_projection_exception)
                {
                    Ok(Some(bytes)) if !bytes.is_empty() => {
                        if patterns.try_reserve(1).is_err() {
                            failure = Some(ExceptionSpec::SystemLimit);
                            false
                        } else {
                            patterns.push(bytes);
                            true
                        }
                    }
                    Ok(_) => {
                        failure = Some(ExceptionSpec::Badarg);
                        false
                    }
                    Err(error) => {
                        failure = Some(error);
                        false
                    }
                }
            }
            TermRefListItem::ImproperTail(_) => {
                failure = Some(ExceptionSpec::Badarg);
                false
            }
        })
        .map_err(crate::arith::selected_projection_exception)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if !matches!(visit, TermRefListVisit::Proper { .. }) || patterns.is_empty() {
        return Err(ExceptionSpec::Badarg);
    }
    let tag = if patterns.len() == 1 { "bm" } else { "ac" };
    let slices: Vec<&[u8]> = patterns.iter().map(Vec::as_slice).collect();
    let compiled = CompiledPattern::build(&slices, tag).ok_or(ExceptionSpec::SystemLimit)?;
    Ok(compiled)
}

/// OTP's AC path charges one reduction for ten examined bytes. A resume
/// visits at most one exact resident window and keeps the NFA state across
/// windows, including the candidate that may still grow to a longer match.
#[cfg(feature = "term-heap-kernel-migration")]
const MATCH_BYTES_PER_REDUCTION: usize = 10;
#[cfg(feature = "term-heap-kernel-migration")]
const MATCH_REDUCTIONS_PER_SLICE: usize = 4_000;
#[cfg(feature = "term-heap-kernel-migration")]
const MATCH_BYTES_PER_SLICE: usize = MATCH_BYTES_PER_REDUCTION * MATCH_REDUCTIONS_PER_SLICE;

#[cfg(feature = "term-heap-kernel-migration")]
enum MatchWindow {
    Continue {
        consumed: usize,
    },
    Done {
        consumed: usize,
        found: Option<(usize, usize)>,
    },
}

/// The closure captures `StateID`, whose type is public through the
/// Automaton trait but not nameable from this crate. It owns only the compiled
/// NFA, state, and scalar offsets; the subject remains in the process root.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_match_scanner(
    compiled: Arc<CompiledPattern>,
) -> Result<Box<dyn FnMut(&[u8], usize, bool) -> MatchWindow>, ExceptionSpec> {
    let automaton = Arc::clone(&compiled.automaton);
    let mut state = automaton
        .start_state(Anchored::No)
        .map_err(|_| ExceptionSpec::RustPanic)?;
    let mut candidate = None;
    Ok(Box::new(move |bytes, offset, final_window| {
        for (index, byte) in bytes.iter().enumerate() {
            state = automaton.next_state(Anchored::No, state, *byte);
            if automaton.is_dead(state) {
                return MatchWindow::Done {
                    consumed: index + 1,
                    found: candidate,
                };
            }
            if automaton.is_match(state) {
                let pattern = automaton.match_pattern(state, 0);
                let length = automaton.pattern_len(pattern);
                let end = offset + index + 1;
                candidate = Some((end - length, length));
            }
        }
        if final_window {
            MatchWindow::Done {
                consumed: bytes.len(),
                found: candidate,
            }
        } else {
            MatchWindow::Continue {
                consumed: bytes.len(),
            }
        }
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct MatchSeed {
    lo: usize,
    hi: usize,
    scanner: Box<dyn FnMut(&[u8], usize, bool) -> MatchWindow>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for MatchSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [subject] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let MatchSeed { lo, hi, scanner } = *self;
        Ok(Box::new(MatchContinuation {
            subject: *subject,
            cursor: lo,
            hi,
            scanner,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct MatchContinuation {
    subject: YieldingRootId,
    cursor: usize,
    hi: usize,
    scanner: Box<dyn FnMut(&[u8], usize, bool) -> MatchWindow>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl MatchContinuation {
    fn complete(
        context: &mut YieldingResumeContext<'_>,
        found: Option<(usize, usize)>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = if let Some((start, length)) = found {
                let start = builder
                    .signed_integer(i64::try_from(start).expect("validated subject size"))?;
                let length = builder
                    .signed_integer(i64::try_from(length).expect("validated subject size"))?;
                builder.tuple(&[start, length])?
            } else {
                builder.atom(erly_symbols::Atom::known("nomatch"))?
            };
            builder.select_result(result)
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for MatchContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.cursor == self.hi {
            return Self::complete(context, None, 0);
        }
        let count = (self.hi - self.cursor).min(MATCH_BYTES_PER_SLICE);
        let final_window = self.cursor + count == self.hi;
        let progress = context
            .with_binary_window(self.subject, self.cursor, count, |bytes| {
                (self.scanner)(bytes, self.cursor, final_window)
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        let consumed = match &progress {
            MatchWindow::Continue { consumed } | MatchWindow::Done { consumed, .. } => *consumed,
        };
        self.cursor += consumed;
        let reductions = consumed.div_ceil(MATCH_BYTES_PER_REDUCTION) as u32;
        match progress {
            MatchWindow::Continue { .. } => Ok(YieldingBifStep::Yielded { reductions }),
            MatchWindow::Done { found, .. } => Self::complete(context, found, reductions),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_match_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    scoped: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let prepared = (|| {
        let bit_len = args
            .with_term_ref(0, |subject| subject.bitstring_bit_len())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        if bit_len % 8 != 0 {
            return Err(ExceptionSpec::Badarg);
        }
        let size = usize::try_from(bit_len / 8).map_err(|_| ExceptionSpec::SystemLimit)?;
        i64::try_from(size).map_err(|_| ExceptionSpec::SystemLimit)?;
        let (lo, hi) = if scoped {
            args.with_term_ref(2, |options| selected_match_scope(options, size))
                .map_err(crate::arith::selected_access_exception)??
        } else {
            (0, size)
        };
        let compiled = args
            .with_term_ref(1, selected_match_pattern)
            .map_err(crate::arith::selected_access_exception)??;
        let scanner = selected_match_scanner(compiled)?;
        Ok::<_, ExceptionSpec>(MatchSeed { lo, hi, scanner })
    })();
    match prepared {
        Ok(seed) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
        }
        Err(error) => call.raise(error).expect("match failure terminal available"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 2, cost = 1)]
pub fn bif_binary_match_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_match_body(call, args, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 3, cost = 1)]
pub fn bif_binary_match_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_match_body(call, args, true)
}

// ---------------------------------------------------------------------------
// binary:matches/{2,3}
// ---------------------------------------------------------------------------

/// Global search keeps only scalar match offsets outside the process heap.
/// The subject and the growing result list stay in exact resident root slots.
#[cfg(feature = "term-heap-kernel-migration")]
struct MatchesSeed {
    lo: usize,
    hi: usize,
    compiled: Arc<CompiledPattern>,
    scanner: Box<dyn FnMut(&[u8], usize, bool) -> MatchWindow>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for MatchesSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [subject, result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let MatchesSeed {
            lo,
            hi,
            compiled,
            scanner,
        } = *self;
        Ok(Box::new(MatchesContinuation {
            subject: *subject,
            result: *result,
            cursor: lo,
            hi,
            compiled,
            scanner,
            found: Vec::new(),
            building: false,
            remaining: 0,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct MatchesContinuation {
    subject: YieldingRootId,
    result: YieldingRootId,
    cursor: usize,
    hi: usize,
    compiled: Arc<CompiledPattern>,
    scanner: Box<dyn FnMut(&[u8], usize, bool) -> MatchWindow>,
    found: Vec<(usize, usize)>,
    building: bool,
    remaining: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl MatchesContinuation {
    fn finish_search(&mut self) {
        self.building = true;
        self.remaining = self.found.len();
    }

    fn build_slice(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // OTP charges both integer conversion and tuple/cons construction.
        // Preparing one bounded graph per resume also bounds destination heap
        // work and leaves the prior root intact on a failed installation.
        const MATCHES_PER_BUILD_SLICE: usize = 2_000;
        let start = self.remaining.saturating_sub(MATCHES_PER_BUILD_SLICE);
        let items = &self.found[start..self.remaining];
        if !items.is_empty() {
            context.replace_root(self.result, &[self.result], |builder, roots| {
                let tail = roots.get(0).expect("one retained result root");
                let mut list = builder.existing(tail)?;
                for &(position, length) in items.iter().rev() {
                    let position = builder
                        .signed_integer(i64::try_from(position).expect("validated subject size"))?;
                    let length = builder
                        .signed_integer(i64::try_from(length).expect("validated subject size"))?;
                    let tuple = builder.tuple(&[position, length])?;
                    list = builder.cons(tuple, list)?;
                }
                builder.select_result(list)
            })?;
            self.remaining = start;
        }
        let reductions = u32::try_from(items.len() * 2).expect("bounded build slice");
        if self.remaining == 0 {
            context.return_root(self.result)?;
            Ok(YieldingBifStep::Complete { reductions })
        } else {
            Ok(YieldingBifStep::Yielded { reductions })
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for MatchesContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.building {
            return self.build_slice(context);
        }
        if self.cursor == self.hi {
            self.finish_search();
            return self.build_slice(context);
        }
        // Reserve before the scanner advances, so an allocation refusal
        // cannot consume a match that the next resume would need to replay.
        self.found
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let count = (self.hi - self.cursor).min(MATCH_BYTES_PER_SLICE);
        let final_window = self.cursor + count == self.hi;
        let progress = context
            .with_binary_window(self.subject, self.cursor, count, |bytes| {
                (self.scanner)(bytes, self.cursor, final_window)
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        let consumed = match progress {
            MatchWindow::Continue { consumed } | MatchWindow::Done { consumed, .. } => consumed,
        };
        self.cursor += consumed;
        let reductions = consumed.div_ceil(MATCH_BYTES_PER_REDUCTION) as u32;
        match progress {
            MatchWindow::Continue { .. } => Ok(YieldingBifStep::Yielded { reductions }),
            MatchWindow::Done {
                found: Some((position, length)),
                ..
            } => {
                self.found.push((position, length));
                // The NFA can read one lookahead byte to settle a longest
                // candidate. Revisit that byte when scanning after the
                // nonoverlapping match instead of silently skipping it.
                self.cursor = position + length;
                self.scanner = selected_match_scanner(Arc::clone(&self.compiled))
                    .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                if self.cursor == self.hi {
                    self.finish_search();
                }
                Ok(YieldingBifStep::Yielded { reductions })
            }
            MatchWindow::Done { found: None, .. } => {
                self.finish_search();
                Ok(YieldingBifStep::Yielded { reductions })
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_matches_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    scoped: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let prepared = (|| {
        let bit_len = args
            .with_term_ref(0, |subject| subject.bitstring_bit_len())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        if bit_len % 8 != 0 {
            return Err(ExceptionSpec::Badarg);
        }
        let size = usize::try_from(bit_len / 8).map_err(|_| ExceptionSpec::SystemLimit)?;
        i64::try_from(size).map_err(|_| ExceptionSpec::SystemLimit)?;
        let (lo, hi) = if scoped {
            args.with_term_ref(2, |options| selected_match_scope(options, size))
                .map_err(crate::arith::selected_access_exception)??
        } else {
            (0, size)
        };
        let compiled = args
            .with_term_ref(1, selected_match_pattern)
            .map_err(crate::arith::selected_access_exception)??;
        let scanner = selected_match_scanner(Arc::clone(&compiled))?;
        Ok::<_, ExceptionSpec>(MatchesSeed {
            lo,
            hi,
            compiled,
            scanner,
        })
    })();
    match prepared {
        Ok(seed) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
        }
        Err(error) => call
            .raise(error)
            .expect("matches failure terminal available"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 2, cost = 1)]
pub fn bif_binary_matches_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_matches_body(call, args, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 3, cost = 1)]
pub fn bif_binary_matches_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_matches_body(call, args, true)
}

/// `binary:matches(Subject, Pattern) -> [{Start, Length}]`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 2, cost = 1)]
pub fn bif_binary_matches_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    matches_inner(&subject, &pattern, &Term::nil())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 3, cost = 1)]
pub fn bif_binary_matches_3(
    subject: Term,
    pattern: Term,
    options: Term,
) -> Result<Term, Exception> {
    matches_inner(&subject, &pattern, &options)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn matches_inner(subject: &Term, pattern: &Term, options: &Term) -> Result<Term, Exception> {
    let bytes = match subject.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;
    let (lo, hi) = match parse_match_scope(options)? {
        Some((pos, len)) => resolve_scope(pos, len, bytes.len())?,
        None => (0, bytes.len()),
    };
    let items: Vec<Term> = find_matches(&bytes[lo..hi], &arg, true)
        .into_iter()
        .map(|(s, l)| Term::tuple(vec![Term::int((s + lo) as i64), Term::int(l as i64)]))
        .collect();
    Ok(build_list(items))
}

/// Parse the option list for `binary:match`/`matches`: only `{scope, {Pos,
/// Len}}` is accepted (any other option is `badarg`). Returns the raw
/// `{Pos, Len}` for [`resolve_scope`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_match_scope(options: &Term) -> Result<Option<(i64, i64)>, Exception> {
    let mut scope = None;
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Ok(scope),
            ReprOwned::Cons(head, tail) => {
                match head.view() {
                    ReprView::Tuple(elems)
                        if elems.len() == 2
                            && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "scope") =>
                    {
                        let ReprView::Tuple(sc) = elems[1].view() else {
                            return Err(Exception::badarg_no_interner());
                        };
                        if sc.len() != 2 {
                            return Err(Exception::badarg_no_interner());
                        }
                        let (ReprView::Int(pos), ReprView::Int(len)) = (sc[0].view(), sc[1].view())
                        else {
                            return Err(Exception::badarg_no_interner());
                        };
                        scope = Some((pos, len));
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// binary:copy/{1,2}
// ---------------------------------------------------------------------------

/// `binary:copy(Subject) -> binary()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 1, cost = 1)]
pub fn bif_binary_copy_1(subject: Term) -> Result<Term, Exception> {
    match subject.view() {
        ReprView::Binary(b) => Ok(Term::binary(b.to_vec())),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:copy(Subject, N) -> binary()`.
///
/// `N` is an unsigned integer up to `2^64 - 1` (OTP reads it with
/// `term_to_Uint`, so a negative or wider value is `badarg`), and a result
/// whose bit length would reach `ERTS_UINT_MAX` is `error:system_limit`, not a
/// wrapped length or a host allocation abort.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c` `do_binary_copy`:
///
/// ```c
/// if (duplicate_count == 0 || cbs.source_size == 0) { ...empty... }
/// if (duplicate_count >= (ERTS_UINT_MAX / cbs.source_size)) {
///     BIF_ERROR(p, SYSTEM_LIMIT);
/// }
/// ```
///
/// `source_size` there is in BITS. Probed on the pinned OTP 29.0.5:
/// `binary:copy(<<0,1>>, 1 bsl 62)` is `system_limit`,
/// `binary:copy(<<0,1>>, 1 bsl 70)` is `badarg` (past `Uint`),
/// `binary:copy(<<>>, 99)` and `binary:copy(<<0>>, 0)` are both `<<>>`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 2, cost = 1)]
pub fn bif_binary_copy_2(subject: Term, n: Term) -> Result<Term, Exception> {
    let bytes = match subject.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let count: u64 = match n.view() {
        ReprView::Int(v) if v >= 0 => v as u64,
        ReprView::BigInt(b) => {
            use num_traits::ToPrimitive;
            b.to_u64().ok_or_else(Exception::badarg_no_interner)?
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    if count == 0 || bytes.is_empty() {
        return Ok(Term::binary(Vec::new()));
    }
    let source_bits = (bytes.len() as u64) * 8;
    if count >= u64::MAX / source_bits {
        return Err(Exception::system_limit_no_interner());
    }
    // Within OTP's limit but still past what this host can address is the same
    // resource failure, so it takes the same exception rather than aborting in
    // the allocator.
    let total = (bytes.len() as u64)
        .checked_mul(count)
        .and_then(|t| usize::try_from(t).ok())
        .ok_or_else(Exception::system_limit_no_interner)?;
    let mut out = Vec::with_capacity(total);
    for _ in 0..count {
        out.extend_from_slice(bytes);
    }
    Ok(Term::binary(out))
}

/// Maximum byte work in one selected copy resume. OTP charges one reduction
/// per cache line copied; the fixed slice bounds work even for a huge result.
#[cfg(feature = "term-heap-kernel-migration")]
const COPY_BYTES_PER_SLICE: usize = 40_000;

#[cfg(feature = "term-heap-kernel-migration")]
const COPY_BYTES_PER_REDUCTION: usize = 64;

#[cfg(feature = "term-heap-kernel-migration")]
struct CopySeed {
    source_len: usize,
    result_len: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for CopySeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(CopyContinuation {
            source: *source,
            source_len: self.source_len,
            result_len: self.result_len,
            output: Vec::new(),
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct CopyContinuation {
    source: YieldingRootId,
    source_len: usize,
    result_len: usize,
    output: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for CopyContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut copied = 0usize;
        while copied < COPY_BYTES_PER_SLICE && self.output.len() < self.result_len {
            let before = self.output.len();
            let source_offset = before % self.source_len;
            let take = (self.result_len - before).min(COPY_BYTES_PER_SLICE - copied);
            let source_window = (self.source_len - source_offset).min(take);
            let whole_repetitions = if source_offset == 0 && source_window == self.source_len {
                take / self.source_len
            } else {
                0
            };
            let trailing = take % self.source_len;
            let appended = if whole_repetitions > 0 {
                take
            } else {
                source_window
            };
            self.output
                .try_reserve(appended)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let projected =
                context.with_binary_window(self.source, source_offset, source_window, |bytes| {
                    if whole_repetitions > 0 {
                        for _ in 0..whole_repetitions {
                            self.output.extend_from_slice(bytes);
                        }
                        self.output.extend_from_slice(&bytes[..trailing]);
                    } else {
                        self.output.extend_from_slice(bytes);
                    }
                });
            match projected {
                Ok(Some(())) => copied += appended,
                Ok(None) => {
                    self.output.truncate(before);
                    return Err(YieldingResumeFailure::Projection);
                }
                Err(rejection) => {
                    self.output.truncate(before);
                    return Err(rejection);
                }
            }
        }
        let reductions = u32::try_from(copied.div_ceil(COPY_BYTES_PER_REDUCTION))
            .expect("one selected copy slice has bounded work");
        if self.output.len() < self.result_len {
            return Ok(YieldingBifStep::Yielded { reductions });
        }
        let bytes = std::mem::take(&mut self.output);
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
            builder.select_result(binary)
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_copy_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    counted: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let prepared = (|| {
        let source_bits = args
            .with_term_ref(0, |source| source.bitstring_bit_len())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        if !source_bits.is_multiple_of(8) {
            return Err(ExceptionSpec::Badarg);
        }
        let count = if counted {
            match args
                .with_term_ref(1, |value| value.integer_sign_magnitude())
                .map_err(crate::arith::selected_access_exception)?
                .map_err(crate::arith::selected_projection_exception)?
            {
                TermIntegerSignMagnitude::Nonnegative(count) => count,
                _ => return Err(ExceptionSpec::Badarg),
            }
        } else {
            1
        };
        let source_len =
            usize::try_from(source_bits / 8).map_err(|_| ExceptionSpec::SystemLimit)?;
        let result_len = if count == 0 || source_bits == 0 {
            0
        } else {
            if count >= u64::MAX / source_bits {
                return Err(ExceptionSpec::SystemLimit);
            }
            let result_bits = source_bits
                .checked_mul(count)
                .ok_or(ExceptionSpec::SystemLimit)?;
            if !dreamvm_term::resident_binary_bit_extent_supported(result_bits) {
                return Err(ExceptionSpec::SystemLimit);
            }
            usize::try_from(result_bits / 8).map_err(|_| ExceptionSpec::SystemLimit)?
        };
        Ok::<_, ExceptionSpec>(CopySeed {
            source_len,
            result_len,
        })
    })();
    match prepared {
        Ok(seed) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
        }
        Err(error) => call
            .raise(error)
            .expect("rejected binary copy leaves the exception terminal available"),
    }
}

/// Copy one whole-byte binary into fresh destination storage.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 1, cost = 1)]
pub fn bif_binary_copy_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_copy_body(call, args, false)
}

/// Repeat one whole-byte binary, using OTP's unsigned count and size bounds.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 2, cost = 1)]
pub fn bif_binary_copy_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_copy_body(call, args, true)
}

// ---------------------------------------------------------------------------
// binary:bin_to_list/1
// ---------------------------------------------------------------------------

/// `binary:bin_to_list(Subject) -> [byte()]`.
/// OTP's BEAM body delegates to the selected `erlang:binary_to_list/1` BIF.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "bin_to_list", arity = 1, cost = 1)]
pub fn bif_binary_bin_to_list_1(subject: Term) -> Result<Term, Exception> {
    match subject.view() {
        ReprView::Binary(b) => Ok(b.iter().rev().fold(Term::nil(), |acc, &byte| {
            Term::cons(Term::int(byte as i64), acc)
        })),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// binary:bin_to_list/{2,3}
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/binary.erl` `bin_to_list/{2,3}` (~line 153-197).
// Selected execution runs these complete BEAM bodies over the lexical
// `erlang:binary_to_list/3` BIF. The owning-term callbacks remain inverse-only.
//
// Semantics (verified against OTP 29.0.5):
//   bin_to_list(Subject, {Pos, Len})    -> bin_to_list(Subject, Pos, Len).
//   bin_to_list(Subject, Pos, 0)        -> [] when 0 =< Pos =< byte_size.
//   bin_to_list(Subject, Pos, Len<0)    -> bin_to_list(Subject, Pos+Len, -Len).
//   bin_to_list(Subject, Pos, Len>0)    -> binary_to_list(Subject, Pos+1,
//                                                          Pos+Len) (1-based).
//   Anything else (bad Pos/Len, out-of-range, non-binary, bad PosLen tuple)
//                                       -> badarg.

/// `binary:bin_to_list(Subject, PosLen) -> [byte()]`.
///
/// `PosLen` is a `{Pos, Len}` tuple (0-based `Pos`, signed `Len`). Delegates to
/// the 3-arg form. A non-`{Pos, Len}` second argument is `badarg`.
///
/// OTP source: `lib/stdlib/src/binary.erl` `bin_to_list/2` (~line 153).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "bin_to_list", arity = 2, cost = 1)]
pub fn bif_binary_bin_to_list_2(subject: Term, pos_len: Term) -> Result<Term, Exception> {
    let (pos, len) = match pos_len.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let (ReprView::Int(p), ReprView::Int(l)) = (elems[0].view(), elems[1].view()) else {
                return Err(Exception::badarg_no_interner());
            };
            (p, l)
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    bin_to_list_range(&subject, pos, len)
}

/// `binary:bin_to_list(Subject, Pos, Len) -> [byte()]`.
///
/// `Pos` is a 0-based byte offset; `Len` is signed (a negative `Len` counts
/// backwards from `Pos`, like `binary:part`). Out-of-range -> `badarg`.
///
/// OTP source: `lib/stdlib/src/binary.erl` `bin_to_list/3` (~line 169).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "bin_to_list", arity = 3, cost = 1)]
pub fn bif_binary_bin_to_list_3(subject: Term, pos: Term, len: Term) -> Result<Term, Exception> {
    let (ReprView::Int(p), ReprView::Int(l)) = (pos.view(), len.view()) else {
        return Err(Exception::badarg_no_interner());
    };
    bin_to_list_range(&subject, p, l)
}

/// Shared `bin_to_list/{2,3}` byte-range extraction.
///
/// Mirrors OTP's `bin_to_list/3` clauses: `Len == 0` returns `[]` (after an
/// in-range `Pos` check), `Len < 0` normalises to `(Pos+Len, -Len)`, and
/// `Len > 0` extracts the 0-based half-open range `[Pos, Pos+Len)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bin_to_list_range(subject: &Term, pos: i64, len: i64) -> Result<Term, Exception> {
    let bytes = match subject.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let size = bytes.len() as i64;

    // Len == 0: [] iff Pos is a valid (inclusive) offset; OTP guards
    // `Pos >= 0, Pos =< byte_size(Subject)`.
    if len == 0 {
        if pos >= 0 && pos <= size {
            return Ok(Term::nil());
        }
        return Err(Exception::badarg_no_interner());
    }

    // Negative Len counts backwards from Pos; normalise to a positive window.
    let (start, length) = if len < 0 {
        (
            pos.checked_add(len)
                .ok_or_else(Exception::badarg_no_interner)?,
            len.checked_neg()
                .ok_or_else(Exception::badarg_no_interner)?,
        )
    } else {
        (pos, len)
    };

    // The window `[start, start+length)` must lie within the subject.
    let end = match start.checked_add(length) {
        Some(e) => e,
        None => return Err(Exception::badarg_no_interner()),
    };
    if start < 0 || end > size {
        return Err(Exception::badarg_no_interner());
    }

    let slice = &bytes[start as usize..end as usize];
    Ok(slice.iter().rev().fold(Term::nil(), |acc, &byte| {
        Term::cons(Term::int(byte as i64), acc)
    }))
}

// ---------------------------------------------------------------------------
// binary:first/1, binary:last/1, binary:at/2
// ---------------------------------------------------------------------------

/// `binary:first(Subject) -> byte()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "first", arity = 1, cost = 1)]
pub fn bif_binary_first_1(subject: Term) -> Result<Term, Exception> {
    match subject.view() {
        ReprView::Binary(b) if !b.is_empty() => Ok(Term::int(b[0] as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:last(Subject) -> byte()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "last", arity = 1, cost = 1)]
pub fn bif_binary_last_1(subject: Term) -> Result<Term, Exception> {
    match subject.view() {
        ReprView::Binary(b) if !b.is_empty() => Ok(Term::int(b[b.len() - 1] as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `binary:at(Subject, Pos) -> byte()`. Pos is 0-based.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "at", arity = 2, cost = 1)]
pub fn bif_binary_at_2(subject: Term, pos: Term) -> Result<Term, Exception> {
    match (subject.view(), pos.view()) {
        (ReprView::Binary(b), ReprView::Int(i)) if i >= 0 && (i as usize) < b.len() => {
            Ok(Term::int(b[i as usize] as i64))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedByteIndex {
    First,
    Last,
    At(usize),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_binary_byte(
    args: BifArgs<'_>,
    index: SelectedByteIndex,
) -> Result<Option<u8>, ExceptionSpec> {
    match args.with_term_ref(0, |subject| {
        let Some(bits) = subject.bitstring_bit_len()? else {
            return Ok(None);
        };
        if bits == 0 || bits % 8 != 0 {
            return Ok(None);
        }
        let Some(len) = usize::try_from(bits / 8).ok() else {
            return Ok(None);
        };
        let position = match index {
            SelectedByteIndex::First => 0,
            SelectedByteIndex::Last => len - 1,
            SelectedByteIndex::At(position) if position < len => position,
            SelectedByteIndex::At(_) => return Ok(None),
        };
        subject.with_binary_window(position, 1, |bytes| bytes[0])
    }) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(rejection)) => Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => Err(crate::arith::selected_access_exception(rejection)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_byte_result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    index: SelectedByteIndex,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_binary_byte(args, index) {
        Ok(Some(byte)) => match call.return_small(args, i64::from(byte)) {
            Ok(result) => result,
            Err(rejection) => call
                .raise(crate::arith::selected_install_exception(rejection))
                .expect("rejected byte result leaves the exception terminal available"),
        },
        Ok(None) => call
            .raise(ExceptionSpec::Badarg)
            .expect("invalid binary byte argument leaves the exception terminal available"),
        Err(exception) => call
            .raise(exception)
            .expect("rejected binary byte projection leaves the exception terminal available"),
    }
}

/// Read the first byte of one whole-byte, nonempty bitstring window.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "first", arity = 1, cost = 1)]
pub fn bif_binary_first_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_byte_result(call, args, SelectedByteIndex::First)
}

/// Read the last byte of one whole-byte, nonempty bitstring window.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "last", arity = 1, cost = 1)]
pub fn bif_binary_last_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_byte_result(call, args, SelectedByteIndex::Last)
}

/// Read a zero-based byte position after OTP's `term_to_Uint` bound.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "at", arity = 2, cost = 1)]
pub fn bif_binary_at_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let position = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(position))) => usize::try_from(position).ok(),
        Ok(Ok(_)) => None,
        Ok(Err(rejection)) => {
            return call
                .raise(crate::arith::selected_projection_exception(rejection))
                .expect("rejected byte index leaves the exception terminal available");
        }
        Err(rejection) => {
            return call
                .raise(crate::arith::selected_access_exception(rejection))
                .expect("rejected byte index access leaves the exception terminal available");
        }
    };
    let Some(position) = position.filter(|position| *position < usize::MAX / 8) else {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("invalid byte index leaves the exception terminal available");
    };
    selected_byte_result(call, args, SelectedByteIndex::At(position))
}

// ---------------------------------------------------------------------------
// binary:longest_common_prefix/1
// ---------------------------------------------------------------------------

/// `binary:longest_common_prefix(Bins) -> non_neg_integer()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "binary",
    name = "longest_common_prefix",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_binary_longest_common_prefix_1(bins: Term) -> Result<NativeOutcome, Exception> {
    start_longest_common(bins, CommonDirection::Prefix)
}

/// Selected lexical `binary:longest_common_prefix/1` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "binary",
    name = "longest_common_prefix",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_binary_longest_common_prefix_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_longest_common(
        CommonDirection::Prefix,
    ))
}

const COMMON_LOOP_FACTOR: usize = 10;
const COMMON_REDUCTIONS_PER_SLICE: usize = 4_000;
const COMMON_BITS_PER_SLICE: usize = COMMON_LOOP_FACTOR * COMMON_REDUCTIONS_PER_SLICE;
const COMMON_STRIDE_BYTES: usize = 64;
#[cfg(feature = "term-heap-kernel-migration")]
const COMMON_SETUP_CELLS_PER_SLICE: usize = 64_000;

#[derive(Clone, Copy)]
enum CommonDirection {
    Prefix,
    Suffix,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_longest_common(
    bins: Term,
    direction: CommonDirection,
) -> Result<NativeOutcome, Exception> {
    let mut binaries = Vec::new();
    let mut min_len = usize::MAX;
    let mut current = &bins;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                let ReprView::Binary(bytes) = head.view() else {
                    return Err(Exception::badarg_no_interner());
                };
                min_len = min_len.min(bytes.len());
                binaries.push(head.clone());
                current = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    if binaries.is_empty() {
        return Err(Exception::badarg_no_interner());
    }
    if binaries.len() == 1 || min_len == 0 {
        return Ok(NativeOutcome::Return(Term::int(min_len as i64)));
    }

    let mut continuation = Box::new(LongestCommonContinuation {
        direction,
        binaries,
        min_len,
        position: 0,
        binary_index: 1,
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            Ok(NativeOutcome::Yielding(continuation))
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            Ok(match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            })
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct LongestCommonContinuation {
    direction: CommonDirection,
    binaries: Vec<Term>,
    min_len: usize,
    position: usize,
    binary_index: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl LongestCommonContinuation {
    fn byte_at(&self, binary_index: usize, offset: usize) -> u8 {
        let ReprView::Binary(bytes) = self.binaries[binary_index].view() else {
            unreachable!("validated retained binary changed representation");
        };
        let index = match self.direction {
            CommonDirection::Prefix => self.position + offset,
            CommonDirection::Suffix => bytes.len() - 1 - self.position - offset,
        };
        bytes[index]
    }

    fn complete(&self, consumed_bits: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result: Ok(Term::int(self.position as i64)),
            reductions: (consumed_bits / COMMON_LOOP_FACTOR) as u32,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for LongestCommonContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let mut remaining_bits = COMMON_BITS_PER_SLICE as isize;
        while self.position < self.min_len {
            if remaining_bits < 0 {
                return YieldingBifStep::Yielded {
                    reductions: COMMON_REDUCTIONS_PER_SLICE as u32,
                };
            }

            // OTP compares one assumed-cache-line stride at a time. It may
            // cross the nominal budget by one stride before trapping, and a
            // mismatch charges only the bytes preceding the mismatch.
            let stride = (self.min_len - self.position).min(COMMON_STRIDE_BYTES);
            let matched = (0..stride)
                .find(|&offset| self.byte_at(0, offset) != self.byte_at(self.binary_index, offset))
                .unwrap_or(stride);
            if matched != stride {
                self.min_len = self.position + matched;
            }
            remaining_bits -= (matched * 8) as isize;
            self.binary_index += 1;

            if self.position == self.min_len {
                break;
            }
            if self.binary_index == self.binaries.len() {
                self.position += matched;
                self.binary_index = 1;
            }
        }
        self.complete((COMMON_BITS_PER_SLICE as isize - remaining_bits) as usize)
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new(self.binaries.iter_mut())
    }

    fn term_root_count(&self) -> usize {
        self.binaries.len()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_longest_common(direction: CommonDirection) -> YieldingBifStart {
    YieldingBifStart::new(LongestCommonSeed { direction })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct LongestCommonSeed {
    direction: CommonDirection,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for LongestCommonSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [list] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(LongestCommonContinuation {
            direction: self.direction,
            list: *list,
            binaries: Vec::new(),
            min_len: usize::MAX,
            setup_complete: false,
            position: 0,
            binary_index: 1,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct LongestCommonContinuation {
    direction: CommonDirection,
    list: YieldingRootId,
    binaries: Vec<(YieldingRootId, usize)>,
    min_len: usize,
    setup_complete: bool,
    position: usize,
    binary_index: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl LongestCommonContinuation {
    fn return_length(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let length = i64::try_from(self.position).map_err(|_| YieldingResumeFailure::Build)?;
        context.return_term(&[], |builder, roots| {
            debug_assert!(roots.is_empty());
            let length = builder.signed_integer(length)?;
            builder.select_result(length)
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }

    fn finish_setup(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        if self.binaries.is_empty() {
            context.raise_badarg()?;
            return Ok(Some(YieldingBifStep::Complete { reductions: 0 }));
        }
        if self.binaries.len() == 1 || self.min_len == 0 {
            self.position = self.min_len;
            return self.return_length(context, 0).map(Some);
        }
        self.setup_complete = true;
        Ok(None)
    }

    fn prepare_binaries(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        for _ in 0..COMMON_SETUP_CELLS_PER_SLICE {
            // The next Cons advances the list root. Reserve before that
            // mutation so allocation refusal cannot skip one input on retry.
            self.binaries
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => return self.finish_setup(context),
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(Some(YieldingBifStep::Complete { reductions: 0 }));
                }
                YieldingListCell::Cons { head } => {
                    let Some(length) = context.binary_len(head)? else {
                        context.raise_badarg()?;
                        return Ok(Some(YieldingBifStep::Complete { reductions: 0 }));
                    };
                    self.binaries.push((head, length));
                    self.min_len = self.min_len.min(length);
                }
            }
        }
        Ok(Some(YieldingBifStep::Yielded { reductions: 0 }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for LongestCommonContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.setup_complete
            && let Some(step) = self.prepare_binaries(context)?
        {
            return Ok(step);
        }

        let mut remaining_bits = COMMON_BITS_PER_SLICE as isize;
        while self.position < self.min_len {
            if remaining_bits < 0 {
                return Ok(YieldingBifStep::Yielded {
                    reductions: COMMON_REDUCTIONS_PER_SLICE as u32,
                });
            }

            let stride = (self.min_len - self.position).min(COMMON_STRIDE_BYTES);
            let (first_root, first_len) = self.binaries[0];
            let (other_root, other_len) = self.binaries[self.binary_index];
            let first_start = match self.direction {
                CommonDirection::Prefix => self.position,
                CommonDirection::Suffix => first_len - self.position - stride,
            };
            let other_start = match self.direction {
                CommonDirection::Prefix => self.position,
                CommonDirection::Suffix => other_len - self.position - stride,
            };
            let direction = self.direction;
            let matched = context
                .with_binary_window_pair(
                    first_root,
                    first_start,
                    other_root,
                    other_start,
                    stride,
                    |first, other| match direction {
                        CommonDirection::Prefix => (0..stride)
                            .find(|&offset| first[offset] != other[offset])
                            .unwrap_or(stride),
                        CommonDirection::Suffix => (0..stride)
                            .find(|&offset| {
                                first[stride - 1 - offset] != other[stride - 1 - offset]
                            })
                            .unwrap_or(stride),
                    },
                )?
                .ok_or(YieldingResumeFailure::Projection)?;
            if matched != stride {
                self.min_len = self.position + matched;
            }
            remaining_bits -= (matched * 8) as isize;
            self.binary_index += 1;
            if self.position == self.min_len {
                break;
            }
            if self.binary_index == self.binaries.len() {
                self.position += matched;
                self.binary_index = 1;
            }
        }
        let reductions = ((COMMON_BITS_PER_SLICE as isize - remaining_bits) as usize
            / COMMON_LOOP_FACTOR) as u32;
        self.return_length(context, reductions)
    }
}

// ---------------------------------------------------------------------------
// binary:part/{2,3}
// ---------------------------------------------------------------------------

/// `binary:part(Subject, PosLen) -> binary()`.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_binary_part_2`, delegating to `erts_binary_part`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "part", arity = 2, cost = 1)]
pub fn bif_binary_part_mod_2(subject: Term, pos_len: Term) -> Result<Term, Exception> {
    crate::stdlib::bif_binary_part_2_inner(subject, pos_len)
}

/// `binary:part(Subject, Start, Length) -> binary()`.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_binary_part_3`, delegating to `erts_binary_part`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "part", arity = 3, cost = 1)]
pub fn bif_binary_part_mod_3(subject: Term, start: Term, length: Term) -> Result<Term, Exception> {
    crate::stdlib::bif_binary_part_3_inner(subject, start, length)
}

/// Selected lexical `binary:part/2` implementation.
///
/// This wrapper preserves the `binary` MFA for EEP-54 metadata while sharing
/// the exact tuple gate and `erts_binary_part` validation path with
/// `erlang:binary_part/2`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "part", arity = 2, cost = 1)]
pub fn bif_binary_part_mod_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    crate::stdlib::selected_binary_part_2_body(call, args)
}

/// Selected lexical `binary:part/3` implementation.
///
/// This wrapper preserves the `binary` MFA for EEP-54 metadata while sharing
/// the exact `erts_binary_part` validation and opaque range build with
/// `erlang:binary_part/3`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "part", arity = 3, cost = 1)]
pub fn bif_binary_part_mod_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    crate::stdlib::selected_binary_part_3_body(call, args)
}

// OTP binary.erl owns replace/3,4; its BEAM body calls match/matches/part.

/// Build the raw split option error information for an invalid option shape.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badopt() -> Exception {
    let atom =
        |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"));
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (atom("cause"), atom("badopt")),
        (atom("module"), atom("erl_stdlib_errors")),
    ]))
}

/// Resolve a `{scope, {Pos, Len}}` against the subject `size` to a byte range
/// `[lo, hi)`, mirroring OTP `binary:part` semantics: a NEGATIVE `Len` counts
/// backwards (the part is `[Pos+Len, Pos)`). Out-of-range -> `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn resolve_scope(pos: i64, len: i64, size: usize) -> Result<(usize, usize), Exception> {
    let (start, length) = if len < 0 {
        (
            pos.checked_add(len)
                .ok_or_else(Exception::badarg_no_interner)?,
            len.checked_neg()
                .ok_or_else(Exception::badarg_no_interner)?,
        )
    } else {
        (pos, len)
    };
    let lo = usize::try_from(start).map_err(|_| Exception::badarg_no_interner())?;
    let length = usize::try_from(length).map_err(|_| Exception::badarg_no_interner())?;
    let hi = lo
        .checked_add(length)
        .ok_or_else(Exception::badarg_no_interner)?;
    if hi > size {
        return Err(Exception::badarg_no_interner());
    }
    Ok((lo, hi))
}

// ---------------------------------------------------------------------------
// binary:join/2
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/binary.erl` `join/2` (~line 1122).
// Pure Erlang in OTP -- joins a list of binaries interleaved with Separator.
// Raises badarg if BinList contains non-binaries or if Separator is not a binary.
//
// Semantics (verified against OTP 27+ source):
//   join([], Sep)          -> <<>>  (empty binary, not error)
//   join([H], Sep)         -> H
//   join([H|T], Sep)       -> H <> Sep <> join(T, Sep)
//   Any non-binary element -> badarg

/// `binary:join(BinList, Separator) -> binary()`.
///
/// Concatenates `BinList` interleaved with `Separator`.  Returns `<<>>`
/// for an empty list.  Raises `badarg` if any element of `BinList` or
/// `Separator` is not a binary.
///
/// OTP source: `lib/stdlib/src/binary.erl` `join/2` (~line 1122).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "binary",
    name = "join",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_binary_join_2(bin_list: Term, separator: Term) -> Result<NativeOutcome, Exception> {
    if !matches!(separator.view(), ReprView::Binary(_)) {
        return Err(Exception::badarg_no_interner());
    }

    let (first, tail) = match bin_list.into_repr_owned() {
        ReprOwned::Nil => return Ok(NativeOutcome::Return(Term::binary(Vec::new()))),
        ReprOwned::Cons(first, tail) => (first, tail),
        _ => return Err(Exception::badarg_no_interner()),
    };
    if !matches!(first.view(), ReprView::Binary(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if matches!(tail.view(), ReprView::Nil) {
        return Ok(NativeOutcome::Return(first));
    }

    Ok(start_binary_join(first, tail, separator))
}

/// Selected lexical `binary:join/2` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "binary",
    name = "join",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_binary_join_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_binary_join())
}

const JOIN_BYTES_PER_REDUCTION: usize = 256;
const JOIN_LIST_CELLS_PER_REDUCTION: usize = 16;
const JOIN_LIST_CELL_UNITS: usize = JOIN_BYTES_PER_REDUCTION / JOIN_LIST_CELLS_PER_REDUCTION;
const JOIN_REDUCTIONS_PER_SLICE: usize = 4_000;
const JOIN_UNITS_PER_SLICE: usize = JOIN_BYTES_PER_REDUCTION * JOIN_REDUCTIONS_PER_SLICE;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_binary_join(first: Term, list: Term, separator: Term) -> NativeOutcome {
    let mut continuation = Box::new(BinaryJoinContinuation {
        list,
        separator,
        part: Some(BinaryJoinCursor {
            term: first,
            offset: 0,
        }),
        separator_offset: None,
        output: Vec::new(),
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct BinaryJoinCursor {
    term: Term,
    offset: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct BinaryJoinContinuation {
    list: Term,
    separator: Term,
    part: Option<BinaryJoinCursor>,
    separator_offset: Option<usize>,
    output: Vec<u8>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl BinaryJoinContinuation {
    fn reductions_for(units: usize) -> u32 {
        units
            .div_ceil(JOIN_BYTES_PER_REDUCTION)
            .try_into()
            .expect("one binary join slice is bounded to 4,000 reductions")
    }

    fn complete(&mut self, units: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result: Ok(Term::binary(std::mem::take(&mut self.output))),
            reductions: Self::reductions_for(units),
        }
    }

    fn badarg(units: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result: Err(Exception::badarg_no_interner()),
            reductions: Self::reductions_for(units),
        }
    }

    fn append_segment(
        output: &mut Vec<u8>,
        term: &Term,
        offset: &mut usize,
        limit: usize,
    ) -> usize {
        let ReprView::Binary(bytes) = term.view() else {
            unreachable!("validated retained binary changed representation");
        };
        let take = (bytes.len() - *offset).min(limit);
        output.extend_from_slice(&bytes[*offset..*offset + take]);
        *offset += take;
        take
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for BinaryJoinContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let mut units = 0usize;
        loop {
            if let Some(mut offset) = self.separator_offset.take() {
                let copied = Self::append_segment(
                    &mut self.output,
                    &self.separator,
                    &mut offset,
                    JOIN_UNITS_PER_SLICE - units,
                );
                units += copied;
                let ReprView::Binary(separator) = self.separator.view() else {
                    return Self::badarg(units);
                };
                if offset < separator.len() {
                    self.separator_offset = Some(offset);
                }
                if units == JOIN_UNITS_PER_SLICE {
                    return YieldingBifStep::Yielded {
                        reductions: JOIN_REDUCTIONS_PER_SLICE as u32,
                    };
                }
                continue;
            }

            if let Some(mut cursor) = self.part.take() {
                let copied = Self::append_segment(
                    &mut self.output,
                    &cursor.term,
                    &mut cursor.offset,
                    JOIN_UNITS_PER_SLICE - units,
                );
                units += copied;
                let ReprView::Binary(part) = cursor.term.view() else {
                    return Self::badarg(units);
                };
                if cursor.offset < part.len() {
                    self.part = Some(cursor);
                }
                if units == JOIN_UNITS_PER_SLICE {
                    return YieldingBifStep::Yielded {
                        reductions: JOIN_REDUCTIONS_PER_SLICE as u32,
                    };
                }
                continue;
            }

            if matches!(self.list.view(), ReprView::Cons(_, _))
                && units + JOIN_LIST_CELL_UNITS > JOIN_UNITS_PER_SLICE
            {
                return YieldingBifStep::Yielded {
                    reductions: Self::reductions_for(units),
                };
            }
            let current = std::mem::replace(&mut self.list, Term::nil());
            match current.into_repr_owned() {
                ReprOwned::Nil => return self.complete(units),
                ReprOwned::Cons(head, tail) => {
                    units += JOIN_LIST_CELL_UNITS;
                    if !matches!(head.view(), ReprView::Binary(_)) {
                        return Self::badarg(units);
                    }
                    self.list = tail;
                    self.part = Some(BinaryJoinCursor {
                        term: head,
                        offset: 0,
                    });
                    self.separator_offset = Some(0);
                }
                _ => return Self::badarg(units),
            }
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new(
            [&mut self.list, &mut self.separator]
                .into_iter()
                .chain(self.part.iter_mut().map(|cursor| &mut cursor.term)),
        )
    }

    fn term_root_count(&self) -> usize {
        2 + usize::from(self.part.is_some())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_binary_join() -> YieldingBifStart {
    YieldingBifStart::new(BinaryJoinSeed)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinaryJoinSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for BinaryJoinSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Argument(1)]
            .get(index)
            .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [list, separator] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(BinaryJoinContinuation {
            list: *list,
            separator: *separator,
            separator_len: None,
            part: None,
            pending_part: None,
            separator_offset: None,
            output: Vec::new(),
            initialized: false,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinaryJoinCursor {
    root: YieldingRootId,
    len: usize,
    offset: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct BinaryJoinContinuation {
    list: YieldingRootId,
    separator: YieldingRootId,
    separator_len: Option<usize>,
    part: Option<BinaryJoinCursor>,
    pending_part: Option<BinaryJoinCursor>,
    separator_offset: Option<usize>,
    output: Vec<u8>,
    initialized: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl BinaryJoinContinuation {
    fn reductions_for(units: usize) -> u32 {
        units
            .div_ceil(JOIN_BYTES_PER_REDUCTION)
            .try_into()
            .expect("one binary join slice is bounded")
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
        units: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions_for(units),
        })
    }

    fn complete(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        units: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let bytes = std::mem::take(&mut self.output);
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
            builder.select_result(binary)
        })?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions_for(units),
        })
    }

    fn reserve_output(
        output: &mut Vec<u8>,
        additional: usize,
    ) -> Result<(), YieldingResumeFailure> {
        output
            .try_reserve(additional)
            .map_err(|_| YieldingResumeFailure::Allocation)
    }

    fn append_segment(
        context: &mut YieldingResumeContext<'_>,
        output: &mut Vec<u8>,
        root: YieldingRootId,
        len: usize,
        offset: &mut usize,
        limit: usize,
    ) -> Result<usize, YieldingResumeFailure> {
        let take = (len - *offset).min(limit);
        Self::reserve_output(output, take)?;
        let appended = context.with_binary_window(root, *offset, take, |bytes| {
            output.extend_from_slice(bytes);
        })?;
        let Some(()) = appended else {
            return Err(YieldingResumeFailure::Projection);
        };
        *offset += take;
        Ok(take)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for BinaryJoinContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut units = 0usize;
        if !self.initialized {
            let Some(separator_len) = context.binary_len(self.separator)? else {
                return Self::badarg(context, 0);
            };
            self.separator_len = Some(separator_len);
            let first = match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => return self.complete(context, 0),
                YieldingListCell::Improper => return Self::badarg(context, 0),
                YieldingListCell::Cons { head } => head,
            };
            let Some(first_len) = context.binary_len(first)? else {
                return Self::badarg(context, 0);
            };
            let second = match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    context.return_root(first)?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
                YieldingListCell::Improper => return Self::badarg(context, 0),
                YieldingListCell::Cons { head } => head,
            };
            units += JOIN_LIST_CELL_UNITS;
            let Some(second_len) = context.binary_len(second)? else {
                return Self::badarg(context, units);
            };
            self.part = Some(BinaryJoinCursor {
                root: first,
                len: first_len,
                offset: 0,
            });
            self.pending_part = Some(BinaryJoinCursor {
                root: second,
                len: second_len,
                offset: 0,
            });
            self.initialized = true;
        }

        loop {
            if let Some(mut offset) = self.separator_offset.take() {
                let len = self
                    .separator_len
                    .expect("selected separator was validated");
                let copied = Self::append_segment(
                    context,
                    &mut self.output,
                    self.separator,
                    len,
                    &mut offset,
                    JOIN_UNITS_PER_SLICE - units,
                );
                let copied = match copied {
                    Ok(copied) => copied,
                    Err(error) => {
                        self.separator_offset = Some(offset);
                        return Err(error);
                    }
                };
                units += copied;
                if offset < len {
                    self.separator_offset = Some(offset);
                }
                if units == JOIN_UNITS_PER_SLICE {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: JOIN_REDUCTIONS_PER_SLICE as u32,
                    });
                }
                continue;
            }

            if let Some(mut cursor) = self.part.take() {
                let copied = Self::append_segment(
                    context,
                    &mut self.output,
                    cursor.root,
                    cursor.len,
                    &mut cursor.offset,
                    JOIN_UNITS_PER_SLICE - units,
                );
                let copied = match copied {
                    Ok(copied) => copied,
                    Err(error) => {
                        self.part = Some(cursor);
                        return Err(error);
                    }
                };
                units += copied;
                if cursor.offset < cursor.len {
                    self.part = Some(cursor);
                } else if let Err(error) = context.release_root(cursor.root) {
                    self.part = Some(cursor);
                    return Err(error);
                }
                if units == JOIN_UNITS_PER_SLICE {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: JOIN_REDUCTIONS_PER_SLICE as u32,
                    });
                }
                continue;
            }

            if let Some(next) = self.pending_part.take() {
                self.part = Some(next);
                self.separator_offset = Some(0);
                continue;
            }
            if units + JOIN_LIST_CELL_UNITS > JOIN_UNITS_PER_SLICE {
                return Ok(YieldingBifStep::Yielded {
                    reductions: Self::reductions_for(units),
                });
            }
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => return self.complete(context, units),
                YieldingListCell::Improper => return Self::badarg(context, units),
                YieldingListCell::Cons { head } => {
                    units += JOIN_LIST_CELL_UNITS;
                    let Some(len) = context.binary_len(head)? else {
                        return Self::badarg(context, units);
                    };
                    self.part = Some(BinaryJoinCursor {
                        root: head,
                        len,
                        offset: 0,
                    });
                    self.separator_offset = Some(0);
                }
            }
        }
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_binary_join_tests {
    use core::num::NonZeroU64;
    use std::collections::VecDeque;

    use super::{
        BinaryJoinContinuation, JOIN_LIST_CELL_UNITS, JOIN_REDUCTIONS_PER_SLICE,
        JOIN_UNITS_PER_SLICE,
    };
    use dreamvm_error::{
        YieldingBifContinuation, YieldingBifStep, YieldingBinaryWindowPairVisitor,
        YieldingBinaryWindowVisitor, YieldingBuildTarget, YieldingEquality, YieldingListCell,
        YieldingMapSnapshotId, YieldingMapSnapshotStep, YieldingResumeContext,
        YieldingResumeDestination, YieldingResumeFailure, YieldingResumeTerminal, YieldingRootId,
    };

    const WRAPPER_GENERATION: NonZeroU64 = NonZeroU64::MIN;

    #[test]
    fn selected_yielding_entries_are_registered() {
        let table = crate::BifTable::new();
        for (module, function, arity) in [
            ("binary", "longest_common_prefix", 1),
            ("binary", "longest_common_suffix", 1),
            ("binary", "join", 2),
            ("erlang", "crc32", 1),
            ("erlang", "crc32", 2),
            ("erlang", "length", 1),
            ("erlang", "binary_to_list", 1),
        ] {
            assert!(
                table.lookup(module, function, arity).is_some(),
                "selected yielding entry is missing: {module}:{function}/{arity}"
            );
        }
    }

    fn root(slot: usize, generation: u64) -> YieldingRootId {
        YieldingRootId::from_resident_parts(
            WRAPPER_GENERATION,
            slot,
            NonZeroU64::new(generation).expect("test generations are nonzero"),
        )
    }

    struct Slot {
        generation: u64,
        bytes: Option<Vec<u8>>,
    }

    struct Destination {
        parts: VecDeque<Vec<u8>>,
        improper_tail: bool,
        slots: Vec<Slot>,
        occupied: usize,
        max_occupied: usize,
        max_slots: usize,
        observed: Vec<u8>,
        visits: usize,
        windows_available: bool,
        returned_root: Option<YieldingRootId>,
        returned_build: bool,
        raised_badarg: bool,
    }

    impl Destination {
        fn new(parts: impl IntoIterator<Item = Vec<u8>>, separator: Vec<u8>) -> Self {
            Self {
                parts: parts.into_iter().collect(),
                improper_tail: false,
                slots: vec![
                    Slot {
                        generation: 1,
                        bytes: None,
                    },
                    Slot {
                        generation: 1,
                        bytes: Some(separator),
                    },
                ],
                occupied: 2,
                max_occupied: 2,
                max_slots: 2,
                observed: Vec::new(),
                visits: 0,
                windows_available: true,
                returned_root: None,
                returned_build: false,
                raised_badarg: false,
            }
        }

        fn allocate_binary(&mut self, bytes: Vec<u8>) -> YieldingRootId {
            let (slot, generation) = if let Some(slot) =
                (2..self.slots.len()).find(|slot| self.slots[*slot].bytes.is_none())
            {
                let generation = self.slots[slot]
                    .generation
                    .checked_add(1)
                    .expect("test generation remains bounded");
                self.slots[slot].generation = generation;
                self.slots[slot].bytes = Some(bytes);
                (slot, generation)
            } else {
                let slot = self.slots.len();
                self.slots.push(Slot {
                    generation: 1,
                    bytes: Some(bytes),
                });
                self.max_slots = self.max_slots.max(self.slots.len());
                (slot, 1)
            };
            self.occupied += 1;
            self.max_occupied = self.max_occupied.max(self.occupied);
            root(slot, generation)
        }

        fn binary(&self, root: YieldingRootId) -> Option<&[u8]> {
            let (wrapper, slot, generation) = root.resident_parts();
            if wrapper != WRAPPER_GENERATION {
                return None;
            }
            let slot = self.slots.get(slot)?;
            (slot.generation == generation.get())
                .then_some(slot.bytes.as_deref())
                .flatten()
        }

        fn continuation(&self) -> BinaryJoinContinuation {
            BinaryJoinContinuation {
                list: root(0, 1),
                separator: root(1, 1),
                separator_len: None,
                part: None,
                pending_part: None,
                separator_offset: None,
                output: Vec::new(),
                initialized: false,
            }
        }
    }

    impl YieldingResumeDestination for Destination {
        fn pop_list_root(
            &mut self,
            source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            if source != root(0, 1) {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            if let Some(bytes) = self.parts.pop_front() {
                return Ok(YieldingListCell::Cons {
                    head: self.allocate_binary(bytes),
                });
            }
            Ok(if self.improper_tail {
                YieldingListCell::Improper
            } else {
                YieldingListCell::Nil
            })
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            unreachable!()
        }

        fn release_root(&mut self, released: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            let (wrapper, slot, generation) = released.resident_parts();
            if wrapper != WRAPPER_GENERATION || slot < 2 {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            let Some(slot) = self.slots.get_mut(slot) else {
                return Err(YieldingResumeFailure::InvalidRoot);
            };
            if slot.generation != generation.get() || slot.bytes.take().is_none() {
                return Err(YieldingResumeFailure::InvalidRoot);
            }
            self.occupied -= 1;
            Ok(())
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            unreachable!()
        }

        fn binary_len(
            &mut self,
            binary: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Ok(self.binary(binary).map(<[u8]>::len))
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            panic!("selected binary join must lend its source window")
        }

        fn visit_binary_window(
            &mut self,
            binary: YieldingRootId,
            start: usize,
            len: usize,
            visitor: &mut dyn YieldingBinaryWindowVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            if !self.windows_available {
                return Ok(false);
            }
            let end = start
                .checked_add(len)
                .ok_or(YieldingResumeFailure::Projection)?;
            let Some(bytes) = self.binary(binary).and_then(|bytes| bytes.get(start..end)) else {
                return Ok(false);
            };
            let observed = bytes.to_vec();
            visitor.visit(bytes);
            self.observed.extend_from_slice(&observed);
            self.visits += 1;
            Ok(true)
        }

        fn visit_binary_window_pair(
            &mut self,
            _left: YieldingRootId,
            _left_start: usize,
            _right: YieldingRootId,
            _right_start: usize,
            _len: usize,
            _visitor: &mut dyn YieldingBinaryWindowPairVisitor,
        ) -> Result<bool, YieldingResumeFailure> {
            unreachable!()
        }

        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_map_snapshot_step(
            &mut self,
            _snapshot: YieldingMapSnapshotId,
            _accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            unreachable!()
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            roots: &[YieldingRootId],
            target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(roots.is_empty());
            assert_eq!(target, YieldingBuildTarget::Return);
            assert!(!self.returned_build);
            self.returned_build = true;
            Ok(())
        }

        fn install_return_root(
            &mut self,
            returned: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            assert!(self.binary(returned).is_some());
            assert!(self.returned_root.is_none());
            self.returned_root = Some(returned);
            Ok(())
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            assert!(!self.raised_badarg);
            self.raised_badarg = true;
            Ok(())
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            unreachable!()
        }
    }

    fn resume(
        continuation: &mut BinaryJoinContinuation,
        destination: &mut Destination,
    ) -> (YieldingBifStep, YieldingResumeTerminal) {
        let mut context = YieldingResumeContext::new(destination);
        let step = continuation
            .resume(&mut context)
            .expect("join slice succeeds");
        (step, context.into_terminal())
    }

    fn assert_complete(step: YieldingBifStep, reductions: u32) {
        assert!(matches!(
            step,
            YieldingBifStep::Complete {
                reductions: observed,
            } if observed == reductions
        ));
    }

    fn assert_yielded(step: YieldingBifStep, reductions: u32) {
        assert!(matches!(
            step,
            YieldingBifStep::Yielded {
                reductions: observed,
            } if observed == reductions
        ));
    }

    #[test]
    fn selected_join_preserves_empty_single_and_multi_shapes() {
        let mut empty = Destination::new([], b",".to_vec());
        let mut continuation = empty.continuation();
        let (step, terminal) = resume(&mut continuation, &mut empty);
        assert_complete(step, 0);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert!(empty.returned_build);
        assert!(empty.observed.is_empty());

        let mut single = Destination::new([b"alone".to_vec()], b",".to_vec());
        let mut continuation = single.continuation();
        let (step, terminal) = resume(&mut continuation, &mut single);
        assert_complete(step, 0);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(
            single.binary(single.returned_root.expect("singleton root returned")),
            Some(b"alone".as_slice())
        );
        assert!(!single.returned_build);

        let mut multi = Destination::new([b"a".to_vec(), Vec::new(), b"c".to_vec()], b",".to_vec());
        let mut continuation = multi.continuation();
        let (step, terminal) = resume(&mut continuation, &mut multi);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(multi.observed, b"a,,c");
        assert!(multi.returned_build);
        assert_eq!(multi.occupied, 2);
        assert_eq!(multi.max_occupied, 4);
        assert_eq!(multi.max_slots, 4);
    }

    #[test]
    fn selected_join_releases_many_small_parts_at_the_slice_boundary() {
        let part_count = JOIN_UNITS_PER_SLICE / JOIN_LIST_CELL_UNITS + 2;
        let mut destination = Destination::new(
            std::iter::repeat_with(Vec::new).take(part_count),
            Vec::new(),
        );
        let mut continuation = destination.continuation();
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_yielded(step, JOIN_REDUCTIONS_PER_SLICE as u32);
        assert_eq!(terminal, YieldingResumeTerminal::Active);
        assert_eq!(destination.occupied, 2);
        assert_eq!(destination.max_occupied, 4);
        assert_eq!(destination.max_slots, 4);
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(destination.occupied, 2);
        assert_eq!(destination.max_slots, 4);
    }

    #[test]
    fn selected_join_late_improper_tail_keeps_work_and_raises_badarg() {
        let mut destination = Destination::new([b"a".to_vec(), b"b".to_vec()], b",".to_vec());
        destination.improper_tail = true;
        let mut continuation = destination.continuation();
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Raised);
        assert_eq!(destination.observed, b"a,b");
        assert!(destination.raised_badarg);
        assert_eq!(destination.occupied, 2);
    }

    #[test]
    fn selected_join_rejection_never_advances_or_publishes() {
        let mut destination = Destination::new([b"a".to_vec(), b"b".to_vec()], b",".to_vec());
        destination.windows_available = false;
        let mut continuation = destination.continuation();
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context),
            Err(YieldingResumeFailure::Projection)
        ));
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(continuation.part.as_ref().map(|part| part.offset), Some(0));
        assert!(continuation.output.is_empty());
        assert_eq!(destination.visits, 0);
        assert_eq!(destination.occupied, 4);

        destination.windows_available = true;
        let mut output = b"kept".to_vec();
        let mut offset = 0;
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_eq!(
            BinaryJoinContinuation::append_segment(
                &mut context,
                &mut output,
                root(1, 1),
                usize::MAX,
                &mut offset,
                usize::MAX,
            ),
            Err(YieldingResumeFailure::Allocation)
        );
        assert_eq!(offset, 0);
        assert_eq!(output, b"kept");
        assert_eq!(destination.visits, 0);
    }
}

// ---------------------------------------------------------------------------
// binary:encode_unsigned/{1,2}
// ---------------------------------------------------------------------------
//
// OTP source: `erts/emulator/beam/erl_bif_binary.c` `do_encode_unsigned`
// (~line 2572).
//
// Semantics:
//   - Argument must be a non-negative integer (`Int` or `BigInt`).
//   - Negative or non-integer -> badarg.
//   - Endianness atom must be `big` or `little`; any other atom -> badarg.
//   - 0 encodes as `<<0>>` (one byte), not `<<>>`.
//     `get_need(0)` in the C source returns 1 (falls through all if-branches
//     to `return 1`).
//   - Non-zero: minimum-width encoding, MSB first (big) or LSB first (little).

/// `binary:encode_unsigned(Unsigned) -> binary()`. Defaults to big endian.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_encode_unsigned_1` (~line 2818).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_encode_unsigned_1(unsigned: Term) -> Result<Term, Exception> {
    encode_unsigned_inner(&unsigned, true)
}

/// `binary:encode_unsigned(Unsigned, Endianness) -> binary()`.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_encode_unsigned_2` (~line 2823).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 2, cost = 1)]
pub fn bif_binary_encode_unsigned_2(unsigned: Term, endianness: Term) -> Result<Term, Exception> {
    let big = parse_endianness(&endianness)?;
    encode_unsigned_inner(&unsigned, big)
}

/// Core encode_unsigned implementation.
///
/// Accepts `Repr::Int` (non-negative) or `Repr::BigInt` (positive).
/// Returns a minimum-width big- or little-endian binary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn encode_unsigned_inner(unsigned: &Term, big_endian: bool) -> Result<Term, Exception> {
    let magnitude: NumBigInt = match unsigned.view() {
        ReprView::Int(n) if n >= 0 => NumBigInt::from(n),
        ReprView::BigInt(n) if n.sign() != Sign::Minus => (*n).clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // 0 -> <<0>> (one byte, per OTP `get_need(0) == 1`).
    if magnitude == NumBigInt::ZERO {
        return Ok(Term::binary(vec![0u8]));
    }

    // `to_bytes_be` returns a minimal big-endian encoding with no leading zeros.
    let (_, mut bytes) = magnitude.to_bytes_be();
    if !big_endian {
        bytes.reverse();
    }
    Ok(Term::binary(bytes))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_encode_unsigned<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_endianness: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let prepared = (|| {
        let big_endian = if has_endianness {
            let endian = args
                .with_term_ref(1, |value| value.as_atom())
                .map_err(crate::arith::selected_access_exception)?
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?;
            match endian.as_str() {
                "big" => true,
                "little" => false,
                _ => return Err(ExceptionSpec::Badarg),
            }
        } else {
            true
        };
        let number = args
            .with_term_ref(0, |value| value.as_number())
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        let dreamvm_bif_traits::TermNumber::Integer(integer) = number else {
            return Err(ExceptionSpec::Badarg);
        };
        if integer.sign() == Sign::Minus {
            return Err(ExceptionSpec::Badarg);
        }
        let (_, mut bytes) = integer.to_bytes_be();
        if bytes.is_empty() {
            bytes.push(0);
        }
        if !big_endian {
            bytes.reverse();
        }
        let bits = bytes
            .len()
            .checked_mul(8)
            .ok_or(ExceptionSpec::SystemLimit)?;
        let bits = u64::try_from(bits).map_err(|_| ExceptionSpec::SystemLimit)?;
        if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
            return Err(ExceptionSpec::SystemLimit);
        }
        Ok::<_, ExceptionSpec>(bytes)
    })();
    match prepared {
        Ok(bytes) => match call.return_built(args, &[], move |builder| {
            let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
            builder.select(binary)
        }) {
            Ok(result) => result,
            Err(rejection) => call
                .raise(crate::arith::selected_install_exception(rejection))
                .expect("rejected unsigned encoding leaves the exception terminal available"),
        },
        Err(exception) => call
            .raise(exception)
            .expect("invalid unsigned encoding leaves the exception terminal available"),
    }
}

/// Encode a nonnegative integer using OTP's default big-endian byte order.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_encode_unsigned_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_encode_unsigned(call, args, false)
}

/// Encode a nonnegative integer using the requested big or little byte order.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 2, cost = 1)]
pub fn bif_binary_encode_unsigned_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_encode_unsigned(call, args, true)
}

// ---------------------------------------------------------------------------
// binary:decode_unsigned/{1,2}
// ---------------------------------------------------------------------------
//
// OTP source: `erts/emulator/beam/erl_bif_binary.c` `do_decode_unsigned`
// (~line 2649).
//
// Semantics:
//   - Argument must be a binary (byte-aligned); bitstring with trailing bits
//     -> badarg.
//   - Endianness atom must be `big` or `little`; any other atom -> badarg.
//   - Empty binary -> 0.
//   - Result is always non-negative.  Fits in i64 -> `Repr::Int`; otherwise
//     `Repr::BigInt` (via `Term::bigint_or_int`).

/// `binary:decode_unsigned(Bin) -> non_neg_integer()`. Defaults to big endian.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_decode_unsigned_1` (~line 2828).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "decode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_decode_unsigned_1(bin: Term) -> Result<Term, Exception> {
    decode_unsigned_inner(&bin, true)
}

/// `binary:decode_unsigned(Bin, Endianness) -> non_neg_integer()`.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_decode_unsigned_2` (~line 2833).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "decode_unsigned", arity = 2, cost = 1)]
pub fn bif_binary_decode_unsigned_2(bin: Term, endianness: Term) -> Result<Term, Exception> {
    let big = parse_endianness(&endianness)?;
    decode_unsigned_inner(&bin, big)
}

/// Core decode_unsigned implementation.
///
/// Takes a binary and interprets it as a non-negative integer in the given
/// byte order.  Leading zero bytes (MSB side) are ignored, matching OTP's
/// behaviour of stripping them before constructing the integer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_unsigned_inner(bin: &Term, big_endian: bool) -> Result<Term, Exception> {
    let bytes = match bin.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };

    if bytes.is_empty() {
        return Ok(Term::int(0));
    }

    // Strip leading zero bytes from the most-significant end, matching OTP
    // `do_decode_unsigned`'s leading-zero stripping before the int conversion.
    let significant: &[u8] = if big_endian {
        let start = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        &bytes[start..]
    } else {
        // little-endian: trailing bytes are the MSB side
        let end = bytes
            .iter()
            .rposition(|&b| b != 0)
            .map(|i| i + 1)
            .unwrap_or(0);
        &bytes[..end]
    };

    if significant.is_empty() {
        return Ok(Term::int(0));
    }

    // `from_bytes_be` expects big-endian bytes.
    let big_endian_bytes: Vec<u8> = if big_endian {
        significant.to_vec()
    } else {
        let mut v = significant.to_vec();
        v.reverse();
        v
    };

    let n = NumBigInt::from_bytes_be(Sign::Plus, &big_endian_bytes);
    Ok(Term::bigint_or_int(n))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_decode_unsigned<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    has_endianness: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let prepared = (|| {
        let big_endian = if has_endianness {
            let endian = args
                .with_term_ref(1, |value| value.as_atom())
                .map_err(crate::arith::selected_access_exception)?
                .map_err(crate::arith::selected_projection_exception)?
                .ok_or(ExceptionSpec::Badarg)?;
            match endian.as_str() {
                "big" => true,
                "little" => false,
                _ => return Err(ExceptionSpec::Badarg),
            }
        } else {
            true
        };
        let number = args
            .with_term_ref(0, |value| {
                value.with_binary_bytes(|bytes| {
                    if big_endian {
                        let first = bytes
                            .iter()
                            .position(|byte| *byte != 0)
                            .unwrap_or(bytes.len());
                        let significant = &bytes[first..];
                        NumBigInt::from_bytes_be(Sign::Plus, significant)
                    } else {
                        let end = bytes
                            .iter()
                            .rposition(|byte| *byte != 0)
                            .map_or(0, |index| index + 1);
                        let significant = &bytes[..end];
                        NumBigInt::from_bytes_le(Sign::Plus, significant)
                    }
                })
            })
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?;
        Ok::<_, ExceptionSpec>(number)
    })();
    match prepared {
        Ok(number) => match call.return_built(args, &[], move |builder| {
            let integer = builder.bigint(number)?;
            builder.select(integer)
        }) {
            Ok(result) => result,
            Err(rejection) => call
                .raise(crate::arith::selected_install_exception(rejection))
                .expect("rejected unsigned decoding leaves the exception terminal available"),
        },
        Err(exception) => call
            .raise(exception)
            .expect("invalid unsigned decoding leaves the exception terminal available"),
    }
}

/// Decode a whole-byte binary using OTP's default big-endian byte order.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "decode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_decode_unsigned_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_decode_unsigned(call, args, false)
}

/// Decode a whole-byte binary using the requested big or little byte order.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "decode_unsigned", arity = 2, cost = 1)]
pub fn bif_binary_decode_unsigned_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_decode_unsigned(call, args, true)
}

/// Parse the `big` / `little` endianness atom argument.
///
/// Returns `true` for `big`, `false` for `little`.  Raises `badarg` for
/// anything else -- including non-atom terms.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_endianness(endianness: &Term) -> Result<bool, Exception> {
    match endianness.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "big" => Ok(true),
            "little" => Ok(false),
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// binary:list_to_bin/1
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/binary.erl` (~line 427):
// ```erlang
// -spec list_to_bin(ByteList) -> binary() when ByteList :: iolist().
// list_to_bin(_) -> erlang:nif_error(undef).
// ```
// It is a NIF stub in OTP that delegates directly to the same C implementation
// as `erlang:list_to_binary/1`. In DREAM, we call our existing `list_to_binary`
// logic directly.
//
// The top-level argument must be a list, though its final improper tail may
// be a whole-byte binary. A bare binary is not accepted.

/// `binary:list_to_bin(IoList) -> binary()`.
///
/// Works exactly like `erlang:list_to_binary/1`.  The input must be an iolist
/// (a list of bytes, binaries, and nested iolists, optionally ending in a
/// binary tail); a bare binary at the top level is `badarg`.
///
/// OTP source: `lib/stdlib/src/binary.erl` `list_to_bin/1` (~line 427):
/// `list_to_bin(_) -> erlang:nif_error(undef)` -- NIF delegating to
/// `erlang:list_to_binary/1`'s C path.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "list_to_bin", arity = 1, cost = 1)]
pub fn bif_binary_list_to_bin_1(iolist: Term) -> Result<Term, Exception> {
    // Delegate directly to the erlang:list_to_binary inner function.
    crate::stdlib::bif_list_to_binary_inner(iolist)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "list_to_bin", arity = 1, cost = 1)]
pub fn bif_binary_list_to_bin_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(
        crate::stdlib::start_list_to_binary_selected(),
    )
}

// ---------------------------------------------------------------------------
// binary:longest_common_suffix/1
// ---------------------------------------------------------------------------
//
// OTP source: `erts/emulator/beam/erl_bif_binary.c`
// `binary_longest_common_suffix_1` (~line 2282):
//   `return start_longest_common(BIF_P, BIF_ARG_1, DIRECTION_SUFFIX);`
//
// Algorithm (suffix): compare bytes from the *end* of each binary backwards.
// `start_longest_common` with `DIRECTION_SUFFIX` finds the longest common
// suffix of all binaries in the list.
//
// Semantics (verified against OTP 29.0.5, not the earlier mistaken note):
// - Input must be a proper list of binaries (non-binary element -> badarg).
// - Empty list `[]` is BADARG (matches `longest_common_prefix([])`). Both
//   raise `badarg`; neither returns 0. (Probed: both `binary:longest_common_
//   suffix([])` and `binary:longest_common_prefix([])` -> `** badarg`.)
// - Single-element list returns that binary's length (the entire binary is
//   trivially its own suffix with itself).
// - Empty binary in the list: suffix is 0.

/// `binary:longest_common_suffix(Binaries) -> non_neg_integer()`.
///
/// Returns the length (in bytes) of the longest common suffix of all binaries
/// in `Binaries`.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_longest_common_suffix_1` (~line 2282).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "binary",
    name = "longest_common_suffix",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_binary_longest_common_suffix_1(bins: Term) -> Result<NativeOutcome, Exception> {
    start_longest_common(bins, CommonDirection::Suffix)
}

/// Selected lexical `binary:longest_common_suffix/1` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "binary",
    name = "longest_common_suffix",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_binary_longest_common_suffix_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_longest_common(
        CommonDirection::Suffix,
    ))
}

// ---------------------------------------------------------------------------
// binary:referenced_byte_size/1
// ---------------------------------------------------------------------------
//
// OTP source: `erts/emulator/beam/erl_bif_binary.c`
// `binary_referenced_byte_size_1` (~line 2508):
//   For a sub-binary: returns the `orig_size` of the underlying refc binary.
//   For a heap binary: returns `BYTE_SIZE(size)` (the binary's own byte size).
//   Non-bitstring argument: badarg. Although the public Erlang type spec says
//   `binary()`, the BIF intentionally accepts partial-byte bitstrings too.
//
// The selected resident owner validates the binary window and reports its
// retained lease charge, or the complete-byte count of an inline bitstring.

/// `binary:referenced_byte_size(Bitstring) -> non_neg_integer()`.
///
/// For an ordinary binary, returns its byte size. For a small extracted
/// partial-byte value, returns the complete-byte count (flooring the final
/// partial byte). A large sub-bitstring returns its backing allocation's byte
/// size. This partial-byte behavior is source-confirmed even though OTP's
/// public `binary()` spec does not advertise it.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_referenced_byte_size_1` (~line 2508).
///
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "binary", name = "referenced_byte_size", arity = 1, cost = 1)]
pub fn bif_binary_referenced_byte_size_1(binary: Term) -> Result<Term, Exception> {
    binary
        .bitstring_referenced_byte_size()
        .map(|size| Term::int(size as i64))
        .ok_or_else(Exception::badarg_no_interner)
}

/// Return the exact retained allocation size without borrowing binary bytes.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "binary", name = "referenced_byte_size", arity = 1, cost = 1)]
pub fn bif_binary_referenced_byte_size_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let size = match args.with_term_ref(0, |binary| binary.bitstring_referenced_byte_size()) {
        Ok(Ok(Some(size))) => match i64::try_from(size) {
            Ok(size) => size,
            Err(_) => {
                return call
                    .raise(ExceptionSpec::SystemLimit)
                    .expect("oversized binary projection leaves the exception terminal available");
            }
        },
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("non-bitstring leaves the exception terminal available");
        }
        Ok(Err(rejection)) => {
            return call
                .raise(crate::arith::selected_projection_exception(rejection))
                .expect("rejected binary projection leaves the exception terminal available");
        }
        Err(rejection) => {
            return call
                .raise(crate::arith::selected_access_exception(rejection))
                .expect("rejected binary argument leaves the exception terminal available");
        }
    };
    match call.return_built(args, &[], move |builder| {
        let value = builder.signed_integer(size)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected binary size return leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    fn bin(s: &[u8]) -> Term {
        Term::binary(s.to_vec())
    }

    fn global_opt() -> Term {
        Term::cons(atom_named("global"), Term::nil())
    }

    fn list_of_bins(bins: &[&[u8]]) -> Term {
        bins.iter()
            .rev()
            .fold(Term::nil(), |acc, &b| Term::cons(bin(b), acc))
    }

    fn finish_native(mut outcome: NativeOutcome) -> Term {
        loop {
            match outcome {
                NativeOutcome::Return(term) => return term,
                NativeOutcome::Yielding(mut continuation) => match continuation.resume() {
                    YieldingBifStep::Yielded { .. } => {
                        outcome = NativeOutcome::Yielding(continuation);
                    }
                    YieldingBifStep::Complete { result, .. } => {
                        return result.expect("native continuation completes");
                    }
                },
                _ => panic!("unexpected native outcome"),
            }
        }
    }

    fn compile_pattern(pattern: Term) -> Result<Term, Exception> {
        crate::stdlib::with_test_reference_env(|env| {
            bif_binary_compile_pattern_1_inner(env, pattern)
        })
    }

    // -----------------------------------------------------------------------
    // compile_pattern/1 -- shape tests
    // -----------------------------------------------------------------------

    /// Single binary -> `{bm, MagicRef}` (`is_reference(element(2, cp))` true).
    ///
    /// OTP: `binary:compile_pattern(<<"rain">>)` -> `{bm, #Ref<...>}`.
    /// `erl_bif_binary.c` `do_binary_match_compile` ~line 1067: single binary
    /// takes the BM path and tags the result `am_bm`.
    #[test]
    fn compile_pattern_single_binary_shape() {
        let cp = compile_pattern(bin(b"rain")).unwrap();
        let ReprView::Tuple(items) = cp.view() else {
            panic!("expected tuple");
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], atom_named("bm"));
        assert!(
            items[1].is_reference(),
            "cp() element 2 must be a reference"
        );
    }

    /// Multi-pattern list -> `{ac, MagicRef}` (`is_reference(element(2, cp))`).
    ///
    /// OTP: `binary:compile_pattern([<<"foo">>, <<"bar">>])` -> `{ac, #Ref<...>}`.
    /// `erl_bif_binary.c` ~line 1095: list of N>1 binaries takes the AC path.
    #[test]
    fn compile_pattern_multi_pattern_shape() {
        let pat = list_of_bins(&[b"foo", b"bar"]);
        let cp = compile_pattern(pat).unwrap();
        let ReprView::Tuple(items) = cp.view() else {
            panic!("expected tuple");
        };
        assert_eq!(items[0], atom_named("ac"));
        assert!(
            items[1].is_reference(),
            "cp() element 2 must be a reference"
        );
    }

    /// Empty binary pattern is badarg.
    ///
    /// OTP: `binary:compile_pattern(<<>>)` raises `{error, badarg}`.
    /// `erl_bif_binary.c` ~line 1044: `characters == 0` -> `goto badarg`.
    #[test]
    fn compile_pattern_empty_binary_is_badarg() {
        assert!(compile_pattern(bin(b"")).is_err());
    }

    /// Empty list `[]` is badarg.
    #[test]
    fn compile_pattern_empty_list_is_badarg() {
        assert!(compile_pattern(Term::nil()).is_err());
    }

    /// List containing an empty binary is badarg.
    #[test]
    fn compile_pattern_list_with_empty_binary_is_badarg() {
        let pat = list_of_bins(&[b"ok", b""]);
        assert!(compile_pattern(pat).is_err());
    }

    // -----------------------------------------------------------------------
    // compile_pattern/1 + match/2 -- round-trip
    // -----------------------------------------------------------------------

    /// Single-pattern compiled search: found.
    ///
    /// OTP: `binary:match(<<"the rain in Spain">>, binary:compile_pattern(<<"rain">>))`
    /// -> `{4, 4}`.
    #[test]
    fn compiled_single_match_found() {
        let cp = compile_pattern(bin(b"rain")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"the rain in Spain"), cp).unwrap();
        assert_eq!(result, Term::tuple(vec![Term::int(4), Term::int(4)]));
    }

    /// Single-pattern compiled search: not found.
    #[test]
    fn compiled_single_match_not_found() {
        let cp = compile_pattern(bin(b"xyz")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"hello world"), cp).unwrap();
        assert_eq!(result, atom_named("nomatch"));
    }

    // -----------------------------------------------------------------------
    // Multi-pattern AC correctness -- the case naive scan miscomputes
    // -----------------------------------------------------------------------

    /// Overlapping-prefix multi-pattern: `"ab"` and `"abc"` in `"xabcy"`.
    ///
    /// OTP returns the LONGEST match at the leftmost start position regardless
    /// of declaration order (POSIX leftmost-longest). `"abc"` (length 3) starts
    /// at position 1 and is longer than `"ab"`, so it wins. After consuming it
    /// the next search position is 4; neither pattern matches again.
    ///
    /// Probed against OTP 29.0.5:
    /// `binary:matches(<<"xabcy">>, [<<"ab">>, <<"abc">>])` -> `[{1,3}]`.
    /// (A `LeftmostFirst` automaton would instead return `[{1,2}]` -- the
    /// earliest-declared pattern -- which is the divergence this regression
    /// pins shut.)
    #[test]
    fn multi_overlapping_prefixes_ac() {
        let pat = list_of_bins(&[b"ab", b"abc"]);
        let cp = compile_pattern(pat).unwrap();
        let result = bif_binary_matches_2_inner(bin(b"xabcy"), cp).unwrap();
        let expected = build_list(vec![Term::tuple(vec![Term::int(1), Term::int(3)])]);
        assert_eq!(result, expected);
    }

    /// Two distinct non-overlapping patterns both appear in the haystack.
    ///
    /// OTP: `binary:matches(<<"foobarfoo">>, [<<"foo">>, <<"bar">>])`
    /// -> `[{0,3},{3,3},{6,3}]`.
    #[test]
    fn multi_both_patterns_match() {
        let pat = list_of_bins(&[b"foo", b"bar"]);
        let cp = compile_pattern(pat).unwrap();
        let result = bif_binary_matches_2_inner(bin(b"foobarfoo"), cp).unwrap();
        let expected = build_list(vec![
            Term::tuple(vec![Term::int(0), Term::int(3)]),
            Term::tuple(vec![Term::int(3), Term::int(3)]),
            Term::tuple(vec![Term::int(6), Term::int(3)]),
        ]);
        assert_eq!(result, expected);
    }

    /// Pattern present in input.
    #[test]
    fn compiled_pattern_found_in_input() {
        let cp = compile_pattern(bin(b"ell")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"hello"), cp).unwrap();
        assert_eq!(result, Term::tuple(vec![Term::int(1), Term::int(3)]));
    }

    /// Pattern not present in input.
    #[test]
    fn compiled_pattern_absent_from_input() {
        let cp = compile_pattern(bin(b"xyz")).unwrap();
        let result = bif_binary_match_2_inner(bin(b"hello"), cp).unwrap();
        assert_eq!(result, atom_named("nomatch"));
    }

    // -----------------------------------------------------------------------
    // split regression
    // -----------------------------------------------------------------------

    /// `binary:split(<<"a,b,c">>, <<",">>)` -> `[<<"a">>, <<"b,c">>]`.
    #[test]
    fn split_2_basic() {
        let result = bif_binary_split_2_inner(bin(b"a,b,c"), bin(b",")).unwrap();
        let expected = build_list(vec![bin(b"a"), bin(b"b,c")]);
        assert_eq!(result, expected);
    }

    /// `binary:split(<<"a,b,c">>, <<",">>, [global])` -> `[<<"a">>,<<"b">>,<<"c">>]`.
    #[test]
    fn split_3_global() {
        let result = bif_binary_split_3_inner(bin(b"a,b,c"), bin(b","), global_opt()).unwrap();
        let expected = build_list(vec![bin(b"a"), bin(b"b"), bin(b"c")]);
        assert_eq!(result, expected);
    }

    // -----------------------------------------------------------------------
    // binary:join/2
    // -----------------------------------------------------------------------

    fn little_opt() -> Term {
        atom_named("little")
    }

    /// `binary:join([<<"a">>, <<"b">>, <<"c">>], <<", ">>) -> <<"a, b, c">>`.
    ///
    /// OTP: `lib/stdlib/src/binary.erl` `join/2` ~line 1117.
    #[test]
    fn join_2_basic() {
        let parts = list_of_bins(&[b"a", b"b", b"c"]);
        let result = finish_native(bif_binary_join_2_inner(parts, bin(b", ")).unwrap());
        assert_eq!(result, bin(b"a, b, c"));
    }

    /// `binary:join([], <<"sep">>) -> <<>>`.
    ///
    /// OTP: `join([], Separator) when is_binary(Separator) -> <<>>`.
    #[test]
    fn join_2_empty_list() {
        let result = finish_native(bif_binary_join_2_inner(Term::nil(), bin(b"sep")).unwrap());
        assert_eq!(result, bin(b""));
    }

    /// `binary:join([<<"alone">>], <<", ">>) -> <<"alone">>`.
    ///
    /// OTP: `join([H], Separator) ... -> H`.
    #[test]
    fn join_2_single_element() {
        let parts = list_of_bins(&[b"alone"]);
        let result = finish_native(bif_binary_join_2_inner(parts, bin(b", ")).unwrap());
        assert_eq!(result, bin(b"alone"));
    }

    /// Non-binary element in list is badarg.
    #[test]
    fn join_2_non_binary_element_is_badarg() {
        let list = Term::cons(Term::int(42), Term::nil());
        assert!(bif_binary_join_2_inner(list, bin(b",")).is_err());
    }

    /// Non-binary separator is badarg.
    #[test]
    fn join_2_non_binary_separator_is_badarg() {
        let parts = list_of_bins(&[b"a", b"b"]);
        assert!(bif_binary_join_2_inner(parts, Term::int(0)).is_err());
    }

    #[test]
    fn join_2_yields_at_the_bounded_copy_budget() {
        let large = Term::binary(vec![b'a'; JOIN_UNITS_PER_SLICE + 1]);
        let parts = Term::cons(large, Term::cons(bin(b"b"), Term::nil()));
        let NativeOutcome::Yielding(mut continuation) =
            bif_binary_join_2_inner(parts, Term::binary(Vec::new())).expect("valid join starts")
        else {
            panic!("copying beyond one activation must yield");
        };
        assert_eq!(continuation.term_root_count(), 3);
        assert_eq!(continuation.term_roots_mut().count(), 3);

        let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
            panic!("the remaining byte completes in the second activation");
        };
        let result = result.expect("valid join completes");
        let ReprView::Binary(bytes) = result.view() else {
            panic!("join result must be binary");
        };
        assert_eq!(bytes.len(), JOIN_UNITS_PER_SLICE + 2);
        assert_eq!(bytes[0], b'a');
        assert_eq!(bytes[JOIN_UNITS_PER_SLICE], b'a');
        assert_eq!(bytes[JOIN_UNITS_PER_SLICE + 1], b'b');
        assert!(reductions <= JOIN_REDUCTIONS_PER_SLICE as u32);
    }

    #[test]
    fn join_2_bounds_empty_binary_list_traversal() {
        let empty = Term::binary(Vec::new());
        let parts = (0..(JOIN_UNITS_PER_SLICE / JOIN_LIST_CELL_UNITS + 2))
            .fold(Term::nil(), |tail, _| Term::cons(empty.clone(), tail));
        assert!(matches!(
            bif_binary_join_2_inner(parts, empty),
            Ok(NativeOutcome::Yielding(_))
        ));
    }

    // -----------------------------------------------------------------------
    // binary:encode_unsigned/{1,2}
    // -----------------------------------------------------------------------

    /// `binary:encode_unsigned(0) -> <<0>>`.
    ///
    /// OTP: `get_need(0) == 1` -> one-byte encoding.
    /// `erl_bif_binary.c` ~line 2568: the function returns 1 for u == 0.
    #[test]
    fn encode_unsigned_1_zero() {
        let result = bif_binary_encode_unsigned_1_inner(Term::int(0)).unwrap();
        assert_eq!(result, bin(&[0u8]));
    }

    /// `binary:encode_unsigned(255) -> <<255>>`.
    ///
    /// OTP: single-byte value.
    #[test]
    fn encode_unsigned_1_single_byte() {
        let result = bif_binary_encode_unsigned_1_inner(Term::int(255)).unwrap();
        assert_eq!(result, bin(&[255u8]));
    }

    /// `binary:encode_unsigned(256) -> <<1, 0>>` (big endian default).
    ///
    /// OTP: `binary:encode_unsigned(256, big) -> <<1, 0>>`.
    #[test]
    fn encode_unsigned_1_two_bytes_big() {
        let result = bif_binary_encode_unsigned_1_inner(Term::int(256)).unwrap();
        assert_eq!(result, bin(&[1u8, 0u8]));
    }

    /// `binary:encode_unsigned(256, little) -> <<0, 1>>`.
    ///
    /// OTP: `binary:encode_unsigned(256, little) -> <<0, 1>>`.
    #[test]
    fn encode_unsigned_2_little_endian() {
        let result = bif_binary_encode_unsigned_2_inner(Term::int(256), little_opt()).unwrap();
        assert_eq!(result, bin(&[0u8, 1u8]));
    }

    /// Negative integer is badarg.
    ///
    /// OTP: `do_encode_unsigned` ~line 2585: `if (x < 0) goto badarg`.
    #[test]
    fn encode_unsigned_1_negative_is_badarg() {
        assert!(bif_binary_encode_unsigned_1_inner(Term::int(-1)).is_err());
    }

    /// Non-integer is badarg.
    #[test]
    fn encode_unsigned_1_non_integer_is_badarg() {
        assert!(bif_binary_encode_unsigned_1_inner(bin(b"oops")).is_err());
    }

    /// Unknown endianness atom is badarg.
    #[test]
    fn encode_unsigned_2_bad_endianness_is_badarg() {
        assert!(bif_binary_encode_unsigned_2_inner(Term::int(1), atom_named("middle")).is_err());
    }

    /// Large value that exceeds i64: encodes correctly via BigInt path.
    ///
    /// `binary:encode_unsigned(1 bsl 64)` -> `<<1, 0, 0, 0, 0, 0, 0, 0, 0>>`.
    #[test]
    fn encode_unsigned_1_bigint_value() {
        use num_bigint::BigInt as NumBigInt;
        let big = NumBigInt::from(1u64) << 64u32;
        let result = bif_binary_encode_unsigned_1_inner(Term::bigint_or_int(big)).unwrap();
        let expected: Vec<u8> = std::iter::once(1u8)
            .chain(std::iter::repeat_n(0u8, 8))
            .collect();
        assert_eq!(result, bin(&expected));
    }

    // -----------------------------------------------------------------------
    // binary:decode_unsigned/{1,2}
    // -----------------------------------------------------------------------

    /// `binary:decode_unsigned(<<>>) -> 0`.
    ///
    /// OTP: `do_decode_unsigned` ~line 2698: empty binary -> `make_small(0)`.
    #[test]
    fn decode_unsigned_1_empty() {
        let result = bif_binary_decode_unsigned_1_inner(bin(b"")).unwrap();
        assert_eq!(result, Term::int(0));
    }

    /// `binary:decode_unsigned(<<7>>) -> 7`.
    ///
    /// OTP docs example 1.
    #[test]
    fn decode_unsigned_1_single_byte() {
        let result = bif_binary_decode_unsigned_1_inner(bin(&[7u8])).unwrap();
        assert_eq!(result, Term::int(7));
    }

    /// `binary:decode_unsigned(<<1, 0>>) -> 256` (big endian default).
    ///
    /// OTP docs example 2: `binary:decode_unsigned(<<1,0>>) -> 256`.
    #[test]
    fn decode_unsigned_1_two_bytes_big() {
        let result = bif_binary_decode_unsigned_1_inner(bin(&[1u8, 0u8])).unwrap();
        assert_eq!(result, Term::int(256));
    }

    /// `binary:decode_unsigned(<<0, 1>>, little) -> 256`.
    ///
    /// OTP: LSB first.
    #[test]
    fn decode_unsigned_2_little_endian() {
        let result = bif_binary_decode_unsigned_2_inner(bin(&[0u8, 1u8]), little_opt()).unwrap();
        assert_eq!(result, Term::int(256));
    }

    /// `binary:decode_unsigned(<<169, 138, 199>>) -> 11111111`.
    ///
    /// OTP docs example 3.
    #[test]
    fn decode_unsigned_1_three_bytes() {
        let result = bif_binary_decode_unsigned_1_inner(bin(&[169u8, 138u8, 199u8])).unwrap();
        assert_eq!(result, Term::int(11_111_111));
    }

    /// Leading zero bytes are stripped: `<<0, 0, 1>> -> 1`.
    ///
    /// OTP: `do_decode_unsigned` strips leading zeroes before constructing the
    /// integer (`while (size && *bytes == 0) { ++bytes; --size; }`).
    #[test]
    fn decode_unsigned_1_leading_zeros_stripped() {
        let result = bif_binary_decode_unsigned_1_inner(bin(&[0u8, 0u8, 1u8])).unwrap();
        assert_eq!(result, Term::int(1));
    }

    /// Non-binary input is badarg.
    #[test]
    fn decode_unsigned_1_non_binary_is_badarg() {
        assert!(bif_binary_decode_unsigned_1_inner(Term::int(42)).is_err());
    }

    /// Round-trip: encode then decode gives back the original value.
    ///
    /// OTP: `binary:decode_unsigned(binary:encode_unsigned(N)) == N` for any
    /// non-negative integer N.
    #[test]
    fn encode_decode_round_trip() {
        for n in [0i64, 1, 127, 128, 255, 256, 65535, 65536, i64::MAX] {
            let encoded = bif_binary_encode_unsigned_1_inner(Term::int(n)).unwrap();
            let decoded = bif_binary_decode_unsigned_1_inner(encoded).unwrap();
            assert_eq!(decoded, Term::int(n), "round-trip failed for {n}");
        }
    }

    /// Little-endian round-trip.
    #[test]
    fn encode_decode_round_trip_little() {
        for n in [0i64, 1, 256, 65536, i64::MAX] {
            let encoded = bif_binary_encode_unsigned_2_inner(Term::int(n), little_opt()).unwrap();
            let decoded = bif_binary_decode_unsigned_2_inner(encoded, little_opt()).unwrap();
            assert_eq!(decoded, Term::int(n), "round-trip failed for {n}");
        }
    }

    // -----------------------------------------------------------------------
    // binary:list_to_bin/1
    // -----------------------------------------------------------------------

    /// `binary:list_to_bin([97, 98, 99]) -> <<"abc">>`.
    ///
    /// OTP: `binary:list_to_bin` works exactly like `erlang:list_to_binary`.
    /// `lib/stdlib/src/binary.erl` `list_to_bin/1` (~line 427).
    #[test]
    fn list_to_bin_flat_bytes() {
        let items = vec![
            Term::int(b'a' as i64),
            Term::int(b'b' as i64),
            Term::int(b'c' as i64),
        ];
        let list_term = items
            .into_iter()
            .rev()
            .fold(Term::nil(), |acc, t| Term::cons(t, acc));
        let result = bif_binary_list_to_bin_1_inner(list_term).unwrap();
        assert_eq!(result, bin(b"abc"));
    }

    /// Empty iolist produces an empty binary.
    #[test]
    fn list_to_bin_empty_list_produces_empty_binary() {
        let result = bif_binary_list_to_bin_1_inner(Term::nil()).unwrap();
        assert_eq!(result, bin(b""));
    }

    /// Nested iolist: `[<<"a">>, [<<"b">>, <<"c">>]]` -> `<<"abc">>`.
    #[test]
    fn list_to_bin_nested_iolist() {
        let inner = Term::cons(bin(b"b"), Term::cons(bin(b"c"), Term::nil()));
        let outer = Term::cons(bin(b"a"), Term::cons(inner, Term::nil()));
        let result = bif_binary_list_to_bin_1_inner(outer).unwrap();
        assert_eq!(result, bin(b"abc"));
    }

    /// Bare binary at the top level is badarg (unlike `erlang:iolist_to_binary`).
    ///
    /// OTP: `binary:list_to_bin` mirrors `erlang:list_to_binary` which requires
    /// a list at the top frame.
    #[test]
    fn list_to_bin_bare_binary_is_badarg() {
        assert!(bif_binary_list_to_bin_1_inner(bin(b"abc")).is_err());
    }

    // -----------------------------------------------------------------------
    // binary:longest_common_suffix/1
    // -----------------------------------------------------------------------

    /// `binary:longest_common_suffix([<<"a">>, <<"b">>])` -> `0`.
    ///
    /// OTP: no common bytes at the end.
    #[test]
    fn longest_common_suffix_no_common() {
        let l = list_of_bins(&[b"a", b"b"]);
        let result = finish_native(bif_binary_longest_common_suffix_1_inner(l).unwrap());
        assert_eq!(result, Term::int(0));
    }

    /// `binary:longest_common_suffix([<<"xab">>, <<"ab">>, <<"b">>])` -> `1`.
    ///
    /// OTP: only `b` is common at the end of all three.
    #[test]
    fn longest_common_suffix_one_byte() {
        let l = list_of_bins(&[b"xab", b"ab", b"b"]);
        let result = finish_native(bif_binary_longest_common_suffix_1_inner(l).unwrap());
        assert_eq!(result, Term::int(1));
    }

    /// `binary:longest_common_suffix([<<"foosuffix">>, <<"barsuffix">>])` -> `6`.
    ///
    /// OTP: 6-byte common suffix `"suffix"`.
    #[test]
    fn longest_common_suffix_multi_byte() {
        let l = list_of_bins(&[b"foosuffix", b"barsuffix"]);
        let result = finish_native(bif_binary_longest_common_suffix_1_inner(l).unwrap());
        assert_eq!(result, Term::int(6));
    }

    /// `binary:longest_common_suffix([<<"abc">>, <<"abc">>])` -> `3` (full match).
    #[test]
    fn longest_common_suffix_full_match() {
        let l = list_of_bins(&[b"abc", b"abc"]);
        let result = finish_native(bif_binary_longest_common_suffix_1_inner(l).unwrap());
        assert_eq!(result, Term::int(3));
    }

    /// Empty binary in the list: common suffix is 0.
    ///
    /// OTP: the min_len is 0 so the loop never runs.
    #[test]
    fn longest_common_suffix_empty_binary_yields_zero() {
        let l = list_of_bins(&[b"abc", b""]);
        let result = finish_native(bif_binary_longest_common_suffix_1_inner(l).unwrap());
        assert_eq!(result, Term::int(0));
    }

    /// Empty list is badarg (matches `longest_common_prefix([])`).
    ///
    /// Probed against OTP 29.0.5: `binary:longest_common_suffix([])` raises
    /// `** exception error: bad argument`. The earlier "returns 0" note was
    /// wrong; this regression pins the corrected behaviour.
    #[test]
    fn longest_common_suffix_empty_list_is_badarg() {
        assert!(bif_binary_longest_common_suffix_1_inner(Term::nil()).is_err());
    }

    /// Non-binary element in list is badarg.
    #[test]
    fn longest_common_suffix_non_binary_element_is_badarg() {
        let l = Term::cons(Term::int(42), Term::nil());
        assert!(bif_binary_longest_common_suffix_1_inner(l).is_err());
    }

    // -----------------------------------------------------------------------
    // binary:referenced_byte_size/1
    // -----------------------------------------------------------------------

    /// `binary:referenced_byte_size(<<"hello">>)` -> `5`.
    ///
    /// OTP: for a heap binary, returns the byte size (BYTE_SIZE(size)).
    /// DREAM's ordinary binary has no larger retained root, so it returns its
    /// own byte size.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_binary.c`
    /// `binary_referenced_byte_size_1` (~line 2508): if `br == NULL` (heap
    /// binary), returns `BYTE_SIZE(size)`.
    #[test]
    fn referenced_byte_size_basic() {
        let result = bif_binary_referenced_byte_size_1_inner(bin(b"hello")).unwrap();
        assert_eq!(result, Term::int(5));
    }

    /// Empty binary -> `0`.
    #[test]
    fn referenced_byte_size_empty() {
        let result = bif_binary_referenced_byte_size_1_inner(bin(b"")).unwrap();
        assert_eq!(result, Term::int(0));
    }

    /// Non-bitstring is badarg.
    ///
    /// OTP: `is_not_bitstring(BIF_ARG_1)` -> `BIF_ERROR(BIF_P, BADARG)`.
    #[test]
    fn referenced_byte_size_non_bitstring_is_badarg() {
        assert!(bif_binary_referenced_byte_size_1_inner(Term::int(42)).is_err());
    }

    /// `referenced_byte_size/1` and `byte_size/1` agree on an ordinary binary.
    #[test]
    fn referenced_byte_size_equals_byte_size_on_an_ordinary_binary() {
        // 100-byte binary: referenced_byte_size must return 100.
        let bytes: Vec<u8> = (0u8..100).collect();
        let t = Term::binary(bytes);
        let result = bif_binary_referenced_byte_size_1_inner(t).unwrap();
        assert_eq!(result, Term::int(100));
    }

    #[test]
    fn referenced_byte_size_reports_large_subbinary_root() {
        let parent = Term::binary(vec![7; 1024]);
        let large = parent.binary_subrange(100, 128).expect("valid subrange");
        let small = parent.binary_subrange(100, 64).expect("valid subrange");

        assert_eq!(
            bif_binary_referenced_byte_size_1_inner(large).unwrap(),
            Term::int(1024)
        );
        assert_eq!(
            bif_binary_referenced_byte_size_1_inner(small).unwrap(),
            Term::int(64)
        );
    }

    #[test]
    fn referenced_byte_size_accepts_partial_bitstrings_at_the_otp_threshold() {
        let parent = Term::binary(vec![0xA5; 1024]);
        let small = parent
            .bitstring_subrange(5, 511)
            .expect("valid small bit range");
        let boundary = parent
            .bitstring_subrange(5, 512)
            .expect("valid boundary range");
        let large = parent
            .bitstring_subrange(5, 513)
            .expect("valid large bit range");

        assert_eq!(
            bif_binary_referenced_byte_size_1_inner(small).unwrap(),
            Term::int(63)
        );
        assert_eq!(
            bif_binary_referenced_byte_size_1_inner(boundary).unwrap(),
            Term::int(64)
        );
        assert_eq!(
            bif_binary_referenced_byte_size_1_inner(large).unwrap(),
            Term::int(1024)
        );
    }

    // -----------------------------------------------------------------------
    // binary:copy/2 -- the system_limit boundary
    //
    // `do_binary_copy` reads N with `term_to_Uint` (so up to 2^64-1; wider is
    // badarg) and rejects a result whose BIT length would reach ERTS_UINT_MAX
    // with system_limit. Probed on the pinned OTP 29.0.5:
    //   binary:copy(<<0,1>>, 1 bsl 62) -> system_limit
    //   binary:copy(<<0,1>>, 1 bsl 70) -> badarg
    //   binary:copy(<<>>,    99)       -> <<>>
    //   binary:copy(<<0>>,   0)        -> <<>>
    //   binary:copy(<<0>>,   -1)       -> badarg
    // -----------------------------------------------------------------------

    fn reason_atom(e: &Exception) -> Option<String> {
        match e.value.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
            _ => None,
        }
    }

    #[test]
    fn binary_copy_2_overflowing_result_is_system_limit() {
        // 2 bytes = 16 bits; u64::MAX / 16 is just under 2^60, so 2^62 is past
        // the limit. Nothing is allocated -- the bound is checked first.
        let err = bif_binary_copy_2_inner(bin(&[0, 1]), Term::int(1i64 << 62))
            .expect_err("an unbuildable copy must raise");
        assert_eq!(reason_atom(&err).as_deref(), Some("system_limit"));
    }

    #[test]
    fn binary_copy_2_count_past_uint_is_badarg() {
        // `term_to_Uint` fails past 2^64-1, which is badarg rather than
        // system_limit -- the argument never became a count at all.
        let huge = Term::bigint(num_bigint::BigInt::from(1u8) << 70);
        let err =
            bif_binary_copy_2_inner(bin(&[0, 1]), huge).expect_err("a count past Uint must raise");
        assert_eq!(reason_atom(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn binary_copy_2_bignum_count_within_uint_is_system_limit() {
        // A bignum count that DOES fit Uint reaches the limit check, so it is
        // system_limit -- not the badarg a strict small-int-only parse gave.
        let big = Term::bigint(num_bigint::BigInt::from(1u8) << 62);
        let err =
            bif_binary_copy_2_inner(bin(&[0, 1]), big).expect_err("an unbuildable copy must raise");
        assert_eq!(reason_atom(&err).as_deref(), Some("system_limit"));
    }

    #[test]
    fn binary_copy_2_empty_source_or_zero_count_is_empty() {
        assert_eq!(
            bif_binary_copy_2_inner(bin(b""), Term::int(99)).unwrap(),
            Term::binary(Vec::new())
        );
        assert_eq!(
            bif_binary_copy_2_inner(bin(&[0]), Term::int(0)).unwrap(),
            Term::binary(Vec::new())
        );
    }

    #[test]
    fn binary_copy_2_negative_count_is_badarg() {
        let err = bif_binary_copy_2_inner(bin(&[0]), Term::int(-1))
            .expect_err("a negative count must raise");
        assert_eq!(reason_atom(&err).as_deref(), Some("badarg"));
    }
}
