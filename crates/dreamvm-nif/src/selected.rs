//! Destination-neutral typed conversion over canonical owned terms.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_term::{
    BuiltTerm, OwnedBinaryBytes, OwnedBitstringBytes, OwnedTermBoundedVisitEvent,
    OwnedTermBoundedVisitor, OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection, PreparedTermBuildPlan,
    RegionSetTermBuildRejection, TermBuildRootCohort, TermBuilder,
};
use erly_symbols::Atom;

pub use crate::imports::ImportError;
pub use dreamvm_error::Class as ExceptionClass;
pub use dreamvm_term::{CanonicalMapBuildBudget, OwnedTerm, Pid, Port, Ref, ResourceRef};
#[doc(hidden)]
pub use inventory;

#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{Decode, Encode, Inspect};
#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{app_env, beam_module, resource};
pub use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwner, ResourceOwnerError,
    ResourceState, resource_info_all, resource_info_one,
};

/// An arbitrary-precision integer for values outside Rust's primitive ranges.
pub use num_bigint::BigInt;

/// A BEAM exception owned independently of the process that raised it.
#[derive(Debug, Clone)]
pub struct BeamException {
    /// Whether the runner raised an `error`, `exit`, or `throw`.
    pub class: ExceptionClass,
    /// Exact canonical exception reason.
    pub reason: OwnedTerm,
    /// Exact canonical stacktrace supplied by the runner.
    pub stacktrace: OwnedTerm,
}

impl std::fmt::Display for BeamException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{:?}", self.class.as_str(), self.reason)
    }
}

impl std::error::Error for BeamException {}

/// Runtime helpers used by selected derive expansions.
#[doc(hidden)]
pub mod __private {
    pub use crate::__dreamvm_nif_codec_boundary;
    pub use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection};
    pub use erly_symbols::Atom;

    /// Construct one compile-time-bounded protocol atom.
    #[must_use]
    pub fn known_atom(name: &'static str) -> Atom {
        Atom::known(name)
    }
}

/// Typed selected codec failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvError {
    expected: &'static str,
    observed: &'static str,
}

impl ConvError {
    /// Build one selected shape mismatch without exposing a resident view.
    #[doc(hidden)]
    pub fn wrong_type(expected: &'static str, observed: &'static str) -> Self {
        Self { expected, observed }
    }
}

impl std::fmt::Display for ConvError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "expected {}, observed {}",
            self.expected, self.observed
        )
    }
}

impl std::error::Error for ConvError {}

/// Opaque destination-plan encoding context used by selected codec impls.
#[doc(hidden)]
pub struct SelectedEncodeContext<'build, 'roles> {
    builder: &'roles mut TermBuilder<'build>,
    roots: TermBuildRootCohort<'build>,
    owned_roles: &'roles mut Vec<OwnedTerm>,
}

impl<'build> SelectedEncodeContext<'build, '_> {
    /// Retain one canonical owned graph as the next imported role.
    pub fn owned_role(
        &mut self,
        role: OwnedTerm,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let ordinal = self.owned_roles.len();
        let root = self
            .roots
            .get(ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        self.owned_roles.push(role);
        self.builder.existing(root)
    }

    /// Stage one canonical atom.
    pub fn atom(&mut self, value: Atom) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.atom(value)
    }

    /// Stage canonical nil.
    pub fn nil(&mut self) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.nil()
    }

    /// Stage one signed machine integer.
    pub fn signed(&mut self, value: i64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.signed_integer(value)
    }

    /// Stage one unsigned machine integer.
    pub fn unsigned(
        &mut self,
        value: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.unsigned_integer(value)
    }

    /// Stage one arbitrary-precision integer.
    pub fn bigint(
        &mut self,
        value: BigInt,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.bigint(value)
    }

    /// Stage one finite BEAM float.
    pub fn float(&mut self, value: f64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.float(value)
    }

    /// Stage one process identity.
    pub fn pid(&mut self, value: Pid) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.pid(value)
    }

    /// Stage one reference identity.
    pub fn reference(
        &mut self,
        value: Ref,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.reference(value)
    }

    /// Stage one port identity.
    pub fn port(&mut self, value: Port) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.port(value)
    }

    /// Stage one whole-byte binary.
    pub fn binary(
        &mut self,
        bytes: Vec<u8>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.binary(OwnedBinaryBytes::from_vec(bytes))
    }

    /// Stage one binary or partial bitstring from canonical host bytes.
    fn bitstring(
        &mut self,
        bytes: Vec<u8>,
        bit_len: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let payload = OwnedBitstringBytes::try_from_vec(bytes, bit_len)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.builder.bitstring(payload)
    }

    /// Stage one cons cell.
    pub fn cons(
        &mut self,
        head: BuiltTerm<'build>,
        tail: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.cons(head, tail)
    }

    /// Stage one tuple.
    pub fn tuple(
        &mut self,
        fields: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.tuple(fields)
    }

    /// Stage one canonical atom-keyed map.
    pub fn ordered_atom_map(
        &mut self,
        pairs: &[(Atom, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.ordered_atom_map(pairs)
    }

    /// Stage one bounded canonical map without exposing the underlying builder.
    #[doc(hidden)]
    pub fn canonical_map(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        budget: CanonicalMapBuildBudget,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.canonical_map(pairs, budget)
    }

    /// Stage a canonical map whose document already supplies exact key order.
    fn destination_ordered_map(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder
            .canonical_map_from_destination_ordered_roots(pairs)
    }

    fn external_fun(
        &mut self,
        module: Atom,
        function: Atom,
        arity: u32,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.external_fun(module, function, arity)
    }

    #[allow(clippy::too_many_arguments)]
    fn local_fun(
        &mut self,
        module: Atom,
        function: Atom,
        creator: dreamvm_term::Pid,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: Option<[u8; 16]>,
        environment: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder.loaded_local_fun(
            module,
            function,
            creator,
            arity,
            fun_label,
            index,
            old_index,
            old_uniq,
            new_uniq,
            environment,
        )
    }

    fn native_record(
        &mut self,
        module: BuiltTerm<'build>,
        name: BuiltTerm<'build>,
        is_exported: bool,
        fields: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.builder
            .native_record(module, name, is_exported, fields)
    }
}

/// Encode one Rust value into a destination-neutral selected build recipe.
pub trait Encode {
    /// Exact number of owned graph roles this value contributes.
    fn selected_owned_role_count(&self) -> usize {
        0
    }

    /// Stage this value in one destination-neutral semantic plan.
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>;
}

impl<T: Encode + ?Sized> Encode for &T {
    fn selected_owned_role_count(&self) -> usize {
        T::selected_owned_role_count(*self)
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        T::encode_selected(*self, context)
    }
}

impl Encode for Arc<dreamvm_bif_traits::NifCallTermDocument> {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        encode_nif_call_term(self, context)
    }
}

fn encode_nif_call_term<'build>(
    source: &dreamvm_bif_traits::NifCallTermDocument,
    context: &mut SelectedEncodeContext<'build, '_>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    use dreamvm_bif_traits::NifCallTermDocument as Document;

    match source {
        Document::Integer(value) => context.bigint(value.clone()),
        Document::Atom(atom) => context.atom(atom.clone()),
        Document::Nil => context.nil(),
        Document::Tuple(fields) => {
            let mut built = Vec::new();
            built
                .try_reserve_exact(fields.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for field in fields {
                built.push(encode_nif_call_term(field, context)?);
            }
            context.tuple(&built)
        }
        Document::Bounded { document, node } => encode_bounded_nif_term(document, *node, context),
    }
}

