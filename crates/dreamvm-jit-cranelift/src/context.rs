//! Private immutable binding context for generated JIT code.
//!
//! The concrete layouts deliberately start with the shared native ABI header.
//! Generated code reaches reload-sensitive runtime state through these layouts
//! instead of embedding process-owned allocation addresses in executable code.

// Arc/Weak provides retained publication ownership and cycle auditing. These
// bindings remain scheduler-hook-affine even though whole CompiledFunction
// moves have an explicit unsafe-jit contract.
#![allow(clippy::arc_with_non_send_sync)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{BsMatchCommand, DreamModule, ModuleValue};
#[cfg(test)]
use dreamvm_native_code::AbiVersion;
use dreamvm_native_code::{
    AbiHeader, AbiKind, AbiLayout, AbiRequirement, HELPER_CATALOG_VERSION, NativeExecutionProduct,
    NativeTarget, RuntimeHelperBinding, validate_runtime_helper_table,
};
use dreamvm_term::Term;

use crate::artifact_material::{ArtifactMaterialEncodingError, SerializedArtifactMaterial};
#[cfg(feature = "test-observability")]
use crate::code_observation::{BindingGroupObservation, BindingShape, record_binding_group};
use crate::dispatch::DispatchSlot;

/// Runtime services shared by one compiled code binding.
#[repr(C)]
pub(crate) struct JitRuntimeCtx {
    pub(crate) header: AbiHeader,
    /// Address of the owning VM's atomic code-load epoch.
    pub(crate) epoch_addr: usize,
    /// Version and dense bindings for generated runtime-helper calls.
    pub(crate) helper_version: dreamvm_native_code::AbiVersion,
    pub(crate) helper_entries_len: u32,
    pub(crate) helper_entries: *const RuntimeHelperBinding,
}

/// Immutable context for one generated function's runtime bindings.
#[repr(C)]
pub(crate) struct JitCodeCtx {
    pub(crate) header: AbiHeader,
    pub(crate) runtime: *const JitRuntimeCtx,
    /// Dense array of `DispatchSlot` addresses in first-IR-encounter order.
    pub(crate) slots: *const usize,
    pub(crate) slots_len: usize,
    /// Dense materialization-address table in first emission encounter order.
    pub(crate) materials: *const usize,
    pub(crate) materials_len: usize,
    /// Contexts for backend-local direct callees, in the lowering plan's
    /// deterministic order. The text relocation supplies the entry address;
    /// this parallel table supplies the exact context for that body.
    pub(crate) local_contexts: *const usize,
    pub(crate) local_contexts_len: usize,
}

pub(crate) const CODE_CTX_RUNTIME_OFFSET: i32 = std::mem::offset_of!(JitCodeCtx, runtime) as i32;
pub(crate) const CODE_CTX_SLOTS_OFFSET: i32 = std::mem::offset_of!(JitCodeCtx, slots) as i32;
pub(crate) const CODE_CTX_MATERIALS_OFFSET: i32 =
    std::mem::offset_of!(JitCodeCtx, materials) as i32;
pub(crate) const CODE_CTX_LOCAL_CONTEXTS_OFFSET: i32 =
    std::mem::offset_of!(JitCodeCtx, local_contexts) as i32;
pub(crate) const RUNTIME_CTX_EPOCH_OFFSET: i32 =
    std::mem::offset_of!(JitRuntimeCtx, epoch_addr) as i32;
pub(crate) const RUNTIME_CTX_HELPERS_OFFSET: i32 =
    std::mem::offset_of!(JitRuntimeCtx, helper_entries) as i32;

/// Owns every allocation reached through [`JitCodeCtx`].
///
/// The boxes make the raw links stable when this owner moves with a
/// `CompiledFunction`. The `Arc`s are the sole retention pins held by that
/// compiled function; the emission plan's temporary clones drop after compile.
#[derive(Clone, Copy)]
pub(crate) struct MaterialRef {
    ordinal: usize,
}

impl MaterialRef {
    pub(crate) fn ordinal(self) -> usize {
        self.ordinal
    }
}

pub(crate) const MATERIAL_LITERAL_FLAG: u64 = 1 << 63;

#[derive(Clone, Copy)]
pub(crate) enum MaterialOperand {
    Immediate(u64),
    Literal(MaterialRef),
}

impl MaterialOperand {
    pub(crate) fn immediate(value: u64) -> Self {
        Self::Immediate(value)
    }

    pub(crate) fn literal(material: MaterialRef) -> Self {
        Self::Literal(material)
    }
}

#[derive(Clone, Copy)]
enum MaterialEntry {
    Literal(usize),
    ModuleLiteral(usize),
    Cases(usize),
    ModuleCases(usize),
    Encoding(usize),
    BsCommands(usize),
}

/// Why portable module material could not bind before native publication.
#[derive(Debug, thiserror::Error)]
pub enum MaterialBindingError {
    /// A coordinate does not belong to the exact activated module generation.
    #[error("foreign portable module coordinate reached native material binding")]
    ForeignCoordinate,
    /// The selected execution-word build cannot project a legacy native `Term`.
    #[error("resident lexical authority is unavailable to the legacy native ABI")]
    ResidentAuthorityUnavailable,
    /// Prepublication storage reservation failed.
    #[error("native material binding storage reservation failed")]
    Storage,
}

