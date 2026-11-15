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

use aho_corasick::Anchored;

use aho_corasick::{MatchKind, automaton::Automaton, nfa::noncontiguous::NFA};

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeCall, RegionSetIntegerSignMagnitude, RegionSetListVisit, TermRef,
    TermRefListItem,
};

use dreamvm_error::{YieldingBifContinuation, YieldingBifStep};

use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

use dreamvm_term::MagicPayload;

#[cfg(test)]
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

    fn make_continuation(
        direction: CommonDirection,
        lengths: &[usize],
    ) -> LongestCommonContinuation {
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
        let mut continuation = make_continuation(CommonDirection::Prefix, &[64, 64]);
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
        let mut continuation = make_continuation(CommonDirection::Suffix, &[65, 65]);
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
        let mut continuation = make_continuation(CommonDirection::Prefix, &[64, 65]);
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
        let mut continuation = make_continuation(CommonDirection::Prefix, &[5_057, 5_057]);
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
        let mut continuation = make_continuation(CommonDirection::Prefix, &[64, 64]);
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
enum CompiledPatternBackend {
    /// Single-byte needle (`memchr::memchr`, zero heap allocation on compile).
    SingleByte(u8),
    /// Multi-byte single needle (`memchr::memmem::Finder`, SIMD prefilter + two-way).
    SingleFinder(Arc<memchr::memmem::Finder<'static>>),
    /// Multi-pattern Aho-Corasick automaton (`MatchKind::LeftmostLongest`).
    Multi(Arc<NFA>),
}

#[derive(Clone)]
struct CompiledPattern {
    /// Compiled pattern backend. `MatchKind::LeftmostLongest` on `Multi` matches OTP's
    /// `binary:match`/`matches` tie-break: at a given start position the
    /// LONGEST pattern wins, independent of declaration order (POSIX leftmost-
    /// longest). `LeftmostFirst` instead prefers the earliest-declared pattern,
    /// which diverges from OTP -- e.g. `matches(<<"xaby">>, [<<"a">>, <<"ab">>])`
    /// is `[{1,2}]` in OTP (longest), not `[{1,1}]`.
    ///
    /// OTP docs (`binary:matches/2`): on overlapping matches "the first and
    /// longest" match is returned. Both the single-pattern SIMD search and
    /// Aho-Corasick backends report the longest match starting at the leftmost position.
    backend: CompiledPatternBackend,
    /// The tag `compile_pattern/1` paired this pattern with: `"bm"` for one
    /// pattern, `"ac"` for two or more.
    ///
    /// `erl_bif_binary.c`'s `get_binary_match_data` rejects the pair when
    /// the tag disagrees with the magic binary's destructor (`cleanup_my_data_bm`
    /// vs `cleanup_my_data_ac`), so `binary:match(Subject, {bm, AcRef})` is
    /// `badarg` on C BEAM even though the referenced automaton is perfectly
    /// usable. Recording which tag was minted lets `selected_match_pattern`
    /// enforce the same check.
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
    fn build<I, P>(patterns: I, tag: &'static str) -> Option<Self>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<[u8]>,
    {
        if tag == "bm" {
            let mut iter = patterns.into_iter();
            let first = iter.next()?;
            debug_assert!(iter.next().is_none(), "bm tag requires a single pattern");
            let needle = first.as_ref();
            if needle.is_empty() {
                return None;
            }
            let backend = if let [byte] = needle {
                CompiledPatternBackend::SingleByte(*byte)
            } else {
                CompiledPatternBackend::SingleFinder(Arc::new(
                    memchr::memmem::Finder::new(needle).into_owned(),
                ))
            };
            return Some(Self { backend, tag });
        }
        let mut builder = NFA::builder();
        builder.match_kind(MatchKind::LeftmostLongest);
        let automaton = Arc::new(builder.build(patterns).ok()?);
        Some(Self {
            backend: CompiledPatternBackend::Multi(automaton),
            tag,
        })
    }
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

/// Compile an OTP-shaped pattern under the current VM's magic-reference
/// identity and install the tagged pair in one resident return transaction.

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
        let reference = builder.magic_reference(identity, MagicPayload::new(Arc::new(compiled)))?;
        let pair = builder.tuple(&[tag, reference])?;
        builder.select(pair)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected compile pattern return leaves the terminal available"),
    }
}

// ---------------------------------------------------------------------------
// binary:split/{2,3}
// ---------------------------------------------------------------------------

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
        RegionSetListVisit::Proper { .. } => Ok(parsed),
        RegionSetListVisit::Improper { elements } if elements > 0 => Ok(parsed),
        _ => Err(ExceptionSpec::Badarg),
    }
}

/// A split owns only scalar match offsets while the subject and result list
/// stay in the process's complete root inventory.
struct SplitSeed {
    size: usize,
    options: SelectedSplitOptions,
    scanner: BilledMatchScanner,
}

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
            scanner,
        } = *self;
        Ok(Box::new(SplitContinuation {
            subject: *subject,
            result: *result,
            size,
            cursor: options.lo,
            options,
            scanner,
            scan_mode: MatchScanMode::Continue,
            found: Vec::new(),
            building: false,
            remaining: 0,
            end: size,
            trim_trailing: false,
            prefix_done: false,
        }))
    }
}

struct SplitContinuation {
    subject: YieldingRootId,
    result: YieldingRootId,
    size: usize,
    cursor: usize,
    options: SelectedSplitOptions,
    scanner: BilledMatchScanner,
    scan_mode: MatchScanMode,
    found: Vec<(usize, usize)>,
    building: bool,
    remaining: usize,
    end: usize,
    trim_trailing: bool,
    prefix_done: bool,
}

impl SplitContinuation {
    fn finish_search(&mut self) {
        self.building = true;
        self.remaining = self.found.len();
        self.trim_trailing = self.options.trim && !self.options.trim_all;
    }

    fn build_slice(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        // Install up to 64 parts in one atomic list-extension transaction per slice.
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

        let mut ranges = [(0_u64, 0_u64); PARTS_PER_BUILD_SLICE];
        let mut range_count = 0_usize;
        let mut processed = 0_usize;
        let mut next_remaining = self.remaining;
        let mut next_end = self.end;
        let mut next_trim_trailing = self.trim_trailing;
        let mut next_prefix_done = self.prefix_done;

        while next_remaining > 0 && processed < PARTS_PER_BUILD_SLICE {
            let (position, length) = self.found[next_remaining - 1];
            let start = position + length;
            let len = next_end - start;
            if !(len == 0 && (self.options.trim_all || next_trim_trailing)) {
                ranges[range_count] = (
                    u64::try_from(start).map_err(|_| YieldingResumeFailure::Projection)?,
                    u64::try_from(len).map_err(|_| YieldingResumeFailure::Projection)?,
                );
                range_count += 1;
                next_trim_trailing = false;
            }
            next_end = position;
            next_remaining -= 1;
            processed += 1;
        }
        if next_remaining == 0 && !next_prefix_done && processed < PARTS_PER_BUILD_SLICE {
            let len = next_end;
            if !(len == 0 && (self.options.trim_all || next_trim_trailing)) {
                ranges[range_count] = (
                    0,
                    u64::try_from(len).map_err(|_| YieldingResumeFailure::Projection)?,
                );
                range_count += 1;
                next_trim_trailing = false;
            }
            next_prefix_done = true;
            processed += 1;
        }
        if range_count > 0 {
            context.prepend_binary_parts(self.subject, self.result, &ranges[..range_count])?;
        }
        self.remaining = next_remaining;
        self.end = next_end;
        self.trim_trailing = next_trim_trailing;
        self.prefix_done = next_prefix_done;
        // OTP bills the parts it conses at one reduction per build slice.
        let reductions = u32::from(processed > 0);
        if self.prefix_done {
            context.return_root(self.result)?;
            Ok(YieldingBifStep::Complete { reductions })
        } else {
            Ok(YieldingBifStep::Yielded { reductions })
        }
    }
}

#[derive(Clone, Copy)]
struct MatchWindowBounds {
    start: usize,
    hi: usize,
    global: bool,
}

