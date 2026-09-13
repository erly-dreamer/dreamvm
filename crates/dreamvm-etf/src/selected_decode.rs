//! Selected ETF semantic compilation for destination-owned term builds.

use std::fmt;

use dreamvm_term::{
    BuiltTerm, CanonicalMapBuildBudget, IdentityClassificationError, OwnedBinaryBytes,
    OwnedBitstringBytes, PreparedTermBuildPlan, RegionSetTermBuildRejection, TermBuilder,
    VmIdentityDomain, VmIdentityError,
};
use erly_etf::{Sign, Term};
use erly_symbols::Atom;
use num_bigint::{BigInt, Sign as BigIntSign};

/// Finite admission envelope for one decoded ETF semantic recipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedEtfTermBuildLimits {
    maximum_terms: usize,
    maximum_scalar_bytes: usize,
}

impl SelectedEtfTermBuildLimits {
    /// Seal one explicit term-count and scalar-byte envelope.
    #[must_use]
    pub const fn new(maximum_terms: usize, maximum_scalar_bytes: usize) -> Self {
        Self {
            maximum_terms,
            maximum_scalar_bytes,
        }
    }
}

/// Failure to compile one structurally validated ETF value.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedEtfTermBuildRecipeFailure {
    /// The explicit term or scalar-byte envelope was exhausted.
    Capacity,
    /// A pid, port, or reference was invalid for the receiving VM.
    Identity(IdentityClassificationError),
    /// The receiving VM could not mint its normalized local-fun creator.
    LocalIdentity(VmIdentityError),
}

impl fmt::Display for SelectedEtfTermBuildRecipeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capacity => formatter.write_str("ETF semantic recipe capacity exhausted"),
            Self::Identity(error) => {
                write!(formatter, "ETF identity classification failed: {error}")
            }
            Self::LocalIdentity(error) => {
                write!(
                    formatter,
                    "ETF local-fun identity normalization failed: {error}"
                )
            }
        }
    }
}

impl std::error::Error for SelectedEtfTermBuildRecipeFailure {}

impl From<IdentityClassificationError> for SelectedEtfTermBuildRecipeFailure {
    fn from(error: IdentityClassificationError) -> Self {
        Self::Identity(error)
    }
}

impl From<VmIdentityError> for SelectedEtfTermBuildRecipeFailure {
    fn from(error: VmIdentityError) -> Self {
        Self::LocalIdentity(error)
    }
}

#[derive(Debug)]
enum BuildOp {
    Nil,
    Small(i64),
    BigInt(Sign, Box<[u8]>),
    Float(f64),
    Atom(Atom),
    Binary(Box<[u8]>),
    BitBinary(Box<[u8]>, u64),
    Pid(dreamvm_term::Pid),
    Port(dreamvm_term::Port),
    Reference(dreamvm_term::Ref),
    MagicReference(dreamvm_term::Ref, dreamvm_term::MagicPayload),
    Tuple(usize),
    List(usize),
    Map(usize),
    NativeRecord {
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_names: Box<[Atom]>,
    },
    ExternalFun {
        module: Atom,
        function: Atom,
        arity: u32,
    },
    LocalFun {
        module: Atom,
        creator: dreamvm_term::Pid,
        arity: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: [u8; 16],
        environment_count: usize,
    },
}

/// Send-safe semantic recipe for one structurally validated ETF value.
///
/// The recipe contains canonical identities and scalar payloads, never an ETF
/// tree, process word, heap owner, or destination authority. Plan preparation
/// is scheduler-local and leaves this immutable recipe available on failure.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedEtfTermBuildRecipe {
    ops: Box<[BuildOp]>,
    atoms: Box<[Atom]>,
    semantic_work: usize,
    scalar_bytes: usize,
}