/// Typed owner assembled while lowering one exact native body.
///
/// The address projection is runtime-only. It is rebuilt from typed values and
/// is never an object/artifact serialization format.
#[derive(Default)]
#[allow(clippy::vec_box)]
pub(crate) struct MaterializationStore {
    literals: Vec<Box<Term>>,
    module_literals: Vec<Box<ModuleValue>>,
    cases: Vec<Box<Vec<(Term, u32)>>>,
    module_cases: Vec<Box<Vec<(ModuleValue, u32)>>>,
    encodings: Vec<Box<Vec<MaterialOperand>>>,
    projected_encodings: Vec<Box<Vec<u64>>>,
    bs_commands: Vec<Box<Vec<BsMatchCommand>>>,
    entries: Vec<MaterialEntry>,
    addresses: Vec<usize>,
}

impl MaterializationStore {
    pub(crate) fn serialize_artifact_materials(
        &self,
        module: &DreamModule,
    ) -> Result<Vec<SerializedArtifactMaterial>, (usize, ArtifactMaterialEncodingError)> {
        self.entries
            .iter()
            .enumerate()
            .map(|(ordinal, entry)| {
                let result = match *entry {
                    MaterialEntry::Literal(index) => {
                        SerializedArtifactMaterial::literal_etf(&self.literals[index])
                    }
                    MaterialEntry::ModuleLiteral(index) => {
                        SerializedArtifactMaterial::module_value_coordinate(
                            module,
                            *self.module_literals[index],
                        )
                    }
                    MaterialEntry::Cases(index) => {
                        SerializedArtifactMaterial::select_cases(&self.cases[index])
                    }
                    MaterialEntry::ModuleCases(index) => {
                        SerializedArtifactMaterial::module_select_cases(
                            module,
                            &self.module_cases[index],
                        )
                    }
                    MaterialEntry::Encoding(index) => {
                        let encoding = &self.encodings[index];
                        for operand in encoding.iter() {
                            if let MaterialOperand::Literal(material) = operand
                                && !matches!(
                                    self.entries.get(material.ordinal()),
                                    Some(
                                        MaterialEntry::Literal(_) | MaterialEntry::ModuleLiteral(_)
                                    )
                                )
                            {
                                return Err((
                                    ordinal,
                                    ArtifactMaterialEncodingError::InvalidLiteralReference {
                                        ordinal: material.ordinal(),
                                    },
                                ));
                            }
                        }
                        SerializedArtifactMaterial::operand_encoding(encoding)
                    }
                    MaterialEntry::BsCommands(index) => {
                        SerializedArtifactMaterial::bit_syntax_commands(&self.bs_commands[index])
                    }
                };
                result.map_err(|error| (ordinal, error))
            })
            .collect()
    }

    pub(crate) fn pin_literal(&mut self, value: Term) -> MaterialRef {
        let value = Box::new(value);
        let index = self.literals.len();
        self.literals.push(value);
        self.push_entry(MaterialEntry::Literal(index))
    }

    pub(crate) fn pin_module_value(&mut self, value: ModuleValue) -> MaterialRef {
        let value = Box::new(value);
        let index = self.module_literals.len();
        self.module_literals.push(value);
        self.push_entry(MaterialEntry::ModuleLiteral(index))
    }

    pub(crate) fn pin_cases(&mut self, value: Vec<(Term, u32)>) -> MaterialRef {
        let value = Box::new(value);
        let index = self.cases.len();
        self.cases.push(value);
        self.push_entry(MaterialEntry::Cases(index))
    }

    pub(crate) fn pin_module_cases(&mut self, value: Vec<(ModuleValue, u32)>) -> MaterialRef {
        let value = Box::new(value);
        let index = self.module_cases.len();
        self.module_cases.push(value);
        self.push_entry(MaterialEntry::ModuleCases(index))
    }

