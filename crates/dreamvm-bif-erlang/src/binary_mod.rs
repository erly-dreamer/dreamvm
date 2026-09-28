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

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use num_bigint::{BigInt as NumBigInt, Sign};

use dreamvm_bif_traits::EnvOps;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, TermIntegerSignMagnitude};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::extra_reductions::charge_extra_reductions;
use dreamvm_error::{Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{MagicPayload, ReprOwned, ReprView, Term};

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
    ac: AhoCorasick,
    /// Pattern byte lengths indexed by AC pattern id.  Required to emit
    /// `{Start, Length}` pairs that match OTP's output shape.
    pat_lens: Vec<usize>,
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
        let pat_lens: Vec<usize> = patterns.iter().map(|p| p.len()).collect();
        let ac = AhoCorasickBuilder::new()
            .match_kind(MatchKind::LeftmostLongest)
            .build(patterns)
            .ok()?;
        Some(Arc::new(Self { ac, pat_lens, tag }))
    }

    /// Find matches in `haystack`, returning `(start, length)` pairs.
    ///
    /// When `global` is `false`, stops after the first match.
    fn find_matches(&self, haystack: &[u8], global: bool) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for m in self.ac.find_iter(haystack) {
            let len = self.pat_lens[m.pattern().as_usize()];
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

/// Decompose the compile_pattern argument into a tag and raw byte patterns.
///
/// Single binary -> `("bm", [bytes])`.
/// List of 1     -> `("bm", [bytes])`.
/// List of N>=2  -> `("ac", [bytes, ...])`.
/// Any empty or malformed input -> `Err(badarg)`.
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
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 2, cost = 1)]
pub fn bif_binary_split_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &Term::nil())
}

/// `binary:split(Subject, Pattern, Options) -> Parts`.
///
/// Options: `global`, `trim`, `trim_all`.
/// `{scope, _}` is not yet supported (badarg).
#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 3, cost = 1)]
pub fn bif_binary_split_3(subject: Term, pattern: Term, options: Term) -> Result<Term, Exception> {
    split_inner(&subject, &pattern, &options)
}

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

// ---------------------------------------------------------------------------
// binary:match/{2,3}
// ---------------------------------------------------------------------------

/// `binary:match(Subject, Pattern) -> {Start, Length} | nomatch`.
#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 2, cost = 1)]
pub fn bif_binary_match_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    match_inner(&subject, &pattern, &Term::nil())
}

#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 3, cost = 1)]
pub fn bif_binary_match_3(subject: Term, pattern: Term, options: Term) -> Result<Term, Exception> {
    match_inner(&subject, &pattern, &options)
}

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

// ---------------------------------------------------------------------------
// binary:matches/{2,3}
// ---------------------------------------------------------------------------

/// `binary:matches(Subject, Pattern) -> [{Start, Length}]`.
#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 2, cost = 1)]
pub fn bif_binary_matches_2(subject: Term, pattern: Term) -> Result<Term, Exception> {
    matches_inner(&subject, &pattern, &Term::nil())
}

#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 3, cost = 1)]
pub fn bif_binary_matches_3(
    subject: Term,
    pattern: Term,
    options: Term,
) -> Result<Term, Exception> {
    matches_inner(&subject, &pattern, &options)
}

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

// ---------------------------------------------------------------------------
// binary:bin_to_list/1
// ---------------------------------------------------------------------------