fn scan_match_window(
    window: &[u8],
    bounds: MatchWindowBounds,
    cursor: &mut usize,
    scan_mode: &mut MatchScanMode,
    scanner: &mut BilledMatchScanner,
    found: &mut Vec<(usize, usize)>,
) -> Result<(u32, bool), ()> {
    let window_end = bounds.start + window.len();
    let final_window = window_end == bounds.hi;
    let mut reductions = 0_u32;
    while *cursor < window_end {
        if found.try_reserve(1).is_err() {
            return Err(());
        }
        let slice = &window[*cursor - bounds.start..];
        let (progress, billed) =
            scanner.scan(slice, *cursor, final_window, std::mem::take(scan_mode));
        reductions = reductions.saturating_add(billed);
        match progress {
            MatchWindow::Continue { consumed } => {
                *cursor += consumed;
                return Ok((reductions, false));
            }
            MatchWindow::Done {
                found: Some((position, length)),
                ..
            } => {
                found.push((position, length));
                // The matcher may consume one lookahead byte when settling a
                // longest candidate. Search it again after the nonoverlapping
                // match.
                *cursor = position + length;
                if !bounds.global {
                    return Ok((reductions, true));
                }
                *scan_mode = MatchScanMode::Restart;
                if *cursor == bounds.hi {
                    return Ok((reductions, true));
                }
            }
            MatchWindow::Done { found: None, .. } => {
                *cursor = window_end;
                return Ok((reductions, true));
            }
        }
    }
    Ok((reductions, *cursor == bounds.hi))
}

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
        // Borrow one bounded window once per slice so dense matches reuse the
        // same byte slice instead of calling `with_binary_window` per match.
        let window_start = self.cursor;
        let count = (self.options.hi - window_start).min(MATCH_BYTES_PER_SLICE);
        let bounds = MatchWindowBounds {
            start: window_start,
            hi: self.options.hi,
            global: self.options.global,
        };
        let scan_result = context
            .with_binary_window(self.subject, window_start, count, |bytes| {
                scan_match_window(
                    bytes,
                    bounds,
                    &mut self.cursor,
                    &mut self.scan_mode,
                    &mut self.scanner,
                    &mut self.found,
                )
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        let (reductions, finished) = scan_result.map_err(|()| YieldingResumeFailure::Allocation)?;
        if finished {
            self.finish_search();
        }
        Ok(YieldingBifStep::Yielded { reductions })
    }
}

fn try_selected_split_fast_path<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    seed: &mut SplitSeed,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    let window_len = seed.options.hi.checked_sub(seed.options.lo)?;
    if window_len > MATCH_BYTES_PER_SLICE {
        return None;
    }
    let mut found = Vec::new();
    let mut cursor = seed.options.lo;
    let mut scan_mode = MatchScanMode::Continue;
    let bounds = MatchWindowBounds {
        start: seed.options.lo,
        hi: seed.options.hi,
        global: seed.options.global,
    };
    let scan_result = args
        .with_term_ref(0, |subject| {
            subject.with_binary_window(seed.options.lo, window_len, |window| {
                scan_match_window(
                    window,
                    bounds,
                    &mut cursor,
                    &mut scan_mode,
                    &mut seed.scanner,
                    &mut found,
                )
            })
        })
        .ok()?
        .ok()??;
    let (reductions, finished) = scan_result.ok()?;
    debug_assert!(finished);
    if found.is_empty() {
        let outcome = if seed.size != 0 || !(seed.options.trim || seed.options.trim_all) {
            call.return_built(args, &[0], |builder| {
                let subject = builder.argument(0)?;
                let nil = builder.nil()?;
                let list = builder.cons(subject, nil)?;
                builder.select(list)
            })
            .ok()?
        } else {
            call.return_nil(args).ok()?
        };
        if reductions > 0 {
            call.charge_extra_reductions(reductions);
        }
        return Some(outcome);
    }
    let mut part_coords = Vec::new();
    let mut end = seed.size;
    let mut trim_trailing = seed.options.trim && !seed.options.trim_all;
    for &(position, length) in found.iter().rev() {
        let start = position + length;
        let len = end - start;
        if !(len == 0 && (seed.options.trim_all || trim_trailing)) {
            let start = u64::try_from(start).ok()?;
            let len = u64::try_from(len).ok()?;
            part_coords.try_reserve(1).ok()?;
            part_coords.push((start, len));
            trim_trailing = false;
        }
        end = position;
    }
    if !(end == 0 && (seed.options.trim_all || trim_trailing)) {
        let len = u64::try_from(end).ok()?;
        part_coords.try_reserve(1).ok()?;
        part_coords.push((0, len));
    }
    if part_coords.is_empty() {
        let outcome = call.return_nil(args).ok()?;
        if reductions > 0 {
            call.charge_extra_reductions(reductions);
        }
        return Some(outcome);
    }
    let built = args.with_term_ref(0, |subject| {
        let mut ranges = Vec::new();
        ranges.try_reserve_exact(part_coords.len()).ok()?;
        for &(start, len) in &part_coords {
            let range = subject.prepare_binary_part_range(start, len).ok()??;
            ranges.push(range);
        }
        call.return_built(args, &[0], move |builder| {
            let mut list = builder.nil()?;
            for range in ranges {
                let part = builder.binary_part_range(range)?;
                list = builder.cons(part, list)?;
            }
            builder.select(list)
        })
        .ok()
    });
    let outcome = built.ok()??;
    if reductions > 0 {
        call.charge_extra_reductions(reductions);
    }
    Some(outcome)
}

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
        let scanner = BilledMatchScanner::new(compiled)?;
        Ok::<_, ExceptionSpec>(SplitSeed {
            size,
            options,
            scanner,
        })
    })();
    match prepared {
        Ok(mut seed) => {
            if let Some(outcome) = try_selected_split_fast_path(call, args, &mut seed) {
                return outcome;
            }
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
        }
        Err(error) => call.raise(error).expect("split failure terminal available"),
    }
}

#[dreamvm_bif_macro::bif(module = "binary", name = "split", arity = 2, cost = 1)]
pub fn bif_binary_split_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_split_body(call, args, false)
}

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
            let RegionSetIntegerSignMagnitude::Nonnegative(start) = start else {
                return Err(ExceptionSpec::Badarg);
            };
            let length = match length {
                RegionSetIntegerSignMagnitude::Nonnegative(value) => {
                    i64::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
                }
                RegionSetIntegerSignMagnitude::Negative(value) => {
                    -i64::try_from(value).map_err(|_| ExceptionSpec::Badarg)?
                }
                _ => return Err(ExceptionSpec::Badarg),
            };
            Ok((start, length))
        })
}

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
        RegionSetListVisit::Proper { .. } => {}
        RegionSetListVisit::Improper { elements } if elements > 0 => {}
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

fn selected_match_pattern(pattern: TermRef<'_>) -> Result<CompiledPattern, ExceptionSpec> {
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
                    CompiledPattern::build([bytes], "bm").ok_or(ExceptionSpec::SystemLimit)?;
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
                        (compiled.tag == tag).then(|| compiled.clone())
                    })
                })
            })
            .map_err(crate::arith::selected_projection_exception)?
            .ok_or(ExceptionSpec::Badarg)?
            .map_err(crate::arith::selected_projection_exception)?
            .flatten()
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
    if !matches!(visit, RegionSetListVisit::Proper { .. }) || patterns.is_empty() {
        return Err(ExceptionSpec::Badarg);
    }
    let tag = if patterns.len() == 1 { "bm" } else { "ac" };
    let compiled =
        CompiledPattern::build(patterns.iter(), tag).ok_or(ExceptionSpec::SystemLimit)?;
    Ok(compiled)
}

/// OTP's AC path charges one reduction for ten examined bytes. A resume
/// visits at most one exact resident window and keeps the NFA state across
/// windows, including the candidate that may still grow to a longer match.
const MATCH_BYTES_PER_REDUCTION: usize = 10;

const MATCH_REDUCTIONS_PER_SLICE: usize = 4_000;

const MATCH_BYTES_PER_SLICE: usize = MATCH_BYTES_PER_REDUCTION * MATCH_REDUCTIONS_PER_SLICE;

#[derive(Clone, Copy, Default)]
enum MatchScanMode {
    #[default]
    Continue,
    Restart,
}

type SelectedMatchScanner = Box<dyn FnMut(&[u8], usize, bool, MatchScanMode) -> MatchWindow + Send>;

/// A match scanner and the reductions OTP bills for what it scans.
///
/// OTP's single-pattern search finds candidates with `memchr`, one unit per
/// eight bytes plus one per match, ten units to the reduction
/// (`BM_LOOP_FACTOR`, `MC_LOOP_FACTOR` in `erl_bif_binary.c`). Its
/// Aho-Corasick search measures at one reduction per fifty bytes on the pinned
/// OTP. The remainder carries between windows so that a match every few bytes
/// does not owe a reduction each.
struct BilledMatchScanner {
    scan: SelectedMatchScanner,
    single_pattern: bool,
    /// Units already spent toward the next reduction, in eighths of a unit.
    carry: usize,
}

impl BilledMatchScanner {
    const EIGHTHS_PER_REDUCTION: usize = 80;

    fn new(compiled: CompiledPattern) -> Result<Self, ExceptionSpec> {
        let single_pattern = compiled.tag == "bm";
        Ok(Self {
            scan: selected_match_scanner(compiled)?,
            single_pattern,
            carry: 0,
        })
    }

    fn scan(
        &mut self,
        bytes: &[u8],
        offset: usize,
        final_window: bool,
        mode: MatchScanMode,
    ) -> (MatchWindow, u32) {
        let window = (self.scan)(bytes, offset, final_window, mode);
        let (consumed, found) = match &window {
            MatchWindow::Continue { consumed } => (*consumed, false),
            MatchWindow::Done { consumed, found } => (*consumed, found.is_some()),
        };
        let eighths = if self.single_pattern {
            consumed + 8 * usize::from(found)
        } else {
            consumed * 8 / 5
        };
        let total = self.carry + eighths;
        self.carry = total % Self::EIGHTHS_PER_REDUCTION;
        let reductions = u32::try_from(total / Self::EIGHTHS_PER_REDUCTION)
            .expect("one match window is bounded");
        (window, reductions)
    }
}