    /// Resolve every portable coordinate through one exact activated owner.
    ///
    /// All fallible work finishes before the store changes, so a caller may
    /// retain the original coordinate plan for interpreter fallback or retry.
    pub(crate) fn bind_module_values(
        &mut self,
        owner: &ActivatedExecutionModule,
    ) -> Result<(), MaterialBindingError> {
        if self.module_literals.is_empty() && self.module_cases.is_empty() {
            return Ok(());
        }

        #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
        {
            let _ = owner;
            return Err(MaterialBindingError::ResidentAuthorityUnavailable);
        }

        #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
        {
            let mut literals = Vec::new();
            literals
                .try_reserve_exact(self.module_literals.len())
                .map_err(|_| MaterialBindingError::Storage)?;
            for (entry_ordinal, entry) in self.entries.iter().enumerate() {
                if let MaterialEntry::ModuleLiteral(index) = *entry {
                    let value = owner
                        .with_default_operand(&self.module_literals[index], Clone::clone)
                        .ok_or(MaterialBindingError::ForeignCoordinate)?;
                    literals.push((entry_ordinal, value));
                }
            }

            let mut cases = Vec::new();
            cases
                .try_reserve_exact(self.module_cases.len())
                .map_err(|_| MaterialBindingError::Storage)?;
            for (entry_ordinal, entry) in self.entries.iter().enumerate() {
                if let MaterialEntry::ModuleCases(index) = *entry {
                    let source = &self.module_cases[index];
                    let mut resolved = Vec::new();
                    resolved
                        .try_reserve_exact(source.len())
                        .map_err(|_| MaterialBindingError::Storage)?;
                    for (value, label) in source.iter().copied() {
                        let value = owner
                            .with_default_operand(&value, Clone::clone)
                            .ok_or(MaterialBindingError::ForeignCoordinate)?;
                        resolved.push((value, label));
                    }
                    cases.push((entry_ordinal, resolved));
                }
            }

            self.literals
                .try_reserve_exact(literals.len())
                .map_err(|_| MaterialBindingError::Storage)?;
            self.cases
                .try_reserve_exact(cases.len())
                .map_err(|_| MaterialBindingError::Storage)?;
            for (entry_ordinal, value) in literals {
                let index = self.literals.len();
                self.literals.push(Box::new(value));
                self.entries[entry_ordinal] = MaterialEntry::Literal(index);
            }
            for (entry_ordinal, value) in cases {
                let index = self.cases.len();
                self.cases.push(Box::new(value));
                self.entries[entry_ordinal] = MaterialEntry::Cases(index);
            }
            self.module_literals.clear();
            self.module_cases.clear();
            Ok(())
        }
    }

    pub(crate) fn pin_encodings(&mut self, value: Vec<MaterialOperand>) -> MaterialRef {
        let value = Box::new(value);
        let index = self.encodings.len();
        self.encodings.push(value);
        self.push_entry(MaterialEntry::Encoding(index))
    }

    pub(crate) fn pin_bs_commands(&mut self, value: Vec<BsMatchCommand>) -> (MaterialRef, usize) {
        let len = value.len();
        let value = Box::new(value);
        let index = self.bs_commands.len();
        self.bs_commands.push(value);
        (self.push_entry(MaterialEntry::BsCommands(index)), len)
    }

    fn push_entry(&mut self, entry: MaterialEntry) -> MaterialRef {
        let ordinal = self.entries.len();
        self.entries.push(entry);
        MaterialRef { ordinal }
    }

    fn finalize(mut self) -> Self {
        assert!(
            self.addresses.is_empty() && self.projected_encodings.is_empty(),
            "material store can only be finalized once"
        );
        self.projected_encodings = self
            .encodings
            .iter()
            .map(|encoding| {
                Box::new(
                    encoding
                        .iter()
                        .map(|operand| self.project_operand(*operand))
                        .collect::<Vec<u64>>(),
                )
            })
            .collect();
        self.addresses = self
            .entries
            .iter()
            .map(|entry| match *entry {
                MaterialEntry::Literal(index) => {
                    std::ptr::from_ref(self.literals[index].as_ref()) as usize
                }
                MaterialEntry::ModuleLiteral(_) | MaterialEntry::ModuleCases(_) => {
                    panic!("portable module material must bind before publication")
                }
                MaterialEntry::Cases(index) => self.cases[index].as_ptr() as usize,
                MaterialEntry::Encoding(index) => self.projected_encodings[index].as_ptr() as usize,
                MaterialEntry::BsCommands(index) => self.bs_commands[index].as_ptr() as usize,
            })
            .collect();
        self
    }

