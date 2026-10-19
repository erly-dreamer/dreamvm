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
use dreamvm_bif_traits::{BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall};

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
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_member())
}

const MEMBER_CELLS_PER_REDUCTION: usize = 16;
const MEMBER_REDUCTIONS_PER_SLICE: usize = 4_000;
const MEMBER_CELLS_PER_SLICE: usize = MEMBER_CELLS_PER_REDUCTION * MEMBER_REDUCTIONS_PER_SLICE;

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
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_key(
        position,
        small_key_float,
        outcome,
    ))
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
}
