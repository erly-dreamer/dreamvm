//! Search and lookup BIFs: `member/2`, `keyfind/3`, `keysearch/3`,
//! `keymember/3`.
//!
//! `member/2` compares with BEAM `=:=` (exact equality): OTP's `lists_member_2`
//! tests each cell with `(item == term) || (non_immed_key && eq(item, term))`,
//! where `eq()` is exact term equality that does not coerce int versus float.
//! So `member(1, [1.0])` and `member(1.0, [1])` are both `false`. The
//! `non_immed_key` branch is a performance shortcut (immediate keys need only
//! pointer equality); it does not change the result. The resident continuation
//! requests exact equality from the process-owned term scope.
//!
//! The key family (`keyfind/3`, `keysearch/3`, `keymember/3`) follows OTP's
//! `erl_bif_lists.c:keyfind`: when the search key is a 60-bit signed small integer
//! (`-(1 << 59) ..= (1 << 59) - 1`), OTP converts the integer to `double` and
//! matches tuple elements using exact term equality first and lossy float
//! equality against float elements. For non-small keys, OTP uses `CMP_EQ`
//! (exact numeric `==`). Verified against OTP 29.0.5:
//! `lists:keyfind(1, 1, [{1.0, a}]) -> {1.0, a}` and
//! `lists:keyfind(9007199254740993, 1, [{9007199254740992.0, a}]) -> {9007199254740992.0, a}`.

use crate::selected_raise;
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, NativePinned, RegionSetListVisit, TermNumber, TermRef, TermRefListItem,
};

use dreamvm_error::{YieldingBifContinuation, YieldingBifStep};
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingEquality, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{LexicalTermClass, RegionSetNumber, RegionSetTermProjectionRejection};

// ---------------------------------------------------------------------------
// lists:member/2 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// Selected lexical `lists:member/2` admission.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "member",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_member_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Some(outcome) = try_fast_member_2(call, args) {
        return outcome;
    }
    NativeOutcome::YieldingBifStart(start_member())
}

const MEMBER_CELLS_PER_REDUCTION: usize = 16;
const MEMBER_REDUCTIONS_PER_SLICE: usize = 4_000;
const MEMBER_CELLS_PER_SLICE: usize = MEMBER_CELLS_PER_REDUCTION * MEMBER_REDUCTIONS_PER_SLICE;
const LIST_SEARCH_FAST_MAX_CELLS: usize = 1_024;
const MEMBER_FAST_MAX_REDUCTIONS: u32 =
    (LIST_SEARCH_FAST_MAX_CELLS / MEMBER_CELLS_PER_REDUCTION) as u32;

fn try_fast_member_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> Option<NativeOutcome<'call>> {
    enum FastMemberOutcome {
        Found(usize),
        NotFound(usize),
        Improper(usize),
        Fallback,
    }

    if call.reductions_remaining() <= MEMBER_FAST_MAX_REDUCTIONS {
        return None;
    }
    let Ok(scan) = args.with_term_ref_pair(0, 1, |elem, list| {
        let mut visited = 0usize;
        let mut found = false;
        let mut improper = false;
        let mut projection_err = false;
        let visit_result = list.visit_list(LIST_SEARCH_FAST_MAX_CELLS, |item| match item {
            TermRefListItem::Element(head) => {
                visited += 1;
                match elem.exact_equal(head) {
                    Ok(true) => {
                        found = true;
                        false
                    }
                    Ok(false) => true,
                    Err(_) => {
                        projection_err = true;
                        false
                    }
                }
            }
            TermRefListItem::ImproperTail(_) => {
                improper = true;
                false
            }
        });
        if projection_err {
            return FastMemberOutcome::Fallback;
        }
        let Ok(visit) = visit_result else {
            return FastMemberOutcome::Fallback;
        };
        if found {
            FastMemberOutcome::Found(visited)
        } else if improper {
            FastMemberOutcome::Improper(visited)
        } else {
            match visit {
                RegionSetListVisit::Proper { elements } => FastMemberOutcome::NotFound(elements),
                RegionSetListVisit::Improper { elements } => FastMemberOutcome::Improper(elements),
                RegionSetListVisit::Limit { .. }
                | RegionSetListVisit::Cycle { .. }
                | RegionSetListVisit::Stopped { .. } => FastMemberOutcome::Fallback,
            }
        }
    }) else {
        return None;
    };

    match scan {
        FastMemberOutcome::Found(cells) => {
            let outcome = call.return_bool(args, true).ok()?;
            let reds = MemberContinuation::reductions_for(cells);
            if reds > 0 {
                call.charge_extra_reductions(reds);
            }
            Some(outcome)
        }
        FastMemberOutcome::NotFound(cells) => {
            let outcome = call.return_bool(args, false).ok()?;
            let reds = MemberContinuation::reductions_for(cells);
            if reds > 0 {
                call.charge_extra_reductions(reds);
            }
            Some(outcome)
        }
        FastMemberOutcome::Improper(cells) => {
            let reds = MemberContinuation::reductions_for(cells);
            if reds > 0 {
                call.charge_extra_reductions(reds);
            }
            Some(selected_raise(call, ExceptionSpec::Badarg))
        }
        FastMemberOutcome::Fallback => None,
    }
}