    fn project_operand(&self, operand: MaterialOperand) -> u64 {
        match operand {
            MaterialOperand::Immediate(value) => value,
            MaterialOperand::Literal(material) => {
                let MaterialEntry::Literal(index) = self.entries[material.ordinal] else {
                    panic!("literal operand must name a literal material entry");
                };
                let address = std::ptr::from_ref(self.literals[index].as_ref()) as u64;
                assert_eq!(
                    address & MATERIAL_LITERAL_FLAG,
                    0,
                    "material allocation address must leave the literal flag clear"
                );
                address | MATERIAL_LITERAL_FLAG
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn allocation_addresses_for_test(&self) -> Vec<usize> {
        let mut addresses = Vec::new();
        addresses.extend(
            self.literals
                .iter()
                .map(|value| std::ptr::from_ref(value.as_ref()) as usize),
        );
        addresses.extend(self.cases.iter().map(|value| value.as_ptr() as usize));
        addresses.extend(self.encodings.iter().map(|value| value.as_ptr() as usize));
        addresses.extend(
            self.projected_encodings
                .iter()
                .map(|value| value.as_ptr() as usize),
        );
        addresses.extend(self.bs_commands.iter().map(|value| value.as_ptr() as usize));
        addresses
    }
}

pub(crate) enum LocalContextBinding {
    Group(usize),
    External(Arc<CodeBinding>),
}

pub(crate) struct CodeBindingSpec {
    pub(crate) epoch_owner: Option<Arc<dreamvm_interp::CodeLoadEpoch>>,
    pub(crate) slot_owners: Vec<Arc<DispatchSlot>>,
    pub(crate) materials: MaterializationStore,
    pub(crate) local_contexts: Vec<LocalContextBinding>,
}

impl CodeBindingSpec {
    pub(crate) fn inert() -> Self {
        Self {
            epoch_owner: None,
            slot_owners: Vec::new(),
            materials: MaterializationStore::default(),
            local_contexts: Vec::new(),
        }
    }
}

struct CodeBindingGroup {
    codes: Box<[Box<JitCodeCtx>]>,
    _runtimes: Box<[Box<JitRuntimeCtx>]>,
    _slot_addrs: Box<[Box<[usize]>]>,
    _material_stores: Box<[MaterializationStore]>,
    _local_context_addrs: Box<[Box<[usize]>]>,
    _epoch_owners: Box<[Option<Arc<dreamvm_interp::CodeLoadEpoch>>]>,
    _slot_owners: Box<[Box<[Arc<DispatchSlot>]>]>,
    _external_bindings: Box<[Arc<CodeBinding>]>,
    #[cfg(feature = "test-observability")]
    _observation: Option<BindingGroupObservation>,
}

pub(crate) struct CodeBinding {
    group: Arc<CodeBindingGroup>,
    index: usize,
}

/// Retained publication owner for one immutable native target and every
/// allocation reachable through its code context.
pub(crate) struct PublishedNativeTarget {
    pub(crate) target: NativeTarget,
    _binding: Arc<CodeBinding>,
}

impl std::fmt::Debug for PublishedNativeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishedNativeTarget")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl PublishedNativeTarget {
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    pub(crate) fn new(target: NativeTarget, binding: Arc<CodeBinding>) -> Self {
        Self {
            target,
            _binding: binding,
        }
    }

    #[cfg(test)]
    pub(crate) fn local_contexts_for_test(&self) -> &[usize] {
        self._binding.local_contexts_for_test()
    }
}

impl CodeBinding {
    pub(crate) fn inert() -> Self {
        Arc::try_unwrap(Self::batch(vec![CodeBindingSpec::inert()]).pop().unwrap())
            .unwrap_or_else(|_| unreachable!("new binding has one owner"))
    }

    #[allow(dead_code)]
    pub(crate) fn new(
        epoch_owner: Option<Arc<dreamvm_interp::CodeLoadEpoch>>,
        slot_owners: Vec<Arc<DispatchSlot>>,
    ) -> Self {
        let spec = CodeBindingSpec {
            epoch_owner,
            slot_owners,
            materials: MaterializationStore::default(),
            local_contexts: Vec::new(),
        };
        Arc::try_unwrap(Self::batch(vec![spec]).pop().unwrap())
            .unwrap_or_else(|_| unreachable!("new binding has one owner"))
    }

    pub(crate) fn batch(specs: Vec<CodeBindingSpec>) -> Vec<Arc<Self>> {
        assert!(!specs.is_empty(), "a binding group needs at least one body");

        #[cfg(feature = "test-observability")]
        let observation_shape = BindingShape {
            contexts: specs.len() as u64,
            material_entries: specs
                .iter()
                .map(|spec| spec.materials.entries.len() as u64)
                .sum(),
            dispatch_slots: specs.iter().map(|spec| spec.slot_owners.len() as u64).sum(),
            local_context_edges: specs
                .iter()
                .map(|spec| spec.local_contexts.len() as u64)
                .sum(),
            epoch_owners: specs
                .iter()
                .filter(|spec| spec.epoch_owner.is_some())
                .count() as u64,
            external_owner_edges: specs
                .iter()
                .flat_map(|spec| &spec.local_contexts)
                .filter(|binding| matches!(binding, LocalContextBinding::External(_)))
                .count() as u64,
        };

        let helper_entries = crate::shims::runtime_helper_bindings();
        validate_runtime_helper_table(HELPER_CATALOG_VERSION, helper_entries)
            .expect("the built-in JIT helper table must match its native ABI catalog");
        let helper_entries_len = u32::try_from(helper_entries.len())
            .expect("the JIT helper table length must fit its stable runtime context field");

        let mut runtimes = Vec::with_capacity(specs.len());
        let mut slot_addrs = Vec::with_capacity(specs.len());
        let mut materials = Vec::with_capacity(specs.len());
        let mut epoch_owners = Vec::with_capacity(specs.len());
        let mut slot_owners = Vec::with_capacity(specs.len());
        let mut local_specs = Vec::with_capacity(specs.len());
        for spec in specs {
            let runtime = Box::new(JitRuntimeCtx {
                header: AbiHeader::new(
                    AbiKind::RUNTIME_CTX,
                    NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                    AbiLayout::of::<JitRuntimeCtx>(),
                ),
                epoch_addr: spec
                    .epoch_owner
                    .as_ref()
                    .map_or(0, |epoch| epoch.atomic_addr()),
                helper_version: HELPER_CATALOG_VERSION,
                helper_entries_len,
                helper_entries: helper_entries.as_ptr(),
            });
            runtimes.push(runtime);
            slot_addrs.push(
                spec.slot_owners
                    .iter()
                    .map(|slot| slot.addr())
                    .collect::<Box<[usize]>>(),
            );
            materials.push(spec.materials.finalize());
            epoch_owners.push(spec.epoch_owner);
            slot_owners.push(spec.slot_owners.into_boxed_slice());
            local_specs.push(spec.local_contexts);
        }

        let mut codes: Vec<Box<JitCodeCtx>> = (0..runtimes.len())
            .map(|index| {
                Box::new(JitCodeCtx {
                    header: AbiHeader::new(
                        AbiKind::CODE_CTX,
                        NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                        AbiLayout::of::<JitCodeCtx>(),
                    ),
                    runtime: std::ptr::from_ref(runtimes[index].as_ref()),
                    slots: slot_addrs[index].as_ptr(),
                    slots_len: slot_addrs[index].len(),
                    materials: materials[index].addresses.as_ptr(),
                    materials_len: materials[index].addresses.len(),
                    local_contexts: std::ptr::null(),
                    local_contexts_len: 0,
                })
            })
            .collect();
        let code_addrs: Vec<usize> = codes
            .iter()
            .map(|code| std::ptr::from_ref(code.as_ref()) as usize)
            .collect();
        let mut external_bindings = Vec::new();
        let local_context_addrs: Vec<Box<[usize]>> = local_specs
            .into_iter()
            .map(|bindings| {
                bindings
                    .into_iter()
                    .map(|binding| match binding {
                        LocalContextBinding::Group(index) => *code_addrs
                            .get(index)
                            .expect("local group context index must exist"),
                        LocalContextBinding::External(binding) => {
                            let address = binding.code_ctx() as usize;
                            external_bindings.push(binding);
                            address
                        }
                    })
                    .collect()
            })
            .collect();
        for (code, locals) in codes.iter_mut().zip(local_context_addrs.iter()) {
            code.local_contexts = locals.as_ptr();
            code.local_contexts_len = locals.len();
            code.header
                .check(AbiRequirement {
                    kind: AbiKind::CODE_CTX,
                    minimum_version: NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                    minimum_layout: AbiLayout::of::<JitCodeCtx>(),
                })
                .expect("private JIT code context must satisfy the native entry ABI");
        }
        for runtime in &runtimes {
            runtime
                .header
                .check(AbiRequirement {
                    kind: AbiKind::RUNTIME_CTX,
                    minimum_version: NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                    minimum_layout: AbiLayout::of::<JitRuntimeCtx>(),
                })
                .expect("private JIT runtime context must satisfy its native ABI");
        }

        let group = Arc::new(CodeBindingGroup {
            codes: codes.into_boxed_slice(),
            _runtimes: runtimes.into_boxed_slice(),
            _slot_addrs: slot_addrs.into_boxed_slice(),
            _material_stores: materials.into_boxed_slice(),
            _local_context_addrs: local_context_addrs.into_boxed_slice(),
            _epoch_owners: epoch_owners.into_boxed_slice(),
            _slot_owners: slot_owners.into_boxed_slice(),
            _external_bindings: external_bindings.into_boxed_slice(),
            #[cfg(feature = "test-observability")]
            _observation: record_binding_group(observation_shape),
        });
        (0..group.codes.len())
            .map(|index| {
                Arc::new(Self {
                    group: Arc::clone(&group),
                    index,
                })
            })
            .collect()
    }

    pub(crate) fn code_ctx(&self) -> *const JitCodeCtx {
        std::ptr::from_ref(self.group.codes[self.index].as_ref())
    }

    #[cfg(test)]
    pub(crate) fn material_count_for_test(&self) -> usize {
        self.group.codes[self.index].materials_len
    }

    #[cfg(test)]
    pub(crate) fn local_contexts_for_test(&self) -> &[usize] {
        &self.group._local_context_addrs[self.index]
    }
}

// The public raw-code execution helper predates binding contexts. Keep its
// signature stable by resolving the owner-live context registered for an entry
// and requiring the same exact activation used for binding. Ordinary hook
// execution does not use this map: it carries `{code_ptr, code_ctx}` directly
// from the cache.
//
// A finalized entry address is unique for its entire live lifetime. Within one
// `JITModule`, distinct `FuncId`s (including SCC/fused siblings and identical
// bodies) occupy disjoint executable ranges. Recompilation and cache replacement
// declare fresh `FuncId`s; retirement retains the old owner. Across live
// `JITModule`s, executable mappings cannot overlap in one process address space.
// `CompiledFunction` is not `Clone`, so an entry has one binding owner. Enforce
// that backend/lifetime invariant here rather than letting a collision overwrite
// an owner whose `Drop` would later unregister the survivor.
#[derive(Clone, Copy)]
struct RegisteredBinding {
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    code_ctx: usize,
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    native_target: usize,
    #[cfg_attr(not(feature = "unsafe-jit"), allow(dead_code))]
    activation_owner: usize,
}

fn binding_registry() -> &'static Mutex<HashMap<usize, RegisteredBinding>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, RegisteredBinding>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn register_binding(
    code_ptr: *const u8,
    binding: &CodeBinding,
    native_target: &Arc<PublishedNativeTarget>,
    activation_owner: *const ActivatedExecutionModule,
) {
    let mut registry = binding_registry()
        .lock()
        .expect("JIT binding registry poisoned");
    if registry.contains_key(&(code_ptr as usize)) {
        drop(registry);
        panic!("live finalized JIT entry address registered twice");
    }
    registry.insert(
        code_ptr as usize,
        RegisteredBinding {
            code_ctx: binding.code_ctx() as usize,
            native_target: Arc::as_ptr(native_target) as usize,
            activation_owner: activation_owner as usize,
        },
    );
    drop(registry);
    #[cfg(feature = "test-observability")]
    crate::code_observation::record_native_entry_binding_published(code_ptr);
}

pub(crate) fn unregister_binding(code_ptr: *const u8) {
    binding_registry()
        .lock()
        .expect("JIT binding registry poisoned")
        .remove(&(code_ptr as usize));
    #[cfg(feature = "test-observability")]
    crate::code_observation::record_native_entry_binding_reclaimed(code_ptr);
}

#[cfg(feature = "unsafe-jit")]
pub(crate) fn registered_code_ctx_for_owner(
    code_ptr: *const u8,
    owner: &ActivatedExecutionModule,
) -> Option<*const JitCodeCtx> {
    binding_registry()
        .lock()
        .expect("JIT binding registry poisoned")
        .get(&(code_ptr as usize))
        .copied()
        .filter(|binding| binding.activation_owner == std::ptr::from_ref(owner) as usize)
        .map(|binding| binding.code_ctx as *const JitCodeCtx)
}

#[cfg(feature = "unsafe-jit")]
#[allow(unsafe_code)]
pub(crate) fn registered_native_target(code_ptr: *const u8) -> Option<Arc<PublishedNativeTarget>> {
    let registry = binding_registry()
        .lock()
        .expect("JIT binding registry poisoned");
    let target = registry
        .get(&(code_ptr as usize))
        .copied()
        .map(|binding| binding.native_target as *const PublishedNativeTarget)?;
    // SAFETY: the registry entry exists only while the CompiledFunction's Arc
    // is live. The registry lock serializes this increment with unregister;
    // the returned Arc then owns the added strong count independently.
    unsafe { Arc::increment_strong_count(target) };
    drop(registry);
    // SAFETY: the increment above created one owned strong count before
    // unregister could remove the registry entry.
    Some(unsafe { Arc::from_raw(target) })
}

#[cfg(not(feature = "unsafe-jit"))]
pub(crate) fn registered_native_target(_code_ptr: *const u8) -> Option<Arc<PublishedNativeTarget>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::DispatchTable;
    use crate::frame::JitFrame;