#[derive(Debug, PartialEq, Eq)]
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
/// Terminal polling preserves its candidate. Repeating callers explicitly
/// restart only after retaining a match, inside the next lent window callback.
fn selected_match_scanner(
    compiled: CompiledPattern,
) -> Result<SelectedMatchScanner, ExceptionSpec> {
    match compiled.backend {
        CompiledPatternBackend::SingleByte(needle) => {
            let mut settled: Option<Option<(usize, usize)>> = None;
            Ok(Box::new(move |bytes, offset, final_window, mode| {
                if matches!(mode, MatchScanMode::Restart) {
                    settled = None;
                }
                if let Some(found) = settled {
                    return MatchWindow::Done {
                        consumed: bytes.len().min(1),
                        found,
                    };
                }
                if let Some(pos) = memchr::memchr(needle, bytes) {
                    let found = Some((offset + pos, 1));
                    settled = Some(found);
                    return MatchWindow::Done {
                        consumed: pos + 1,
                        found,
                    };
                }
                if final_window {
                    settled = Some(None);
                    MatchWindow::Done {
                        consumed: bytes.len(),
                        found: None,
                    }
                } else {
                    MatchWindow::Continue {
                        consumed: bytes.len(),
                    }
                }
            }))
        }
        CompiledPatternBackend::SingleFinder(finder) => {
            let k = finder.needle().len();
            debug_assert!(k >= 2, "SingleFinder handles needles of length >= 2");
            let mut overlap: Vec<u8> = Vec::new();
            let mut settled: Option<Option<(usize, usize)>> = None;
            Ok(Box::new(move |bytes, offset, final_window, mode| {
                if matches!(mode, MatchScanMode::Restart) {
                    overlap.clear();
                    settled = None;
                }
                if let Some(found) = settled {
                    return MatchWindow::Done {
                        consumed: bytes.len().min(1),
                        found,
                    };
                }
                if !overlap.is_empty() {
                    let prev_len = overlap.len();
                    let take = bytes.len().min(k - 1);
                    overlap.extend_from_slice(&bytes[..take]);
                    if let Some(rel_pos) = finder.find(&overlap) {
                        let match_start = (offset - prev_len) + rel_pos;
                        let consumed = (match_start + k) - offset;
                        let found = Some((match_start, k));
                        overlap.clear();
                        settled = Some(found);
                        return MatchWindow::Done { consumed, found };
                    }
                    if bytes.len() < k {
                        if final_window {
                            overlap.clear();
                            settled = Some(None);
                            return MatchWindow::Done {
                                consumed: bytes.len(),
                                found: None,
                            };
                        }
                        if overlap.len() > k - 1 {
                            let drop_n = overlap.len() - (k - 1);
                            overlap.drain(..drop_n);
                        }
                        return MatchWindow::Continue {
                            consumed: bytes.len(),
                        };
                    }
                    overlap.clear();
                }
                if let Some(pos) = finder.find(bytes) {
                    let found = Some((offset + pos, k));
                    settled = Some(found);
                    return MatchWindow::Done {
                        consumed: pos + k,
                        found,
                    };
                }
                if final_window {
                    settled = Some(None);
                    MatchWindow::Done {
                        consumed: bytes.len(),
                        found: None,
                    }
                } else {
                    let keep = bytes.len().min(k - 1);
                    overlap.extend_from_slice(&bytes[bytes.len() - keep..]);
                    MatchWindow::Continue {
                        consumed: bytes.len(),
                    }
                }
            }))
        }
        CompiledPatternBackend::Multi(automaton) => {
            let start = automaton
                .start_state(Anchored::No)
                .map_err(|_| ExceptionSpec::RustPanic)?;
            let mut state = start;
            let mut candidate = None;
            Ok(Box::new(move |bytes, offset, final_window, mode| {
                if matches!(mode, MatchScanMode::Restart) {
                    state = start;
                    candidate = None;
                }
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
    }
}

#[cfg(test)]
mod scanner_reuse_tests {
    use super::*;

    #[test]
    fn restart_preserves_longest_candidate_and_terminal_polling() {
        let pattern = CompiledPattern::build([b"a".as_slice(), b"ab".as_slice()], "ac").unwrap();
        let mut scan = selected_match_scanner(pattern).unwrap();
        assert_eq!(
            scan(b"xa", 0, false, MatchScanMode::Continue),
            MatchWindow::Continue { consumed: 2 }
        );
        assert_eq!(
            scan(b"b", 2, false, MatchScanMode::Continue),
            MatchWindow::Continue { consumed: 1 }
        );
        assert_eq!(
            scan(b"z", 3, false, MatchScanMode::Continue),
            MatchWindow::Done {
                consumed: 1,
                found: Some((1, 2))
            }
        );
        // A completed one-shot search keeps its exact candidate. It does not
        // silently become a fresh search if the caller polls the terminal.
        assert_eq!(
            scan(b"tail", 4, true, MatchScanMode::Continue),
            MatchWindow::Done {
                consumed: 1,
                found: Some((1, 2))
            }
        );
        assert_eq!(
            scan(b"ab", 4, true, MatchScanMode::Restart),
            MatchWindow::Done {
                consumed: 2,
                found: Some((4, 2))
            }
        );
    }

    #[test]
    fn reused_searches_preserve_fresh_window_progress_and_charges() {
        fn trace(
            pattern: &CompiledPattern,
            subject: &[u8],
            window: usize,
            reuse: bool,
        ) -> Vec<(usize, MatchWindow, usize)> {
            let mut scan = selected_match_scanner(pattern.clone()).unwrap();
            let mut cursor = 0;
            let mut search_start = 0;
            let mut restart = false;
            let mut output = Vec::new();
            loop {
                let mode = if restart {
                    if reuse {
                        MatchScanMode::Restart
                    } else {
                        scan = selected_match_scanner(pattern.clone()).unwrap();
                        MatchScanMode::Continue
                    }
                } else {
                    MatchScanMode::Continue
                };
                let count = (subject.len() - cursor).min(window);
                let progress = scan(
                    &subject[cursor..cursor + count],
                    cursor,
                    cursor + count == subject.len(),
                    mode,
                );
                let (consumed, next) = match &progress {
                    MatchWindow::Continue { consumed } => (*consumed, Some(cursor + consumed)),
                    MatchWindow::Done { consumed, found } => {
                        (*consumed, found.map(|(position, length)| position + length))
                    }
                };
                restart = matches!(progress, MatchWindow::Done { found: Some(_), .. });
                output.push((
                    cursor,
                    progress,
                    consumed.div_ceil(MATCH_BYTES_PER_REDUCTION),
                ));
                let Some(next) = next.filter(|next| *next < subject.len()) else {
                    break;
                };
                if restart {
                    assert!(next > search_start, "a nonempty match advances its search");
                    search_start = next;
                } else {
                    assert!(next > cursor, "a continuing window consumes bytes");
                }
                cursor = next;
            }
            output
        }
        for (patterns, subject) in [
            (vec![b"a".as_slice()], b"aaa".as_slice()),
            (vec![b"a".as_slice(), b"ab"], b"ababa"),
            (vec![b"aa".as_slice(), b"aaa"], b"aaaaaa"),
            (vec![b"a".as_slice(), b"abcd"], b"abcxabcda"),
            (vec![b"zz".as_slice()], b"abc"),
            (vec![b"a".as_slice()], b""),
        ] {
            let pattern = CompiledPattern::build(&patterns, "ac").unwrap();
            for window in [1, 2, 3, MATCH_BYTES_PER_SLICE] {
                assert_eq!(
                    trace(&pattern, subject, window, true),
                    trace(&pattern, subject, window, false)
                );
            }
        }
        let mut subject = vec![b'x'; MATCH_BYTES_PER_SLICE * 2 + 4];
        for offset in [
            MATCH_BYTES_PER_SLICE - 1,
            MATCH_BYTES_PER_SLICE + 1,
            MATCH_BYTES_PER_SLICE * 2 - 1,
        ] {
            subject[offset..offset + 2].copy_from_slice(b"ab");
        }
        let pattern = CompiledPattern::build([b"a".as_slice(), b"ab".as_slice()], "ac").unwrap();
        assert_eq!(
            trace(&pattern, &subject, MATCH_BYTES_PER_SLICE, true),
            trace(&pattern, &subject, MATCH_BYTES_PER_SLICE, false)
        );
        for (single, subj) in [
            (b"a".as_slice(), b"aaa".as_slice()),
            (b"\n".as_slice(), b"hello\nworld\n\nend".as_slice()),
            (b"ab".as_slice(), subject.as_slice()),
            (b"abcd".as_slice(), b"abcxabcdabcd".as_slice()),
            (b"zz".as_slice(), b"abc".as_slice()),
        ] {
            let bm = CompiledPattern::build([single], "bm").unwrap();
            let ac = CompiledPattern::build([single], "ac").unwrap();
            for window in [1, 2, 3, MATCH_BYTES_PER_SLICE] {
                assert_eq!(
                    trace(&bm, subj, window, true),
                    trace(&bm, subj, window, false)
                );
                let bm_found: Vec<_> = trace(&bm, subj, window, true)
                    .into_iter()
                    .filter_map(|(_, w, _)| match w {
                        MatchWindow::Done { found: Some(m), .. } => Some(m),
                        _ => None,
                    })
                    .collect();
                let ac_found: Vec<_> = trace(&ac, subj, window, true)
                    .into_iter()
                    .filter_map(|(_, w, _)| match w {
                        MatchWindow::Done { found: Some(m), .. } => Some(m),
                        _ => None,
                    })
                    .collect();
                assert_eq!(bm_found, ac_found);
            }
        }
    }
}

struct MatchSeed {
    lo: usize,
    hi: usize,
    scanner: BilledMatchScanner,
}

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

struct MatchContinuation {
    subject: YieldingRootId,
    cursor: usize,
    hi: usize,
    scanner: BilledMatchScanner,
}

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
                self.scanner
                    .scan(bytes, self.cursor, final_window, MatchScanMode::Continue)
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        let (progress, reductions) = progress;
        let consumed = match &progress {
            MatchWindow::Continue { consumed } | MatchWindow::Done { consumed, .. } => *consumed,
        };
        self.cursor += consumed;
        match progress {
            MatchWindow::Continue { .. } => Ok(YieldingBifStep::Yielded { reductions }),
            MatchWindow::Done { found, .. } => Self::complete(context, found, reductions),
        }
    }
}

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
        let scanner = BilledMatchScanner::new(compiled)?;
        Ok::<_, ExceptionSpec>(MatchSeed { lo, hi, scanner })
    })();
    match prepared {
        Ok(seed) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
        }
        Err(error) => call.raise(error).expect("match failure terminal available"),
    }
}

