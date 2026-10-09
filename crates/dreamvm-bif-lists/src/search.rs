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
//! The key family (`keyfind/3`, `keysearch/3`, `keymember/3`) compares the key
//! with BEAM `==` (numeric coercion): OTP uses `CMP_EQ`, so those use
//! the owner's numeric-equivalent equality relation. Verified against OTP 28.3:
//! `lists:keyfind(1, 1, [{1.0, a}]) -> {1.0, a}`.

use dreamvm_bif_traits::{BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall};

use dreamvm_error::{YieldingBifContinuation, YieldingBifStep};
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingEquality, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::RegionSetTermProjectionRejection;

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

fn start_key(pos: usize, outcome: KeyOutcome) -> YieldingBifStart {
    YieldingBifStart::new(KeySeed { pos, outcome })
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
            list: *list,
            outcome: self.outcome,
        }))
    }
}

struct KeyContinuation {
    key: YieldingRootId,
    pos: usize,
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
                        let matched =
                            context.roots_equal(field, self.key, YieldingEquality::Equivalent)?;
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
// DREAM's wider small representation does not widen this public BIF guard.
const OTP_KEY_POSITION_MAX: i64 = (1_i64 << 59) - 1;

const KEYMEMBER_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYMEMBER_CELLS_PER_SLICE: usize = 10 * KEYMEMBER_REDUCTIONS_PER_SLICE as usize;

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
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_key(position, outcome))
}

fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("selected key admission has not installed another terminal")
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------