    fn atom(name: &str) -> erly_symbols::Atom {
        name.parse().expect("atom")
    }

    #[test]
    fn contexts_are_abi_headed_and_self_describing() {
        let binding = CodeBinding::inert();
        let runtime = &binding.group._runtimes[binding.index];
        let code = &binding.group.codes[binding.index];
        assert_eq!(runtime.header.kind(), AbiKind::RUNTIME_CTX);
        assert_eq!(runtime.header.layout(), AbiLayout::of::<JitRuntimeCtx>());
        assert_eq!(runtime.helper_version, HELPER_CATALOG_VERSION);
        assert_eq!(
            runtime.helper_entries_len as usize,
            dreamvm_native_code::NativeHelper::COUNT
        );
        assert_eq!(
            runtime.helper_entries,
            crate::shims::runtime_helper_bindings().as_ptr()
        );
        assert_eq!(code.header.kind(), AbiKind::CODE_CTX);
        assert_eq!(code.header.layout(), AbiLayout::of::<JitCodeCtx>());
        assert_eq!(code.runtime, std::ptr::from_ref(runtime.as_ref()));
        assert_eq!(code.slots_len, 0);
        assert_eq!(code.materials_len, 0);
        assert_eq!(code.local_contexts_len, 0);
        assert_eq!(std::mem::offset_of!(JitRuntimeCtx, header), 0);
        assert_eq!(std::mem::offset_of!(JitRuntimeCtx, epoch_addr), 24);
        assert_eq!(std::mem::offset_of!(JitRuntimeCtx, helper_version), 32);
        assert_eq!(std::mem::offset_of!(JitRuntimeCtx, helper_entries_len), 36);
        assert_eq!(std::mem::offset_of!(JitRuntimeCtx, helper_entries), 40);
        assert_eq!(std::mem::size_of::<JitRuntimeCtx>(), 48);
        assert_eq!(std::mem::offset_of!(JitCodeCtx, header), 0);
        assert_eq!(std::mem::offset_of!(JitFrame, header), 0);
        let frame_header = JitFrame::abi_header();
        assert_eq!(frame_header.kind(), AbiKind::NATIVE_FRAME);
        assert_eq!(frame_header.layout(), AbiLayout::of::<JitFrame>());
    }