fn encode_bounded_nif_term<'build>(
    document: &dreamvm_bif_traits::NifLoadTermDocument,
    node: dreamvm_bif_traits::NifLoadTermNodeId,
    context: &mut SelectedEncodeContext<'build, '_>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    use dreamvm_bif_traits::{NifLoadFunKind, NifLoadTermNodeKind as Kind};
    let kind = document
        .kind(node)
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    match kind {
        Kind::Small(value) => context.signed(*value),
        Kind::Atom(atom) => context.atom(atom.clone()),
        Kind::Nil => context.nil(),
        Kind::Float(bits) => context.float(f64::from_bits(*bits)),
        Kind::BigInt { sign, limbs } => {
            let limbs = document
                .limbs(*limbs)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let mut value = BigInt::from(0_u8);
            for limb in limbs.iter().rev() {
                value = (value << 64) + BigInt::from(*limb);
            }
            if matches!(sign, dreamvm_bif_traits::NifLoadBigIntSign::Negative) {
                value = -value;
            }
            context.bigint(value)
        }
        Kind::Reference(identity) => context.reference(identity.clone()),
        Kind::Port(identity) => context.port(identity.clone()),
        Kind::Pid(identity) => context.pid(identity.clone()),
        Kind::Binary { bytes, bit_len } => {
            let bytes = document
                .bytes(*bytes)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                .to_vec();
            context.bitstring(bytes, *bit_len)
        }
        Kind::Tuple { arity } => {
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(*arity)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in 0..*arity {
                let child = document
                    .child_at(node, index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                fields.push(encode_bounded_nif_term(document, child, context)?);
            }
            context.tuple(&fields)
        }
        Kind::Cons => {
            let head = document
                .child_at(node, 0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let tail = document
                .child_at(node, 1)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let head = encode_bounded_nif_term(document, head, context)?;
            let tail = encode_bounded_nif_term(document, tail, context)?;
            context.cons(head, tail)
        }
        Kind::Map { pair_count } => {
            let mut pairs = Vec::new();
            pairs
                .try_reserve_exact(*pair_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in 0..*pair_count {
                let key = document
                    .child_at(node, index.saturating_mul(2))
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let value = document
                    .child_at(node, index.saturating_mul(2).saturating_add(1))
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                pairs.push((
                    encode_bounded_nif_term(document, key, context)?,
                    encode_bounded_nif_term(document, value, context)?,
                ));
            }
            context.destination_ordered_map(&pairs)
        }
        Kind::Fun(header) => {
            let mut environment = Vec::new();
            environment
                .try_reserve_exact(header.env_len)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in 0..header.env_len {
                let child = document
                    .child_at(node, index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                environment.push(encode_bounded_nif_term(document, child, context)?);
            }
            match header.kind {
                NifLoadFunKind::External if environment.is_empty() => context.external_fun(
                    header.module.clone(),
                    header.function.clone(),
                    header.arity,
                ),
                NifLoadFunKind::Local => context.local_fun(
                    header.module.clone(),
                    header.function.clone(),
                    header
                        .creator
                        .clone()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    header.arity,
                    header.fun_label,
                    header.index,
                    header.old_index,
                    header.old_uniq,
                    header.new_uniq,
                    &environment,
                ),
                NifLoadFunKind::External => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
            }
        }
        Kind::NativeRecord {
            module,
            name,
            is_exported,
            field_names,
        } => {
            let field_names = document
                .native_field_names(*field_names)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(field_names.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for (index, field_name) in field_names.iter().enumerate() {
                let child = document
                    .child_at(node, index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                fields.push((
                    context.atom(field_name.clone())?,
                    encode_bounded_nif_term(document, child, context)?,
                ));
            }
            let module = context.atom(module.clone())?;
            let name = context.atom(name.clone())?;
            context.native_record(module, name, *is_exported, &fields)
        }
    }
}

/// One move-only destination-owned selected encoding.
#[must_use = "a selected encoding must enter the scheduler send transaction or be retired"]
pub struct SelectedEncodeRecipe {
    owned_roles: Vec<OwnedTerm>,
    plan: PreparedTermBuildPlan,
}

/// One Send-safe typed source for a selected off-thread encoding.
///
/// [`PreparedTermBuildPlan`] is deliberately scheduler-thread-bound. Public
/// async and blocking import wrappers therefore move their Rust values through
/// this purpose-specific carrier and seal the ordinary
/// [`SelectedEncodeRecipe`] only after the destination scheduler admits the
/// request. The source remains exact through any encoding rejection.
#[must_use = "a selected encoding source must enter the scheduler or be retired"]
pub struct SelectedEncodeSource {
    source: Box<dyn SelectedEncodeSourceValue>,
}

trait SelectedEncodeSourceValue: Send {
    fn seal(self: Box<Self>) -> Result<SelectedEncodeRecipe, SelectedEncodeSourceFailure>;
}

struct TypedSelectedEncodeSource<T>(T);

impl<T> SelectedEncodeSourceValue for TypedSelectedEncodeSource<T>
where
    T: Encode + Send + 'static,
{
    fn seal(self: Box<Self>) -> Result<SelectedEncodeRecipe, SelectedEncodeSourceFailure> {
        let source = self.0;
        match SelectedEncodeRecipe::try_from_borrowed(&source) {
            Ok(recipe) => {
                drop(source);
                Ok(recipe)
            }
            Err(failure) => Err(SelectedEncodeSourceFailure {
                source: Box::new(source),
                failure,
            }),
        }
    }
}

impl std::fmt::Debug for SelectedEncodeSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedEncodeSource")
            .finish_non_exhaustive()
    }
}

impl SelectedEncodeSource {
    /// Retain one typed Rust value for encoding by its destination scheduler.
    pub fn from_owned<T>(source: T) -> Self
    where
        T: Encode + Send + 'static,
    {
        Self {
            source: Box::new(TypedSelectedEncodeSource(source)),
        }
    }

    /// Seal this source into the scheduler-local semantic build recipe.
    #[doc(hidden)]
    pub fn seal(self) -> Result<SelectedEncodeRecipe, SelectedEncodeSourceFailure> {
        self.source.seal()
    }
}

/// A rejected off-thread encoding retaining the exact typed Rust source and
/// every canonical role formed before rejection.
#[must_use = "the typed source and formed roles must be retired"]
pub struct SelectedEncodeSourceFailure {
    source: Box<dyn std::any::Any + Send>,
    failure: SelectedEncodeBorrowFailure,
}

impl std::fmt::Debug for SelectedEncodeSourceFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedEncodeSourceFailure")
            .field("source_type", &self.source.as_ref().type_id())
            .finish()
    }
}

impl SelectedEncodeSourceFailure {
    /// Recover the exact typed source and every role formed by the rejected
    /// scheduler-local seal.
    #[doc(hidden)]
    pub fn into_parts(self) -> (Box<dyn std::any::Any + Send>, SelectedEncodeBorrowFailure) {
        (self.source, self.failure)
    }
}

impl std::fmt::Debug for SelectedEncodeRecipe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedEncodeRecipe")
            .field("owned_role_count", &self.owned_roles.len())
            .finish_non_exhaustive()
    }
}

impl SelectedEncodeRecipe {
    /// Encode a borrowed Rust value without transferring its source authority.
    ///
    /// Purpose-specific cross-thread ingress holders use this only after they
    /// enter the destination scheduler. A rejection leaves the borrowed value
    /// installed in that holder while returning every shared role formed by
    /// the failed attempt.
    #[doc(hidden)]
    pub fn try_from_borrowed<T: Encode + ?Sized>(
        value: &T,
    ) -> Result<Self, SelectedEncodeBorrowFailure> {
        let role_count = value.selected_owned_role_count();
        let mut owned_roles = Vec::new();
        if owned_roles.try_reserve_exact(role_count).is_err() {
            return Err(SelectedEncodeBorrowFailure::new(
                owned_roles,
                Some(SelectedEncodeRejection::Storage),
                None,
            ));
        }
        let plan = catch_unwind(AssertUnwindSafe(|| {
            Self::build_borrowed_plan(value, role_count, &mut owned_roles)
        }));
        match plan {
            Err(incident) => Err(SelectedEncodeBorrowFailure::new(
                owned_roles,
                None,
                Some(incident),
            )),
            Ok(plan) => match plan {
                Ok(plan) if owned_roles.len() == role_count => Ok(Self { owned_roles, plan }),
                Ok(_) => Err(SelectedEncodeBorrowFailure::new(
                    owned_roles,
                    Some(SelectedEncodeRejection::RoleArity),
                    None,
                )),
                Err(rejection) => Err(SelectedEncodeBorrowFailure::new(
                    owned_roles,
                    Some(SelectedEncodeRejection::Plan(rejection)),
                    None,
                )),
            },
        }
    }

    /// Encode an owned Rust value while retaining it exactly on failure.
    pub fn try_from_owned<T: Encode>(value: T) -> Result<Self, SelectedEncodeFailure<T>> {
        let role_count = value.selected_owned_role_count();
        let mut owned_roles = Vec::new();
        if owned_roles.try_reserve_exact(role_count).is_err() {
            return Err(SelectedEncodeFailure {
                source: value,
                owned_roles,
                rejection: SelectedEncodeRejection::Storage,
            });
        }
        match Self::build_borrowed_plan(&value, role_count, &mut owned_roles) {
            Ok(plan) if owned_roles.len() == role_count => Ok(Self { owned_roles, plan }),
            Ok(_) => Err(SelectedEncodeFailure {
                source: value,
                owned_roles,
                rejection: SelectedEncodeRejection::RoleArity,
            }),
            Err(rejection) => Err(SelectedEncodeFailure {
                source: value,
                owned_roles,
                rejection: SelectedEncodeRejection::Plan(rejection),
            }),
        }
    }

    fn build_borrowed_plan<T: Encode + ?Sized>(
        value: &T,
        role_count: usize,
        owned_roles: &mut Vec<OwnedTerm>,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(role_count, |builder, roots| {
            let mut context = SelectedEncodeContext {
                builder,
                roots,
                owned_roles,
            };
            let root = value.encode_selected(&mut context)?;
            context.builder.select_result(root)
        })
    }

    /// Consume into exact owned roles and the enclosing semantic plan.
    #[must_use]
    pub fn into_parts(self) -> (Vec<OwnedTerm>, PreparedTermBuildPlan) {
        (self.owned_roles, self.plan)
    }
}

/// Why a selected recipe could not be sealed.
#[derive(Debug)]
pub enum SelectedEncodeRejection {
    /// Exact host-only role storage could not be reserved.
    Storage,
    /// An implementation's declared and observed role arities differed.
    RoleArity,
    /// The destination-neutral plan rejected.
    Plan(RegionSetTermBuildRejection),
}