fn start_member() -> YieldingBifStart {
    YieldingBifStart::new(MemberSeed)
}

struct MemberSeed;

impl YieldingBifSeed for MemberSeed {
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
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [elem, list] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(MemberContinuation {
            elem: *elem,
            list: *list,
        }))
    }
}

struct MemberContinuation {
    elem: YieldingRootId,
    list: YieldingRootId,
}

impl MemberContinuation {
    fn reductions_for(cells: usize) -> u32 {
        cells
            .div_ceil(MEMBER_CELLS_PER_REDUCTION)
            .try_into()
            .expect("one member slice is bounded")
    }
}

fn bool_atom(value: bool) -> erly_symbols::Atom {
    use std::sync::OnceLock;
    static TRUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if value {
        TRUE.get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is an ASCII atom"))
            .clone()
    } else {
        FALSE
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"false").expect("false is an ASCII atom")
            })
            .clone()
    }
}

fn return_bool(
    context: &mut YieldingResumeContext<'_>,
    value: bool,
) -> Result<(), YieldingResumeFailure> {
    context.return_term(&[], |builder, roots| {
        debug_assert!(roots.is_empty());
        let value = builder.atom(bool_atom(value))?;
        builder.select_result(value)
    })
}

impl YieldingBifContinuation for MemberContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        for scanned in 0..MEMBER_CELLS_PER_SLICE {
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    return_bool(context, false)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Cons { head } => {
                    let equal = context.roots_equal(head, self.elem, YieldingEquality::Exact)?;
                    context.release_root(head)?;
                    if equal {
                        return_bool(context, true)?;
                        return Ok(YieldingBifStep::Complete {
                            reductions: Self::reductions_for(scanned + 1),
                        });
                    }
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: MEMBER_REDUCTIONS_PER_SLICE as u32,
        })
    }
}

// ---------------------------------------------------------------------------
// lists:keyfind/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// Selected lexical `lists:keyfind/3` admission.
///
/// The position must be a positive integer at most `2^59 - 1`; otherwise the
/// call raises `badarg` before searching the list.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keyfind",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keyfind_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_key_admission(call, args, KeyOutcome::Tuple)
}

const KEYFIND_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYFIND_CELLS_PER_SLICE: usize = 10 * KEYFIND_REDUCTIONS_PER_SLICE as usize;

fn start_key(pos: usize, small_key_float: Option<f64>, outcome: KeyOutcome) -> YieldingBifStart {
    YieldingBifStart::new(KeySeed {
        pos,
        small_key_float,
        outcome,
    })
}

#[derive(Clone, Copy)]
enum KeyOutcome {
    Tuple,
    Search,
    Boolean,
}

impl KeyOutcome {
    fn cells_per_slice(self) -> usize {
        match self {
            Self::Tuple => KEYFIND_CELLS_PER_SLICE,
            Self::Search => KEYSEARCH_CELLS_PER_SLICE,
            Self::Boolean => KEYMEMBER_CELLS_PER_SLICE,
        }
    }