    #[test]
    fn code_context_minor_extension_is_size_negotiated_in_one_direction() {
        #[repr(C)]
        struct V1_0CodeCtx {
            header: AbiHeader,
            runtime: *const JitRuntimeCtx,
            slots: *const usize,
            slots_len: usize,
        }

        let old_version = AbiVersion::new(1, 0);
        let old = AbiHeader::new(
            AbiKind::CODE_CTX,
            old_version,
            AbiLayout::of::<V1_0CodeCtx>(),
        );
        assert!(
            old.check(AbiRequirement {
                kind: AbiKind::CODE_CTX,
                minimum_version: NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                minimum_layout: AbiLayout::of::<JitCodeCtx>(),
            })
            .is_err(),
            "new generated code must reject a 1.0 context without material tables"
        );
        let current = AbiHeader::new(
            AbiKind::CODE_CTX,
            NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
            AbiLayout::of::<JitCodeCtx>(),
        );
        assert!(
            current
                .check(AbiRequirement {
                    kind: AbiKind::CODE_CTX,
                    minimum_version: old_version,
                    minimum_layout: AbiLayout::of::<V1_0CodeCtx>(),
                })
                .is_ok(),
            "the 1.1 full context must satisfy an older prefix-only consumer"
        );

        let truncated = AbiHeader::new(
            AbiKind::CODE_CTX,
            NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
            AbiLayout::new(
                std::mem::size_of::<AbiHeader>() as u32,
                std::mem::align_of::<AbiHeader>() as u32,
            ),
        );
        assert!(
            truncated
                .check(AbiRequirement {
                    kind: AbiKind::CODE_CTX,
                    minimum_version: NativeExecutionProduct::LegacyOwningAbi12.abi_version(),
                    minimum_layout: AbiLayout::of::<JitCodeCtx>(),
                })
                .is_err(),
            "matching version cannot excuse a truncated concrete layout"
        );
    }

