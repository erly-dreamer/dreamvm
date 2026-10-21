//! Representation-neutral semantic traversal shared by detached Store roots
//! and live resident roots.
//!
//! Sources expose only typed scalars, immutable object headers, and indexed
//! children. The kernel owns the bounded traversal state and never projects a
//! raw source representation.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::execution_word) enum SemanticEquality {
    Exact,
    Equivalent,
}

fn shifted_u64_matches_bigint(value: CanonicalBigInt<'_>, significand: u64, shift: u32) -> bool {
    let low_zeros = shift / 64;
    let intra = shift % 64;
    let significant_limbs = if intra == 0 || significand <= (u64::MAX >> intra) {
        1
    } else {
        2
    };
    let expected_len = usize::try_from(low_zeros)
        .ok()
        .and_then(|zeros| zeros.checked_add(significant_limbs));
    if expected_len != Some(value.limb_count()) {
        return false;
    }
    let expected_limb = |index: usize| {
        let low_zeros = low_zeros as usize;
        if index < low_zeros {
            0
        } else if index == low_zeros {
            significand << intra
        } else if index == low_zeros + 1 && intra != 0 {
            significand >> (64 - intra)
        } else {
            0
        }
    };
    match value {
        CanonicalBigInt::NumBigInt(number) => number
            .iter_u64_digits()
            .enumerate()
            .all(|(index, limb)| limb == expected_limb(index)),
        CanonicalBigInt::Fragment { limbs, .. } => {
            (0..limbs.len()).all(|index| limbs.get(index) == Some(expected_limb(index)))
        }
        CanonicalBigInt::Borrowed { limbs, .. } => limbs
            .iter()
            .copied()
            .enumerate()
            .all(|(index, limb)| limb == expected_limb(index)),
    }
}

fn integer_matches_float(
    negative: bool,
    small: Option<u64>,
    big: Option<CanonicalBigInt<'_>>,
    float: ExactFiniteFloat,
) -> bool {
    let bits = float.0;
    let float_negative = bits >> 63 != 0;
    let raw_exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    if raw_exponent == 0 && fraction == 0 {
        return small == Some(0);
    }
    if negative != float_negative {
        return false;
    }
    let significand = if raw_exponent == 0 {
        fraction
    } else {
        fraction | 0x0010_0000_0000_0000
    };
    let exponent = if raw_exponent == 0 {
        -1074
    } else {
        raw_exponent - 1075
    };
    if exponent < 0 {
        let right_shift = u32::try_from(-exponent).expect("finite f64 exponent magnitude fits u32");
        if right_shift >= 64 {
            return false;
        }
        let mask = (1_u64 << right_shift) - 1;
        if significand & mask != 0 {
            return false;
        }
        let magnitude = significand >> right_shift;
        return small == Some(magnitude);
    }
    let shift = exponent as u32;
    if let Some(small) = small {
        return shift < 64 && significand <= (u64::MAX >> shift) && small == significand << shift;
    }
    big.is_some_and(|big| shifted_u64_matches_bigint(big, significand, shift))
}

pub(in crate::execution_word) fn scalar_equal_with(
    left: &SemanticScalar<'_>,
    right: &SemanticScalar<'_>,
    relation: SemanticEquality,
) -> bool {
    if relation == SemanticEquality::Exact {
        return scalar_equal(left, right);
    }
    match (left, right) {
        (SemanticScalar::Small(integer), SemanticScalar::Float(float)) => integer_matches_float(
            integer.value().is_negative(),
            Some(integer.value().unsigned_abs()),
            None,
            *float,
        ),
        (SemanticScalar::Float(float), SemanticScalar::Small(integer)) => integer_matches_float(
            integer.value().is_negative(),
            Some(integer.value().unsigned_abs()),
            None,
            *float,
        ),
        (SemanticScalar::BigInt(integer), SemanticScalar::Float(float)) => {
            integer_matches_float(integer.negative(), None, Some(*integer), *float)
        }
        (SemanticScalar::Float(float), SemanticScalar::BigInt(integer)) => {
            integer_matches_float(integer.negative(), None, Some(*integer), *float)
        }
        (SemanticScalar::Float(left), SemanticScalar::Float(right)) => {
            f64::from_bits(left.0) == f64::from_bits(right.0)
        }
        _ => scalar_equal(left, right),
    }
}