    fn reductions_per_slice(self) -> u32 {
        match self {
            Self::Tuple => KEYFIND_REDUCTIONS_PER_SLICE,
            Self::Search => KEYSEARCH_REDUCTIONS_PER_SLICE,
            Self::Boolean => KEYMEMBER_REDUCTIONS_PER_SLICE,
        }
    }
}

struct KeySeed {
    pos: usize,
    small_key_float: Option<f64>,
    outcome: KeyOutcome,
}

impl YieldingBifSeed for KeySeed {
    fn root_seed_count(&self) -> usize {
        2
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Argument(2)]
            .get(index)
            .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [key, list] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(KeyContinuation {
            key: *key,
            pos: self.pos,
            small_key_float: self.small_key_float,
            list: *list,
            outcome: self.outcome,
        }))
    }
}

struct KeyContinuation {
    key: YieldingRootId,
    pos: usize,
    small_key_float: Option<f64>,
    list: YieldingRootId,
    outcome: KeyOutcome,
}

fn value_atom() -> erly_symbols::Atom {
    use std::sync::OnceLock;
    static VALUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    VALUE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"value").expect("value is an ASCII atom"))
        .clone()
}

impl YieldingBifContinuation for KeyContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        for _ in 0..self.outcome.cells_per_slice() {
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    return_bool(context, false)?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
                YieldingListCell::Cons { head } => {
                    let matched = if context
                        .tuple_arity(head)?
                        .is_some_and(|arity| arity >= self.pos)
                    {
                        let field = context.retain_tuple_element(head, self.pos - 1)?;
                        let matched = if let Some(float_key) = self.small_key_float {
                            if context.roots_equal(field, self.key, YieldingEquality::Exact)? {
                                true
                            } else if context.etf_term_class(field)? == LexicalTermClass::Float {
                                matches!(
                                    context.number(field)?,
                                    Some(RegionSetNumber::Float(f)) if f == float_key
                                )
                            } else {
                                false
                            }
                        } else {
                            context.roots_equal(field, self.key, YieldingEquality::Equivalent)?
                        };
                        context.release_root(field)?;
                        matched
                    } else {
                        false
                    };
                    if matched {
                        match self.outcome {
                            KeyOutcome::Tuple => context.return_root(head)?,
                            KeyOutcome::Boolean => {
                                context.release_root(head)?;
                                return_bool(context, true)?;
                            }
                            KeyOutcome::Search => {
                                context.return_term(&[head], |builder, roots| {
                                    let value = builder.atom(value_atom())?;
                                    let tuple = builder.existing(roots.get(0).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?)?;
                                    let result = builder.tuple(&[value, tuple])?;
                                    builder.select_result(result)
                                })?;
                            }
                        }
                        return Ok(YieldingBifStep::Complete { reductions: 0 });
                    }
                    context.release_root(head)?;
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: self.outcome.reductions_per_slice(),
        })
    }
}

// ---------------------------------------------------------------------------
// lists:keysearch/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// Selected lexical `lists:keysearch/3` admission.
///
/// The position must be a positive integer at most `2^59 - 1`; otherwise the
/// call raises `badarg` before searching the list.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keysearch",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keysearch_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_key_admission(call, args, KeyOutcome::Search)
}

const KEYSEARCH_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYSEARCH_CELLS_PER_SLICE: usize = 10 * KEYSEARCH_REDUCTIONS_PER_SLICE as usize;

// ---------------------------------------------------------------------------
// lists:keymember/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// Selected lexical `lists:keymember/3` admission.
///
/// The position must be a positive integer at most `2^59 - 1`; otherwise the
/// call raises `badarg` before searching the list.
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keymember",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keymember_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_key_admission(call, args, KeyOutcome::Boolean)
}

// OTP 29.0.5 erl_term.h uses a signed 60-bit small payload on 64-bit BEAM.
// DREAM's wider small representation does not widen this public BIF guard
// or OTP's lossy float fast path.
const OTP_SMALL_MIN: i64 = -(1_i64 << 59);
const OTP_KEY_POSITION_MAX: i64 = (1_i64 << 59) - 1;

const KEYMEMBER_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYMEMBER_CELLS_PER_SLICE: usize = 10 * KEYMEMBER_REDUCTIONS_PER_SLICE as usize;