    #[test]
    fn native_frame_keeps_call_services_after_the_abi_header() {
        let header_end = std::mem::size_of::<AbiHeader>();
        assert_eq!(std::mem::offset_of!(JitFrame, bif_table), header_end);
        assert!(std::mem::offset_of!(JitFrame, module) > header_end);
        assert!(std::mem::offset_of!(JitFrame, call_stack) > header_end);
        assert!(std::mem::offset_of!(JitFrame, unwind) > header_end);
        assert!(std::mem::offset_of!(JitFrame, process_ctx) > header_end);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn legacy_native_frame_keeps_reserved_words_and_tail_offsets() {
        assert_eq!(std::mem::size_of::<JitFrame>(), 272);
        assert_eq!(std::mem::align_of::<JitFrame>(), 8);
        assert_eq!(std::mem::offset_of!(JitFrame, process_resume_ip), 200);
        assert_eq!(std::mem::offset_of!(JitFrame, process_step_tag), 208);
        assert_eq!(std::mem::offset_of!(JitFrame, legacy_abi12_reserved_0), 216);
        assert_eq!(std::mem::offset_of!(JitFrame, legacy_abi12_reserved_1), 224);
        assert_eq!(std::mem::offset_of!(JitFrame, append_nil_cache_src), 232);
        assert_eq!(std::mem::offset_of!(JitFrame, append_nil_cache_word), 240);
        assert_eq!(
            std::mem::offset_of!(JitFrame, append_nil_cache_raw_cost),
            248
        );
        assert_eq!(std::mem::offset_of!(JitFrame, append_nil_cache_valid), 252);
        assert_eq!(std::mem::offset_of!(JitFrame, fcalls), 256);
        assert_eq!(std::mem::offset_of!(JitFrame, status), 260);
        assert_eq!(std::mem::offset_of!(JitFrame, exception_ptr), 264);
        assert_eq!(JitFrame::abi_header().layout(), AbiLayout::new(272, 8));
    }

    #[test]
    fn binding_is_the_retention_owner_for_epoch_and_slots() {
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
        let epoch_weak = Arc::downgrade(&epoch);
        let mut table = DispatchTable::default();
        let key = (atom("m"), atom("f"), 0);
        let slot = table.slot(&key, 0);
        let slot_weak = Arc::downgrade(&slot);

        let binding = CodeBinding::new(Some(epoch), vec![slot]);
        drop(table);

        assert!(epoch_weak.upgrade().is_some());
        assert!(slot_weak.upgrade().is_some());
        let code = &binding.group.codes[binding.index];
        assert_eq!(code.slots_len, 1);
        assert_eq!(
            binding.group._slot_addrs[binding.index][0],
            slot_weak.upgrade().unwrap().addr()
        );

        drop(binding);
        assert!(epoch_weak.upgrade().is_none());
        assert!(slot_weak.upgrade().is_none());
    }

    #[test]
    fn material_ordinals_preserve_typed_first_encounter_order() {
        let mut materials = MaterializationStore::default();
        let literal = materials.pin_literal(Term::int(7));
        let cases = materials.pin_cases(vec![(Term::int(1), 11)]);
        let encodings = materials.pin_encodings(vec![MaterialOperand::literal(literal)]);
        let (commands, command_len) =
            materials.pin_bs_commands(vec![BsMatchCommand::EnsureExactly { stride: 8 }]);
        assert_eq!(command_len, 1);
        assert_eq!(literal.ordinal(), 0);
        assert_eq!(cases.ordinal(), 1);
        assert_eq!(encodings.ordinal(), 2);
        assert_eq!(commands.ordinal(), 3);

        let binding = CodeBinding::batch(vec![CodeBindingSpec {
            epoch_owner: None,
            slot_owners: Vec::new(),
            materials,
            local_contexts: Vec::new(),
        }])
        .pop()
        .unwrap();
        let code = &binding.group.codes[binding.index];
        assert_eq!(code.materials_len, 4);
        assert_eq!(
            code.materials,
            binding.group._material_stores[binding.index]
                .addresses
                .as_ptr()
        );
        let store = &binding.group._material_stores[binding.index];
        let literal_address = std::ptr::from_ref(store.literals[0].as_ref()) as usize;
        assert_eq!(store.addresses[0], literal_address);
        assert_eq!(store.addresses[1], store.cases[0].as_ptr() as usize);
        assert_eq!(
            store.addresses[2],
            store.projected_encodings[0].as_ptr() as usize
        );
        assert_eq!(store.addresses[3], store.bs_commands[0].as_ptr() as usize);
        assert_eq!(
            store.projected_encodings[0].as_slice(),
            &[literal_address as u64 | MATERIAL_LITERAL_FLAG],
            "typed nested literals project only while the binding is finalized"
        );
    }

    #[test]
    fn batch_contexts_resolve_group_edges_without_arc_cycles() {
        let bindings = CodeBinding::batch(vec![
            CodeBindingSpec {
                epoch_owner: None,
                slot_owners: Vec::new(),
                materials: MaterializationStore::default(),
                local_contexts: vec![LocalContextBinding::Group(1)],
            },
            CodeBindingSpec {
                epoch_owner: None,
                slot_owners: Vec::new(),
                materials: MaterializationStore::default(),
                local_contexts: vec![LocalContextBinding::Group(0)],
            },
        ]);
        let group_weak = Arc::downgrade(&bindings[0].group);
        for (index, peer) in [1, 0].into_iter().enumerate() {
            let code = &bindings[index].group.codes[index];
            assert_eq!(code.local_contexts_len, 1);
            assert_eq!(
                bindings[index].group._local_context_addrs[index][0],
                bindings[peer].code_ctx() as usize
            );
        }
        drop(bindings);
        assert!(group_weak.upgrade().is_none());
    }

    #[test]
    fn external_context_binding_retains_its_owner() {
        let external = CodeBinding::batch(vec![CodeBindingSpec::inert()])
            .pop()
            .unwrap();
        let external_group = Arc::downgrade(&external.group);
        let expected = external.code_ctx() as usize;
        let owner = CodeBinding::batch(vec![CodeBindingSpec {
            epoch_owner: None,
            slot_owners: Vec::new(),
            materials: MaterializationStore::default(),
            local_contexts: vec![LocalContextBinding::External(external)],
        }])
        .pop()
        .unwrap();
        assert_eq!(owner.group._local_context_addrs[owner.index][0], expected);
        assert!(external_group.upgrade().is_some());
        drop(owner);
        assert!(external_group.upgrade().is_none());
    }

    #[test]
    fn compatibility_registry_rejects_collision_without_losing_first_owner() {
        let first = CodeBinding::inert();
        let second = CodeBinding::inert();
        let fake_entry = test_entry as *const () as *const u8;
        let first = Arc::new(first);
        let second = Arc::new(second);
        let first_target = Arc::new(PublishedNativeTarget::new(
            test_target(first.as_ref()),
            Arc::clone(&first),
        ));
        let second_target = Arc::new(PublishedNativeTarget::new(
            test_target(second.as_ref()),
            Arc::clone(&second),
        ));
        register_binding(fake_entry, &first, &first_target, std::ptr::null());
        assert_eq!(
            registered_code_ctx_for_test(fake_entry),
            Some(first.code_ctx())
        );

        let collision = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            register_binding(fake_entry, &second, &second_target, std::ptr::null());
        }));
        assert!(collision.is_err());
        assert_eq!(
            registered_code_ctx_for_test(fake_entry),
            Some(first.code_ctx()),
            "a rejected collision must not overwrite the live owner"
        );

        unregister_binding(fake_entry);
        assert_eq!(registered_code_ctx_for_test(fake_entry), None);
    }

    #[cfg(feature = "unsafe-jit")]
    #[test]
    fn registered_target_clone_survives_unregister_and_owner_drop() {
        let binding = Arc::new(CodeBinding::inert());
        let target = Arc::new(PublishedNativeTarget::new(
            test_target(binding.as_ref()),
            Arc::clone(&binding),
        ));
        let target_weak = Arc::downgrade(&target);
        let fake_entry = test_entry_alt as *const () as *const u8;
        register_binding(fake_entry, binding.as_ref(), &target, std::ptr::null());

        let registered = registered_native_target(fake_entry).expect("registered target");
        unregister_binding(fake_entry);
        drop(target);
        drop(binding);

        assert!(target_weak.upgrade().is_some());
        assert!(!registered.target.code_ctx.is_null());
        drop(registered);
        assert!(target_weak.upgrade().is_none());
    }

    fn registered_code_ctx_for_test(code_ptr: *const u8) -> Option<*const JitCodeCtx> {
        binding_registry()
            .lock()
            .expect("JIT binding registry poisoned")
            .get(&(code_ptr as usize))
            .copied()
            .map(|binding| binding.code_ctx as *const JitCodeCtx)
    }

    extern "C" fn test_entry(
        _frame: *mut dreamvm_native_code::NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        0
    }

    #[cfg(feature = "unsafe-jit")]
    extern "C" fn test_entry_alt(
        _frame: *mut dreamvm_native_code::NativeFrame,
        _ctx: *const dreamvm_native_code::CodeCtx,
    ) -> u64 {
        1
    }

    fn test_target(binding: &CodeBinding) -> NativeTarget {
        NativeTarget {
            entry: test_entry,
            code_ctx: binding.code_ctx().cast(),
        }
    }
}