// Brent's doubling checkpoints detect a repeated scalar tail without retaining
// every cons cell. Each source has its own checkpoint, so unrelated cycle
// lengths cannot delay detection until their pair repeats.
struct ScalarTailCycle<Object> {
    checkpoint: Object,
    distance: u64,
    span: u64,
}

impl<Object: Copy + Eq> ScalarTailCycle<Object> {
    fn visit(state: &mut Option<Self>, object: Object) -> Result<(), PersistentMapRejection> {
        let Some(state) = state else {
            *state = Some(Self {
                checkpoint: object,
                distance: 0,
                span: 1,
            });
            return Ok(());
        };
        if object == state.checkpoint {
            return Err(PersistentMapRejection::CyclicFragmentGraph);
        }
        state.distance = state
            .distance
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if state.distance == state.span {
            state.checkpoint = object;
            state.distance = 0;
            state.span = state
                .span
                .checked_mul(2)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        Ok(())
    }
}

struct SemanticEqualityScratch<'budget, 'left, 'right, LeftObject, RightObject> {
    stack: Vec<EqualityTask<'left, 'right, LeftObject, RightObject>>,
    seen: HashMap<(LeftObject, RightObject, SemanticEquality), EqualityVisit>,
    budget: SemanticWorkspaceScratchBudget<'budget>,
}

impl<'budget, 'left, 'right, LeftObject, RightObject>
    SemanticEqualityScratch<'budget, 'left, 'right, LeftObject, RightObject>
where
    LeftObject: Copy + Eq + Hash,
    RightObject: Copy + Eq + Hash,
{
    fn new(budget: SemanticWorkspaceScratchBudget<'budget>) -> Self {
        Self {
            stack: Vec::new(),
            seen: HashMap::new(),
            budget,
        }
    }

    fn reserve_stack(
        &mut self,
        additional: usize,
        exact: bool,
    ) -> Result<(), PersistentMapRejection> {
        self.budget.reserve_vec(
            &mut self.stack,
            additional,
            exact,
            "semantic equality tasks",
        )
    }

    fn reserve_seen(&mut self, additional: usize) -> Result<(), PersistentMapRejection> {
        self.budget
            .reserve_table(&mut self.seen, additional, "semantic equality visits")
    }
}

#[cfg(test)]
pub(in crate::execution_word) fn semantic_equal_with<Left, Right>(
    left_source: &Left,
    right_source: &Right,
    relation: SemanticEquality,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    if let (Some(left_budget), Some(right_budget)) = (
        left_source.semantic_workspace_budget(),
        right_source.semantic_workspace_budget(),
    ) && core::ptr::eq(left_budget, right_budget)
    {
        return semantic_equal_using_budget(left_source, right_source, relation, left_budget);
    }
    let mut operation = PreparedSemanticOperation::new(((left_source, right_source), relation));
    semantic_equal_prepared(&mut operation)
}

#[cfg(test)]
fn semantic_equal_prepared<Left, Right>(
    operation: &mut PreparedSemanticOperation<((&Left, &Right), SemanticEquality)>,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    let left_source = operation.prepared.0.0;
    let right_source = operation.prepared.0.1;
    let relation = operation.prepared.1;
    semantic_equal_using_budget(left_source, right_source, relation, &operation.budget)
}