#[dreamvm_bif_macro::bif(module = "binary", name = "match", arity = 2, cost = 1)]
pub fn bif_binary_match_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_match_body(call, args, false)
}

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
struct MatchesSeed {
    lo: usize,
    hi: usize,
    scanner: BilledMatchScanner,
}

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
        let MatchesSeed { lo, hi, scanner } = *self;
        Ok(Box::new(MatchesContinuation {
            subject: *subject,
            result: *result,
            cursor: lo,
            hi,
            scanner,
            scan_mode: MatchScanMode::Continue,
            found: Vec::new(),
            building: false,
            remaining: 0,
        }))
    }
}

struct MatchesContinuation {
    subject: YieldingRootId,
    result: YieldingRootId,
    cursor: usize,
    hi: usize,
    scanner: BilledMatchScanner,
    scan_mode: MatchScanMode,
    found: Vec<(usize, usize)>,
    building: bool,
    remaining: usize,
}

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
        // Preparing one bounded slice per resume also bounds destination heap
        // work and leaves the prior root intact on a failed installation.
        const MATCHES_PER_BUILD_SLICE: usize = 2_000;
        let start = self.remaining.saturating_sub(MATCHES_PER_BUILD_SLICE);
        let items = &self.found[start..self.remaining];
        if !items.is_empty() {
            let mut pairs = Vec::new();
            pairs
                .try_reserve_exact(items.len())
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            for &(position, length) in items {
                pairs.push((
                    u64::try_from(position).expect("validated subject size"),
                    u64::try_from(length).expect("validated subject size"),
                ));
            }
            context.prepend_match_pairs(self.result, &pairs)?;
            self.remaining = start;
        }
        let reductions = 0;
        if self.remaining == 0 {
            context.return_root(self.result)?;
            Ok(YieldingBifStep::Complete { reductions })
        } else {
            Ok(YieldingBifStep::Yielded { reductions })
        }
    }
}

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
        // Borrow one bounded window once per slice so dense matches reuse the
        // same byte slice instead of calling `with_binary_window` per match.
        let window_start = self.cursor;
        let count = (self.hi - window_start).min(MATCH_BYTES_PER_SLICE);
        let bounds = MatchWindowBounds {
            start: window_start,
            hi: self.hi,
            global: true,
        };
        let scan_result = context
            .with_binary_window(self.subject, window_start, count, |bytes| {
                scan_match_window(
                    bytes,
                    bounds,
                    &mut self.cursor,
                    &mut self.scan_mode,
                    &mut self.scanner,
                    &mut self.found,
                )
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        let (reductions, finished) = scan_result.map_err(|()| YieldingResumeFailure::Allocation)?;
        if finished {
            self.finish_search();
        }
        Ok(YieldingBifStep::Yielded { reductions })
    }
}

fn try_selected_matches_fast_path<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    seed: &mut MatchesSeed,
) -> Option<dreamvm_bif_traits::NativeOutcome<'call>> {
    let window_len = seed.hi.checked_sub(seed.lo)?;
    if window_len > MATCH_BYTES_PER_SLICE {
        return None;
    }
    let mut found = Vec::new();
    let mut cursor = seed.lo;
    let mut scan_mode = MatchScanMode::Continue;
    let bounds = MatchWindowBounds {
        start: seed.lo,
        hi: seed.hi,
        global: true,
    };
    let scan_result = args
        .with_term_ref(0, |subject| {
            subject.with_binary_window(seed.lo, window_len, |window| {
                scan_match_window(
                    window,
                    bounds,
                    &mut cursor,
                    &mut scan_mode,
                    &mut seed.scanner,
                    &mut found,
                )
            })
        })
        .ok()?
        .ok()??;
    let (reductions, finished) = scan_result.ok()?;
    debug_assert!(finished);
    let outcome = if found.is_empty() {
        call.return_nil(args).ok()?
    } else {
        call.return_built(args, &[], move |builder| {
            let mut list = builder.nil()?;
            for &(position, length) in found.iter().rev() {
                let position =
                    builder.unsigned_integer(u64::try_from(position).expect("validated size"))?;
                let length =
                    builder.unsigned_integer(u64::try_from(length).expect("validated size"))?;
                let tuple = builder.tuple(&[position, length])?;
                list = builder.cons(tuple, list)?;
            }
            builder.select(list)
        })
        .ok()?
    };
    if reductions > 0 {
        call.charge_extra_reductions(reductions);
    }
    Some(outcome)
}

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
        let scanner = BilledMatchScanner::new(compiled)?;
        Ok::<_, ExceptionSpec>(MatchesSeed { lo, hi, scanner })
    })();
    match prepared {
        Ok(mut seed) => {
            if let Some(outcome) = try_selected_matches_fast_path(call, args, &mut seed) {
                return outcome;
            }
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
        }
        Err(error) => call
            .raise(error)
            .expect("matches failure terminal available"),
    }
}

#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 2, cost = 1)]
pub fn bif_binary_matches_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_matches_body(call, args, false)
}

#[dreamvm_bif_macro::bif(module = "binary", name = "matches", arity = 3, cost = 1)]
pub fn bif_binary_matches_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_matches_body(call, args, true)
}

// ---------------------------------------------------------------------------
// binary:copy/{1,2}
// ---------------------------------------------------------------------------

/// Maximum byte work in one selected copy resume. OTP charges one reduction
/// per cache line copied; the fixed slice bounds work even for a huge result.
const COPY_BYTES_PER_SLICE: usize = 40_000;

const COPY_BYTES_PER_REDUCTION: usize = 64;

/// The most one `binary:copy` call bills, one scheduler slot of reductions.
const COPY_REDUCTIONS_PER_CALL: u32 = 4_000;

struct CopySeed {
    source_len: usize,
    result_len: usize,
}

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
            billed: 0,
        }))
    }
}

struct CopyContinuation {
    source: YieldingRootId,
    source_len: usize,
    result_len: usize,
    output: Vec<u8>,
    /// Reductions this call has billed so far.
    billed: u32,
}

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
        // OTP's trap copies everything left in one step and bumps the process
        // by at most the reductions it has left, so a call bills one slice's
        // worth and no more however large the result.
        let reductions = u32::try_from(copied.div_ceil(COPY_BYTES_PER_REDUCTION))
            .expect("one selected copy slice has bounded work")
            .min(COPY_REDUCTIONS_PER_CALL - self.billed);
        self.billed += reductions;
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
                RegionSetIntegerSignMagnitude::Nonnegative(count) => count,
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

#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 1, cost = 1)]
pub fn bif_binary_copy_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_copy_body(call, args, false)
}

/// Repeat one whole-byte binary, using OTP's unsigned count and size bounds.
///
/// Pinned OTP `erl_bif_binary.c::do_binary_copy` reads `N` through
/// `term_to_Uint`. A value past that domain raises `badarg`; a result whose
/// bit length reaches `ERTS_UINT_MAX` raises `system_limit` before allocation.

#[dreamvm_bif_macro::bif(module = "binary", name = "copy", arity = 2, cost = 1)]
pub fn bif_binary_copy_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_copy_body(call, args, true)
}

// ---------------------------------------------------------------------------
// binary:first/1, binary:last/1, binary:at/2
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SelectedByteIndex {
    First,
    Last,
    At(usize),
}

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