enum CompileWork<'a> {
    Visit(&'a Term),
    Tuple(usize),
    List(usize),
    Map(usize),
    NativeRecord(&'a erly_etf::NativeRecord),
    LocalFun(&'a erly_etf::NewFun, dreamvm_term::Pid),
}

fn try_push<T>(values: &mut Vec<T>, value: T) -> Result<(), SelectedEtfTermBuildRecipeFailure> {
    values
        .try_reserve(1)
        .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
    values.push(value);
    Ok(())
}

fn clone_bytes(bytes: &[u8]) -> Result<Box<[u8]>, SelectedEtfTermBuildRecipeFailure> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
    copy.extend_from_slice(bytes);
    Ok(copy.into_boxed_slice())
}

fn charge_bytes(
    scalar_bytes: &mut usize,
    count: usize,
    maximum: usize,
) -> Result<(), SelectedEtfTermBuildRecipeFailure> {
    *scalar_bytes = scalar_bytes
        .checked_add(count)
        .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
    if *scalar_bytes > maximum {
        return Err(SelectedEtfTermBuildRecipeFailure::Capacity);
    }
    Ok(())
}

fn retain_atom(
    atoms: &mut Vec<Atom>,
    scalar_bytes: &mut usize,
    maximum_scalar_bytes: usize,
    atom: &Atom,
) -> Result<(), SelectedEtfTermBuildRecipeFailure> {
    charge_bytes(scalar_bytes, atom.as_str().len(), maximum_scalar_bytes)?;
    try_push(atoms, atom.clone())
}

impl SelectedEtfTermBuildRecipe {
    /// Compile one structurally validated ETF tree without consuming it.
    ///
    /// Every visited term and retained scalar byte is charged before the
    /// recipe is published. On failure the caller still owns the exact source
    /// tree unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`SelectedEtfTermBuildRecipeFailure::Capacity`] when allocation
    /// fails or the source exceeds the term or scalar-byte envelope. Invalid
    /// canonical identities return
    /// [`SelectedEtfTermBuildRecipeFailure::Identity`], while a local fun whose
    /// creator cannot be normalized for the receiving VM returns
    /// [`SelectedEtfTermBuildRecipeFailure::LocalIdentity`].
    pub fn from_structurally_validated(
        source: &Term,
        identity_domain: &VmIdentityDomain,
        limits: SelectedEtfTermBuildLimits,
    ) -> Result<Self, SelectedEtfTermBuildRecipeFailure> {
        let mut work = Vec::new();
        let mut ops = Vec::new();
        let mut atoms = Vec::new();
        let mut semantic_work = 0usize;
        let mut scalar_bytes = 0usize;
        try_push(&mut work, CompileWork::Visit(source))?;

        while let Some(step) = work.pop() {
            match step {
                CompileWork::Visit(term) => {
                    semantic_work = semantic_work
                        .checked_add(1)
                        .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
                    if semantic_work > limits.maximum_terms {
                        return Err(SelectedEtfTermBuildRecipeFailure::Capacity);
                    }
                    match term {
                        Term::Nil => try_push(&mut ops, BuildOp::Nil)?,
                        Term::SmallInteger(value) => {
                            try_push(&mut ops, BuildOp::Small(i64::from(*value)))?
                        }
                        Term::Integer(value) => {
                            try_push(&mut ops, BuildOp::Small(i64::from(*value)))?
                        }
                        Term::BigInt(value) => {
                            charge_bytes(
                                &mut scalar_bytes,
                                value.digits.len(),
                                limits.maximum_scalar_bytes,
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::BigInt(value.sign, clone_bytes(&value.digits)?),
                            )?;
                        }
                        Term::Float(value) => try_push(&mut ops, BuildOp::Float(value.value()))?,
                        Term::Atom(atom) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                atom,
                            )?;
                            try_push(&mut ops, BuildOp::Atom(atom.clone()))?;
                        }
                        Term::Binary(bytes) => {
                            charge_bytes(
                                &mut scalar_bytes,
                                bytes.len(),
                                limits.maximum_scalar_bytes,
                            )?;
                            try_push(&mut ops, BuildOp::Binary(clone_bytes(bytes)?))?;
                        }
                        Term::BitBinary(value) => {
                            let bytes = value.bytes();
                            charge_bytes(
                                &mut scalar_bytes,
                                bytes.len(),
                                limits.maximum_scalar_bytes,
                            )?;
                            let bit_len = if bytes.is_empty() {
                                0
                            } else {
                                u64::try_from(bytes.len() - 1)
                                    .ok()
                                    .and_then(|whole| whole.checked_mul(8))
                                    .and_then(|whole| {
                                        whole.checked_add(u64::from(value.bits_in_last_byte()))
                                    })
                                    .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?
                            };
                            try_push(&mut ops, BuildOp::BitBinary(clone_bytes(bytes)?, bit_len))?;
                        }
                        Term::Pid(value) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                value.node(),
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::Pid(identity_domain.classify_pid(value.clone(), None)?),
                            )?;
                        }
                        Term::Port(value) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                value.node(),
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::Port(identity_domain.classify_port(value.clone(), None)?),
                            )?;
                        }
                        Term::Reference(value) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                value.node(),
                            )?;
                            let reference = identity_domain.classify_ref(value.clone(), None)?;
                            let op = match identity_domain.recover_magic_reference(&reference) {
                                Some(payload) => BuildOp::MagicReference(reference, payload),
                                None => BuildOp::Reference(reference),
                            };
                            try_push(&mut ops, op)?;
                        }
                        Term::Tuple(fields) => {
                            try_push(&mut work, CompileWork::Tuple(fields.len()))?;
                            work.try_reserve(fields.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
                            work.extend(fields.iter().rev().map(CompileWork::Visit));
                        }
                        Term::List { elements, tail } => {
                            try_push(&mut work, CompileWork::List(elements.len()))?;
                            try_push(&mut work, CompileWork::Visit(tail))?;
                            work.try_reserve(elements.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
                            work.extend(elements.iter().rev().map(CompileWork::Visit));
                        }
                        Term::Map(pairs) => {
                            try_push(&mut work, CompileWork::Map(pairs.len()))?;
                            let children = pairs
                                .len()
                                .checked_mul(2)
                                .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
                            work.try_reserve(children)
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
                            for (key, value) in pairs.iter().rev() {
                                work.push(CompileWork::Visit(value));
                                work.push(CompileWork::Visit(key));
                            }
                        }
                        Term::NativeRecord(record) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &record.module,
                            )?;
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &record.name,
                            )?;
                            for (name, _) in &record.fields {
                                retain_atom(
                                    &mut atoms,
                                    &mut scalar_bytes,
                                    limits.maximum_scalar_bytes,
                                    name,
                                )?;
                            }
                            try_push(&mut work, CompileWork::NativeRecord(record))?;
                            work.try_reserve(record.fields.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
                            work.extend(
                                record
                                    .fields
                                    .iter()
                                    .rev()
                                    .map(|(_, value)| CompileWork::Visit(value)),
                            );
                        }
                        Term::Export(fun) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &fun.module,
                            )?;
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &fun.function,
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::ExternalFun {
                                    module: fun.module.clone(),
                                    function: fun.function.clone(),
                                    arity: u32::from(fun.arity),
                                },
                            )?;
                        }
                        Term::NewFun(fun) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &fun.module,
                            )?;
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                fun.pid.node(),
                            )?;
                            identity_domain.classify_pid(fun.pid.clone(), None)?;
                            let creator = identity_domain.mint_pid(0, 0)?;
                            try_push(&mut work, CompileWork::LocalFun(fun, creator))?;
                            work.try_reserve(fun.free_vars.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
                            work.extend(fun.free_vars.iter().rev().map(CompileWork::Visit));
                        }
                    }
                }
                CompileWork::Tuple(count) => try_push(&mut ops, BuildOp::Tuple(count))?,
                CompileWork::List(count) => try_push(&mut ops, BuildOp::List(count))?,
                CompileWork::Map(count) => try_push(&mut ops, BuildOp::Map(count))?,
                CompileWork::NativeRecord(record) => {
                    let mut field_names = Vec::new();
                    field_names
                        .try_reserve_exact(record.fields.len())
                        .map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
                    field_names.extend(record.fields.iter().map(|(name, _)| name.clone()));
                    try_push(
                        &mut ops,
                        BuildOp::NativeRecord {
                            module: record.module.clone(),
                            name: record.name.clone(),
                            is_exported: record.is_exported,
                            field_names: field_names.into_boxed_slice(),
                        },
                    )?;
                }
                CompileWork::LocalFun(fun, creator) => try_push(
                    &mut ops,
                    BuildOp::LocalFun {
                        module: fun.module.clone(),
                        creator,
                        arity: u32::from(fun.arity),
                        index: fun.index,
                        old_index: fun.old_index,
                        old_uniq: fun.old_uniq as u32,
                        new_uniq: fun.uniq,
                        environment_count: fun.free_vars.len(),
                    },
                )?,
            }
        }

        Ok(Self {
            ops: ops.into_boxed_slice(),
            atoms: atoms.into_boxed_slice(),
            semantic_work,
            scalar_bytes,
        })
    }

    /// Visit canonical atoms in ETF decode order for prepublication admission.
    ///
    /// # Errors
    ///
    /// Returns the first error produced by `visit` and does not visit any
    /// later atom.
    pub fn try_for_each_atom<E>(
        &self,
        mut visit: impl FnMut(&Atom) -> Result<(), E>,
    ) -> Result<(), E> {
        for atom in &self.atoms {
            visit(atom)?;
        }
        Ok(())
    }

    /// Build the destination-local semantic plan without borrowing an owner.
    ///
    /// # Errors
    ///
    /// Returns a [`RegionSetTermBuildRejection`] when the destination plan
    /// cannot represent or allocate the recipe's value.
    pub fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = self.stage_value(builder)?;
            builder.select_result(result)
        })
    }

    /// Build one atomic mailbox payload and sequence-label pair.
    ///
    /// The sole plan result is a private two-tuple. The exact destination heap
    /// terminal unpacks its children into the reserved payload and label slots
    /// before publishing either slot. Neither recipe is consumed, so a
    /// prepublication rejection leaves the durable distribution front exact.
    ///
    /// # Errors
    ///
    /// Returns a [`RegionSetTermBuildRejection`] when the destination plan
    /// cannot represent or allocate either value or their private pair.
    pub fn prepare_mailbox_payload_and_label_plan(
        &self,
        label: &Self,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let payload = self.stage_value(builder)?;
            let label = label.stage_value(builder)?;
            let pair = builder.tuple(&[payload, label])?;
            builder.select_result(pair)
        })
    }

    fn stage_value<'build>(
        &self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut values: Vec<BuiltTerm<'build>> = Vec::new();
        values
            .try_reserve(self.semantic_work)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for op in &self.ops {
            let value = match op {
                BuildOp::Nil => builder.nil()?,
                BuildOp::Small(value) => builder.small(*value)?,
                BuildOp::BigInt(sign, digits) => {
                    let sign = match sign {
                        Sign::Positive => BigIntSign::Plus,
                        Sign::Negative => BigIntSign::Minus,
                    };
                    builder.bigint(BigInt::from_bytes_le(sign, digits))?
                }
                BuildOp::Float(value) => builder.float(*value)?,
                BuildOp::Atom(atom) => builder.atom(atom.clone())?,
                BuildOp::Binary(bytes) => {
                    builder.binary(OwnedBinaryBytes::from_vec(bytes.to_vec()))?
                }
                BuildOp::BitBinary(bytes, bit_len) => builder.bitstring(
                    OwnedBitstringBytes::try_from_vec(bytes.to_vec(), *bit_len)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                )?,
                BuildOp::Pid(pid) => builder.pid(pid.clone())?,
                BuildOp::Port(port) => builder.port(port.clone())?,
                BuildOp::Reference(reference) => builder.reference(reference.clone())?,
                BuildOp::MagicReference(reference, payload) => {
                    builder.magic_reference(reference.clone(), payload.clone())?
                }
                BuildOp::Tuple(count) => builder.tuple(&take_last(&mut values, *count)?)?,
                BuildOp::List(count) => {
                    let mut tail = values
                        .pop()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let heads = take_last(&mut values, *count)?;
                    for head in heads.into_iter().rev() {
                        tail = builder.cons(head, tail)?;
                    }
                    tail
                }
                BuildOp::Map(count) => {
                    let children = take_last(
                        &mut values,
                        count
                            .checked_mul(2)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    )?;
                    let pairs: Vec<_> = children
                        .chunks_exact(2)
                        .map(|pair| (pair[0], pair[1]))
                        .collect();
                    let comparisons = count
                        .checked_mul(usize::BITS as usize)
                        .and_then(|work| work.checked_add(*count))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let semantic_work = self
                        .semantic_work
                        .checked_mul(self.semantic_work)
                        .and_then(|work| work.checked_mul(comparisons.max(1)))
                        .and_then(|work| work.checked_add(self.semantic_work))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let workspace = self
                        .semantic_work
                        .checked_mul(256)
                        .and_then(|bytes| bytes.checked_add(self.scalar_bytes))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    builder.canonical_map(
                        &pairs,
                        CanonicalMapBuildBudget::new(*count, comparisons, semantic_work, workspace),
                    )?
                }
                BuildOp::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                } => {
                    let field_values = take_last(&mut values, field_names.len())?;
                    let module = builder.atom(module.clone())?;
                    let name = builder.atom(name.clone())?;
                    let mut fields = Vec::new();
                    fields
                        .try_reserve_exact(field_names.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for (field_name, field_value) in field_names.iter().zip(field_values) {
                        fields.push((builder.atom(field_name.clone())?, field_value));
                    }
                    builder.native_record(module, name, *is_exported, &fields)?
                }
                BuildOp::ExternalFun {
                    module,
                    function,
                    arity,
                } => builder.external_fun(module.clone(), function.clone(), *arity)?,
                BuildOp::LocalFun {
                    module,
                    creator,
                    arity,
                    index,
                    old_index,
                    old_uniq,
                    new_uniq,
                    environment_count,
                } => builder.local_fun(
                    module.clone(),
                    creator.clone(),
                    *arity,
                    *index,
                    *old_index,
                    *old_uniq,
                    *new_uniq,
                    &take_last(&mut values, *environment_count)?,
                )?,
            };
            values.push(value);
        }
        if values.len() != 1 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        Ok(values[0])
    }
}