pub(super) fn semantic_equal_using_budget<Left, Right>(
    left_source: &Left,
    right_source: &Right,
    relation: SemanticEquality,
    budget: &SemanticWorkspaceBudget,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    let roots = (left_source.root_value()?, right_source.root_value()?);
    if let (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) = &roots {
        return Ok((
            scalar_equal_with(left, right, relation),
            SemanticWork {
                exact_comparisons: 1,
                hash_table_bucket_layout_unavailable: true,
                allocator_header_bytes_unavailable: true,
                ..SemanticWork::default()
            },
        ));
    }
    let mut work = SemanticWork::default();
    let mut scratch = SemanticEqualityScratch::<Left::Object, Right::Object>::new(budget.scratch());
    scratch.reserve_stack(1, true)?;
    scratch
        .stack
        .push(EqualityTask::Values(roots.0, roots.1, relation));

    let mut stack_peak_len = scratch.stack.len();
    let mut seen_peak_len = 0;
    let mut equal = true;
    let mut left_scalar_tail = None;
    let mut right_scalar_tail = None;

    while let Some(task) = scratch.stack.pop() {
        let EqualityTask::Values(left_value, right_value, relation) = task else {
            let EqualityTask::Finish(left_object, right_object, relation) = task else {
                unreachable!()
            };
            left_scalar_tail = None;
            right_scalar_tail = None;
            scratch
                .seen
                .insert((left_object, right_object, relation), EqualityVisit::Done);
            continue;
        };
        work.exact_comparisons = work
            .exact_comparisons
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        match (left_value, right_value) {
            (SemanticValue::Scalar(left_scalar), SemanticValue::Scalar(right_scalar)) => {
                left_scalar_tail = None;
                right_scalar_tail = None;
                if !scalar_equal_with(&left_scalar, &right_scalar, relation) {
                    equal = false;
                    break;
                }
            }
            (SemanticValue::Object(left_object), SemanticValue::Object(right_object)) => {
                let left_header = left_source.object_header(left_object)?;
                let right_header = right_source.object_header(right_object)?;
                if compare_object_headers(
                    left_source,
                    left_object,
                    left_header,
                    right_source,
                    right_object,
                    right_header,
                )? != Ordering::Equal
                {
                    equal = false;
                    break;
                }
                // Follow scalar-headed cons tails without a completion frame
                // and memo entry for each cell. Branching and compound-headed
                // values keep the ordinary shared-DAG memo below.
                if matches!(left_header, SemanticObjectHeader::Cons)
                    && matches!(right_header, SemanticObjectHeader::Cons)
                {
                    let left_head = left_source.object_field_value(left_object, 0)?;
                    let right_head = right_source.object_field_value(right_object, 0)?;
                    if let (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) =
                        (left_head, right_head)
                    {
                        ScalarTailCycle::visit(&mut left_scalar_tail, left_object)?;
                        ScalarTailCycle::visit(&mut right_scalar_tail, right_object)?;
                        if !scalar_equal_with(&left, &right, relation) {
                            equal = false;
                            break;
                        }
                        work.object_visits = work
                            .object_visits
                            .checked_add(2)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        work.field_visits = work
                            .field_visits
                            .checked_add(4)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        work.exact_comparisons = work
                            .exact_comparisons
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        scratch.reserve_stack(1, false)?;
                        scratch.stack.push(EqualityTask::Values(
                            left_source.object_field_value(left_object, 1)?,
                            right_source.object_field_value(right_object, 1)?,
                            relation,
                        ));
                        continue;
                    }
                }
                left_scalar_tail = None;
                right_scalar_tail = None;
                let pair = (left_object, right_object, relation);
                match scratch.seen.get(&pair).copied() {
                    Some(EqualityVisit::Visiting) => {
                        return Err(PersistentMapRejection::CyclicFragmentGraph);
                    }
                    Some(EqualityVisit::Done) => continue,
                    None => {
                        scratch.reserve_seen(1)?;
                        scratch.seen.insert(pair, EqualityVisit::Visiting);
                        #[cfg(feature = "test-observability")]
                        crate::storage_access_observation::note_semantic_seen_insertion();
                    }
                }
                let arity = left_header.value_count();
                if arity != right_header.value_count() {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                work.object_visits = work
                    .object_visits
                    .checked_add(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                work.field_visits = work
                    .field_visits
                    .checked_add(
                        u64::try_from(arity)
                            .map_err(|_| PersistentMapRejection::CounterOverflow)?
                            .checked_mul(2)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                    )
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                scratch.reserve_stack(
                    arity
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    false,
                )?;
                scratch
                    .stack
                    .push(EqualityTask::Finish(left_object, right_object, relation));
                for index in (0..arity).rev() {
                    scratch.stack.push(EqualityTask::Values(
                        left_source.object_field_value(left_object, index)?,
                        right_source.object_field_value(right_object, index)?,
                        if matches!(left_header, SemanticObjectHeader::Map { pair_count, .. } if index < pair_count) {
                            SemanticEquality::Exact
                        } else {
                            relation
                        },
                    ));
                }
            }
            (SemanticValue::Scalar(SemanticScalar::EmptyTuple), SemanticValue::Object(object)) => {
                if !matches!(
                    right_source.object_header(object)?,
                    SemanticObjectHeader::Tuple { arity: 0 }
                ) {
                    equal = false;
                    break;
                }
            }
            (SemanticValue::Object(object), SemanticValue::Scalar(SemanticScalar::EmptyTuple)) => {
                if !matches!(
                    left_source.object_header(object)?,
                    SemanticObjectHeader::Tuple { arity: 0 }
                ) {
                    equal = false;
                    break;
                }
            }
            (SemanticValue::Scalar(_), SemanticValue::Object(_))
            | (SemanticValue::Object(_), SemanticValue::Scalar(_)) => {
                equal = false;
                break;
            }
        }
        stack_peak_len = stack_peak_len.max(scratch.stack.len());
        seen_peak_len = seen_peak_len.max(scratch.seen.len());
    }
    record_equality_scratch(
        &mut work,
        &scratch.stack,
        stack_peak_len,
        &scratch.seen,
        seen_peak_len,
    )?;
    Ok((equal, work))
}

#[cfg(test)]
pub(super) fn semantic_equal_with_limit<Left, Right>(
    left_source: &Left,
    right_source: &Right,
    relation: SemanticEquality,
    configured_known_payload_bytes: usize,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    let mut operation = PreparedSemanticOperation::with_limit(
        ((left_source, right_source), relation),
        configured_known_payload_bytes,
    );
    semantic_equal_prepared(&mut operation)
}

/// Largest number of visited values and fields one inline exact decision may
/// spend before it declines and the resumable engine takes over.
///
/// The bound is a latency policy, not a semantic limit: a decision made inline
/// is the decision the engine would reach, and only preemption granularity
/// differs.
pub(in crate::execution_word) const INLINE_EXACT_WORK: usize = 4096;

/// Deepest pending-task stack one inline equality may use.
const INLINE_EQUALITY_STACK: usize = 64;

/// Work spent by one inline exact decision, shared by hashing, candidate
/// selection and comparison.
#[derive(Clone, Copy, Debug)]
pub(in crate::execution_word) struct InlineWork {
    remaining: usize,
    nested_maps: bool,
}

impl InlineWork {
    #[cfg(test)]
    pub(in crate::execution_word) const fn new(limit: usize) -> Self {
        Self {
            remaining: limit,
            nested_maps: true,
        }
    }

    /// A budget that declines any map met while comparing or hashing a key.
    ///
    /// Map-valued keys compare by physical field order, which differs between
    /// resident and Store representations of one map. Only the resumable
    /// engine reconciles them, so a key lookup leaves such keys to it.
    pub(in crate::execution_word) const fn without_nested_maps(limit: usize) -> Self {
        Self {
            remaining: limit,
            nested_maps: false,
        }
    }

    /// Spend `units`; false means the bound is exhausted.
    pub(in crate::execution_word) fn charge(&mut self, units: usize) -> bool {
        match self.remaining.checked_sub(units) {
            Some(remaining) => {
                self.remaining = remaining;
                true
            }
            None => {
                self.remaining = 0;
                false
            }
        }
    }
}

type InlinePending<LeftObject, RightObject> = (LeftObject, RightObject, SemanticEquality);

enum InlineStep<LeftObject, RightObject> {
    Equal,
    Unequal,
    Undecided,
    Descend(LeftObject, RightObject),
}

fn inline_step<Left, Right>(
    left_source: &Left,
    right_source: &Right,
    left: SemanticValue<'_, Left::Object>,
    right: SemanticValue<'_, Right::Object>,
    relation: SemanticEquality,
    work: &mut InlineWork,
) -> Result<InlineStep<Left::Object, Right::Object>, PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    if !work.charge(1) {
        return Ok(InlineStep::Undecided);
    }
    Ok(match (left, right) {
        (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) => {
            if let SemanticScalar::Binary(binary) = &left {
                let words = usize::try_from(binary.bit_len() / 512).unwrap_or(usize::MAX);
                if !work.charge(words) {
                    return Ok(InlineStep::Undecided);
                }
            }
            if scalar_equal_with(&left, &right, relation) {
                InlineStep::Equal
            } else {
                InlineStep::Unequal
            }
        }
        (SemanticValue::Object(left), SemanticValue::Object(right)) => {
            InlineStep::Descend(left, right)
        }
        (SemanticValue::Scalar(SemanticScalar::EmptyTuple), SemanticValue::Object(object)) => {
            if matches!(
                right_source.object_header(object)?,
                SemanticObjectHeader::Tuple { arity: 0 }
            ) {
                InlineStep::Equal
            } else {
                InlineStep::Unequal
            }
        }
        (SemanticValue::Object(object), SemanticValue::Scalar(SemanticScalar::EmptyTuple)) => {
            if matches!(
                left_source.object_header(object)?,
                SemanticObjectHeader::Tuple { arity: 0 }
            ) {
                InlineStep::Equal
            } else {
                InlineStep::Unequal
            }
        }
        (SemanticValue::Scalar(_), SemanticValue::Object(_))
        | (SemanticValue::Object(_), SemanticValue::Scalar(_)) => InlineStep::Unequal,
    })
}

/// Decide equality of two semantic values without allocating, memoizing, or
/// leaving the caller's immutable borrow.
///
/// `Ok(None)` means undecided: the work bound or the pending-object stack was
/// exhausted. Nothing is retained, so the caller may fall back to the
/// resumable engine. A source error is returned as is. Cycles are not
/// detected: valid terms are acyclic and a malformed cyclic graph exhausts the
/// bound.
pub(in crate::execution_word) fn semantic_values_equal_bounded<Left, Right>(
    left_source: &Left,
    left: SemanticValue<'_, Left::Object>,
    right_source: &Right,
    right: SemanticValue<'_, Right::Object>,
    relation: SemanticEquality,
    work: &mut InlineWork,
) -> Result<Option<bool>, PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    let mut stack: [Option<InlinePending<Left::Object, Right::Object>>; INLINE_EQUALITY_STACK] =
        [const { None }; INLINE_EQUALITY_STACK];
    let mut length = match inline_step(left_source, right_source, left, right, relation, work)? {
        InlineStep::Equal => return Ok(Some(true)),
        InlineStep::Unequal => return Ok(Some(false)),
        InlineStep::Undecided => return Ok(None),
        InlineStep::Descend(left, right) => {
            stack[0] = Some((left, right, relation));
            1
        }
    };
    while length > 0 {
        length -= 1;
        let (left_object, right_object, relation) =
            stack[length].take().expect("live stack slots are occupied");
        let left_header = left_source.object_header(left_object)?;
        let right_header = right_source.object_header(right_object)?;
        if compare_object_headers(
            left_source,
            left_object,
            left_header,
            right_source,
            right_object,
            right_header,
        )? != Ordering::Equal
        {
            return Ok(Some(false));
        }
        let arity = left_header.value_count();
        if arity != right_header.value_count() {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        }
        if !work.charge(arity)
            || (!work.nested_maps && matches!(left_header, SemanticObjectHeader::Map { .. }))
        {
            return Ok(None);
        }
        for index in 0..arity {
            let field_relation = match left_header {
                SemanticObjectHeader::Map { pair_count, .. } if index < pair_count => {
                    SemanticEquality::Exact
                }
                _ => relation,
            };
            match inline_step(
                left_source,
                right_source,
                left_source.object_field_value(left_object, index)?,
                right_source.object_field_value(right_object, index)?,
                field_relation,
                work,
            )? {
                InlineStep::Equal => {}
                InlineStep::Unequal => return Ok(Some(false)),
                InlineStep::Undecided => return Ok(None),
                InlineStep::Descend(left, right) => {
                    if length == INLINE_EQUALITY_STACK {
                        return Ok(None);
                    }
                    stack[length] = Some((left, right, field_relation));
                    length += 1;
                }
            }
        }
    }
    Ok(Some(true))
}