/// `binary:bin_to_list(Subject) -> [byte()]`.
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
// Pure Erlang over `binary_to_list/3` (a BIF) -- DREAM implements it natively
// to keep the whole `binary:` surface off the autoload path.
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
// binary:encode_hex/{1,2}, binary:decode_hex/1
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/binary.erl` `encode_hex/{1,2}` (~line 939) and
// `decode_hex/1` (~line 1073). Pure Erlang in OTP; DREAM implements them
// natively to keep the `binary:` surface off the autoload path.
//
// Semantics (verified against OTP 29.0.5):
//   encode_hex(Bin)              -> encode_hex(Bin, uppercase) (DEFAULT is
//                                   uppercase: `encode_hex(<<"foo">>)` ==
//                                   <<"666F6F">>).
//   encode_hex(Bin, uppercase)   -> hex digits A-F.
//   encode_hex(Bin, lowercase)   -> hex digits a-f.
//   encode_hex(_, OtherCase)     -> badarg.
//   encode_hex(NonBinary, _)     -> badarg.
//   decode_hex(Bin)              -> the decoded bytes; accepts BOTH cases.
//     byte_size(Bin) odd         -> badarg.
//     any non-hex character      -> badarg.

/// `binary:encode_hex(Bin) -> binary()`. Defaults to **uppercase**.
///
/// OTP source: `lib/stdlib/src/binary.erl` `encode_hex/1` (~line 939):
/// `encode_hex(Bin) when is_binary(Bin) -> encode_hex(Bin, uppercase)`.
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_hex", arity = 1, cost = 1)]
pub fn bif_binary_encode_hex_1(bin: Term) -> Result<Term, Exception> {
    encode_hex_inner(&bin, true)
}

/// `binary:encode_hex(Bin, Case) -> binary()`, `Case :: uppercase | lowercase`.
///
/// OTP source: `lib/stdlib/src/binary.erl` `encode_hex/2` (~line 957).
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_hex", arity = 2, cost = 1)]
pub fn bif_binary_encode_hex_2(bin: Term, case: Term) -> Result<Term, Exception> {
    let uppercase = match case.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "uppercase" => true,
            "lowercase" => false,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    encode_hex_inner(&bin, uppercase)
}

fn encode_hex_inner(bin: &Term, uppercase: bool) -> Result<Term, Exception> {
    let bytes = match bin.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let digits: &[u8; 16] = if uppercase {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(digits[(b >> 4) as usize]);
        out.push(digits[(b & 0x0f) as usize]);
    }
    Ok(Term::binary(out))
}

/// `binary:decode_hex(Bin) -> binary()`.
///
/// Decodes a hex-encoded binary. Accepts upper- and lower-case digits. An odd
/// byte size or any non-hex character raises `badarg`.
///
/// OTP source: `lib/stdlib/src/binary.erl` `decode_hex/1` (~line 1073):
/// `decode_hex(Data) when byte_size(Data) rem 2 =:= 0 -> ...; decode_hex(_) ->
/// badarg`. The `unhex/1` table accepts `0-9`, `a-f`, `A-F` only.
#[dreamvm_bif_macro::bif(module = "binary", name = "decode_hex", arity = 1, cost = 1)]
pub fn bif_binary_decode_hex_1(bin: Term) -> Result<Term, Exception> {
    let bytes = match bin.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    if !bytes.len().is_multiple_of(2) {
        return Err(Exception::badarg_no_interner());
    }
    let unhex = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let (Some(hi), Some(lo)) = (unhex(pair[0]), unhex(pair[1])) else {
            return Err(Exception::badarg_no_interner());
        };
        out.push((hi << 4) | lo);
    }
    Ok(Term::binary(out))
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
                    self.binaries
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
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

// ---------------------------------------------------------------------------
// binary:replace/{3,4}
// ---------------------------------------------------------------------------
//
// OTP source: `lib/stdlib/src/binary.erl` `replace/4` (pure Erlang) over the
// `binary:matches` NIF. `global`, `{scope, Part}`, and
// `{insert_replaced, Pos | [Pos]}` are supported.
//
// Fun-based replacement (`binary:replace(S, P, fun(Match) -> ... end)`) raises
// `badarg` where OTP calls the fun -- an open parity gap, found by
// `binary_module_SUITE:interesting`. The reason is NOT that no consumer
// exercises it: "no consumer yet" is explicitly not a valid parity deferral
// (`docs/reference/otp-parity-gaps.md`). Closing it needs this to become a
// higher-order BIF, because calling a fun requires a `BifProcess`, which the
// `#[bif]` macro's plain form does not provide. The synchronous
// `BifProcess::apply_fun` would suffice -- at most one call per match -- but
// reaching it means either the `NativeOutcome::ApplyFunCall` protocol, whose
// resume arm lives in `dreamvm-interp`'s dispatch loop, or a macro form that
// hands a `BifProcess` to the body. OTP has it easier: its `replace/4` is pure
// Erlang over the `binary:matches` NIF, so the fun call happens in BEAM code.

/// `binary:replace/3`.
#[dreamvm_bif_macro::bif(module = "binary", name = "replace", arity = 3, cost = 1)]
pub fn bif_binary_replace_3(
    subject: Term,
    pattern: Term,
    replacement: Term,
) -> Result<Term, Exception> {
    replace_inner(&subject, &pattern, &replacement, &Term::nil())
}