#[must_use]
const fn small_key_float(key: i64) -> Option<f64> {
    if key >= OTP_SMALL_MIN && key <= OTP_KEY_POSITION_MAX {
        Some(key as f64)
    } else {
        None
    }
}

fn selected_key_admission<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    outcome: KeyOutcome,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let position = match args.with_term_ref(1, |position| position.as_small()) {
        Ok(Some(position)) if (1..=OTP_KEY_POSITION_MAX).contains(&position) => position as usize,
        Ok(_) => return selected_raise(call, ExceptionSpec::Badarg),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_raise(call, ExceptionSpec::RustPanic),
    };
    let small_key_float = match args.with_term_ref(0, |key| key.as_small()) {
        Ok(Some(key)) => small_key_float(key),
        Ok(None) => None,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_raise(call, ExceptionSpec::RustPanic),
    };
    if let Some(fast_outcome) = try_fast_key(call, args, position, small_key_float, outcome) {
        return fast_outcome;
    }
    NativeOutcome::YieldingBifStart(start_key(position, small_key_float, outcome))
}

fn key_tuple_matches(
    head: TermRef<'_>,
    key: TermRef<'_>,
    position: usize,
    small_key_float: Option<f64>,
) -> Result<bool, RegionSetTermProjectionRejection> {
    let matched = head
        .with_tuple(|tuple| {
            if tuple.arity() < position {
                return Ok(false);
            }
            tuple.with_element(position - 1, |field| {
                if let Some(float_key) = small_key_float {
                    if field.exact_equal(key)? {
                        Ok(true)
                    } else if field.class()? == LexicalTermClass::Float {
                        Ok(matches!(
                            field.as_number()?,
                            Some(TermNumber::Float(f)) if f == float_key
                        ))
                    } else {
                        Ok(false)
                    }
                } else {
                    field.equivalent_equal(key)
                }
            })?
        })?
        .transpose()?
        .unwrap_or(false);
    Ok(matched)
}