#[dreamvm_bif_macro::bif(module = "binary", name = "first", arity = 1, cost = 1)]
pub fn bif_binary_first_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_byte_result(call, args, SelectedByteIndex::First)
}

/// Read the last byte of one whole-byte, nonempty bitstring window.

#[dreamvm_bif_macro::bif(module = "binary", name = "last", arity = 1, cost = 1)]
pub fn bif_binary_last_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_byte_result(call, args, SelectedByteIndex::Last)
}

/// Read a zero-based byte position after OTP's `term_to_Uint` bound.

#[dreamvm_bif_macro::bif(module = "binary", name = "at", arity = 2, cost = 1)]
pub fn bif_binary_at_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let position = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(position))) => {
            usize::try_from(position).ok()
        }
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

/// Selected lexical `binary:longest_common_prefix/1` admission.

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

const COMMON_SETUP_CELLS_PER_SLICE: usize = 64_000;

#[derive(Clone, Copy)]
enum CommonDirection {
    Prefix,
    Suffix,
}

fn start_longest_common(direction: CommonDirection) -> YieldingBifStart {
    YieldingBifStart::new(LongestCommonSeed { direction })
}

struct LongestCommonSeed {
    direction: CommonDirection,
}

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

struct LongestCommonContinuation {
    direction: CommonDirection,
    list: YieldingRootId,
    binaries: Vec<(YieldingRootId, usize)>,
    min_len: usize,
    setup_complete: bool,
    position: usize,
    binary_index: usize,
}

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

/// Selected lexical `binary:part/2` implementation.
///
/// This wrapper preserves the `binary` MFA for EEP-54 metadata while sharing
/// the exact tuple gate and `erts_binary_part` validation path with
/// `erlang:binary_part/2`.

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

#[dreamvm_bif_macro::bif(module = "binary", name = "part", arity = 3, cost = 1)]
pub fn bif_binary_part_mod_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    crate::stdlib::selected_binary_part_3_body(call, args)
}

// OTP binary.erl owns replace/3,4; its BEAM body calls match/matches/part.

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
/// Selected lexical `binary:join/2` admission.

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

fn start_binary_join() -> YieldingBifStart {
    YieldingBifStart::new(BinaryJoinSeed)
}

struct BinaryJoinSeed;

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
            pending_head: None,
            separator_offset: None,
            output: Vec::new(),
            return_copy: Vec::new(),
            pending_terminal: None,
            initialized: false,
        }))
    }
}

struct BinaryJoinCursor {
    root: YieldingRootId,
    len: usize,
    offset: usize,
}

struct BinaryJoinContinuation {
    list: YieldingRootId,
    separator: YieldingRootId,
    separator_len: Option<usize>,
    part: Option<BinaryJoinCursor>,
    pending_part: Option<BinaryJoinCursor>,
    pending_head: Option<YieldingRootId>,
    separator_offset: Option<usize>,
    output: Vec<u8>,
    return_copy: Vec<u8>,
    pending_terminal: Option<BinaryJoinTerminal>,
    initialized: bool,
}

#[derive(Clone, Copy)]
enum BinaryJoinTerminal {
    Badarg,
    ReturnRoot(YieldingRootId),
    ReturnBinary,
}

impl BinaryJoinContinuation {
    fn reductions_for(units: usize) -> u32 {
        units
            .div_ceil(JOIN_BYTES_PER_REDUCTION)
            .try_into()
            .expect("one binary join slice is bounded")
    }

    fn retry(
        error: YieldingResumeFailure,
        units: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match error {
            YieldingResumeFailure::Allocation
            | YieldingResumeFailure::Build
            | YieldingResumeFailure::RootInventory => Ok(YieldingBifStep::Yielded {
                reductions: Self::reductions_for(units).max(1),
            }),
            other => Err(other),
        }
    }

    fn badarg(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        units: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.pending_terminal = Some(BinaryJoinTerminal::Badarg);
        self.finish_terminal(context, units)
    }

    fn complete(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        units: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.pending_terminal = Some(BinaryJoinTerminal::ReturnBinary);
        self.finish_terminal(context, units)
    }

    fn return_root(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
        units: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.pending_terminal = Some(BinaryJoinTerminal::ReturnRoot(root));
        self.finish_terminal(context, units)
    }

    fn finish_terminal(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        mut units: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.pending_terminal.expect("join terminal is retained") {
            BinaryJoinTerminal::Badarg => {
                if let Err(error) = context.raise_badarg() {
                    return Self::retry(error, units);
                }
            }
            BinaryJoinTerminal::ReturnRoot(root) => {
                if let Err(error) = context.return_root(root) {
                    return Self::retry(error, units);
                }
            }
            BinaryJoinTerminal::ReturnBinary => {
                let copied = self.return_copy.len();
                let remaining = self.output.len() - copied;
                let take = remaining.min(JOIN_UNITS_PER_SLICE - units);
                if let Err(error) = Self::reserve_output(&mut self.return_copy, take) {
                    return Self::retry(error, units);
                }
                self.return_copy
                    .extend_from_slice(&self.output[copied..copied + take]);
                units += take;
                if copied + take != self.output.len() {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: Self::reductions_for(units),
                    });
                }
                let bytes = std::mem::take(&mut self.return_copy);
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    builder.select_result(binary)
                });
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(_) => return Self::retry(YieldingResumeFailure::Build, units),
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    return Self::retry(error, units);
                }
            }
        }
        self.pending_terminal = None;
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