/// Failed borrowed selected encoding retaining every formed shared role.
#[doc(hidden)]
#[must_use = "formed owned roles must be retried or retired"]
pub struct SelectedEncodeBorrowFailure {
    owned_roles: Option<Vec<OwnedTerm>>,
    rejection: Option<SelectedEncodeRejection>,
    incident: Option<SelectedEncodePanic>,
}

/// Panic caught while a borrowed selected encoder still owns every fresh role.
#[doc(hidden)]
pub type SelectedEncodePanic = Box<dyn Any + Send + 'static>;

impl SelectedEncodeBorrowFailure {
    fn new(
        owned_roles: Vec<OwnedTerm>,
        rejection: Option<SelectedEncodeRejection>,
        incident: Option<SelectedEncodePanic>,
    ) -> Self {
        debug_assert_eq!(rejection.is_some(), incident.is_none());
        Self {
            owned_roles: Some(owned_roles),
            rejection,
            incident,
        }
    }

    /// Recover every fresh role and the exact typed or panic rejection.
    #[doc(hidden)]
    pub fn into_parts(
        mut self,
    ) -> (
        Vec<OwnedTerm>,
        Option<SelectedEncodeRejection>,
        Option<SelectedEncodePanic>,
    ) {
        (
            self.owned_roles
                .take()
                .expect("a borrowed encode failure retains its fresh roles"),
            self.rejection.take(),
            self.incident.take(),
        )
    }
}

impl Drop for SelectedEncodeBorrowFailure {
    fn drop(&mut self) {
        if let Some(roles) = self.owned_roles.take() {
            retire_selected_encode_roles_contained(roles);
        }
        if let Some(incident) = self.incident.take() {
            contain_selected_encode_panic(incident);
        }
    }
}

fn retire_selected_encode_roles_contained(mut roles: Vec<OwnedTerm>) {
    while let Some(role) = roles.pop() {
        if let Err(incident) = catch_unwind(AssertUnwindSafe(|| drop(role))) {
            contain_selected_encode_panic(incident);
        }
    }
}

fn contain_selected_encode_panic(incident: SelectedEncodePanic) {
    if let Err(replacement) = catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

/// Failed selected encoding retaining its exact Rust source and shared roles.
#[must_use = "the source and retained owned roles must be recovered or retired"]
pub struct SelectedEncodeFailure<T> {
    /// Exact input value.
    pub source: T,
    /// Shared immutable roles formed before the rejection.
    pub owned_roles: Vec<OwnedTerm>,
    /// Typed rejection.
    pub rejection: SelectedEncodeRejection,
}

impl Encode for OwnedTerm {
    fn selected_owned_role_count(&self) -> usize {
        1
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.owned_role(self.clone())
    }
}

impl Encode for bool {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.atom(Atom::known(if *self { "true" } else { "false" }))
    }
}

macro_rules! impl_signed_encode {
    ($($ty:ty),* $(,)?) => {$(
        impl Encode for $ty {
            fn encode_selected<'build>(
                &self,
                context: &mut SelectedEncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                context.signed(*self as i64)
            }
        }
    )*};
}

macro_rules! impl_unsigned_encode {
    ($($ty:ty),* $(,)?) => {$(
        impl Encode for $ty {
            fn encode_selected<'build>(
                &self,
                context: &mut SelectedEncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                context.unsigned(*self as u64)
            }
        }
    )*};
}

impl_signed_encode!(i8, i16, i32, i64, isize);
impl_unsigned_encode!(u8, u16, u32, u64, usize);

impl Encode for i128 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(BigInt::from(*self))
    }
}

impl Encode for u128 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(BigInt::from(*self))
    }
}

impl Encode for BigInt {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.bigint(self.clone())
    }
}

impl Encode for f64 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.float(*self)
    }
}

impl Encode for f32 {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.float(f64::from(*self))
    }
}

impl Encode for Atom {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.atom(self.clone())
    }
}

impl Encode for Pid {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.pid(self.clone())
    }
}

impl Encode for Ref {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.reference(self.clone())
    }
}

impl Encode for Port {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.port(self.clone())
    }
}

/// Owned byte buffer encoded as a BEAM binary.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Bytes(Vec<u8>);

impl Bytes {
    /// Copy one byte slice.
    #[must_use]
    pub fn copy_from_slice(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }

    /// Borrow the bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Consume the bytes.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl std::ops::Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Encode for Bytes {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.binary(self.0.clone())
    }
}

impl Encode for str {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.binary(self.as_bytes().to_vec())
    }
}

impl Encode for String {
    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.as_str().encode_selected(context)
    }
}

impl<T: Encode> Encode for Option<T> {
    fn selected_owned_role_count(&self) -> usize {
        self.as_ref().map_or(0, Encode::selected_owned_role_count)
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Some(value) => value.encode_selected(context),
            None => context.nil(),
        }
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn selected_owned_role_count(&self) -> usize {
        self.iter().fold(0usize, |total, value| {
            total.saturating_add(value.selected_owned_role_count())
        })
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut tail = context.nil()?;
        for value in self.iter().rev() {
            let head = value.encode_selected(context)?;
            tail = context.cons(head, tail)?;
        }
        Ok(tail)
    }
}

macro_rules! impl_tuple_encode {
    ($($name:ident),+ $(,)?) => {
        impl<$($name: Encode),+> Encode for ($($name,)+) {
            fn selected_owned_role_count(&self) -> usize {
                #[allow(non_snake_case)]
                let ($($name,)+) = self;
                0usize $(.saturating_add($name.selected_owned_role_count()))+
            }

            fn encode_selected<'build>(
                &self,
                context: &mut SelectedEncodeContext<'build, '_>,
            ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
                #[allow(non_snake_case)]
                let ($($name,)+) = self;
                let fields = [$($name.encode_selected(context)?,)+];
                context.tuple(&fields)
            }
        }
    };
}

impl_tuple_encode!(A);
impl_tuple_encode!(A, B);
impl_tuple_encode!(A, B, C);
impl_tuple_encode!(A, B, C, D);
impl_tuple_encode!(A, B, C, D, E);
impl_tuple_encode!(A, B, C, D, E, F);

/// Complete metadata for one selected fun node.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadFunHeader as SelectedFunHeader;
/// Canonical source-free semantic document built by the bounded owned walk.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermDocument as SelectedTermDocument;
/// One node in the canonical source-free semantic carrier.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermNodeId as SelectedNodeId;
/// Scalar or compound family in the canonical source-free carrier.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermNodeKind as SelectedNodeKind;
type SelectedNode = dreamvm_bif_traits::NifLoadTermNode;