/// `binary:replace/4`.
#[dreamvm_bif_macro::bif(module = "binary", name = "replace", arity = 4, cost = 1)]
pub fn bif_binary_replace_4(
    subject: Term,
    pattern: Term,
    replacement: Term,
    options: Term,
) -> Result<Term, Exception> {
    replace_inner(&subject, &pattern, &replacement, &options)
}

fn replace_inner(
    subject: &Term,
    pattern: &Term,
    replacement: &Term,
    options: &Term,
) -> Result<Term, Exception> {
    // Argument order follows `binary.erl`'s `replace/4` body, because the order
    // decides WHICH failure's `error_info` survives when more than one argument
    // is wrong. OTP checks the replacement's type, then runs
    // `get_opts_replace/2`, and only then calls `binary:matches/3` -- which is
    // where the subject and pattern are validated. Validating the subject first
    // cost the `badopt` cause on
    // `binary:replace(<<"xyz",1:1>>, <<"x">>, <<"y">>, [bad_option])`.
    let repl_bytes = match replacement.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let opts = parse_replace_opts(options)?;
    let bytes = match subject.view() {
        ReprView::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let arg = parse_pattern(pattern).ok_or_else(Exception::badarg_no_interner)?;
    validate_non_empty(&arg)?;

    // `{insert_replaced, _}` splits the replacement into fragments at the given
    // (sorted) byte offsets; the matched subject bytes are spliced between them.
    // OTP `binary.erl` `splitat` uses `binary:part`, so an offset outside
    // `0..=byte_size(Replacement)` raises `badarg`.
    let splits = split_replacement(repl_bytes, &opts.insert)?;

    // `{scope, {Pos, Len}}` restricts matching to a sub-range of the subject
    // (OTP `binary:part` semantics, Len may be negative). Matches are found in
    // that window and offset back into the full subject; bytes outside it are
    // copied through unchanged.
    let (lo, hi) = match opts.scope {
        Some((pos, len)) => resolve_scope(pos, len, bytes.len())?,
        None => (0, bytes.len()),
    };
    let ms: Vec<(usize, usize)> = find_matches(&bytes[lo..hi], &arg, opts.global)
        .into_iter()
        .map(|(s, l)| (s + lo, l))
        .collect();
    if ms.is_empty() {
        // No match: OTP returns the subject unchanged, so this is the one
        // place the payload has to be owned -- and only on this arm.
        return Ok(Term::binary(bytes.to_vec()));
    }

    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut last = 0usize;
    for (s, l) in &ms {
        out.extend_from_slice(&bytes[last..*s]);
        // Effective replacement = the split fragments joined by the matched
        // subject bytes (OTP `lists:join(M, Splits)`). With no insertion this
        // is exactly the replacement verbatim.
        let matched = &bytes[*s..s + l];
        for (i, frag) in splits.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(matched);
            }
            out.extend_from_slice(frag);
        }
        last = s + l;
    }
    out.extend_from_slice(&bytes[last..]);
    Ok(Term::binary(out))
}

/// Split `replacement` at the `insert_replaced` byte offsets, returning the
/// fragments to be joined by the matched subject bytes. Mirrors OTP
/// `binary.erl` `splitat(Replacement, 0, lists:sort(Positions))`.
///
/// An empty `positions` yields a single fragment (the whole replacement), so
/// the join interposes nothing -- the replacement is used verbatim. A position
/// outside `0..=len` (including negative) raises `badarg`, matching the
/// `binary:part` call OTP makes.
fn split_replacement(replacement: &[u8], positions: &[i64]) -> Result<Vec<Vec<u8>>, Exception> {
    if positions.is_empty() {
        return Ok(vec![replacement.to_vec()]);
    }
    let mut sorted: Vec<i64> = positions.to_vec();
    sorted.sort_unstable();
    // Validate range; offsets index into the replacement (0..=len inclusive).
    let len = replacement.len() as i64;
    let mut fragments: Vec<Vec<u8>> = Vec::with_capacity(sorted.len() + 1);
    let mut prev = 0i64;
    for &pos in &sorted {
        if pos < prev || pos > len {
            return Err(Exception::badarg_no_interner());
        }
        fragments.push(replacement[prev as usize..pos as usize].to_vec());
        prev = pos;
    }
    fragments.push(replacement[prev as usize..].to_vec());
    Ok(fragments)
}