/// Deepest chain of partially hashed objects one inline hash may hold.
const INLINE_HASH_FRAMES: usize = 32;
/// Most child digests one inline hash may hold unfinished across all frames.
const INLINE_HASH_DIGESTS: usize = 128;

#[derive(Clone, Copy)]
struct InlineHashFrame<Object> {
    object: Object,
    header: SemanticHashHeader,
    pair_count: Option<usize>,
    arity: usize,
    next: usize,
    digest_start: usize,
}

enum InlineHashed<Object> {
    Digest(u64),
    Descend(Object),
    Undecided,
}

fn inline_hash_step<Object>(
    routing: &FixedMapKeyState,
    value: SemanticValue<'_, Object>,
    work: &mut InlineWork,
    scalar_work: &mut SemanticWork,
) -> Result<InlineHashed<Object>, PersistentMapRejection> {
    if !work.charge(1) {
        return Ok(InlineHashed::Undecided);
    }
    match value {
        SemanticValue::Scalar(scalar) => {
            if let SemanticScalar::Binary(binary) = &scalar {
                let words = usize::try_from(binary.bit_len() / 512).unwrap_or(usize::MAX);
                if !work.charge(words) {
                    return Ok(InlineHashed::Undecided);
                }
            }
            Ok(InlineHashed::Digest(hash_scalar(
                routing,
                &scalar,
                scalar_work,
            )?))
        }
        SemanticValue::Object(object) => Ok(InlineHashed::Descend(object)),
    }
}