/// Progress from one bounded typed decode workspace.
#[must_use = "typed decode progress must be resumed or settled"]
pub enum SelectedDecodeProgress<T> {
    /// More typed work remains.
    Pending {
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Host-only typed output storage must grow before retry.
    NeedCapacity {
        /// Work charged before the request.
        work_charged: usize,
        /// Additional typed output slots required.
        additional: usize,
    },
    /// Typed decode completed.
    Ready {
        /// Decoded value.
        value: T,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Typed decode rejected the semantic shape.
    Failed {
        /// Typed error.
        error: ConvError,
        /// Work charged before rejection.
        work_charged: usize,
    },
}

/// Bounded selected decoder for one owned Rust output type.
pub trait Decode: Sized {
    /// Move-only resumable decoder state.
    type State;

    /// Start decoding one semantic node without source access.
    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError>;

    /// Advance typed decoding under a positive work budget.
    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self>;
}

/// One-shot scalar decoder state.
#[doc(hidden)]
pub struct SelectedScalarDecodeState {
    node: SelectedNodeId,
    terminal: bool,
}

fn begin_scalar(node: SelectedNodeId) -> SelectedScalarDecodeState {
    SelectedScalarDecodeState {
        node,
        terminal: false,
    }
}

macro_rules! impl_scalar_decode {
    ($ty:ty, $expected:literal, $pattern:pat => $value:expr) => {
        impl Decode for $ty {
            type State = SelectedScalarDecodeState;

            fn begin_decode(
                _document: &SelectedTermDocument,
                node: SelectedNodeId,
            ) -> Result<Self::State, ConvError> {
                Ok(begin_scalar(node))
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &SelectedTermDocument,
                work_budget: usize,
            ) -> SelectedDecodeProgress<Self> {
                if work_budget == 0 || state.terminal {
                    return SelectedDecodeProgress::Pending { work_charged: 0 };
                }
                state.terminal = true;
                match document.kind(state.node) {
                    Some($pattern) => SelectedDecodeProgress::Ready {
                        value: $value,
                        work_charged: 1,
                    },
                    _ => SelectedDecodeProgress::Failed {
                        error: ConvError::wrong_type($expected, document.kind_name(state.node)),
                        work_charged: 1,
                    },
                }
            }
        }
    };
}

impl_scalar_decode!(Atom, "atom", SelectedNodeKind::Atom(value) => value.clone());
impl_scalar_decode!(Pid, "pid", SelectedNodeKind::Pid(value) => value.clone());
impl_scalar_decode!(Port, "port", SelectedNodeKind::Port(value) => value.clone());
impl_scalar_decode!(Ref, "reference", SelectedNodeKind::Reference(value) => value.clone());
impl_scalar_decode!(f64, "float", SelectedNodeKind::Float(value) => f64::from_bits(*value));
impl_scalar_decode!(f32, "float", SelectedNodeKind::Float(value) => f64::from_bits(*value) as f32);

impl Decode for bool {
    type State = SelectedScalarDecodeState;

    fn begin_decode(
        _document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Ok(begin_scalar(node))
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 || state.terminal {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        state.terminal = true;
        match document.kind(state.node) {
            Some(SelectedNodeKind::Atom(atom)) if atom.as_str() == "true" => {
                SelectedDecodeProgress::Ready {
                    value: true,
                    work_charged: 1,
                }
            }
            Some(SelectedNodeKind::Atom(atom)) if atom.as_str() == "false" => {
                SelectedDecodeProgress::Ready {
                    value: false,
                    work_charged: 1,
                }
            }
            _ => SelectedDecodeProgress::Failed {
                error: ConvError::wrong_type(
                    "boolean atom true or false",
                    document.kind_name(state.node),
                ),
                work_charged: 1,
            },
        }
    }
}

fn decode_small_signed<T>(
    state: &mut SelectedScalarDecodeState,
    document: &SelectedTermDocument,
    work_budget: usize,
    expected: &'static str,
) -> SelectedDecodeProgress<T>
where
    T: TryFrom<i64>,
{
    if work_budget == 0 || state.terminal {
        return SelectedDecodeProgress::Pending { work_charged: 0 };
    }
    state.terminal = true;
    let Some(SelectedNodeKind::Small(value)) = document.kind(state.node) else {
        return SelectedDecodeProgress::Failed {
            error: ConvError::wrong_type(expected, document.kind_name(state.node)),
            work_charged: 1,
        };
    };
    match T::try_from(*value) {
        Ok(value) => SelectedDecodeProgress::Ready {
            value,
            work_charged: 1,
        },
        Err(_) => SelectedDecodeProgress::Failed {
            error: ConvError::wrong_type(expected, "integer outside target range"),
            work_charged: 1,
        },
    }
}

macro_rules! impl_signed_decode {
    ($($ty:ty),* $(,)?) => {$(
        impl Decode for $ty {
            type State = SelectedScalarDecodeState;

            fn begin_decode(
                _document: &SelectedTermDocument,
                node: SelectedNodeId,
            ) -> Result<Self::State, ConvError> {
                Ok(begin_scalar(node))
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &SelectedTermDocument,
                work_budget: usize,
            ) -> SelectedDecodeProgress<Self> {
                decode_small_signed(state, document, work_budget, stringify!($ty))
            }
        }
    )*};
}

impl_signed_decode!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

/// Bounded binary decoder state used by `Bytes` and `String`.
#[doc(hidden)]
pub struct SelectedBytesDecodeState {
    range: dreamvm_bif_traits::NifLoadTermRange,
    offset: usize,
    bytes: Vec<u8>,
}

impl Decode for Bytes {
    type State = SelectedBytesDecodeState;

    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        let Some(SelectedNodeKind::Binary { bytes, bit_len }) = document.kind(node) else {
            return Err(ConvError::wrong_type("binary", document.kind_name(node)));
        };
        if !bit_len.is_multiple_of(8) {
            return Err(ConvError::wrong_type("whole-byte binary", "bitstring"));
        }
        Ok(Self::State {
            range: bytes.clone(),
            offset: 0,
            bytes: Vec::new(),
        })
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        let Some(source) = document.bytes(state.range) else {
            return SelectedDecodeProgress::Failed {
                error: ConvError::wrong_type("binary", "invalid binary range"),
                work_charged: 0,
            };
        };
        let remaining = source.len().saturating_sub(state.offset);
        let chunks = remaining.div_ceil(8).min(work_budget);
        let copy_len = remaining.min(chunks.saturating_mul(8));
        if state.bytes.try_reserve(copy_len).is_err() {
            return SelectedDecodeProgress::NeedCapacity {
                work_charged: 0,
                additional: copy_len,
            };
        }
        state
            .bytes
            .extend_from_slice(&source[state.offset..state.offset + copy_len]);
        state.offset += copy_len;
        if state.offset == source.len() {
            SelectedDecodeProgress::Ready {
                value: Bytes(std::mem::take(&mut state.bytes)),
                work_charged: chunks.max(1),
            }
        } else {
            SelectedDecodeProgress::Pending {
                work_charged: chunks,
            }
        }
    }
}

/// Bounded UTF-8 string decoder state.
#[doc(hidden)]
pub struct SelectedStringDecodeState(SelectedBytesDecodeState);

impl Decode for String {
    type State = SelectedStringDecodeState;

    fn begin_decode(
        document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Bytes::begin_decode(document, node).map(SelectedStringDecodeState)
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        match Bytes::resume_decode(&mut state.0, document, work_budget) {
            SelectedDecodeProgress::Pending { work_charged } => {
                SelectedDecodeProgress::Pending { work_charged }
            }
            SelectedDecodeProgress::NeedCapacity {
                work_charged,
                additional,
            } => SelectedDecodeProgress::NeedCapacity {
                work_charged,
                additional,
            },
            SelectedDecodeProgress::Ready {
                value,
                work_charged,
            } => match String::from_utf8(value.into_vec()) {
                Ok(value) => SelectedDecodeProgress::Ready {
                    value,
                    work_charged,
                },
                Err(_) => SelectedDecodeProgress::Failed {
                    error: ConvError::wrong_type("UTF-8 binary", "non-UTF-8 binary"),
                    work_charged,
                },
            },
            SelectedDecodeProgress::Failed {
                error,
                work_charged,
            } => SelectedDecodeProgress::Failed {
                error,
                work_charged,
            },
        }
    }
}

/// Bounded optional-value decoder state.
#[doc(hidden)]
pub enum SelectedOptionDecodeState<T: Decode> {
    /// The shape has not been inspected yet.
    Start(SelectedNodeId),
    /// A non-nil value is being decoded.
    Some(T::State),
    /// The value was already returned.
    Terminal,
}

impl<T: Decode> Decode for Option<T> {
    type State = SelectedOptionDecodeState<T>;

    fn begin_decode(
        _document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Ok(SelectedOptionDecodeState::Start(node))
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        if work_budget == 0 {
            return SelectedDecodeProgress::Pending { work_charged: 0 };
        }
        if let SelectedOptionDecodeState::Start(node) = state {
            if matches!(document.kind(*node), Some(SelectedNodeKind::Nil)) {
                *state = SelectedOptionDecodeState::Terminal;
                return SelectedDecodeProgress::Ready {
                    value: None,
                    work_charged: 1,
                };
            }
            let child = match T::begin_decode(document, *node) {
                Ok(child) => child,
                Err(error) => {
                    *state = SelectedOptionDecodeState::Terminal;
                    return SelectedDecodeProgress::Failed {
                        error,
                        work_charged: 1,
                    };
                }
            };
            *state = SelectedOptionDecodeState::Some(child);
        }
        match state {
            SelectedOptionDecodeState::Some(child) => {
                match T::resume_decode(child, document, work_budget) {
                    SelectedDecodeProgress::Ready {
                        value,
                        work_charged,
                    } => {
                        *state = SelectedOptionDecodeState::Terminal;
                        SelectedDecodeProgress::Ready {
                            value: Some(value),
                            work_charged,
                        }
                    }
                    SelectedDecodeProgress::Pending { work_charged } => {
                        SelectedDecodeProgress::Pending { work_charged }
                    }
                    SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    } => SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    },
                    SelectedDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        *state = SelectedOptionDecodeState::Terminal;
                        SelectedDecodeProgress::Failed {
                            error,
                            work_charged,
                        }
                    }
                }
            }
            SelectedOptionDecodeState::Start(_) | SelectedOptionDecodeState::Terminal => {
                SelectedDecodeProgress::Pending { work_charged: 0 }
            }
        }
    }
}

/// Bounded proper-list decoder state.
#[doc(hidden)]
pub struct SelectedVecDecodeState<T: Decode> {
    cursor: SelectedNodeId,
    head_state: Option<T::State>,
    values: Vec<T>,
    terminal: bool,
}

impl<T: Decode> Decode for Vec<T> {
    type State = SelectedVecDecodeState<T>;