/// Parsed `binary:replace/4` options.
struct ReplaceOpts {
    global: bool,
    /// Raw `{Pos, Len}` of a `{scope, {Pos, Len}}` option (resolved against the
    /// subject size by [`resolve_scope`]).
    scope: Option<(i64, i64)>,
    /// `{insert_replaced, Pos | [Pos]}` byte offsets into the replacement at
    /// which the matched subject bytes are spliced. Empty means no insertion
    /// (the replacement is used verbatim). `None` distinguishes "option absent"
    /// from `{insert_replaced, []}`, though both behave identically.
    insert: Vec<i64>,
}

/// `badarg` carrying OTP's `badopt` cause, for an option list whose SHAPE
/// `binary.erl`'s `get_opts_replace/2` does not recognise.
///
/// The cause is load-bearing, not decoration:
/// `erl_stdlib_errors:format_binary_error(replace, [_,_,_,_], Cause)` only adds
/// the `*** argument 4: invalid options` line when `Cause` is `badopt`, OR when
/// the first three arguments are all valid. So a call that is wrong in BOTH the
/// subject and the options -- `binary:replace(<<"xyz",1:1>>, <<"x">>, <<"y">>,
/// [bad_option])`, which `binary_module_SUITE:error_info` asserts explains
/// arguments 1 AND 4 -- loses the argument-4 line entirely without it.
fn badopt() -> Exception {
    let atom =
        |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"));
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (atom("cause"), atom("badopt")),
        (atom("module"), atom("erl_stdlib_errors")),
    ]))
}