fn try_fast_key<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    position: usize,
    small_key_float: Option<f64>,
    outcome: KeyOutcome,
) -> Option<NativeOutcome<'call>> {
    enum FastKeyHit<'call> {
        Boolean,
        Return(NativeOutcome<'call>),
        SearchPin(NativePinned<'call>),
        InstallError(NativeCallInstallRejection),
    }
    enum FastKeyScan<'call> {
        Hit(FastKeyHit<'call>),
        NotFound,
        Improper,
        Fallback,
    }

    let Ok(scan) = args.with_term_ref_pair(0, 2, |key, list| {
        let mut hit = None;
        let mut improper = false;
        let mut projection_err = false;
        let visit_result = list.visit_list(LIST_SEARCH_FAST_MAX_CELLS, |item| match item {
            TermRefListItem::Element(head) => {
                match key_tuple_matches(head, key, position, small_key_float) {
                    Ok(false) => true,
                    Ok(true) => {
                        hit = Some(match outcome {
                            KeyOutcome::Boolean => FastKeyHit::Boolean,
                            KeyOutcome::Tuple => match call.return_term(head) {
                                Ok(out) => FastKeyHit::Return(out),
                                Err(err) => FastKeyHit::InstallError(err),
                            },
                            KeyOutcome::Search => match call.pin(head) {
                                Ok(pin) => FastKeyHit::SearchPin(pin),
                                Err(err) => FastKeyHit::InstallError(err),
                            },
                        });
                        false
                    }
                    Err(_) => {
                        projection_err = true;
                        false
                    }
                }
            }
            TermRefListItem::ImproperTail(_) => {
                improper = true;
                false
            }
        });
        if projection_err {
            return FastKeyScan::Fallback;
        }
        if let Some(hit) = hit {
            return FastKeyScan::Hit(hit);
        }
        let Ok(visit) = visit_result else {
            return FastKeyScan::Fallback;
        };
        if improper {
            return FastKeyScan::Improper;
        }
        match visit {
            RegionSetListVisit::Proper { .. } => FastKeyScan::NotFound,
            RegionSetListVisit::Improper { .. } => FastKeyScan::Improper,
            RegionSetListVisit::Limit { .. }
            | RegionSetListVisit::Cycle { .. }
            | RegionSetListVisit::Stopped { .. } => FastKeyScan::Fallback,
        }
    }) else {
        return None;
    };

    match scan {
        FastKeyScan::Hit(FastKeyHit::Boolean) => call.return_bool(args, true).ok(),
        FastKeyScan::Hit(FastKeyHit::Return(out)) => Some(out),
        FastKeyScan::Hit(FastKeyHit::SearchPin(pinned)) => {
            match call.return_built_with_pins(args, &[], &[pinned], |builder| {
                let value = builder.atom(value_atom())?;
                let tuple = builder.pinned(0)?;
                let result = builder.tuple(&[value, tuple])?;
                builder.select(result)
            }) {
                Ok(out) => Some(out),
                Err(err) => Some(selected_raise(call, ExceptionSpec::from(err))),
            }
        }
        FastKeyScan::Hit(FastKeyHit::InstallError(err)) => {
            Some(selected_raise(call, ExceptionSpec::from(err)))
        }
        FastKeyScan::NotFound => call.return_bool(args, false).ok(),
        FastKeyScan::Improper => Some(selected_raise(call, ExceptionSpec::Badarg)),
        FastKeyScan::Fallback => None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_key_float_boundary_and_lossy_conversion() {
        assert_eq!(small_key_float(0), Some(0.0));
        assert_eq!(small_key_float(1), Some(1.0));
        assert_eq!(small_key_float(-1), Some(-1.0));
        // 2^53 + 1 rounds to 2^53 in f64 (lossy fast path in OTP keyfind)
        assert_eq!(
            small_key_float(9_007_199_254_740_993),
            Some(9_007_199_254_740_992.0)
        );
        assert_eq!(
            small_key_float(-9_007_199_254_740_993),
            Some(-9_007_199_254_740_992.0)
        );
        // Boundaries of 60-bit signed small integer
        assert_eq!(small_key_float(OTP_SMALL_MIN), Some(OTP_SMALL_MIN as f64));
        assert_eq!(
            small_key_float(OTP_KEY_POSITION_MAX),
            Some(OTP_KEY_POSITION_MAX as f64)
        );
        // Outside 60-bit signed range (bignums on OTP)
        assert_eq!(small_key_float(OTP_SMALL_MIN - 1), None);
        assert_eq!(small_key_float(OTP_KEY_POSITION_MAX + 1), None);
    }

    #[test]
    fn key_seed_declares_exact_argument_roots() {
        let seed = KeySeed {
            pos: 1,
            small_key_float: Some(9_007_199_254_740_992.0),
            outcome: KeyOutcome::Tuple,
        };
        assert_eq!(seed.root_seed_count(), 2);
        assert_eq!(seed.root_seed(0), Some(YieldingRootSeed::Argument(0)));
        assert_eq!(seed.root_seed(1), Some(YieldingRootSeed::Argument(2)));
        assert_eq!(seed.root_seed(2), None);
    }

    use dreamvm_bif_traits::{
        NativeCallBackend, NativeCallBackendRejection, NativeCallBrand, RegionTermRefPairVisitor,
        RegionTermRefVisitor, TermScope, TermScopeBackend,
    };
    use dreamvm_term::{
        ExecutionWord, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
        RegionSetPinnedTerm, RegionSetTermBuildRejection, SchedulerTermLease, TermBuildRootMap,
        VmIdentityDomain, VmIdentityRuntimeOwner,
    };
    use std::sync::atomic::{AtomicU32, Ordering};

    fn test_intern_atom(
        atom: erly_symbols::Atom,
    ) -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
        static NEXT_ID: AtomicU32 = AtomicU32::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Ok(dreamvm_term::AtomIndex::pack(atom, id, 0))
    }

    type SearchArgBuilder = Box<
        dyn FnOnce(&mut dreamvm_term::TermBuilder<'_>) -> Result<(), RegionSetTermBuildRejection>,
    >;

    struct ResidentSearchArgs {
        _runtime: VmIdentityRuntimeOwner,
        owner: RegionSetOwner,
        lease: SchedulerTermLease,
        words: Vec<ExecutionWord>,
    }

    impl ResidentSearchArgs {
        fn build(builders: Vec<SearchArgBuilder>) -> Self {
            let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
            let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
            let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
            let mut words = Vec::with_capacity(builders.len());
            for build in builders {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| build(builder))
                    .unwrap()
                    .prepare_same_vm_process_term_build(
                        test_intern_atom,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                    )
                    .unwrap();
                let word = owner
                    .install_prepared_term_build(
                        &lease,
                        Box::new([]),
                        RegionSetFragmentInstallVHeapBase::default(),
                        plan,
                    )
                    .unwrap()
                    .exported_root;
                words.push(word);
            }
            Self {
                _runtime: runtime,
                owner,
                lease,
                words,
            }
        }
    }

    impl TermScopeBackend for ResidentSearchArgs {
        fn argument_count(&self) -> usize {
            self.words.len()
        }

        fn with_argument(
            &self,
            index: usize,
            visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let word = *self
                .words
                .get(index)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, word, |value| visitor.visit(value))
                .map_err(BifArgAccessRejection::Resident)
        }

        fn with_argument_pair(
            &self,
            left: usize,
            right: usize,
            visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            let left_word = *self
                .words
                .get(left)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: left,
                    len: self.words.len(),
                })?;
            let right_word = *self
                .words
                .get(right)
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index: right,
                    len: self.words.len(),
                })?;
            self.owner
                .with_term_ref(&self.lease, left_word, |left_value| {
                    self.owner
                        .with_term_ref(&self.lease, right_word, |right_value| {
                            visitor.visit(left_value, right_value)
                        })
                        .expect("right search argument remains resident")
                })
                .map_err(BifArgAccessRejection::Resident)
        }

        fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
            if index < self.words.len() {
                Ok(1)
            } else {
                Err(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })
            }
        }
    }

    #[derive(Default)]
    struct SearchCallBackend {
        reductions_remaining: u32,
        direct_atoms: bool,
        atom: Option<erly_symbols::Atom>,
        returned_term: Option<RegionSetPinnedTerm>,
        pins: Vec<RegionSetPinnedTerm>,
        built: Option<(Vec<usize>, Vec<usize>, PreparedTermBuildPlan)>,
        exception: Option<ExceptionSpec>,
    }

    impl NativeCallBackend for SearchCallBackend {
        fn retain_pin(
            &mut self,
            value: RegionSetPinnedTerm,
        ) -> Result<usize, NativeCallBackendRejection> {
            let idx = self.pins.len();
            self.pins.push(value);
            Ok(idx)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, value: RegionSetPinnedTerm) -> bool {
            self.returned_term = Some(value);
            true
        }

        fn install_return_atom(
            &mut self,
            value: erly_symbols::Atom,
        ) -> Result<(), erly_symbols::Atom> {
            if self.direct_atoms {
                self.atom = Some(value);
                Ok(())
            } else {
                Err(value)
            }
        }

        fn install_return_build(
            &mut self,
            arguments: &[usize],
            pins: Vec<usize>,
            plan: PreparedTermBuildPlan,
        ) -> Result<(), NativeCallBackendRejection> {
            self.built = Some((arguments.to_vec(), pins, plan));
            Ok(())
        }

        fn install_exception(
            &mut self,
            exception: ExceptionSpec,
            _value: Option<RegionSetPinnedTerm>,
        ) -> bool {
            self.exception = Some(exception);
            true
        }

        fn reductions_remaining(&self) -> u32 {
            self.reductions_remaining
        }
    }

    fn run_search_bif(
        func: for<'r, 'call> fn(&'r mut NativeCall<'call>, BifArgs<'call>) -> NativeOutcome<'call>,
        args_owner: &ResidentSearchArgs,
        reductions_remaining: u32,
    ) -> (
        Result<Option<bool>, ()>,
        Option<ExceptionSpec>,
        bool,
        u32,
        SearchCallBackend,
    ) {
        let brand = NativeCallBrand::new();
        let scope = TermScope::from_backend(&brand, args_owner);
        let args = BifArgs::from_scope(scope);
        let mut backend = SearchCallBackend {
            reductions_remaining,
            direct_atoms: true,
            ..Default::default()
        };
        let mut call = NativeCall::from_backend(&brand, &mut backend);
        let outcome = func(&mut call, args);
        let (yielded, ret_kind) = match outcome {
            NativeOutcome::Return(_) => (false, Ok(())),
            NativeOutcome::Except(_) => (false, Err(())),
            NativeOutcome::YieldingBifStart(_) => (true, Ok(())),
            _ => panic!("unexpected search outcome"),
        };
        let extra_reds = call.take_extra_reductions();
        if yielded {
            assert_eq!(extra_reds, 0);
            return (Ok(None), None, true, extra_reds, backend);
        }
        let ret = ret_kind.map(|()| backend.atom.as_ref().map(|a| a.as_str() == "true"));
        let exc = backend.exception;
        (ret, exc, false, extra_reds, backend)
    }

    #[test]
    fn fast_member_matches_exact_equality_reductions_and_fallbacks() {
        let build_seq = |len: usize| {
            Box::new(move |b: &mut dreamvm_term::TermBuilder<'_>| {
                let mut list = b.nil()?;
                for i in (0..len).rev() {
                    let elem = b.small(i as i64)?;
                    list = b.cons(elem, list)?;
                }
                b.select_result(list)
            })
        };

        // Empty list -> false, 0 extra reductions
        let empty = ResidentSearchArgs::build(vec![
            Box::new(|b| {
                let s = b.small(1)?;
                b.select_result(s)
            }),
            Box::new(|b| {
                let n = b.nil()?;
                b.select_result(n)
            }),
        ]);
        let (ret, _, yielded, reds, _) = run_search_bif(bif_member_2_selected_shim, &empty, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Ok(Some(false)));
        assert_eq!(reds, 0);

        // Exact equality: 1 is NOT a member of [1.0]
        let float_list = ResidentSearchArgs::build(vec![
            Box::new(|b| {
                let s = b.small(1)?;
                b.select_result(s)
            }),
            Box::new(|b| {
                let f = b.float(1.0)?;
                let n = b.nil()?;
                let c = b.cons(f, n)?;
                b.select_result(c)
            }),
        ]);
        let (ret, _, yielded, reds, _) =
            run_search_bif(bif_member_2_selected_shim, &float_list, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Ok(Some(false)));
        assert_eq!(reds, 1);

        // Reduction parity across 16-cell boundaries
        for (target, len, expected_found, expected_reds) in [
            (0, 16, true, 1),
            (15, 16, true, 1),
            (16, 17, true, 2),
            (999, 16, false, 1),
            (999, 17, false, 2),
            (1_023, 1_024, true, 64),
        ] {
            let args = ResidentSearchArgs::build(vec![
                Box::new(move |b| {
                    let s = b.small(target)?;
                    b.select_result(s)
                }),
                build_seq(len),
            ]);
            let (ret, _, yielded, reds, _) =
                run_search_bif(bif_member_2_selected_shim, &args, 4_000);
            assert!(!yielded);
            assert_eq!(ret, Ok(Some(expected_found)));
            assert_eq!(reds, expected_reds);
        }

        // Improper tail raises badarg with exact reduction count
        let improper = ResidentSearchArgs::build(vec![
            Box::new(|b| {
                let s = b.small(9)?;
                b.select_result(s)
            }),
            Box::new(|b| {
                let h = b.small(1)?;
                let t = b.small(2)?;
                let c = b.cons(h, t)?;
                b.select_result(c)
            }),
        ]);
        let (ret, exc, yielded, reds, _) =
            run_search_bif(bif_member_2_selected_shim, &improper, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Err(()));
        assert_eq!(exc, Some(ExceptionSpec::Badarg));
        assert_eq!(reds, 1);

        // > 1,024 cells and <= 64 reductions fall back to YieldingBifStart
        let over_limit = ResidentSearchArgs::build(vec![
            Box::new(|b| {
                let s = b.small(1_024)?;
                b.select_result(s)
            }),
            build_seq(1_025),
        ]);
        let (_, _, yielded, _, _) = run_search_bif(bif_member_2_selected_shim, &over_limit, 4_000);
        assert!(yielded);

        let low_budget = ResidentSearchArgs::build(vec![
            Box::new(|b| {
                let s = b.small(0)?;
                b.select_result(s)
            }),
            build_seq(4),
        ]);
        let (_, _, yielded, _, _) = run_search_bif(bif_member_2_selected_shim, &low_budget, 64);
        assert!(yielded);
    }

    #[test]
    fn fast_key_family_handles_hit_miss_improper_lossy_float_and_fallback() {
        let one = |b: &mut dreamvm_term::TermBuilder<'_>| {
            let s = b.small(1)?;
            b.select_result(s)
        };

        // Hit for keymember, keyfind, keysearch with non-tuple/short-tuple skipped
        let make_hit_args = |key: i64| {
            ResidentSearchArgs::build(vec![
                Box::new(move |b| {
                    let s = b.small(key)?;
                    b.select_result(s)
                }),
                Box::new(one),
                Box::new(|b| {
                    let skip_atom = b.atom(erly_symbols::Atom::known("skip"))?;
                    let empty_tup = b.tuple(&[])?;
                    let k1 = b.small(9_007_199_254_740_992)?;
                    let flt = b.float(9_007_199_254_740_992.0)?;
                    let v1 = b.atom(erly_symbols::Atom::known("hit"))?;
                    let match_tup = b.tuple(&[flt, v1])?;
                    let _ = k1;
                    let n = b.nil()?;
                    let c1 = b.cons(match_tup, n)?;
                    let c2 = b.cons(empty_tup, c1)?;
                    let c3 = b.cons(skip_atom, c2)?;
                    b.select_result(c3)
                }),
            ])
        };

        // 2^53 + 1 lossy matches 2^53.0 float via small_key_float
        let lossy_args = make_hit_args(9_007_199_254_740_993);
        let (ret, _, yielded, reds, _) =
            run_search_bif(bif_keymember_3_selected_shim, &lossy_args, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Ok(Some(true)));
        assert_eq!(reds, 0);

        let (ret, _, yielded, reds, backend) =
            run_search_bif(bif_keyfind_3_selected_shim, &lossy_args, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Ok(None));
        assert_eq!(reds, 0);
        assert!(backend.returned_term.is_some());

        let (ret, _, yielded, reds, backend) =
            run_search_bif(bif_keysearch_3_selected_shim, &lossy_args, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Ok(None));
        assert_eq!(reds, 0);
        assert_eq!(backend.pins.len(), 1);
        assert!(
            matches!(backend.built, Some((ref args, ref pins, _)) if args.is_empty() && pins == &[0])
        );

        // Miss -> false, 0 extra reductions
        let miss_args = make_hit_args(42);
        let (ret, _, yielded, reds, _) =
            run_search_bif(bif_keyfind_3_selected_shim, &miss_args, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Ok(Some(false)));
        assert_eq!(reds, 0);

        // Improper tail -> badarg, 0 extra reductions
        let improper = ResidentSearchArgs::build(vec![
            Box::new(one),
            Box::new(one),
            Box::new(|b| {
                let k = b.small(2)?;
                let tup = b.tuple(&[k])?;
                let tail = b.atom(erly_symbols::Atom::known("tail"))?;
                let c = b.cons(tup, tail)?;
                b.select_result(c)
            }),
        ]);
        let (ret, exc, yielded, reds, _) =
            run_search_bif(bif_keysearch_3_selected_shim, &improper, 4_000);
        assert!(!yielded);
        assert_eq!(ret, Err(()));
        assert_eq!(exc, Some(ExceptionSpec::Badarg));
        assert_eq!(reds, 0);

        // > 1,024 cells -> YieldingBifStart fallback
        let over_limit = ResidentSearchArgs::build(vec![
            Box::new(|b| {
                let s = b.small(2_000)?;
                b.select_result(s)
            }),
            Box::new(one),
            Box::new(|b| {
                let mut list = b.nil()?;
                for i in (0..1_025).rev() {
                    let k = b.small(i)?;
                    let tup = b.tuple(&[k])?;
                    list = b.cons(tup, list)?;
                }
                b.select_result(list)
            }),
        ]);
        let (_, _, yielded, _, _) = run_search_bif(bif_keyfind_3_selected_shim, &over_limit, 4_000);
        assert!(yielded);
    }
}