fn take_last<'build>(
    values: &mut Vec<BuiltTerm<'build>>,
    count: usize,
) -> Result<Vec<BuiltTerm<'build>>, RegionSetTermBuildRejection> {
    let start = values
        .len()
        .checked_sub(count)
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    Ok(values.drain(start..).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{Export, NewFun};
    use erly_symbols::Pid;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, Weak};

    fn limits() -> SelectedEtfTermBuildLimits {
        SelectedEtfTermBuildLimits::new(256, 16 * 1024)
    }

    fn assert_send_sync<T: Send + Sync>() {}

    struct RecoveryPayload {
        value: u8,
        saves: Arc<AtomicUsize>,
    }

    fn record_recovery_save(
        opaque: &Arc<dyn std::any::Any + Send + Sync>,
        _reference: &dreamvm_term::Ref,
    ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
        opaque
            .downcast_ref::<RecoveryPayload>()
            .expect("the recovery hook retains its exact payload")
            .saves
            .fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    struct TestRecovery {
        entry: Mutex<Option<(dreamvm_term::Ref, Weak<RecoveryPayload>)>>,
    }

    impl dreamvm_term::MagicReferenceRecovery for TestRecovery {
        fn recover_magic_reference(
            &self,
            reference: &dreamvm_term::Ref,
        ) -> Option<dreamvm_term::MagicPayload> {
            let entry = self.entry.lock().unwrap();
            let (saved, payload) = entry.as_ref()?;
            (saved == reference)
                .then(|| payload.upgrade())
                .flatten()
                .map(|payload| {
                    dreamvm_term::MagicPayload::with_save_hook(payload, record_recovery_save)
                })
        }
    }

    fn install_recipe(
        recipe: &SelectedEtfTermBuildRecipe,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<bool, dreamvm_term::RegionSetTermBuildRejection> {
        use dreamvm_term::{
            RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap, atom_registry,
        };

        let mut owner = RegionSetOwner::new_empty(lease).unwrap();
        let plan = recipe
            .prepare_plan()
            .unwrap()
            .prepare_same_vm_process_term_build(
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
        let root = owner
            .install_prepared_term_build(
                lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )?
            .exported_root;
        Ok(owner
            .with_term_ref(lease, root, |term| {
                term.with_magic_ref(|_, payload| {
                    payload
                        .downcast_ref::<RecoveryPayload>()
                        .is_some_and(|payload| payload.value == 7)
                })
                .unwrap()
                .unwrap_or(false)
            })
            .unwrap())
    }

    #[test]
    fn compiles_full_fun_and_container_dialect_to_one_plan() {
        assert_send_sync::<SelectedEtfTermBuildRecipe>();
        let domain = VmIdentityDomain::new();
        let node = Atom::known("nonode@nohost");
        let creator = Pid::new(node, 0, 0, 0);
        let source = Term::Tuple(vec![
            Term::Export(Export {
                module: Atom::known("erlang"),
                function: Atom::known("length"),
                arity: 1,
            }),
            Term::new_fun(NewFun {
                size: 0,
                arity: 1,
                uniq: [7; 16],
                index: 2,
                module: Atom::known("fixture"),
                old_index: -3,
                old_uniq: 4,
                pid: creator,
                free_vars: vec![Term::Map(vec![(
                    Term::Atom(Atom::known("key")),
                    Term::Binary(vec![1, 2, 3]),
                )])],
            }),
        ]);
        let recipe =
            SelectedEtfTermBuildRecipe::from_structurally_validated(&source, &domain, limits())
                .unwrap();
        assert!(recipe.prepare_plan().is_ok());
        let mut names = Vec::new();
        recipe
            .try_for_each_atom(|atom| {
                names.push(atom.as_str().to_owned());
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            names,
            ["erlang", "length", "fixture", "nonode@nohost", "key"]
        );
    }

    #[test]
    fn magic_reference_recipe_retains_live_payload_across_rejected_install() {
        let domain = VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let (_domain_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let saves = Arc::new(AtomicUsize::new(0));
        let payload = Arc::new(RecoveryPayload {
            value: 7,
            saves: Arc::clone(&saves),
        });
        let reference = domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(9_001))
            .unwrap();
        let recovery = Arc::new(TestRecovery {
            entry: Mutex::new(Some((reference.clone(), Arc::downgrade(&payload)))),
        });
        let service: Arc<dyn dreamvm_term::MagicReferenceRecovery> = recovery.clone();
        domain.bind_magic_reference_recovery(Arc::downgrade(&service));
        let source = Term::Reference(reference.to_erly());
        let recipe =
            SelectedEtfTermBuildRecipe::from_structurally_validated(&source, &domain, limits())
                .unwrap();
        drop(payload);
        assert_eq!(saves.load(Ordering::SeqCst), 0);

        let foreign = VmIdentityDomain::new();
        let foreign_runtime = dreamvm_term::VmIdentityRuntimeOwner::new(foreign);
        let (_foreign_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
        assert_eq!(
            install_recipe(&recipe, &foreign_lease),
            Err(dreamvm_term::RegionSetTermBuildRejection::RefIdentity),
        );
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(install_recipe(&recipe, &lease), Ok(true));
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        drop(recipe);

        let ordinary =
            SelectedEtfTermBuildRecipe::from_structurally_validated(&source, &domain, limits())
                .unwrap();
        assert_eq!(install_recipe(&ordinary, &lease), Ok(false));
    }

    #[test]
    fn capacity_failure_leaves_borrowed_source_unchanged() {
        let domain = VmIdentityDomain::new();
        let source = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        let before = source.clone();
        assert!(matches!(
            SelectedEtfTermBuildRecipe::from_structurally_validated(
                &source,
                &domain,
                SelectedEtfTermBuildLimits::new(2, 0),
            ),
            Err(SelectedEtfTermBuildRecipeFailure::Capacity)
        ));
        assert_eq!(source, before);
    }

    #[test]
    fn deep_compile_is_iterative_and_term_bounded() {
        let domain = VmIdentityDomain::new();
        let mut source = Term::Nil;
        for _ in 0..2_000 {
            source = Term::Tuple(vec![source]);
        }
        let recipe = SelectedEtfTermBuildRecipe::from_structurally_validated(
            &source,
            &domain,
            SelectedEtfTermBuildLimits::new(2_001, 0),
        )
        .unwrap();
        assert!(recipe.prepare_plan().is_ok());
    }

    #[test]
    fn payload_and_sequence_label_share_one_atomic_plan() {
        let domain = VmIdentityDomain::new();
        let payload_source = Term::Tuple(vec![
            Term::Atom(Atom::known("payload")),
            Term::List {
                elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            },
        ]);
        let label_source = Term::Map(vec![(
            Term::Atom(Atom::known("trace_label")),
            Term::SmallInteger(7),
        )]);
        let payload_before = payload_source.clone();
        let label_before = label_source.clone();
        let payload = SelectedEtfTermBuildRecipe::from_structurally_validated(
            &payload_source,
            &domain,
            limits(),
        )
        .unwrap();
        let label = SelectedEtfTermBuildRecipe::from_structurally_validated(
            &label_source,
            &domain,
            limits(),
        )
        .unwrap();

        assert!(
            payload
                .prepare_mailbox_payload_and_label_plan(&label)
                .is_ok()
        );
        assert_eq!(payload_source, payload_before);
        assert_eq!(label_source, label_before);
    }
}