fn inline_hash_frame<Source>(
    routing: &FixedMapKeyState,
    source: &Source,
    object: Source::Object,
    digest_start: usize,
    work: &mut InlineWork,
    scalar_work: &mut SemanticWork,
) -> Result<Option<InlineHashFrame<Source::Object>>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let object_header = source.object_header(object)?;
    let arity = object_header.value_count();
    if !work.charge(arity)
        || (!work.nested_maps && matches!(object_header, SemanticObjectHeader::Map { .. }))
    {
        return Ok(None);
    }
    Ok(Some(InlineHashFrame {
        object,
        header: hash_object_header(routing, source, object, object_header, scalar_work)?,
        pair_count: match object_header {
            SemanticObjectHeader::Map { pair_count, .. } => Some(pair_count),
            _ => None,
        },
        arity,
        next: 0,
        digest_start,
    }))
}

/// Hash one semantic value exactly as `exact_semantic_hash` does, without
/// allocating or memoizing.
///
/// `Ok(None)` means the work bound or a fixed stack was exhausted. Shared
/// substructure is hashed once per reference; the bound makes that finite.
pub(in crate::execution_word) fn semantic_hash_bounded<Source>(
    source: &Source,
    root: SemanticValue<'_, Source::Object>,
    work: &mut InlineWork,
) -> Result<Option<u64>, PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let routing = FixedMapKeyState;
    let mut scalar_work = SemanticWork::default();
    let root = match inline_hash_step(&routing, root, work, &mut scalar_work)? {
        InlineHashed::Digest(digest) => return Ok(Some(digest)),
        InlineHashed::Undecided => return Ok(None),
        InlineHashed::Descend(object) => object,
    };
    let mut frames: [Option<InlineHashFrame<Source::Object>>; INLINE_HASH_FRAMES] =
        [const { None }; INLINE_HASH_FRAMES];
    let mut digests = [0_u64; INLINE_HASH_DIGESTS];
    let mut digest_len = 0;
    let Some(first) = inline_hash_frame(&routing, source, root, 0, work, &mut scalar_work)? else {
        return Ok(None);
    };
    frames[0] = Some(first);
    let mut frame_len = 1;
    loop {
        let top = frame_len - 1;
        let frame = frames[top].expect("live frame slots are occupied");
        if frame.next < frame.arity {
            frames[top] = Some(InlineHashFrame {
                next: frame.next + 1,
                ..frame
            });
            let index = match frame.pair_count {
                Some(pair_count) if frame.next % 2 == 1 => pair_count + frame.next / 2,
                Some(_) => frame.next / 2,
                None => frame.next,
            };
            let field = source.object_field_value(frame.object, index)?;
            match inline_hash_step(&routing, field, work, &mut scalar_work)? {
                InlineHashed::Undecided => return Ok(None),
                InlineHashed::Digest(digest) => {
                    if digest_len == INLINE_HASH_DIGESTS {
                        return Ok(None);
                    }
                    digests[digest_len] = digest;
                    digest_len += 1;
                }
                InlineHashed::Descend(object) => {
                    if frame_len == INLINE_HASH_FRAMES {
                        return Ok(None);
                    }
                    let Some(child) = inline_hash_frame(
                        &routing,
                        source,
                        object,
                        digest_len,
                        work,
                        &mut scalar_work,
                    )?
                    else {
                        return Ok(None);
                    };
                    frames[frame_len] = Some(child);
                    frame_len += 1;
                }
            }
            continue;
        }
        let digest = finish_semantic_object_hash(
            &routing,
            frame.header,
            &digests[frame.digest_start..digest_len],
            &mut scalar_work,
        )?;
        digest_len = frame.digest_start;
        frames[top] = None;
        frame_len -= 1;
        if frame_len == 0 {
            return Ok(Some(digest));
        }
        if digest_len == INLINE_HASH_DIGESTS {
            return Ok(None);
        }
        digests[digest_len] = digest;
        digest_len += 1;
    }
}