    fn begin_decode(
        _document: &SelectedTermDocument,
        node: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Ok(SelectedVecDecodeState {
            cursor: node,
            head_state: None,
            values: Vec::new(),
            terminal: false,
        })
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        let mut work_charged = 0usize;
        while work_charged < work_budget && !state.terminal {
            match document.kind(state.cursor) {
                Some(SelectedNodeKind::Nil) => {
                    state.terminal = true;
                    work_charged += 1;
                    return SelectedDecodeProgress::Ready {
                        value: std::mem::take(&mut state.values),
                        work_charged,
                    };
                }
                Some(SelectedNodeKind::Cons) => {}
                _ => {
                    state.terminal = true;
                    return SelectedDecodeProgress::Failed {
                        error: ConvError::wrong_type(
                            "proper list",
                            document.kind_name(state.cursor),
                        ),
                        work_charged: work_charged + 1,
                    };
                }
            }
            let Some(head) = document.child_at(state.cursor, 0) else {
                state.terminal = true;
                return SelectedDecodeProgress::Failed {
                    error: ConvError::wrong_type("complete cons", "missing head"),
                    work_charged,
                };
            };
            let Some(tail) = document.child_at(state.cursor, 1) else {
                state.terminal = true;
                return SelectedDecodeProgress::Failed {
                    error: ConvError::wrong_type("complete cons", "missing tail"),
                    work_charged,
                };
            };
            if state.head_state.is_none() {
                if state.values.try_reserve(1).is_err() {
                    return SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional: 1,
                    };
                }
                match T::begin_decode(document, head) {
                    Ok(child) => state.head_state = Some(child),
                    Err(error) => {
                        state.terminal = true;
                        return SelectedDecodeProgress::Failed {
                            error,
                            work_charged,
                        };
                    }
                }
            }
            match T::resume_decode(
                state.head_state.as_mut().expect("list element decoder"),
                document,
                work_budget - work_charged,
            ) {
                SelectedDecodeProgress::Pending {
                    work_charged: child,
                } => {
                    work_charged += child;
                    return SelectedDecodeProgress::Pending { work_charged };
                }
                SelectedDecodeProgress::NeedCapacity {
                    work_charged: child,
                    additional,
                } => {
                    work_charged += child;
                    return SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    };
                }
                SelectedDecodeProgress::Ready {
                    value,
                    work_charged: child,
                } => {
                    work_charged += child;
                    state.values.push(value);
                    state.head_state = None;
                    state.cursor = tail;
                }
                SelectedDecodeProgress::Failed {
                    error,
                    work_charged: child,
                } => {
                    state.terminal = true;
                    return SelectedDecodeProgress::Failed {
                        error,
                        work_charged: work_charged + child,
                    };
                }
            }
        }
        SelectedDecodeProgress::Pending { work_charged }
    }
}

macro_rules! impl_tuple_decode {
    ($state:ident; $(($ty:ident, $index:tt)),+ $(,)?) => {
        /// Bounded tuple decoder state.
        #[doc(hidden)]
        pub struct $state<$($ty: Decode),+> {
            nodes: [SelectedNodeId; impl_tuple_decode!(@count $($ty),+)],
            phase: usize,
            states: ($(Option<$ty::State>,)+),
            values: ($(Option<$ty>,)+),
        }

        impl<$($ty: Decode),+> Decode for ($($ty,)+) {
            type State = $state<$($ty),+>;

            fn begin_decode(
                document: &SelectedTermDocument,
                node: SelectedNodeId,
            ) -> Result<Self::State, ConvError> {
                const ARITY: usize = impl_tuple_decode!(@count $($ty),+);
                let Some(SelectedNodeKind::Tuple { arity: ARITY }) = document.kind(node) else {
                    return Err(ConvError::wrong_type("tuple", document.kind_name(node)));
                };
                Ok($state {
                    nodes: [$(document.child_at(node, $index).ok_or_else(||
                        ConvError::wrong_type("complete tuple", "missing tuple field")
                    )?,)+],
                    phase: 0,
                    states: ($(None::<$ty::State>,)+),
                    values: ($(None::<$ty>,)+),
                })
            }

            fn resume_decode(
                state: &mut Self::State,
                document: &SelectedTermDocument,
                work_budget: usize,
            ) -> SelectedDecodeProgress<Self> {
                let mut work_charged = 0usize;
                while work_charged < work_budget {
                    $(
                        if state.phase == $index {
                            if state.states.$index.is_none() {
                                match $ty::begin_decode(document, state.nodes[$index]) {
                                    Ok(child) => state.states.$index = Some(child),
                                    Err(error) => return SelectedDecodeProgress::Failed {
                                        error,
                                        work_charged,
                                    },
                                }
                            }
                            let remaining = work_budget - work_charged;
                            match $ty::resume_decode(
                                state.states.$index.as_mut().expect("tuple field decoder"),
                                document,
                                remaining,
                            ) {
                                SelectedDecodeProgress::Pending { work_charged: child } => {
                                    work_charged += child;
                                    return SelectedDecodeProgress::Pending { work_charged };
                                }
                                SelectedDecodeProgress::NeedCapacity {
                                    work_charged: child,
                                    additional,
                                } => {
                                    work_charged += child;
                                    return SelectedDecodeProgress::NeedCapacity {
                                        work_charged,
                                        additional,
                                    };
                                }
                                SelectedDecodeProgress::Ready {
                                    value,
                                    work_charged: child,
                                } => {
                                    work_charged += child;
                                    state.values.$index = Some(value);
                                    state.states.$index = None;
                                    state.phase += 1;
                                }
                                SelectedDecodeProgress::Failed {
                                    error,
                                    work_charged: child,
                                } => {
                                    work_charged += child;
                                    return SelectedDecodeProgress::Failed {
                                        error,
                                        work_charged,
                                    };
                                }
                            }
                        }
                    )+
                    if state.phase == impl_tuple_decode!(@count $($ty),+) {
                        return SelectedDecodeProgress::Ready {
                            value: ($(state.values.$index.take().expect("decoded tuple field"),)+),
                            work_charged,
                        };
                    }
                }
                SelectedDecodeProgress::Pending { work_charged }
            }
        }
    };
    (@count $head:ident $(,$tail:ident)*) => {
        1usize $(+ { let _ = stringify!($tail); 1usize })*
    };
}

impl_tuple_decode!(SelectedTupleDecodeState1; (A, 0));
impl_tuple_decode!(SelectedTupleDecodeState2; (A, 0), (B, 1));
impl_tuple_decode!(SelectedTupleDecodeState3; (A, 0), (B, 1), (C, 2));
impl_tuple_decode!(SelectedTupleDecodeState4; (A, 0), (B, 1), (C, 2), (D, 3));
impl_tuple_decode!(SelectedTupleDecodeState5; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4));
impl_tuple_decode!(SelectedTupleDecodeState6; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5));
impl_tuple_decode!(SelectedTupleDecodeState7; (A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5), (G, 6));

#[derive(Debug)]
enum OpenFrameKind {
    Compound {
        expected_children: usize,
    },
    BigInt {
        expected_limbs: usize,
    },
    Binary {
        bit_len: u64,
    },
    NativeRecord {
        expected_field_names: usize,
        expected_children: usize,
    },
}

#[derive(Debug)]
struct OpenFrame {
    node: SelectedNodeId,
    kind: OpenFrameKind,
    observed_children: usize,
    scalar_start: usize,
}

#[derive(Debug, Default)]
struct SelectedDocumentBuilder {
    nodes: Vec<SelectedNode>,
    frames: Vec<OpenFrame>,
    root: Option<SelectedNodeId>,
    limbs: Vec<u64>,
    bytes: Vec<u8>,
    native_field_names: Vec<Atom>,
}

/// Structural failure while consuming one bounded semantic event stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedDocumentRejection {
    /// More than one top-level value was emitted.
    MultipleRoots,
    /// A closing event did not match the current open scalar or container.
    Unbalanced,
    /// A container emitted a different number of direct children than declared.
    ChildArity,
    /// A binary chunk exceeded the declared significant-bit length.
    BinaryLength,
    /// Exact output storage could not be reserved.
    Storage,
}

impl SelectedDocumentBuilder {
    fn reserve_for_budget(&mut self, work_budget: usize) -> Result<(), SelectedDocumentRejection> {
        let byte_budget = work_budget
            .checked_mul(8)
            .ok_or(SelectedDocumentRejection::Storage)?;
        self.nodes
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.frames
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.limbs
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.bytes
            .try_reserve(byte_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)?;
        self.native_field_names
            .try_reserve(work_budget)
            .map_err(|_| SelectedDocumentRejection::Storage)
    }

    fn push_node(
        &mut self,
        kind: SelectedNodeKind,
    ) -> Result<SelectedNodeId, SelectedDocumentRejection> {
        let parent = self.frames.last().map(|frame| frame.node);
        let node = SelectedNodeId(self.nodes.len());
        self.nodes.push(SelectedNode {
            kind,
            parent,
            first_child: None,
            last_child: None,
            next_sibling: None,
        });
        if let Some(parent) = parent {
            let last = self.nodes[parent.0].last_child;
            if let Some(last) = last {
                self.nodes[last.0].next_sibling = Some(node);
            } else {
                self.nodes[parent.0].first_child = Some(node);
            }
            self.nodes[parent.0].last_child = Some(node);
            self.frames
                .last_mut()
                .expect("a parent node has one open frame")
                .observed_children += 1;
        } else if self.root.replace(node).is_some() {
            return Err(SelectedDocumentRejection::MultipleRoots);
        }
        Ok(node)
    }

    fn begin(
        &mut self,
        kind: SelectedNodeKind,
        frame: OpenFrameKind,
    ) -> Result<(), SelectedDocumentRejection> {
        let node = self.push_node(kind)?;
        let scalar_start = match frame {
            OpenFrameKind::BigInt { .. } => self.limbs.len(),
            OpenFrameKind::Binary { .. } => self.bytes.len(),
            OpenFrameKind::NativeRecord { .. } => self.native_field_names.len(),
            OpenFrameKind::Compound { .. } => 0,
        };
        self.frames.push(OpenFrame {
            node,
            kind: frame,
            observed_children: 0,
            scalar_start,
        });
        Ok(())
    }