/// Parse `binary:replace/4` options.
///
/// An option whose shape `get_opts_replace/2` does not match is [`badopt`]; an
/// option it DOES match but whose payload is invalid is a plain `badarg`,
/// because OTP accepts those shapes here and only rejects them further in
/// (`binary:matches` for a bad `{scope, {A, B}}`, `splitat` for a bad
/// `{insert_replaced, N}`).
fn parse_replace_opts(options: &Term) -> Result<ReplaceOpts, Exception> {
    let mut opts = ReplaceOpts {
        global: false,
        scope: None,
        insert: Vec::new(),
    };
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Ok(opts),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "global" => opts.global = true,
                        // An atom `get_opts_replace/2` has no clause for.
                        _ => return Err(badopt()),
                    },
                    // {scope, {Pos, Len}}: restrict the match window.
                    ReprView::Tuple(elems)
                        if elems.len() == 2
                            && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "scope") =>
                    {
                        // `get_opts_replace` matches `{scope, {A, B}}` and
                        // nothing else, so a non-pair payload is a shape it
                        // rejects (badopt) while a pair with bad CONTENTS is
                        // accepted here and fails later in `binary:matches`.
                        let ReprView::Tuple(sc) = elems[1].view() else {
                            return Err(badopt());
                        };
                        if sc.len() != 2 {
                            return Err(badopt());
                        }
                        let (ReprView::Int(pos), ReprView::Int(len)) = (sc[0].view(), sc[1].view())
                        else {
                            return Err(Exception::badarg_no_interner());
                        };
                        opts.scope = Some((pos, len));
                    }
                    // {insert_replaced, Pos | [Pos]}: a single non-negative
                    // integer, or a list of them. OTP `binary.erl` normalises a
                    // bare integer `Y` to the singleton split `[Y]`.
                    ReprView::Tuple(elems)
                        if elems.len() == 2
                            && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "insert_replaced") =>
                    {
                        opts.insert = parse_insert_positions(&elems[1])?;
                    }
                    ReprView::Tuple(_) => return Err(Exception::badarg_no_interner()),
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Parse the `Pos | [Pos]` payload of `{insert_replaced, _}`. A bare
/// non-negative integer becomes a single-element vector; a proper list of
/// non-negative integers is taken as-is. Anything else (atom, negative,
/// improper list, ...) is `badarg`.
fn parse_insert_positions(term: &Term) -> Result<Vec<i64>, Exception> {
    match term.view() {
        ReprView::Int(p) => Ok(vec![p]),
        ReprView::Nil => Ok(Vec::new()),
        ReprView::Cons(_, _) => {
            let mut positions = Vec::new();
            let mut cur = term.clone();
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => return Ok(positions),
                    ReprOwned::Cons(head, tail) => {
                        match head.view() {
                            ReprView::Int(p) => positions.push(p),
                            _ => return Err(Exception::badarg_no_interner()),
                        }
                        cur = tail;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Resolve a `{scope, {Pos, Len}}` against the subject `size` to a byte range
/// `[lo, hi)`, mirroring OTP `binary:part` semantics: a NEGATIVE `Len` counts
/// backwards (the part is `[Pos+Len, Pos)`). Out-of-range -> `badarg`.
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
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_encode_unsigned_1(unsigned: Term) -> Result<Term, Exception> {
    encode_unsigned_inner(&unsigned, true)
}

/// `binary:encode_unsigned(Unsigned, Endianness) -> binary()`.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_encode_unsigned_2` (~line 2823).
#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 2, cost = 1)]
pub fn bif_binary_encode_unsigned_2(unsigned: Term, endianness: Term) -> Result<Term, Exception> {
    let big = parse_endianness(&endianness)?;
    encode_unsigned_inner(&unsigned, big)
}

/// Core encode_unsigned implementation.
///
/// Accepts `Repr::Int` (non-negative) or `Repr::BigInt` (positive).
/// Returns a minimum-width big- or little-endian binary.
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
#[dreamvm_bif_macro::bif(module = "binary", name = "decode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_decode_unsigned_1(bin: Term) -> Result<Term, Exception> {
    decode_unsigned_inner(&bin, true)
}

/// `binary:decode_unsigned(Bin, Endianness) -> non_neg_integer()`.
///
/// OTP source: `erts/emulator/beam/erl_bif_binary.c`
/// `binary_decode_unsigned_2` (~line 2833).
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

/// Parse the `big` / `little` endianness atom argument.
///
/// Returns `true` for `big`, `false` for `little`.  Raises `badarg` for
/// anything else -- including non-atom terms.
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
// Note: the top-level argument must be a proper list (like `erlang:list_to_binary`);
// a bare binary at the top level is NOT accepted (OTP: `is_list/1` check before
// delegation).

/// `binary:list_to_bin(IoList) -> binary()`.
///
/// Works exactly like `erlang:list_to_binary/1`.  The input must be an iolist
/// (a proper list of bytes, binaries, and nested iolists); a bare binary at
/// the top level is `badarg`.
///
/// OTP source: `lib/stdlib/src/binary.erl` `list_to_bin/1` (~line 427):
/// `list_to_bin(_) -> erlang:nif_error(undef)` -- NIF delegating to
/// `erlang:list_to_binary/1`'s C path.
#[dreamvm_bif_macro::bif(module = "binary", name = "list_to_bin", arity = 1, cost = 1)]
pub fn bif_binary_list_to_bin_1(iolist: Term) -> Result<Term, Exception> {
    // Delegate directly to the erlang:list_to_binary inner function.
    crate::stdlib::bif_list_to_binary_inner(iolist)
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
// DREAM retains the same distinction with a private window over `Arc<[u8]>`:
// small extracted values own their bytes, while large sub-binaries retain the
// root allocation.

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
#[dreamvm_bif_macro::bif(module = "binary", name = "referenced_byte_size", arity = 1, cost = 1)]
pub fn bif_binary_referenced_byte_size_1(binary: Term) -> Result<Term, Exception> {
    binary
        .bitstring_referenced_byte_size()
        .map(|size| Term::int(size as i64))
        .ok_or_else(Exception::badarg_no_interner)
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
    // replace regression
    // -----------------------------------------------------------------------

    /// OTP: `binary:replace(<<"abcde">>, <<"b">>, <<"X">>) -> <<"aXcde">>`.
    #[test]
    fn replace_3_single_match() {
        let result = bif_binary_replace_3_inner(bin(b"abcde"), bin(b"b"), bin(b"X")).unwrap();
        assert_eq!(result, bin(b"aXcde"));
    }

    /// Replace only the first occurrence (no `global`).
    #[test]
    fn replace_3_first_only() {
        let result = bif_binary_replace_3_inner(bin(b"ababab"), bin(b"a"), bin(b"X")).unwrap();
        assert_eq!(result, bin(b"Xbabab"));
    }

    /// `global` option replaces all occurrences.
    #[test]
    fn replace_4_global() {
        let result =
            bif_binary_replace_4_inner(bin(b"ababab"), bin(b"a"), bin(b"X"), global_opt()).unwrap();
        assert_eq!(result, bin(b"XbXbXb"));
    }

    /// `{scope, {Pos, Len}}` option (OTP 24+): restrict matching to a window.
    /// Positive len, negative len (counts backwards), and an out-of-range scope
    /// (badarg), matching `binary:part` semantics.
    #[test]
    fn replace_4_scope() {
        let scope = |pos: i64, len: i64| {
            Term::cons(
                Term::tuple(vec![
                    atom_named("scope"),
                    Term::tuple(vec![Term::int(pos), Term::int(len)]),
                ]),
                Term::nil(),
            )
        };
        // Replace the first `a` within bytes [0,2): "aaa" -> "baa".
        assert_eq!(
            bif_binary_replace_4_inner(bin(b"aaa"), bin(b"a"), bin(b"b"), scope(0, 2)).unwrap(),
            bin(b"baa")
        );
        // Negative len: scope {2,-2} == bytes [0,2) = "he"; no "l" there.
        assert_eq!(
            bif_binary_replace_4_inner(bin(b"hello"), bin(b"l"), bin(b"L"), scope(2, -2)).unwrap(),
            bin(b"hello")
        );
        // Out-of-range scope -> badarg.
        assert!(bif_binary_replace_4_inner(bin(b"ab"), bin(b"a"), bin(b"x"), scope(0, 5)).is_err());
    }

    /// No match: subject returned unchanged.
    #[test]
    fn replace_3_no_match() {
        let result = bif_binary_replace_3_inner(bin(b"hello"), bin(b"z"), bin(b"X")).unwrap();
        assert_eq!(result, bin(b"hello"));
    }

    /// Multi-binary pattern list: matches any of the patterns.
    ///
    /// OTP: `binary:replace(<<"abcde">>, [<<"b">>, <<"d">>], <<"X">>, [global])`
    /// -> `<<"aXcXe">>`.
    #[test]
    fn replace_4_global_multi_pattern() {
        let pat_list = list_of_bins(&[b"b", b"d"]);
        let result =
            bif_binary_replace_4_inner(bin(b"abcde"), pat_list, bin(b"X"), global_opt()).unwrap();
        assert_eq!(result, bin(b"aXcXe"));
    }

    /// Non-binary replacement is badarg.
    #[test]
    fn replace_3_non_binary_replacement_is_badarg() {
        let result = bif_binary_replace_3_inner(bin(b"hello"), bin(b"l"), Term::int(42));
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // binary:replace/4 with {insert_replaced, Pos | [Pos]}
    //
    // Expected values captured from OTP 29.0.5 (`mise exec -- erl`). See
    // `lib/stdlib/src/binary.erl` `replace/4` -- the `Y when is_integer(Y)`
    // (single split) and `Li when is_list(Li)` (`splitat` + `lists:join`) arms.
    // -----------------------------------------------------------------------

    /// `{insert_replaced, Pos}` builds an option list `[Opt | ...]`.
    fn insert_opt(payload: Term, global: bool) -> Term {
        let opt = Term::tuple(vec![atom_named("insert_replaced"), payload]);
        let tail = if global {
            Term::cons(atom_named("global"), Term::nil())
        } else {
            Term::nil()
        };
        Term::cons(opt, tail)
    }

    /// Single position splices the matched bytes into the replacement.
    ///
    /// OTP: `binary:replace(<<"abc">>, <<"b">>, <<"[&]">>, [{insert_replaced, 1}])`
    /// -> `<<"a[b&]c">>` (the `&` is a literal byte, not special).
    #[test]
    fn replace_insert_replaced_single_pos() {
        let r = bif_binary_replace_4_inner(
            bin(b"abc"),
            bin(b"b"),
            bin(b"[&]"),
            insert_opt(Term::int(1), false),
        )
        .unwrap();
        assert_eq!(r, bin(b"a[b&]c"));
    }

    /// `global` + `{insert_replaced, 1}` over multiple matches.
    ///
    /// OTP: `binary:replace(<<"aXbXc">>, <<"X">>, <<"-&-">>, [global,{insert_replaced,1}])`
    /// -> `<<"a-X&-b-X&-c">>`.
    #[test]
    fn replace_insert_replaced_global() {
        let r = bif_binary_replace_4_inner(
            bin(b"aXbXc"),
            bin(b"X"),
            bin(b"-&-"),
            insert_opt(Term::int(1), true),
        )
        .unwrap();
        assert_eq!(r, bin(b"a-X&-b-X&-c"));
    }

    /// A list of positions splices the matched bytes at each (sorted) offset.
    ///
    /// OTP: `binary:replace(<<"abc">>, <<"b">>, <<"XY">>, [{insert_replaced, [0,2]}])`
    /// -> `<<"abXYbc">>`.
    #[test]
    fn replace_insert_replaced_pos_list() {
        let positions = Term::cons(Term::int(0), Term::cons(Term::int(2), Term::nil()));
        let r = bif_binary_replace_4_inner(
            bin(b"abc"),
            bin(b"b"),
            bin(b"XY"),
            insert_opt(positions, false),
        )
        .unwrap();
        assert_eq!(r, bin(b"abXYbc"));
    }

    /// An unsorted position list is sorted before splicing.
    ///
    /// OTP: `binary:replace(<<"abc">>, <<"b">>, <<"XYZ">>, [{insert_replaced, [2,0]}])`
    /// -> `<<"abXYbZc">>`.
    #[test]
    fn replace_insert_replaced_unsorted_pos_list() {
        let positions = Term::cons(Term::int(2), Term::cons(Term::int(0), Term::nil()));
        let r = bif_binary_replace_4_inner(
            bin(b"abc"),
            bin(b"b"),
            bin(b"XYZ"),
            insert_opt(positions, false),
        )
        .unwrap();
        assert_eq!(r, bin(b"abXYbZc"));
    }

    /// A position equal to the replacement length appends the matched bytes.
    ///
    /// OTP: `binary:replace(<<"abc">>, <<"b">>, <<"XY">>, [{insert_replaced, 2}])`
    /// -> `<<"aXYbc">>`.
    #[test]
    fn replace_insert_replaced_pos_at_end() {
        let r = bif_binary_replace_4_inner(
            bin(b"abc"),
            bin(b"b"),
            bin(b"XY"),
            insert_opt(Term::int(2), false),
        )
        .unwrap();
        assert_eq!(r, bin(b"aXYbc"));
    }

    /// A position beyond the replacement length is `badarg`.
    ///
    /// OTP: `binary:replace(<<"abc">>, <<"b">>, <<"XY">>, [{insert_replaced, 5}])`
    /// raises `badarg`.
    #[test]
    fn replace_insert_replaced_out_of_range_is_badarg() {
        let r = bif_binary_replace_4_inner(
            bin(b"abc"),
            bin(b"b"),
            bin(b"XY"),
            insert_opt(Term::int(5), false),
        );
        assert!(r.is_err());
    }

    /// A negative position is `badarg`.
    ///
    /// OTP: `binary:replace(<<"abc">>, <<"b">>, <<"XY">>, [{insert_replaced, -1}])`
    /// raises `badarg`.
    #[test]
    fn replace_insert_replaced_negative_is_badarg() {
        let r = bif_binary_replace_4_inner(
            bin(b"abc"),
            bin(b"b"),
            bin(b"XY"),
            insert_opt(Term::int(-1), false),
        );
        assert!(r.is_err());
    }

    /// `{insert_replaced, []}` is equivalent to no insertion.
    ///
    /// OTP: `binary:replace(<<"abc">>, <<"b">>, <<"XY">>, [{insert_replaced, []}])`
    /// -> `<<"aXYc">>`.
    #[test]
    fn replace_insert_replaced_empty_list_is_verbatim() {
        let r = bif_binary_replace_4_inner(
            bin(b"abc"),
            bin(b"b"),
            bin(b"XY"),
            insert_opt(Term::nil(), false),
        )
        .unwrap();
        assert_eq!(r, bin(b"aXYc"));
    }

    /// Multi-pattern + `{insert_replaced, 1}`.
    ///
    /// OTP: `binary:replace(<<"abXc">>, [<<"b">>,<<"X">>], <<"[&]">>, [global,{insert_replaced,1}])`
    /// -> `<<"a[b&][X&]c">>`.
    #[test]
    fn replace_insert_replaced_multi_pattern() {
        let pat_list = list_of_bins(&[b"b", b"X"]);
        let r = bif_binary_replace_4_inner(
            bin(b"abXc"),
            pat_list,
            bin(b"[&]"),
            insert_opt(Term::int(1), true),
        )
        .unwrap();
        assert_eq!(r, bin(b"a[b&][X&]c"));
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