impl YieldingBifContinuation for BinaryJoinContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut units = 0usize;
        if self.pending_terminal.is_some() {
            return self.finish_terminal(context, units);
        }
        if !self.initialized {
            if self.separator_len.is_none() {
                let separator_len = match context.binary_len(self.separator) {
                    Ok(Some(len)) => len,
                    Ok(None) => return self.badarg(context, units),
                    Err(error) => return Self::retry(error, units),
                };
                self.separator_len = Some(separator_len);
            }
            if self.part.is_none() {
                let first = if let Some(head) = self.pending_head.take() {
                    head
                } else {
                    let first = match context.pop_list_root(self.list) {
                        Ok(first) => first,
                        Err(error) => return Self::retry(error, units),
                    };
                    match first {
                        YieldingListCell::Nil => return self.complete(context, 0),
                        YieldingListCell::Improper => return self.badarg(context, 0),
                        YieldingListCell::Cons { head } => head,
                    }
                };
                let first_len = match context.binary_len(first) {
                    Ok(Some(len)) => len,
                    Ok(None) => return self.badarg(context, 0),
                    Err(error) => {
                        self.pending_head = Some(first);
                        return Self::retry(error, units);
                    }
                };
                self.part = Some(BinaryJoinCursor {
                    root: first,
                    len: first_len,
                    offset: 0,
                });
            }
            let second = if let Some(head) = self.pending_head.take() {
                YieldingListCell::Cons { head }
            } else {
                match context.pop_list_root(self.list) {
                    Ok(second) => second,
                    Err(error) => return Self::retry(error, units),
                }
            };
            let second = match second {
                YieldingListCell::Nil => {
                    let first = self.part.take().expect("first join part is retained");
                    return self.return_root(context, first.root, 0);
                }
                YieldingListCell::Improper => return self.badarg(context, 0),
                YieldingListCell::Cons { head } => head,
            };
            units += JOIN_LIST_CELL_UNITS;
            let second_len = match context.binary_len(second) {
                Ok(Some(len)) => len,
                Ok(None) => return self.badarg(context, units),
                Err(error) => {
                    self.pending_head = Some(second);
                    return Self::retry(error, units);
                }
            };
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
                        return Self::retry(error, units);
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
                        return Self::retry(error, units);
                    }
                };
                units += copied;
                if cursor.offset < cursor.len {
                    self.part = Some(cursor);
                } else if let Err(error) = context.release_root(cursor.root) {
                    self.part = Some(cursor);
                    return Self::retry(error, units);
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
            let next = if let Some(head) = self.pending_head.take() {
                YieldingListCell::Cons { head }
            } else {
                match context.pop_list_root(self.list) {
                    Ok(next) => next,
                    Err(error) => return Self::retry(error, units),
                }
            };
            match next {
                YieldingListCell::Nil => return self.complete(context, units),
                YieldingListCell::Improper => return self.badarg(context, units),
                YieldingListCell::Cons { head } => {
                    units += JOIN_LIST_CELL_UNITS;
                    let len = match context.binary_len(head) {
                        Ok(Some(len)) => len,
                        Ok(None) => return self.badarg(context, units),
                        Err(error) => {
                            self.pending_head = Some(head);
                            return Self::retry(error, units);
                        }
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

#[cfg(test)]
mod selected_binary_join_tests {
    use core::num::NonZeroU64;
    use std::collections::VecDeque;

    use super::{
        BinaryJoinContinuation, BinaryJoinTerminal, JOIN_LIST_CELL_UNITS,
        JOIN_REDUCTIONS_PER_SLICE, JOIN_UNITS_PER_SLICE,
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
        refuse_window_once: bool,
        returned_root: Option<YieldingRootId>,
        returned_build: bool,
        raised_badarg: bool,
        refuse_term_once: bool,
        refuse_root_once: bool,
        refuse_badarg_once: bool,
        invalid_head_at: Option<usize>,
        invalid_root: Option<YieldingRootId>,
        refuse_binary_len_at: Option<usize>,
        refused_binary_len_root: Option<YieldingRootId>,
        popped_parts: usize,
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
                refuse_window_once: false,
                returned_root: None,
                returned_build: false,
                raised_badarg: false,
                refuse_term_once: false,
                refuse_root_once: false,
                refuse_badarg_once: false,
                invalid_head_at: None,
                invalid_root: None,
                refuse_binary_len_at: None,
                refused_binary_len_root: None,
                popped_parts: 0,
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

        fn make_continuation(&self) -> BinaryJoinContinuation {
            BinaryJoinContinuation {
                list: root(0, 1),
                separator: root(1, 1),
                separator_len: None,
                part: None,
                pending_part: None,
                pending_head: None,
                separator_offset: None,
                output: Vec::new(),
                return_copy: Vec::new(),
                pending_terminal: None,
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
                let index = self.popped_parts;
                self.popped_parts += 1;
                let head = self.allocate_binary(bytes);
                if self.invalid_head_at == Some(index) {
                    self.invalid_root = Some(head);
                }
                if self.refuse_binary_len_at == Some(index) {
                    self.refused_binary_len_root = Some(head);
                }
                return Ok(YieldingListCell::Cons { head });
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
            if self.refused_binary_len_root == Some(binary) {
                self.refused_binary_len_root = None;
                return Err(YieldingResumeFailure::Allocation);
            }
            if self.invalid_root == Some(binary) {
                return Ok(None);
            }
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
            if std::mem::take(&mut self.refuse_window_once) {
                return Err(YieldingResumeFailure::Allocation);
            }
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
            if std::mem::take(&mut self.refuse_term_once) {
                return Err(YieldingResumeFailure::Allocation);
            }
            assert!(!self.returned_build);
            self.returned_build = true;
            Ok(())
        }

        fn install_return_root(
            &mut self,
            returned: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            if std::mem::take(&mut self.refuse_root_once) {
                return Err(YieldingResumeFailure::Allocation);
            }
            assert!(self.binary(returned).is_some());
            assert!(self.returned_root.is_none());
            self.returned_root = Some(returned);
            Ok(())
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            if std::mem::take(&mut self.refuse_badarg_once) {
                return Err(YieldingResumeFailure::Allocation);
            }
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
        let mut continuation = empty.make_continuation();
        let (step, terminal) = resume(&mut continuation, &mut empty);
        assert_complete(step, 0);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert!(empty.returned_build);
        assert!(empty.observed.is_empty());

        let mut single = Destination::new([b"alone".to_vec()], b",".to_vec());
        let mut continuation = single.make_continuation();
        let (step, terminal) = resume(&mut continuation, &mut single);
        assert_complete(step, 0);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(
            single.binary(single.returned_root.expect("singleton root returned")),
            Some(b"alone".as_slice())
        );
        assert!(!single.returned_build);

        let mut multi = Destination::new([b"a".to_vec(), Vec::new(), b"c".to_vec()], b",".to_vec());
        let mut continuation = multi.make_continuation();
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
        let mut continuation = destination.make_continuation();
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_yielded(step, JOIN_REDUCTIONS_PER_SLICE as u32);
        assert_eq!(terminal, YieldingResumeTerminal::Active);
        // The final cell consumes the slice's remaining work. Its head is
        // retained until the next slice copies and releases that exact root.
        let pending = continuation.part.as_ref().expect("next part stays rooted");
        assert_eq!(pending.offset, 0);
        assert_eq!(pending.len, 0);
        let retained_root = pending.root;
        assert_eq!(destination.binary(retained_root), Some([].as_slice()));
        assert_eq!(destination.occupied, 3);
        assert_eq!(destination.max_occupied, 4);
        assert_eq!(destination.max_slots, 4);
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(destination.occupied, 2);
        assert!(destination.binary(retained_root).is_none());
        assert!(continuation.part.is_none());
        assert!(continuation.pending_part.is_none());
        assert!(continuation.pending_head.is_none());
        assert_eq!(destination.max_slots, 4);
    }

    #[test]
    fn selected_join_late_improper_tail_keeps_work_and_raises_badarg() {
        let mut destination = Destination::new([b"a".to_vec(), b"b".to_vec()], b",".to_vec());
        destination.improper_tail = true;
        let mut continuation = destination.make_continuation();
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
        let mut continuation = destination.make_continuation();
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

    #[test]
    fn selected_join_retries_each_terminal_without_losing_its_source() {
        let mut multi = Destination::new([b"a".to_vec(), b"b".to_vec()], b",".to_vec());
        multi.refuse_term_once = true;
        let mut continuation = multi.make_continuation();
        let mut context = YieldingResumeContext::new(&mut multi);
        assert_yielded(
            continuation.resume(&mut context).expect("refusal yields"),
            1,
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(continuation.output, b"a,b");
        assert!(matches!(
            continuation.pending_terminal,
            Some(BinaryJoinTerminal::ReturnBinary)
        ));
        let (step, terminal) = resume(&mut continuation, &mut multi);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert!(multi.returned_build);
        assert_eq!(continuation.output, b"a,b");

        let mut single = Destination::new([b"only".to_vec()], b",".to_vec());
        single.refuse_root_once = true;
        let mut continuation = single.make_continuation();
        let mut context = YieldingResumeContext::new(&mut single);
        assert_yielded(
            continuation.resume(&mut context).expect("refusal yields"),
            1,
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        let Some(BinaryJoinTerminal::ReturnRoot(expected)) = continuation.pending_terminal else {
            panic!("singleton root must remain pending");
        };
        let (step, terminal) = resume(&mut continuation, &mut single);
        assert_complete(step, 0);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(single.returned_root, Some(expected));
        assert_eq!(single.binary(expected), Some(b"only".as_slice()));

        let mut invalid = Destination::new([b"good".to_vec(), b"bad".to_vec()], b",".to_vec());
        invalid.invalid_head_at = Some(1);
        invalid.refuse_badarg_once = true;
        let mut continuation = invalid.make_continuation();
        let mut context = YieldingResumeContext::new(&mut invalid);
        assert_yielded(
            continuation.resume(&mut context).expect("refusal yields"),
            1,
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert!(matches!(
            continuation.pending_terminal,
            Some(BinaryJoinTerminal::Badarg)
        ));
        let (step, terminal) = resume(&mut continuation, &mut invalid);
        assert_complete(step, 0);
        assert_eq!(terminal, YieldingResumeTerminal::Raised);
        assert!(invalid.raised_badarg);
        assert_eq!(invalid.popped_parts, 2);
    }

    #[test]
    fn selected_join_retries_binary_projection_after_popping_a_head() {
        let mut destination = Destination::new([b"a".to_vec(), b"b".to_vec()], b",".to_vec());
        destination.refuse_binary_len_at = Some(1);
        let mut continuation = destination.make_continuation();
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_yielded(
            continuation.resume(&mut context).expect("refusal yields"),
            1,
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert!(continuation.pending_head.is_some());
        assert_eq!(destination.popped_parts, 2);
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(destination.observed, b"a,b");
        assert_eq!(destination.popped_parts, 2);
    }

    #[test]
    fn selected_join_retries_a_refused_binary_window_without_copying_twice() {
        let mut destination = Destination::new([b"a".to_vec(), b"b".to_vec()], b",".to_vec());
        destination.refuse_window_once = true;
        let mut continuation = destination.make_continuation();
        let mut context = YieldingResumeContext::new(&mut destination);
        assert_yielded(
            continuation.resume(&mut context).expect("refusal yields"),
            1,
        );
        assert_eq!(context.into_terminal(), YieldingResumeTerminal::Active);
        assert_eq!(continuation.part.as_ref().map(|part| part.offset), Some(0));
        assert!(continuation.output.is_empty());
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert_eq!(destination.observed, b"a,b");
    }

    #[test]
    fn selected_join_copies_the_return_plan_with_a_bounded_slice() {
        let large = vec![b'a'; JOIN_UNITS_PER_SLICE + 1];
        let mut destination = Destination::new([large, b"b".to_vec()], Vec::new());
        let mut continuation = destination.make_continuation();
        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_yielded(step, JOIN_REDUCTIONS_PER_SLICE as u32);
        assert_eq!(terminal, YieldingResumeTerminal::Active);

        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_yielded(step, JOIN_REDUCTIONS_PER_SLICE as u32);
        assert_eq!(terminal, YieldingResumeTerminal::Active);
        assert_eq!(continuation.output.len(), JOIN_UNITS_PER_SLICE + 2);
        assert!(continuation.return_copy.len() < continuation.output.len());
        assert!(matches!(
            continuation.pending_terminal,
            Some(BinaryJoinTerminal::ReturnBinary)
        ));

        let (step, terminal) = resume(&mut continuation, &mut destination);
        assert_complete(step, 1);
        assert_eq!(terminal, YieldingResumeTerminal::Returned);
        assert!(destination.returned_build);
        assert_eq!(continuation.output[JOIN_UNITS_PER_SLICE + 1], b'b');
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

struct EncodeUnsignedSeed {
    has_endianness: bool,
}

impl YieldingBifSeed for EncodeUnsignedSeed {
    fn root_seed_count(&self) -> usize {
        if self.has_endianness { 2 } else { 1 }
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if roots.len() != self.root_seed_count() || !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(EncodeUnsignedContinuation {
            integer: roots[0],
            endianness: roots.get(1).copied(),
            big_endian: true,
            phase: EncodeUnsignedPhase::Init,
            limb_count: 0,
            cursor: 0,
            high_bytes: 0,
            output: Vec::new(),
            return_copy: Vec::new(),
        }))
    }
}

#[derive(Clone, Copy)]
enum EncodeUnsignedPhase {
    Init,
    Encode,
    Return,
    Badarg,
    SystemLimit,
}

struct EncodeUnsignedContinuation {
    integer: YieldingRootId,
    endianness: Option<YieldingRootId>,
    big_endian: bool,
    phase: EncodeUnsignedPhase,
    limb_count: usize,
    cursor: usize,
    high_bytes: usize,
    output: Vec<u8>,
    return_copy: Vec<u8>,
}

impl EncodeUnsignedContinuation {
    const LIMBS_PER_SLICE: usize = 8192;
    const BYTES_PER_SLICE: usize = Self::LIMBS_PER_SLICE * 8;

    fn yielded() -> YieldingBifStep {
        YieldingBifStep::Yielded { reductions: 1 }
    }

    fn retry(error: YieldingResumeFailure) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match error {
            YieldingResumeFailure::Allocation
            | YieldingResumeFailure::Build
            | YieldingResumeFailure::RootInventory => Ok(Self::yielded()),
            other => Err(other),
        }
    }

    fn initialize(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Some(root) = self.endianness {
            self.big_endian = match context
                .atom_identity(root)?
                .as_ref()
                .map(|atom| atom.as_str())
            {
                Some("big") => true,
                Some("little") => false,
                _ => {
                    self.phase = EncodeUnsignedPhase::Badarg;
                    return self.finish(context);
                }
            };
        }
        match context.integer_sign_magnitude(self.integer)? {
            dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(_)
            | dreamvm_term::RegionSetIntegerSignMagnitude::PositiveOverflow => {}
            _ => {
                self.phase = EncodeUnsignedPhase::Badarg;
                return self.finish(context);
            }
        }
        let limb_count = context
            .copy_integer_limb_window(self.integer, 0, &mut [])?
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if limb_count == 0 {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let mut high = [0_u64; 1];
        if context.copy_integer_limb_window(self.integer, limb_count - 1, &mut high)?
            != Some(limb_count)
        {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let high_bytes = ((64 - high[0].leading_zeros()) as usize).div_ceil(8).max(1);
        let Some(byte_count) = (limb_count - 1)
            .checked_mul(8)
            .and_then(|bytes| bytes.checked_add(high_bytes))
        else {
            self.phase = EncodeUnsignedPhase::SystemLimit;
            return self.finish(context);
        };
        let supported = byte_count
            .checked_mul(8)
            .and_then(|bits| u64::try_from(bits).ok())
            .is_some_and(dreamvm_term::resident_binary_bit_extent_supported);
        if !supported {
            self.phase = EncodeUnsignedPhase::SystemLimit;
            return self.finish(context);
        }
        self.output
            .try_reserve_exact(byte_count)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        self.limb_count = limb_count;
        self.cursor = if self.big_endian { limb_count } else { 0 };
        self.high_bytes = high_bytes;
        self.phase = EncodeUnsignedPhase::Encode;
        Ok(Self::yielded())
    }

    fn encode(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let (start, width) = if self.big_endian {
            let start = self.cursor.saturating_sub(Self::LIMBS_PER_SLICE);
            (start, self.cursor - start)
        } else {
            (
                self.cursor,
                (self.limb_count - self.cursor).min(Self::LIMBS_PER_SLICE),
            )
        };
        let mut limbs = [0_u64; Self::LIMBS_PER_SLICE];
        if context.copy_integer_limb_window(self.integer, start, &mut limbs[..width])?
            != Some(self.limb_count)
        {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        if self.big_endian {
            for (offset, limb) in limbs[..width].iter().enumerate().rev() {
                let bytes = limb.to_be_bytes();
                let count = if start + offset == self.limb_count - 1 {
                    self.high_bytes
                } else {
                    8
                };
                self.output.extend_from_slice(&bytes[8 - count..]);
            }
            self.cursor = start;
        } else {
            for (offset, limb) in limbs[..width].iter().enumerate() {
                let bytes = limb.to_le_bytes();
                let count = if start + offset == self.limb_count - 1 {
                    self.high_bytes
                } else {
                    8
                };
                self.output.extend_from_slice(&bytes[..count]);
            }
            self.cursor += width;
        }
        if self.cursor == if self.big_endian { 0 } else { self.limb_count } {
            self.phase = EncodeUnsignedPhase::Return;
        }
        Ok(Self::yielded())
    }

    fn finish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.phase {
            EncodeUnsignedPhase::Badarg => context.raise_badarg()?,
            EncodeUnsignedPhase::SystemLimit => context.raise_system_limit()?,
            EncodeUnsignedPhase::Return => {
                let copied = self.return_copy.len();
                let take = (self.output.len() - copied).min(Self::BYTES_PER_SLICE);
                self.return_copy
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                self.return_copy
                    .extend_from_slice(&self.output[copied..copied + take]);
                if copied + take != self.output.len() {
                    return Ok(Self::yielded());
                }
                let bytes = std::mem::take(&mut self.return_copy);
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    builder.select_result(value)
                })
                .map_err(|_| YieldingResumeFailure::Build)?;
                context.return_prepared_term_plan(plan)?;
            }
            EncodeUnsignedPhase::Init | EncodeUnsignedPhase::Encode => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

impl YieldingBifContinuation for EncodeUnsignedContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = match self.phase {
            EncodeUnsignedPhase::Init => self.initialize(context),
            EncodeUnsignedPhase::Encode => self.encode(context),
            EncodeUnsignedPhase::Return
            | EncodeUnsignedPhase::Badarg
            | EncodeUnsignedPhase::SystemLimit => self.finish(context),
        };
        match result {
            Err(error) => Self::retry(error),
            step => step,
        }
    }
}

/// Encode a nonnegative integer using OTP's default big-endian byte order.

#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_encode_unsigned_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(EncodeUnsignedSeed {
        has_endianness: false,
    }))
}

/// Encode a nonnegative integer using the requested big or little byte order.

#[dreamvm_bif_macro::bif(module = "binary", name = "encode_unsigned", arity = 2, cost = 1)]
pub fn bif_binary_encode_unsigned_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(EncodeUnsignedSeed {
        has_endianness: true,
    }))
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

struct DecodeUnsignedSeed {
    has_endianness: bool,
}

impl YieldingBifSeed for DecodeUnsignedSeed {
    fn root_seed_count(&self) -> usize {
        if self.has_endianness { 2 } else { 1 }
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if roots.len() != self.root_seed_count() || !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(DecodeUnsignedContinuation {
            binary: roots[0],
            endianness: roots.get(1).copied(),
            big_endian: true,
            phase: DecodeUnsignedPhase::Init,
            length: 0,
            cursor: 0,
            bound: 0,
            current_limb: 0,
            bytes_in_limb: 0,
            limbs: Vec::new(),
        }))
    }
}

#[derive(Clone, Copy)]
enum DecodeUnsignedPhase {
    Init,
    Scan,
    Reserve,
    Assemble,
    Return,
    Badarg,
    SystemLimit,
}

struct DecodeUnsignedContinuation {
    binary: YieldingRootId,
    endianness: Option<YieldingRootId>,
    big_endian: bool,
    phase: DecodeUnsignedPhase,
    length: usize,
    cursor: usize,
    bound: usize,
    current_limb: u64,
    bytes_in_limb: usize,
    limbs: Vec<u64>,
}

impl DecodeUnsignedContinuation {
    const BYTES_PER_SLICE: usize = 64 * 1024;

    fn yielded() -> YieldingBifStep {
        YieldingBifStep::Yielded { reductions: 1 }
    }

    fn retry(error: YieldingResumeFailure) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match error {
            YieldingResumeFailure::Allocation
            | YieldingResumeFailure::Build
            | YieldingResumeFailure::RootInventory => Ok(Self::yielded()),
            other => Err(other),
        }
    }

    fn initialize(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Some(root) = self.endianness {
            self.big_endian = match context
                .atom_identity(root)?
                .as_ref()
                .map(|atom| atom.as_str())
            {
                Some("big") => true,
                Some("little") => false,
                _ => {
                    self.phase = DecodeUnsignedPhase::Badarg;
                    return self.finish(context);
                }
            };
        }
        let Some(length) = context.binary_len(self.binary)? else {
            self.phase = DecodeUnsignedPhase::Badarg;
            return self.finish(context);
        };
        self.length = length;
        self.cursor = if self.big_endian { 0 } else { length };
        self.phase = if length == 0 {
            DecodeUnsignedPhase::Return
        } else {
            DecodeUnsignedPhase::Scan
        };
        Ok(Self::yielded())
    }

    fn scan(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let (start, width) = if self.big_endian {
            (
                self.cursor,
                (self.length - self.cursor).min(Self::BYTES_PER_SLICE),
            )
        } else {
            let start = self.cursor.saturating_sub(Self::BYTES_PER_SLICE);
            (start, self.cursor - start)
        };
        let significant = context
            .with_binary_window(self.binary, start, width, |bytes| {
                if self.big_endian {
                    bytes.iter().position(|byte| *byte != 0)
                } else {
                    bytes.iter().rposition(|byte| *byte != 0)
                }
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        if let Some(offset) = significant {
            self.bound = if self.big_endian {
                start + offset
            } else {
                start + offset + 1
            };
            self.phase = DecodeUnsignedPhase::Reserve;
        } else {
            self.cursor = if self.big_endian {
                start + width
            } else {
                start
            };
            if self.cursor == if self.big_endian { self.length } else { 0 } {
                self.phase = DecodeUnsignedPhase::Return;
            }
        }
        Ok(Self::yielded())
    }

    fn reserve(&mut self) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let significant_bytes = if self.big_endian {
            self.length - self.bound
        } else {
            self.bound
        };
        let limbs = significant_bytes / 8 + usize::from(significant_bytes % 8 != 0);
        if limbs > (crate::numeric::MAX_BIGNUM_BITS / 64) as usize {
            self.phase = DecodeUnsignedPhase::SystemLimit;
            return Ok(Self::yielded());
        }
        self.limbs
            .try_reserve_exact(limbs)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        self.cursor = if self.big_endian { self.length } else { 0 };
        self.phase = DecodeUnsignedPhase::Assemble;
        Ok(Self::yielded())
    }

    fn assemble(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let (start, width) = if self.big_endian {
            let start = self
                .cursor
                .saturating_sub(Self::BYTES_PER_SLICE)
                .max(self.bound);
            (start, self.cursor - start)
        } else {
            (
                self.cursor,
                (self.bound - self.cursor).min(Self::BYTES_PER_SLICE),
            )
        };
        context
            .with_binary_window(self.binary, start, width, |bytes| {
                if self.big_endian {
                    for byte in bytes.iter().rev() {
                        self.push_byte(*byte);
                    }
                } else {
                    for byte in bytes {
                        self.push_byte(*byte);
                    }
                }
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        if self.big_endian {
            self.cursor = start;
        } else {
            self.cursor += width;
        }
        if self.cursor == self.bound {
            if self.bytes_in_limb != 0 {
                self.limbs.push(self.current_limb);
                self.current_limb = 0;
                self.bytes_in_limb = 0;
            }
            self.phase = DecodeUnsignedPhase::Return;
        }
        Ok(Self::yielded())
    }

    fn push_byte(&mut self, byte: u8) {
        self.current_limb |= u64::from(byte) << (self.bytes_in_limb * 8);
        self.bytes_in_limb += 1;
        if self.bytes_in_limb == 8 {
            self.limbs.push(self.current_limb);
            self.current_limb = 0;
            self.bytes_in_limb = 0;
        }
    }

    fn finish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.phase {
            DecodeUnsignedPhase::Badarg => context.raise_badarg()?,
            DecodeUnsignedPhase::SystemLimit => context.raise_system_limit()?,
            DecodeUnsignedPhase::Return => {
                context.return_term(&[], |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let value = builder.integer_from_magnitude(false, &self.limbs)?;
                    builder.select_result(value)
                })?;
            }
            DecodeUnsignedPhase::Init
            | DecodeUnsignedPhase::Scan
            | DecodeUnsignedPhase::Reserve
            | DecodeUnsignedPhase::Assemble => return Err(YieldingResumeFailure::BackendInvariant),
        }
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

impl YieldingBifContinuation for DecodeUnsignedContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = match self.phase {
            DecodeUnsignedPhase::Init => self.initialize(context),
            DecodeUnsignedPhase::Scan => self.scan(context),
            DecodeUnsignedPhase::Reserve => self.reserve(),
            DecodeUnsignedPhase::Assemble => self.assemble(context),
            DecodeUnsignedPhase::Return
            | DecodeUnsignedPhase::Badarg
            | DecodeUnsignedPhase::SystemLimit => self.finish(context),
        };
        match result {
            Err(error) => Self::retry(error),
            step => step,
        }
    }
}

/// Decode a whole-byte binary using OTP's default big-endian byte order.

#[dreamvm_bif_macro::bif(module = "binary", name = "decode_unsigned", arity = 1, cost = 1)]
pub fn bif_binary_decode_unsigned_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(DecodeUnsignedSeed {
        has_endianness: false,
    }))
}

/// Decode a whole-byte binary using the requested big or little byte order.

#[dreamvm_bif_macro::bif(module = "binary", name = "decode_unsigned", arity = 2, cost = 1)]
pub fn bif_binary_decode_unsigned_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(YieldingBifStart::new(DecodeUnsignedSeed {
        has_endianness: true,
    }))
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
// It is a NIF stub in OTP that delegates to the same C implementation as
// `erlang:list_to_binary/1`. DREAM uses the selected bounded traversal for
// both lexical registrations.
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

#[dreamvm_bif_macro::bif(module = "binary", name = "list_to_bin", arity = 1, cost = 1)]
pub fn bif_binary_list_to_bin_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    crate::stdlib::selected_list_to_binary_body(call, args)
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

/// Selected lexical `binary:longest_common_suffix/1` admission.
///
/// Returns the common suffix length in bytes. OTP's
/// `erl_bif_binary.c::binary_longest_common_suffix_1` calls the same bounded
/// comparison as the prefix BIF, with reverse-byte order.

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
/// Return the exact retained allocation size without borrowing binary bytes.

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

#[cfg(test)]
mod stage15_fast_path_tests {
    use super::*;

    #[test]
    fn scan_match_window_collects_multiple_matches_in_single_borrow() {
        for (patterns, expected_matches) in [
            (vec![b",".as_slice()], vec![(1, 1), (3, 1), (5, 1), (7, 1)]),
            (vec![b"ab".as_slice()], vec![(0, 2), (2, 2), (4, 2)]),
            (
                vec![b"a".as_slice(), b"ab".as_slice()],
                vec![(0, 2), (2, 2), (4, 2), (6, 1)],
            ),
        ] {
            let haystack = match expected_matches.len() {
                4 if patterns[0] == b"," => b"x,y,z,w,q".as_slice(),
                3 => b"abababx".as_slice(),
                _ => b"abababa".as_slice(),
            };
            let tag = if patterns.len() > 1 { "ac" } else { "bm" };
            let compiled = CompiledPattern::build(patterns, tag).unwrap();
            let mut scanner = BilledMatchScanner::new(compiled).unwrap();
            let mut cursor = 0_usize;
            let mut mode = MatchScanMode::Continue;
            let mut found = Vec::new();
            let (_, finished) = scan_match_window(
                haystack,
                MatchWindowBounds {
                    start: 0,
                    hi: haystack.len(),
                    global: true,
                },
                &mut cursor,
                &mut mode,
                &mut scanner,
                &mut found,
            )
            .unwrap();
            assert!(finished);
            assert_eq!(found, expected_matches);
        }
    }

    #[test]
    fn scan_match_window_matches_across_sliced_windows() {
        let haystack = b"xxabxxabxabxx";
        let compiled_full =
            CompiledPattern::build([b"a".as_slice(), b"ab".as_slice()], "ac").unwrap();
        let compiled_split =
            CompiledPattern::build([b"a".as_slice(), b"ab".as_slice()], "ac").unwrap();

        let mut full_scanner = BilledMatchScanner::new(compiled_full).unwrap();
        let mut full_cursor = 0;
        let mut full_mode = MatchScanMode::Continue;
        let mut full_found = Vec::new();
        let (_, finished) = scan_match_window(
            haystack,
            MatchWindowBounds {
                start: 0,
                hi: haystack.len(),
                global: true,
            },
            &mut full_cursor,
            &mut full_mode,
            &mut full_scanner,
            &mut full_found,
        )
        .unwrap();
        assert!(finished);

        let mut split_scanner = BilledMatchScanner::new(compiled_split).unwrap();
        let mut split_cursor = 0;
        let mut split_mode = MatchScanMode::Continue;
        let mut split_found = Vec::new();
        while split_cursor < haystack.len() {
            let start = split_cursor;
            let end = (start + 3).min(haystack.len());
            let (_, done) = scan_match_window(
                &haystack[start..end],
                MatchWindowBounds {
                    start,
                    hi: haystack.len(),
                    global: true,
                },
                &mut split_cursor,
                &mut split_mode,
                &mut split_scanner,
                &mut split_found,
            )
            .unwrap();
            if done {
                break;
            }
        }
        assert_eq!(split_found, full_found);
    }
}