    fn finish(mut self) -> Result<SelectedTermDocument, SelectedDocumentRejection> {
        if !self.frames.is_empty() {
            return Err(SelectedDocumentRejection::Unbalanced);
        }
        let root = self.root.ok_or(SelectedDocumentRejection::Unbalanced)?;
        if self.nodes.iter().any(|node| {
            node.parent
                .is_some_and(|parent| parent.0 >= self.nodes.len())
        }) {
            return Err(SelectedDocumentRejection::Unbalanced);
        }
        self.nodes.shrink_to_fit();
        self.limbs.shrink_to_fit();
        self.bytes.shrink_to_fit();
        self.native_field_names.shrink_to_fit();
        Ok(SelectedTermDocument::from_bounded_visit(
            dreamvm_bif_traits::NifLoadTermDocumentParts {
                nodes: self.nodes,
                root,
                limbs: self.limbs,
                bytes: self.bytes,
                native_field_names: self.native_field_names,
            },
        ))
    }
}

impl OwnedTermBoundedVisitor for SelectedDocumentBuilder {
    type Error = SelectedDocumentRejection;

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::Small(value) => {
                self.push_node(SelectedNodeKind::Small(value))?;
            }
            OwnedTermBoundedVisitEvent::Atom(atom) => {
                self.push_node(SelectedNodeKind::Atom(atom))?;
            }
            OwnedTermBoundedVisitEvent::Nil => {
                self.push_node(SelectedNodeKind::Nil)?;
            }
            OwnedTermBoundedVisitEvent::Float(value) => {
                self.push_node(SelectedNodeKind::Float(value.to_bits()))?;
            }
            OwnedTermBoundedVisitEvent::BeginBigInt { sign, limb_count } => {
                let start = self.limbs.len();
                self.begin(
                    SelectedNodeKind::BigInt {
                        sign: match sign {
                            dreamvm_term::FragmentBigIntSign::Positive => {
                                dreamvm_bif_traits::NifLoadBigIntSign::Positive
                            }
                            dreamvm_term::FragmentBigIntSign::Negative => {
                                dreamvm_bif_traits::NifLoadBigIntSign::Negative
                            }
                        },
                        limbs: dreamvm_bif_traits::NifLoadTermRange::new(start, start),
                    },
                    OpenFrameKind::BigInt {
                        expected_limbs: limb_count,
                    },
                )?;
            }
            OwnedTermBoundedVisitEvent::BigIntLimb(limb) => {
                let Some(frame) = self.frames.last() else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::BigInt { .. }) {
                    return Err(SelectedDocumentRejection::Unbalanced);
                }
                self.limbs.push(limb);
            }
            OwnedTermBoundedVisitEvent::EndBigInt => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(SelectedDocumentRejection::Unbalanced)?;
                let OpenFrameKind::BigInt { expected_limbs } = frame.kind else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                let end = self.limbs.len();
                if end.saturating_sub(frame.scalar_start) != expected_limbs {
                    return Err(SelectedDocumentRejection::ChildArity);
                }
                let SelectedNodeKind::BigInt { limbs, .. } = &mut self.nodes[frame.node.0].kind
                else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                *limbs = dreamvm_bif_traits::NifLoadTermRange::new(frame.scalar_start, end);
            }
            OwnedTermBoundedVisitEvent::Reference(value) => {
                self.push_node(SelectedNodeKind::Reference(value))?;
            }
            OwnedTermBoundedVisitEvent::Port(value) => {
                self.push_node(SelectedNodeKind::Port(value))?;
            }
            OwnedTermBoundedVisitEvent::Pid(value) => {
                self.push_node(SelectedNodeKind::Pid(value))?;
            }
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => {
                let start = self.bytes.len();
                self.begin(
                    SelectedNodeKind::Binary {
                        bytes: dreamvm_bif_traits::NifLoadTermRange::new(start, start),
                        bit_len,
                    },
                    OpenFrameKind::Binary { bit_len },
                )?;
            }
            OwnedTermBoundedVisitEvent::BinaryChunk { bits, width } => {
                let Some(frame) = self.frames.last() else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::Binary { .. }) || width == 0 || width > 64 {
                    return Err(SelectedDocumentRejection::Unbalanced);
                }
                let byte_count = usize::from(width).div_ceil(8);
                self.bytes
                    .extend_from_slice(&bits.to_be_bytes()[..byte_count]);
            }
            OwnedTermBoundedVisitEvent::EndBinary => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(SelectedDocumentRejection::Unbalanced)?;
                let OpenFrameKind::Binary { bit_len } = frame.kind else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                let byte_count = usize::try_from(bit_len.div_ceil(8))
                    .map_err(|_| SelectedDocumentRejection::BinaryLength)?;
                let end = self.bytes.len();
                if end.saturating_sub(frame.scalar_start) != byte_count {
                    return Err(SelectedDocumentRejection::BinaryLength);
                }
                let SelectedNodeKind::Binary { bytes, .. } = &mut self.nodes[frame.node.0].kind
                else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                *bytes = dreamvm_bif_traits::NifLoadTermRange::new(frame.scalar_start, end);
            }
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => self.begin(
                SelectedNodeKind::Tuple { arity },
                OpenFrameKind::Compound {
                    expected_children: arity,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginCons => self.begin(
                SelectedNodeKind::Cons,
                OpenFrameKind::Compound {
                    expected_children: 2,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => self.begin(
                SelectedNodeKind::Map { pair_count },
                OpenFrameKind::Compound {
                    expected_children: pair_count
                        .checked_mul(2)
                        .ok_or(SelectedDocumentRejection::ChildArity)?,
                },
            )?,
            OwnedTermBoundedVisitEvent::BeginFun(header) => {
                let expected_children = header.env_len;
                self.begin(
                    SelectedNodeKind::Fun(SelectedFunHeader {
                        kind: match header.kind {
                            dreamvm_term::FunKind::Local => {
                                dreamvm_bif_traits::NifLoadFunKind::Local
                            }
                            dreamvm_term::FunKind::External => {
                                dreamvm_bif_traits::NifLoadFunKind::External
                            }
                        },
                        module: header.module,
                        function: header.function,
                        arity: header.arity,
                        fun_label: header.fun_label,
                        index: header.index,
                        old_index: header.old_index,
                        old_uniq: header.old_uniq,
                        new_uniq: header.new_uniq,
                        creator: header.creator,
                        env_len: header.env_len,
                    }),
                    OpenFrameKind::Compound { expected_children },
                )?;
            }
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => {
                let start = self.native_field_names.len();
                self.begin(
                    SelectedNodeKind::NativeRecord {
                        module,
                        name,
                        is_exported,
                        field_names: dreamvm_bif_traits::NifLoadTermRange::new(start, start),
                    },
                    OpenFrameKind::NativeRecord {
                        expected_field_names: field_count,
                        expected_children: field_count,
                    },
                )?;
            }
            OwnedTermBoundedVisitEvent::NativeRecordField { atom, .. } => {
                let Some(frame) = self.frames.last() else {
                    return Err(SelectedDocumentRejection::Unbalanced);
                };
                if !matches!(frame.kind, OpenFrameKind::NativeRecord { .. }) {
                    return Err(SelectedDocumentRejection::Unbalanced);
                }
                self.native_field_names.push(atom);
            }
            OwnedTermBoundedVisitEvent::NativeRecordValue { .. } => {}
            OwnedTermBoundedVisitEvent::End => {
                let frame = self
                    .frames
                    .pop()
                    .ok_or(SelectedDocumentRejection::Unbalanced)?;
                let expected_children = match frame.kind {
                    OpenFrameKind::Compound { expected_children } => expected_children,
                    OpenFrameKind::NativeRecord {
                        expected_field_names,
                        expected_children,
                    } => {
                        let end = self.native_field_names.len();
                        if end.saturating_sub(frame.scalar_start) != expected_field_names {
                            return Err(SelectedDocumentRejection::ChildArity);
                        }
                        let SelectedNodeKind::NativeRecord { field_names, .. } =
                            &mut self.nodes[frame.node.0].kind
                        else {
                            return Err(SelectedDocumentRejection::Unbalanced);
                        };
                        *field_names =
                            dreamvm_bif_traits::NifLoadTermRange::new(frame.scalar_start, end);
                        expected_children
                    }
                    OpenFrameKind::BigInt { .. } | OpenFrameKind::Binary { .. } => {
                        return Err(SelectedDocumentRejection::Unbalanced);
                    }
                };
                if frame.observed_children != expected_children {
                    return Err(SelectedDocumentRejection::ChildArity);
                }
            }
        }
        Ok(())
    }
}

/// Why one bounded owned decode could not finish.
#[derive(Debug)]
pub enum OwnedDecodeRejection {
    /// The caller supplied no work budget.
    EmptyWorkBudget,
    /// The destination semantic document rejected the event stream.
    Document(SelectedDocumentRejection),
    /// Host-only traversal or semantic output storage was unavailable.
    Storage,
    /// The immutable source failed its sealed projection contract.
    Projection,
    /// A resource cannot be represented by the selected public codec yet.
    Resource,
    /// An internal-only term family reached the public native boundary.
    PrivateTerm,
    /// A magic reference could not preserve its recovery association.
    MagicReference,
    /// A completed or rejected session was resumed.
    Terminal,
    /// The typed decoder rejected the semantic document.
    Typed(ConvError),
}

/// Capacity requested by one resumable decode session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedDecodeCapacityRequest {
    /// The source cursor needs this total opaque traversal-stack capacity.
    CursorWork(usize),
    /// Destination semantic storage could not reserve for this work slice.
    DocumentWork(usize),
    /// Typed output storage requires this many additional slots.
    TypedOutput(usize),
}

/// Capacity requested by the canonical bounded document session.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermDocumentCapacityRequest as OwnedTermDocumentCapacityRequest;
/// Progress from the canonical bounded document session.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermDocumentProgress as OwnedTermDocumentProgress;
/// Canonical bounded document session shared with selected runtime settlement.
#[doc(hidden)]
pub use dreamvm_bif_traits::NifLoadTermDocumentSession as OwnedTermDocumentSession;

enum OwnedDecodePhase<T: Decode> {
    Visiting {
        cursor: OwnedTermVisitCursor,
        document: SelectedDocumentBuilder,
    },
    Decoding {
        source: OwnedTerm,
        document: SelectedTermDocument,
        state: T::State,
    },
}

/// Move-only bounded semantic decode session retaining one exact source.
#[must_use = "a decode session must resume, finish, or recover its source"]
pub struct OwnedDecodeSession<T: Decode> {
    phase: OwnedDecodePhase<T>,
}

impl<T: Decode> OwnedDecodeSession<T> {
    /// Retain `source` without reading it or allocating traversal storage.
    #[must_use]
    pub fn new(source: OwnedTerm) -> Self {
        Self {
            phase: OwnedDecodePhase::Visiting {
                cursor: OwnedTermVisitCursor::new(source),
                document: SelectedDocumentBuilder::default(),
            },
        }
    }

    /// Recover the exact source retained by this session.
    #[must_use]
    pub fn into_source(self) -> OwnedTerm {
        match self.phase {
            OwnedDecodePhase::Visiting { cursor, .. } => cursor.into_source(),
            OwnedDecodePhase::Decoding { source, .. } => source,
        }
    }

    /// Grow the opaque source cursor between source-read continuations.
    pub fn reserve_cursor_capacity(
        self,
        required: usize,
    ) -> Result<Self, OwnedDecodeCapacityFailure<T>> {
        match self.phase {
            OwnedDecodePhase::Visiting {
                mut cursor,
                document,
            } => match cursor.reserve_work_capacity(required) {
                Ok(()) => Ok(Self {
                    phase: OwnedDecodePhase::Visiting { cursor, document },
                }),
                Err(rejection) => Err(OwnedDecodeCapacityFailure {
                    session: Self {
                        phase: OwnedDecodePhase::Visiting { cursor, document },
                    },
                    rejection,
                }),
            },
            phase @ OwnedDecodePhase::Decoding { .. } => Err(OwnedDecodeCapacityFailure {
                session: Self { phase },
                rejection: OwnedTermVisitCursorCapacityRejection::Terminal,
            }),
        }
    }

    /// Advance source projection or typed decoding under a positive budget.
    pub fn resume(self, work_budget: usize) -> OwnedDecodeProgress<T> {
        if work_budget == 0 {
            return OwnedDecodeProgress::Failed {
                source: self.into_source(),
                rejection: OwnedDecodeRejection::EmptyWorkBudget,
                work_charged: 0,
            };
        }
        match self.phase {
            OwnedDecodePhase::Visiting {
                mut cursor,
                mut document,
            } => {
                if document.reserve_for_budget(work_budget).is_err() {
                    return OwnedDecodeProgress::NeedCapacity {
                        session: Self {
                            phase: OwnedDecodePhase::Visiting { cursor, document },
                        },
                        request: OwnedDecodeCapacityRequest::DocumentWork(work_budget),
                        work_charged: 0,
                    };
                }
                match cursor.resume(&mut document, work_budget) {
                    Ok(OwnedTermVisitCursorProgress::Pending { work_charged }) => {
                        OwnedDecodeProgress::Pending {
                            session: Self {
                                phase: OwnedDecodePhase::Visiting { cursor, document },
                            },
                            work_charged,
                        }
                    }
                    Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                        work_charged,
                        required,
                    }) => OwnedDecodeProgress::NeedCapacity {
                        session: Self {
                            phase: OwnedDecodePhase::Visiting { cursor, document },
                        },
                        request: OwnedDecodeCapacityRequest::CursorWork(required),
                        work_charged,
                    },
                    Ok(OwnedTermVisitCursorProgress::Ready { work_charged }) => {
                        let source = cursor.into_source();
                        let document = match document.finish() {
                            Ok(document) => document,
                            Err(rejection) => {
                                return OwnedDecodeProgress::Failed {
                                    source,
                                    rejection: OwnedDecodeRejection::Document(rejection),
                                    work_charged,
                                };
                            }
                        };
                        match T::begin_decode(&document, document.root()) {
                            Ok(state) => OwnedDecodeProgress::Pending {
                                session: Self {
                                    phase: OwnedDecodePhase::Decoding {
                                        source,
                                        document,
                                        state,
                                    },
                                },
                                work_charged,
                            },
                            Err(error) => OwnedDecodeProgress::Failed {
                                source,
                                rejection: OwnedDecodeRejection::Typed(error),
                                work_charged,
                            },
                        }
                    }
                    Err(failure) => {
                        let rejection = match failure.rejection {
                            OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                                OwnedDecodeRejection::EmptyWorkBudget
                            }
                            OwnedTermVisitCursorRejection::Visitor(rejection) => {
                                OwnedDecodeRejection::Document(rejection)
                            }
                            OwnedTermVisitCursorRejection::Storage => OwnedDecodeRejection::Storage,
                            OwnedTermVisitCursorRejection::Projection => {
                                OwnedDecodeRejection::Projection
                            }
                            OwnedTermVisitCursorRejection::Resource => {
                                OwnedDecodeRejection::Resource
                            }
                            OwnedTermVisitCursorRejection::PrivateTerm => {
                                OwnedDecodeRejection::PrivateTerm
                            }
                            OwnedTermVisitCursorRejection::MagicReferenceSave(_) => {
                                OwnedDecodeRejection::MagicReference
                            }
                            OwnedTermVisitCursorRejection::Terminal => {
                                OwnedDecodeRejection::Terminal
                            }
                        };
                        OwnedDecodeProgress::Failed {
                            source: cursor.into_source(),
                            rejection,
                            work_charged: failure.work_charged,
                        }
                    }
                }
            }
            OwnedDecodePhase::Decoding {
                source,
                document,
                mut state,
            } => match T::resume_decode(&mut state, &document, work_budget) {
                SelectedDecodeProgress::Pending { work_charged } => OwnedDecodeProgress::Pending {
                    session: Self {
                        phase: OwnedDecodePhase::Decoding {
                            source,
                            document,
                            state,
                        },
                    },
                    work_charged,
                },
                SelectedDecodeProgress::NeedCapacity {
                    work_charged,
                    additional,
                } => OwnedDecodeProgress::NeedCapacity {
                    session: Self {
                        phase: OwnedDecodePhase::Decoding {
                            source,
                            document,
                            state,
                        },
                    },
                    request: OwnedDecodeCapacityRequest::TypedOutput(additional),
                    work_charged,
                },
                SelectedDecodeProgress::Ready {
                    value,
                    work_charged,
                } => OwnedDecodeProgress::Ready {
                    source,
                    value,
                    work_charged,
                },
                SelectedDecodeProgress::Failed {
                    error,
                    work_charged,
                } => OwnedDecodeProgress::Failed {
                    source,
                    rejection: OwnedDecodeRejection::Typed(error),
                    work_charged,
                },
            },
        }
    }
}

/// Cursor-capacity rejection retaining the exact decode session.
pub struct OwnedDecodeCapacityFailure<T: Decode> {
    /// Exact source and semantic progress.
    pub session: OwnedDecodeSession<T>,
    /// Why cursor capacity could not grow.
    pub rejection: OwnedTermVisitCursorCapacityRejection,
}

/// One bounded source-projection outcome.
#[must_use = "pending decode work and exact source ownership must be settled"]
pub enum OwnedDecodeProgress<T: Decode> {
    /// More semantic source work remains.
    Pending {
        /// Exact retained session.
        session: OwnedDecodeSession<T>,
        /// Work charged in this slice.
        work_charged: usize,
    },
    /// The session requires source-free host capacity before retry.
    NeedCapacity {
        /// Exact retained session.
        session: OwnedDecodeSession<T>,
        /// Required capacity class.
        request: OwnedDecodeCapacityRequest,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// The semantic source projection is complete.
    Ready {
        /// Exact source retained for messaging role selection.
        source: OwnedTerm,
        /// Fully decoded typed value.
        value: T,
        /// Work charged in this slice.
        work_charged: usize,
    },
    /// Projection failed and returned the exact source.
    Failed {
        /// Exact original source.
        source: OwnedTerm,
        /// Typed failure.
        rejection: OwnedDecodeRejection,
        /// Work charged before failure.
        work_charged: usize,
    },
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_term::{
        AtomIndex, SchedulerTermLease, TermBuildRootMap, TermDomainOwner, VmIdentityDomain,
        VmIdentityRuntimeOwner, atom_registry,
    };

    use super::*;

    #[cfg(feature = "derive")]
    #[derive(Encode)]
    #[term(tuple)]
    struct SelectedEnvelope {
        sequence: u64,
        payload: OwnedTerm,
    }

    struct SelectedCanonicalMap;

    impl Encode for SelectedCanonicalMap {
        fn encode_selected<'build>(
            &self,
            context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            let first_key = context.atom(Atom::known("zeta"))?;
            let first_value = context.signed(1)?;
            let second_key = context.atom(Atom::known("alpha"))?;
            let second_value = context.signed(2)?;
            context.canonical_map(
                &[(first_key, first_value), (second_key, second_value)],
                CanonicalMapBuildBudget::new(2, 8, usize::MAX, usize::MAX),
            )
        }
    }

    struct ImpossibleRoles;

    impl Encode for ImpossibleRoles {
        fn selected_owned_role_count(&self) -> usize {
            usize::MAX
        }

        fn encode_selected<'build>(
            &self,
            _context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            unreachable!("impossible exact role storage rejects before plan construction")
        }
    }

    struct RejectedSource(Arc<AtomicUsize>);

    impl Encode for RejectedSource {
        fn selected_owned_role_count(&self) -> usize {
            usize::MAX
        }

        fn encode_selected<'build>(
            &self,
            _context: &mut SelectedEncodeContext<'build, '_>,
        ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
            unreachable!("impossible role storage rejects before encoding")
        }
    }

    impl Drop for RejectedSource {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn off_thread_source_is_send_and_returns_exact_rejected_value() {
        fn assert_send<T: Send>() {}
        assert_send::<SelectedEncodeSource>();

        let drops = Arc::new(AtomicUsize::new(0));
        let failure = SelectedEncodeSource::from_owned(RejectedSource(Arc::clone(&drops)))
            .seal()
            .expect_err("impossible role storage rejects the typed source");
        let (source, formed_roles) = failure.into_parts();
        assert!(source.is::<RejectedSource>());
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(formed_roles);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(source);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "derive")]
    #[derive(Decode)]
    #[term(tuple)]
    #[allow(dead_code)]
    struct SelectedDecodeEnvelope {
        sequence: u64,
        enabled: bool,
    }

    #[cfg(feature = "derive")]
    #[derive(Decode)]
    #[allow(dead_code)]
    struct SelectedMapEnvelope {
        sequence: u64,
        enabled: bool,
        optional: Option<u32>,
    }

    #[cfg(feature = "derive")]
    #[derive(Debug, PartialEq, Eq, Decode)]
    enum SelectedProtocol {
        Stop,
        Ping(u64),
        #[term(tuple)]
        Status {
            sequence: u64,
            enabled: bool,
        },
    }

    #[cfg(feature = "derive")]
    fn assert_selected_decode<T: Decode>() {}

    struct OwnedFixture {
        _runtime: VmIdentityRuntimeOwner,
        _owner: TermDomainOwner,
        _lease: SchedulerTermLease,
    }

    fn materialize(plan: PreparedTermBuildPlan) -> (OwnedTerm, OwnedFixture) {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let commit = heap
            .with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        &lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                        |atom| Ok::<AtomIndex, Infallible>(atom_registry::intern_atom(&atom)),
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .build()
            })
            .unwrap();
        let mut output = heap.with_term_scope(|scope| scope.nil());
        commit.into_parts().0.publish_into(&mut output);
        let owned = heap
            .with_term_scope(|mut scope| scope.detach_owned_term(&lease, output))
            .unwrap();
        drop(heap);
        (
            owned,
            OwnedFixture {
                _runtime: runtime,
                _owner: owner,
                _lease: lease,
            },
        )
    }

    fn drive<T: Decode>(mut session: OwnedDecodeSession<T>) -> (OwnedTerm, T) {
        loop {
            match session.resume(2) {
                OwnedDecodeProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::Ready { source, value, .. } => return (source, value),
                OwnedDecodeProgress::Failed { rejection, .. } => {
                    panic!("selected decode rejected: {rejection:?}")
                }
            }
        }
    }

    #[test]
    fn bounded_scalar_decode_preserves_the_exact_source() {
        let source = OwnedTerm::portable_small(42).expect("portable small");
        let (source, value) = drive::<i64>(OwnedDecodeSession::new(source));
        assert_eq!(value, 42);
        let (_source, second) = drive::<i64>(OwnedDecodeSession::new(source));
        assert_eq!(second, 42);
    }

    #[test]
    fn bounded_document_session_seals_the_canonical_callback_carrier() {
        let source = OwnedTerm::portable_small(42).expect("portable small");
        let mut session = OwnedTermDocumentSession::new(source);
        let (source, document) = loop {
            match session.resume(1) {
                OwnedTermDocumentProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedTermDocumentProgress::NeedCapacity {
                    session: pending,
                    request: OwnedTermDocumentCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                OwnedTermDocumentProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedTermDocumentProgress::Ready {
                    source, document, ..
                } => break (source, document),
                OwnedTermDocumentProgress::Failed { rejection, .. } => {
                    panic!("callback document rejected: {rejection:?}")
                }
            }
        };
        assert!(matches!(
            document.kind(document.root()),
            Some(SelectedNodeKind::Small(42))
        ));
        let (_source, value) = drive::<i64>(OwnedDecodeSession::new(source));
        assert_eq!(value, 42);
    }

    #[cfg(feature = "derive")]
    #[test]
    fn selected_derive_decodes_protocol_shapes() {
        assert_selected_decode::<SelectedDecodeEnvelope>();
        assert_selected_decode::<SelectedMapEnvelope>();
        assert_selected_decode::<SelectedProtocol>();
        let source = OwnedTerm::portable_atom(Atom::known("stop"));
        let (_source, value) = drive::<SelectedProtocol>(OwnedDecodeSession::new(source));
        assert_eq!(value, SelectedProtocol::Stop);
    }

    #[test]
    fn malformed_decode_and_capacity_refusal_return_the_exact_source() {
        let source = OwnedTerm::portable_atom(Atom::known("not_an_integer"));
        let mut session = OwnedDecodeSession::<i64>::new(source);
        let source = loop {
            match session.resume(1) {
                OwnedDecodeProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => {
                    session = pending
                        .reserve_cursor_capacity(required)
                        .unwrap_or_else(|failure| failure.session);
                }
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::Failed { source, .. } => break source,
                OwnedDecodeProgress::Ready { .. } => {
                    panic!("atom-to-integer decode must fail")
                }
            }
        };
        let (_source, atom) = drive::<Atom>(OwnedDecodeSession::new(source));
        assert_eq!(atom.as_str(), "not_an_integer");

        let source = OwnedTerm::portable_atom(Atom::known("capacity_source"));
        let failure =
            match OwnedDecodeSession::<Atom>::new(source).reserve_cursor_capacity(usize::MAX) {
                Ok(_) => panic!("impossible cursor capacity must be rejected"),
                Err(failure) => failure,
            };
        let (_source, atom) = drive::<Atom>(failure.session);
        assert_eq!(atom.as_str(), "capacity_source");
    }

    #[test]
    fn deep_selected_lists_decode_in_bounded_slices() {
        const LENGTH: i64 = 2_048;
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let mut list = builder.nil()?;
            for value in (0..LENGTH).rev() {
                let head = builder.small(value)?;
                list = builder.cons(head, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        let (source, _fixture) = materialize(plan);
        let (_source, values) = drive::<Vec<i64>>(OwnedDecodeSession::new(source));
        assert_eq!(values.len(), LENGTH as usize);
        assert_eq!(values.first(), Some(&0));
        assert_eq!(values.last(), Some(&(LENGTH - 1)));
    }

    #[cfg(feature = "derive")]
    #[test]
    fn selected_encode_recipe_keeps_owned_roles_outside_the_plan() {
        let payload = OwnedTerm::portable_atom(Atom::known("payload"));
        let recipe = SelectedEncodeRecipe::try_from_owned(SelectedEnvelope {
            sequence: 7,
            payload,
        })
        .unwrap_or_else(|_| panic!("selected recipe"));
        let (roles, _plan) = recipe.into_parts();
        assert_eq!(roles.len(), 1);
        let (_role, decoded) = drive::<Atom>(OwnedDecodeSession::new(
            roles.into_iter().next().expect("payload role"),
        ));
        assert_eq!(decoded.as_str(), "payload");
    }

    #[test]
    fn composite_role_arity_saturates_before_exact_storage_admission() {
        let value = (ImpossibleRoles, ImpossibleRoles);
        assert_eq!(value.selected_owned_role_count(), usize::MAX);
        let failure = match SelectedEncodeRecipe::try_from_owned(value) {
            Ok(_) => panic!("impossible exact role storage must reject"),
            Err(failure) => failure,
        };
        assert!(matches!(
            failure.rejection,
            SelectedEncodeRejection::Storage
        ));
        assert!(failure.owned_roles.is_empty());
        let (_left, _right) = failure.source;
    }

    #[test]
    fn selected_encode_context_delegates_bounded_canonical_maps() {
        let recipe =
            SelectedEncodeRecipe::try_from_owned(SelectedCanonicalMap).unwrap_or_else(|failure| {
                panic!("selected canonical map recipe: {:?}", failure.rejection)
            });
        let (roles, _plan) = recipe.into_parts();
        assert!(roles.is_empty());
    }
}
