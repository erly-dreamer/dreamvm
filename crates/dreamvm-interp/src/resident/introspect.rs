//! Resident introspection requests.

use crate::*;
use dreamvm_ir::Instruction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModuleInfoKey {
    All,
    Module,
    Md5,
    Exports,
    Functions,
    Nifs,
    Attributes,
    Compile,
    NativeAddresses,
    Native,
    DebugInfo,
    RecordDefinition { record_index: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModuleInfoDispatchSite {
    CallExt,
    CallExtOnly,
    Apply,
    ApplyLast,
    CallFun,
    CallFunLast,
    Apply2,
    Apply2Last,
    Apply3,
    Apply3Last,
}

impl From<DispatchSite> for ModuleInfoDispatchSite {
    fn from(site: DispatchSite) -> Self {
        match site {
            DispatchSite::CallExt => Self::CallExt,
            DispatchSite::CallExtOnly => Self::CallExtOnly,
            DispatchSite::Apply => Self::Apply,
            DispatchSite::ApplyLast => Self::ApplyLast,
            DispatchSite::CallFun => Self::CallFun,
            DispatchSite::CallFunLast => Self::CallFunLast,
            DispatchSite::Apply2 { is_tail: false } => Self::Apply2,
            DispatchSite::Apply2 { is_tail: true } => Self::Apply2Last,
            DispatchSite::Apply3 { is_tail: false } => Self::Apply3,
            DispatchSite::Apply3 { is_tail: true } => Self::Apply3Last,
        }
    }
}

/// Typed pre-side-effect request for one complete module-info answer.
#[doc(hidden)]
#[must_use = "a module-info request must publish or terminate the resident"]
pub struct ModuleInfoMaterializationRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) site: ModuleInfoDispatchSite,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) module: Atom,
    pub(crate) key: ModuleInfoKey,
    pub(crate) stripped: bool,
    pub(crate) literals: Box<[ResidentActivatedOperandCoordinate]>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for ModuleInfoMaterializationRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ModuleInfoMaterializationRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("module", &self.module)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl ModuleInfoMaterializationRequest {
    /// Prepare the exact generation's selected literal batch under the run lease.
    ///
    /// # Errors
    ///
    /// Reports storage refusal or rejected activated-image coordinates under
    /// the supplied term-domain lease.
    pub fn prepare_literal_batch(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PreparedModuleLiteralValueBatch, ModuleLiteralValueBatchPreparationRejection> {
        prepare_resident_module_literal_batch(
            &self.owner,
            None,
            self.literals.iter().copied(),
            lease,
        )
    }

    /// Rebuild the semantic answer plan without consuming this retry carrier.
    ///
    /// # Errors
    ///
    /// Reports answer-plan construction or activated-literal preparation
    /// failure while leaving this request available for retry.
    pub fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, ModuleInfoMaterializationFailure> {
        prepare_module_info_term_build_plan(
            &self.owner,
            self.module.clone(),
            self.key,
            self.stripped,
        )
    }

    /// Whether this request imports native-record field default literals.
    #[must_use]
    pub const fn uses_record_literal_roles(&self) -> bool {
        matches!(self.key, ModuleInfoKey::RecordDefinition { .. })
    }
}

pub(crate) struct ResidentModuleInfoCohort {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) site: ModuleInfoDispatchSite,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) module: Atom,
    pub(crate) key: ModuleInfoKey,
    pub(crate) value: ProcessWord,
    pub(crate) ready: bool,
}

crate::resident_owner_transfer::cold_plain_box! {
    pub(crate) struct ResidentModuleInfoOwner(pub(crate) ResidentModuleInfoCohort);
}

/// Allocation-free postcommit coordinate for a module-info result.
#[doc(hidden)]
#[must_use = "a prepared module-info target must publish after commit"]
pub struct PreparedResidentModuleInfoTarget {
    generation: core::num::NonZeroU64,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One-shot publication partition for a module-info answer.
#[doc(hidden)]
#[must_use = "a committed module-info answer must publish before retry"]
pub struct ResidentModuleInfoResultPartition<'slot> {
    holder: &'slot mut ResidentModuleInfoCohort,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One-shot publication partition for an imported introspection request role.
#[doc(hidden)]
#[must_use = "a committed introspection source must publish before service"]
pub struct ResidentIntrospectSourcePartition<'slot> {
    slot: &'slot mut ProcessWord,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One validated selected process-info key retained without a legacy term.
#[doc(hidden)]
pub enum SelectedIntrospectParsedKey {
    Atom(erly_symbols::Atom),
    DictionaryLookup { key_pin: usize },
}

// Parsing shape only; both callers retain their existing resident source owner.
#[derive(Clone, Copy)]
enum SelectedIntrospectShape {
    Debugger(dreamvm_resources::DebuggerInspection),
    DefaultList,
    Named(&'static str),
    DictionaryKey,
    OwnerRead,
    KeyList,
}

impl SelectedIntrospectShape {
    fn needs_source(self) -> bool {
        matches!(self, Self::DictionaryKey | Self::OwnerRead | Self::KeyList)
    }
}

/// Target-local parsed process-info request and its exact transient pins.
#[doc(hidden)]
pub struct SelectedIntrospectParsedRequest {
    pub keys: Vec<SelectedIntrospectParsedKey>,
    pub pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
    pub list_form: bool,
    pub omit_absent_registered_name: bool,
    pub debugger: Option<dreamvm_resources::DebuggerInspection>,
}

/// Scalar and pinned execution state needed by one selected introspection build.
#[doc(hidden)]
pub struct SelectedIntrospectExecutionSnapshot {
    pub debugger_plan: Option<PreparedTermBuildPlan>,
    pub current: Option<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
    pub current_location: Option<(String, u32)>,
    pub frames: Vec<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
    pub backtrace: Vec<u8>,
    pub stack_size: usize,
    pub catch_level: usize,
    pub dictionary: Vec<(usize, usize)>,
    pub label_pin: Option<usize>,
    pub lookup_value_pins: Vec<Option<usize>>,
}

/// Dictionary roles pinned from one process's original heap for introspection.
#[doc(hidden)]
pub struct SelectedIntrospectDictionarySnapshot {
    pub dictionary: Vec<(usize, usize)>,
    pub label_pin: Option<usize>,
    pub lookup_value_pins: Vec<Option<usize>>,
}

/// Pin dictionary and label roles under their original process heap loan.
///
/// Every dictionary word must belong to `scope`'s original heap. Lookup key
/// ordinals refer to the request pins already retained in `pins`; returned
/// ordinals refer to that same vector. The caller retains these pins until
/// building or abandoning the selected answer, without moving the heap.
///
/// # Errors
/// Rejects a stale lookup pin or a dictionary role that cannot be qualified or
/// pinned in the original heap, including allocation refusal.
#[doc(hidden)]
pub fn prepare_process_dictionary_introspection(
    source: &ResidentProcessDictionary,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    parsed: &SelectedIntrospectParsedRequest,
    pins: &mut Vec<dreamvm_term::RegionSetPinnedTerm>,
    sensitive: bool,
) -> Result<SelectedIntrospectDictionarySnapshot, ResidentStatelessBifFailure> {
    let wants_dictionary = parsed.keys.iter().any(|key| {
        matches!(key, SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "dictionary")
    });
    let wants_label = parsed.keys.iter().any(
        |key| matches!(key, SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "label"),
    );
    let wants_lookup = parsed
        .keys
        .iter()
        .any(|key| matches!(key, SelectedIntrospectParsedKey::DictionaryLookup { .. }));
    let mut dictionary_words = Vec::new();
    if (!sensitive && (wants_dictionary || wants_lookup)) || wants_label {
        dictionary_words
            .try_reserve_exact(source.len())
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        scope
            .visit_process_dictionary_pairs(source, |_, key, value| {
                dictionary_words.push((key, value));
                Ok::<(), core::convert::Infallible>(())
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    }
    let mut dictionary = Vec::new();
    let mut label_pin = None;
    if (!sensitive && wants_dictionary) || wants_label {
        if !sensitive && wants_dictionary {
            dictionary
                .try_reserve_exact(dictionary_words.len())
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        }
        for (key, value) in &dictionary_words {
            let is_label = wants_label
                && scope
                    .with_term_ref(*key, |key| key.as_atom())
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                    .is_some_and(|key| key.as_str() == "$process_label");
            let mut dictionary_value_ordinal = None;
            if !sensitive && wants_dictionary {
                let key_pin = scope
                    .with_term_ref(*key, |key| key.pin())
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let value_pin = scope
                    .with_term_ref(*value, |value| value.pin())
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let key_ordinal = pins.len();
                pins.push(key_pin);
                let value_ordinal = pins.len();
                pins.push(value_pin);
                dictionary.push((key_ordinal, value_ordinal));
                dictionary_value_ordinal = Some(value_ordinal);
            }
            if is_label {
                let value_ordinal = match dictionary_value_ordinal {
                    Some(ordinal) => ordinal,
                    None => {
                        let value_pin = scope
                            .with_term_ref(*value, |value| value.pin())
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                        let ordinal = pins.len();
                        pins.push(value_pin);
                        ordinal
                    }
                };
                label_pin = Some(value_ordinal);
            }
        }
    }

    let mut lookup_value_pins = Vec::new();
    lookup_value_pins
        .try_reserve_exact(parsed.keys.len())
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    for key in &parsed.keys {
        let SelectedIntrospectParsedKey::DictionaryLookup { key_pin, .. } = key else {
            lookup_value_pins.push(None);
            continue;
        };
        let mut selected = None;
        if !sensitive {
            let lookup = pins
                .get(*key_pin)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            for (candidate, value) in &dictionary_words {
                let equal = scope
                    .with_pinned_term_ref_pair(lookup, *candidate, |lookup, candidate| {
                        lookup.exact_equal(&candidate)
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                if equal {
                    let pin = scope
                        .with_term_ref(*value, |value| value.pin())
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                    selected = Some(pins.len());
                    pins.push(pin);
                    break;
                }
            }
        }
        lookup_value_pins.push(selected);
    }
    Ok(SelectedIntrospectDictionarySnapshot {
        dictionary,
        label_pin,
        lookup_value_pins,
    })
}

impl ResidentIntrospectSourcePartition<'_> {
    /// Publish one completely imported request role without allocation.
    pub fn publish(self, result: dreamvm_gc::ProcessBuiltTerm) {
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(self.slot);
        drop(literal_area_admissions);
    }
}

impl ResidentModuleInfoResultPartition<'_> {
    /// Publish the fused transaction result without allocation or failure.
    pub fn publish(self, result: dreamvm_gc::ProcessBuiltTerm) {
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(&mut self.holder.value);
        self.holder.ready = true;
        drop(literal_area_admissions);
    }
}

pub(crate) fn module_info_atom(name: &'static str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("module-info keys are valid atoms")
}

pub(crate) fn build_module_info_mfa_list<'build>(
    builder: &mut TermBuilder<'build>,
    rows: impl Iterator<Item = (Atom, u32)>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for (name, arity) in rows {
        let name = builder.atom(name)?;
        let arity = builder.small(i64::from(arity))?;
        let pair = builder.tuple(&[name, arity])?;
        list = builder.cons(pair, list)?;
    }
    Ok(list)
}

pub(crate) fn copy_module_info_md5_bytes(
    digest: &[u8; 16],
) -> Result<Vec<u8>, RegionSetTermBuildRejection> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(digest.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if bytes.capacity() != digest.len() {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    bytes.extend_from_slice(digest);
    Ok(bytes)
}

pub(crate) fn prepare_module_info_literals(
    owner: &ExecutionModuleDispatchBorrow,
    key: ModuleInfoKey,
    stripped: bool,
) -> Result<Vec<ResidentActivatedOperandCoordinate>, ModuleInfoMaterializationFailure> {
    let module = owner.module();
    let debug_info_needed = key == ModuleInfoKey::DebugInfo
        && module.breakpoint_lines.debug_info().is_some()
        && owner.activated_module().line_breakpoint_instrumented();
    let record_literal_count = match key {
        ModuleInfoKey::RecordDefinition { record_index } => {
            module.records.get(record_index).map_or(0, |def| {
                def.fields
                    .iter()
                    .filter(|f| matches!(f.default, Some(ModuleValue::Image(_))))
                    .count()
            })
        }
        _ => 0,
    };
    let literal_count = usize::from(
        !stripped
            && matches!(key, ModuleInfoKey::All | ModuleInfoKey::Attributes)
            && module.metadata.attributes.is_some(),
    ) + usize::from(
        !stripped
            && matches!(key, ModuleInfoKey::All | ModuleInfoKey::Compile)
            && module.metadata.compile.is_some(),
    ) + usize::from(debug_info_needed)
        + record_literal_count;
    let mut literals = Vec::new();
    literals
        .try_reserve_exact(literal_count)
        .map_err(|_| ModuleInfoMaterializationFailure::HolderAllocation)?;
    if literals.capacity() != literal_count {
        return Err(ModuleInfoMaterializationFailure::HolderAllocation);
    }
    let attributes_role =
        if !stripped && matches!(key, ModuleInfoKey::All | ModuleInfoKey::Attributes) {
            module
                .metadata
                .attributes
                .map(|index| {
                    let role = literals.len();
                    literals.push(ResidentActivatedOperandCoordinate::Literal {
                        owner: ResidentActivatedOperandOwner::Execution,
                        value: ModuleValue::Image(index),
                    });
                    Ok(role)
                })
                .transpose()?
        } else {
            None
        };
    let compile_role = if !stripped && matches!(key, ModuleInfoKey::All | ModuleInfoKey::Compile) {
        module
            .metadata
            .compile
            .map(|index| {
                let role = literals.len();
                literals.push(ResidentActivatedOperandCoordinate::Literal {
                    owner: ResidentActivatedOperandOwner::Execution,
                    value: ModuleValue::Image(index),
                });
                Ok(role)
            })
            .transpose()?
    } else {
        None
    };
    let debug_info_role = if debug_info_needed {
        module
            .breakpoint_lines
            .debug_info()
            .map(|index| {
                let role = literals.len();
                literals.push(ResidentActivatedOperandCoordinate::Literal {
                    owner: ResidentActivatedOperandOwner::Execution,
                    value: ModuleValue::Image(index),
                });
                Ok(role)
            })
            .transpose()?
    } else {
        None
    };
    if let ModuleInfoKey::RecordDefinition { record_index } = key
        && let Some(def) = module.records.get(record_index)
    {
        for field in &def.fields {
            if let Some(ModuleValue::Image(index)) = field.default {
                literals.push(ResidentActivatedOperandCoordinate::Literal {
                    owner: ResidentActivatedOperandOwner::Execution,
                    value: ModuleValue::Image(index),
                });
            }
        }
    }
    let _ = (attributes_role, compile_role, debug_info_role);
    Ok(literals)
}

pub(crate) fn prepare_module_info_term_build_plan(
    owner: &ExecutionModuleDispatchBorrow,
    module_atom: Atom,
    key: ModuleInfoKey,
    stripped: bool,
) -> Result<PreparedTermBuildPlan, ModuleInfoMaterializationFailure> {
    let module = owner.module();
    let attributes_role = if !stripped
        && matches!(key, ModuleInfoKey::All | ModuleInfoKey::Attributes)
        && module.metadata.attributes.is_some()
    {
        Some(0)
    } else {
        None
    };
    let compile_role = if !stripped
        && matches!(key, ModuleInfoKey::All | ModuleInfoKey::Compile)
        && module.metadata.compile.is_some()
    {
        Some(usize::from(attributes_role.is_some()))
    } else {
        None
    };
    let debug_info_needed = key == ModuleInfoKey::DebugInfo
        && module.breakpoint_lines.debug_info().is_some()
        && owner.activated_module().line_breakpoint_instrumented();
    let debug_info_role = if debug_info_needed {
        Some(usize::from(attributes_role.is_some()) + usize::from(compile_role.is_some()))
    } else {
        None
    };

    let record_root_count = match key {
        ModuleInfoKey::RecordDefinition { record_index } => {
            module.records.get(record_index).map_or(0, |def| {
                def.fields
                    .iter()
                    .filter(|f| matches!(f.default, Some(ModuleValue::Image(_))))
                    .count()
            })
        }
        _ => 0,
    };

    let descriptors = owner.activated_module().nif_descriptors();
    let local_root_count = usize::from(attributes_role.is_some())
        + usize::from(compile_role.is_some())
        + usize::from(debug_info_role.is_some())
        + record_root_count;
    let has_debug_info = module.breakpoint_lines.debug_info().is_some();
    let line_breakpoint_instrumented = owner.activated_module().line_breakpoint_instrumented();
    let plan =
        PreparedTermBuildPlan::build(local_root_count, move |builder, roots| {
            let answer =
                match key {
                    ModuleInfoKey::All => {
                        let md5 = copy_module_info_md5_bytes(&module.metadata.md5)?;
                        let module_value = builder.atom(module_atom.clone())?;
                        let exports_value =
                            build_module_info_mfa_list(
                                builder,
                                module.metadata.exports.iter().rev().map(|(name, arity)| {
                                    (owner.atom(*name).atom().clone(), *arity)
                                }),
                            )?;
                        let attributes_value = match attributes_role {
                            Some(role) => builder.existing(
                                roots
                                    .get(role)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?,
                            None => builder.nil()?,
                        };
                        let compile_value = match compile_role {
                            Some(role) => builder.existing(
                                roots
                                    .get(role)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?,
                            None => builder.nil()?,
                        };
                        let md5_value = builder.binary(OwnedBinaryBytes::from_vec(md5))?;
                        let rows = [
                            (module_info_atom("module"), module_value),
                            (module_info_atom("exports"), exports_value),
                            (module_info_atom("attributes"), attributes_value),
                            (module_info_atom("compile"), compile_value),
                            (module_info_atom("md5"), md5_value),
                        ];
                        let mut list = builder.nil()?;
                        for (name, value) in rows.into_iter().rev() {
                            let name = builder.atom(name)?;
                            let pair = builder.tuple(&[name, value])?;
                            list = builder.cons(pair, list)?;
                        }
                        list
                    }
                    ModuleInfoKey::Module => builder.atom(module_atom)?,
                    ModuleInfoKey::Md5 => builder.binary(OwnedBinaryBytes::from_vec(
                        copy_module_info_md5_bytes(&module.metadata.md5)?,
                    ))?,
                    ModuleInfoKey::Exports => build_module_info_mfa_list(
                        builder,
                        module
                            .metadata
                            .exports
                            .iter()
                            .rev()
                            .map(|(name, arity)| (owner.atom(*name).atom().clone(), *arity)),
                    )?,
                    ModuleInfoKey::Functions => build_module_info_mfa_list(
                        builder,
                        module.functions.iter().rev().map(|function| {
                            (owner.atom(function.name).atom().clone(), function.arity)
                        }),
                    )?,
                    ModuleInfoKey::Nifs => build_module_info_mfa_list(
                        builder,
                        descriptors.iter().rev().map(|descriptor| {
                            (descriptor.name().atom().clone(), descriptor.arity())
                        }),
                    )?,
                    ModuleInfoKey::NativeAddresses => builder.nil()?,
                    ModuleInfoKey::Attributes => match attributes_role {
                        Some(role) => builder.existing(
                            roots
                                .get(role)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?,
                        None => builder.nil()?,
                    },
                    ModuleInfoKey::Compile => match compile_role {
                        Some(role) => builder.existing(
                            roots
                                .get(role)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                        )?,
                        None => builder.nil()?,
                    },
                    ModuleInfoKey::Native => builder.atom(module_info_atom("false"))?,
                    ModuleInfoKey::DebugInfo => {
                        if !has_debug_info {
                            builder.atom(module_info_atom("none"))?
                        } else if !line_breakpoint_instrumented {
                            builder.nil()?
                        } else {
                            let role = debug_info_role
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                            builder.existing(
                                roots
                                    .get(role)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?
                        }
                    }
                    ModuleInfoKey::RecordDefinition { record_index } => {
                        let def = module
                            .records
                            .get(record_index)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let is_exported_key = builder.atom(module_info_atom("is_exported"))?;
                        let is_exported_val = builder.atom(if def.is_exported {
                            module_info_atom("true")
                        } else {
                            module_info_atom("false")
                        })?;
                        let options_map =
                            builder.singleton_map(is_exported_key, is_exported_val)?;

                        let mut field_roots_idx = 0;
                        let mut field_specs = Vec::new();
                        for field in &def.fields {
                            let field_name_atom = owner.atom(field.name).atom().clone();
                            let field_spec = match field.default {
                                None => builder.atom(field_name_atom)?,
                                Some(ModuleValue::Small(val)) => {
                                    let k = builder.atom(field_name_atom)?;
                                    let v = builder.small(val)?;
                                    builder.tuple(&[k, v])?
                                }
                                Some(ModuleValue::Atom(atom_idx)) => {
                                    let k = builder.atom(field_name_atom)?;
                                    let v = builder.atom(owner.atom(atom_idx).atom().clone())?;
                                    builder.tuple(&[k, v])?
                                }
                                Some(ModuleValue::Nil) => {
                                    let k = builder.atom(field_name_atom)?;
                                    let v = builder.nil()?;
                                    builder.tuple(&[k, v])?
                                }
                                Some(ModuleValue::Image(_)) => {
                                    let root_seat = roots
                                        .get(field_roots_idx)
                                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                                    field_roots_idx += 1;
                                    let k = builder.atom(field_name_atom)?;
                                    let v = builder.existing(root_seat)?;
                                    builder.tuple(&[k, v])?
                                }
                            };
                            field_specs.push(field_spec);
                        }

                        let mut list = builder.nil()?;
                        for spec in field_specs.into_iter().rev() {
                            list = builder.cons(spec, list)?;
                        }
                        builder.tuple(&[options_map, list])?
                    }
                };
            builder.select_result(answer)
        })
        .map_err(|_| ModuleInfoMaterializationFailure::BuildPlan)?;
    Ok(plan)
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Validate one request and retain its allocation-free destination.
    #[doc(hidden)]
    pub fn prepare_resident_module_info_target(
        &self,
        request: &ModuleInfoMaterializationRequest,
    ) -> Result<PreparedResidentModuleInfoTarget, ModuleInfoMaterializationFailure> {
        self.validate_module_info_request(request)?;
        Ok(PreparedResidentModuleInfoTarget {
            generation: request.generation,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Retire one exact unpublished request after a precommit failure.
    #[doc(hidden)]
    pub fn abort_resident_module_info(
        &mut self,
        request: ModuleInfoMaterializationRequest,
    ) -> Result<(), ModuleInfoMaterializationFailure> {
        self.validate_module_info_request(&request)?;
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_module_info.take())
            .ok_or(ModuleInfoMaterializationFailure::StaleRequest)?;
        Ok(())
    }

    /// Mint the infallible postcommit partition for one prepared result.
    #[doc(hidden)]
    pub fn resident_module_info_result_partition(
        &mut self,
        target: PreparedResidentModuleInfoTarget,
    ) -> ResidentModuleInfoResultPartition<'_> {
        let holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_module_info.as_deref_mut())
            .expect("a prepared module-info target retains its holder");
        assert_eq!(holder.generation, target.generation);
        assert!(!holder.ready);
        ResidentModuleInfoResultPartition {
            holder,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Reserve the sole resident request-source holder for introspection.
    #[doc(hidden)]
    pub fn begin_resident_introspect_source(
        &mut self,
        nil: ProcessWord,
    ) -> Result<(), ResidentStatelessBifFailure> {
        if self.cold.resident_introspect_source.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let cold = self
            .cold
            .try_ensure_mut()
            .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
        cold.resident_introspect_source = Some(nil);
        Ok(())
    }

    /// Whether an imported introspection request role is retained for retry.
    #[doc(hidden)]
    #[must_use]
    pub fn has_resident_introspect_source(&self) -> bool {
        self.cold.resident_introspect_source.is_some()
    }

    /// Mint the infallible publication partition after request import commits.
    #[doc(hidden)]
    pub fn resident_introspect_source_partition(
        &mut self,
    ) -> Result<ResidentIntrospectSourcePartition<'_>, ResidentStatelessBifFailure> {
        let slot = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.resident_introspect_source.as_mut())
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        Ok(ResidentIntrospectSourcePartition {
            slot,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Lend the imported request role through the resident term facade.
    #[doc(hidden)]
    pub fn with_resident_introspect_source<R>(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        read: impl for<'view> FnOnce(dreamvm_term::RegionSetTermRef<'view>) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        let source = self
            .cold
            .resident_introspect_source
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        scope
            .with_term_ref(source, read)
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }

    /// Retire an imported request role after reply preparation or failed import.
    #[doc(hidden)]
    pub fn clear_resident_introspect_source(&mut self) {
        if let Some(cold) = self.cold.as_mut_opt() {
            cold.resident_introspect_source = None;
        }
    }

    /// Parse one selected process-info request against its imported source.
    #[doc(hidden)]
    pub fn parse_selected_introspect_request(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        items: &dreamvm_resources::IntrospectItems,
    ) -> Result<SelectedIntrospectParsedRequest, ResidentStatelessBifFailure> {
        use dreamvm_resources::IntrospectItems as Items;
        let shape = match items {
            Items::Debugger(query) => SelectedIntrospectShape::Debugger(*query),
            Items::TraceInfo { .. } => return Err(ResidentStatelessBifFailure::TerminalInstall),
            Items::DefaultList => SelectedIntrospectShape::DefaultList,
            Items::CurrentStacktrace => SelectedIntrospectShape::Named("current_stacktrace"),
            Items::Dictionary => SelectedIntrospectShape::Named("dictionary"),
            Items::StackSize => SelectedIntrospectShape::Named("stack_size"),
            Items::CatchLevel => SelectedIntrospectShape::Named("catchlevel"),
            Items::Label => SelectedIntrospectShape::Named("label"),
            Items::Backtrace | Items::ProcessDisplay => SelectedIntrospectShape::Named("backtrace"),
            Items::CurrentFunction => SelectedIntrospectShape::Named("current_function"),
            Items::CurrentLocation => SelectedIntrospectShape::Named("current_location"),
            Items::GcInfo => SelectedIntrospectShape::Named("garbage_collection_info"),
            Items::DictionaryKey(_) => SelectedIntrospectShape::DictionaryKey,
            Items::OwnerRead(_) => SelectedIntrospectShape::OwnerRead,
            Items::KeyList(_) => SelectedIntrospectShape::KeyList,
        };
        if shape.needs_source() {
            self.with_resident_introspect_source(scope, |source| {
                Self::parse_selected_introspect_shape(shape, Some(source))
            })?
        } else {
            Self::parse_selected_introspect_shape(shape, None)
        }
    }

    /// Parse a self query directly from its original retained call arguments.
    #[doc(hidden)]
    pub fn parse_direct_process_info_request(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        call: &ResidentProcessBifCall,
        request: &dreamvm_process::SelectedIntrospectRequest,
    ) -> Result<SelectedIntrospectParsedRequest, ResidentStatelessBifFailure> {
        use dreamvm_process::SelectedIntrospectRequest as Request;
        let (shape, argument, element) = match request {
            Request::DefaultList => (SelectedIntrospectShape::DefaultList, None, None),
            Request::CurrentStacktrace => (
                SelectedIntrospectShape::Named("current_stacktrace"),
                None,
                None,
            ),
            Request::Dictionary => (SelectedIntrospectShape::Named("dictionary"), None, None),
            Request::StackSize => (SelectedIntrospectShape::Named("stack_size"), None, None),
            Request::CatchLevel => (SelectedIntrospectShape::Named("catchlevel"), None, None),
            Request::Label => (SelectedIntrospectShape::Named("label"), None, None),
            Request::Backtrace => (SelectedIntrospectShape::Named("backtrace"), None, None),
            Request::CurrentFunction => (
                SelectedIntrospectShape::Named("current_function"),
                None,
                None,
            ),
            Request::CurrentLocation => (
                SelectedIntrospectShape::Named("current_location"),
                None,
                None,
            ),
            Request::GcInfo => (
                SelectedIntrospectShape::Named("garbage_collection_info"),
                None,
                None,
            ),
            Request::DictionaryKey {
                request_argument,
                tuple_element,
            } => (
                SelectedIntrospectShape::DictionaryKey,
                Some(*request_argument),
                Some(*tuple_element),
            ),
            Request::OwnerRead { request_argument } => (
                SelectedIntrospectShape::OwnerRead,
                Some(*request_argument),
                None,
            ),
            Request::KeyList { request_argument } => (
                SelectedIntrospectShape::KeyList,
                Some(*request_argument),
                None,
            ),
            Request::Debugger(_) | Request::TraceInfo { .. } | Request::ProcessDisplay => {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
        };
        self.validate_direct_process_bif_call(call)?;
        let Some(argument) = argument else {
            return Self::parse_selected_introspect_shape(shape, None);
        };
        let word = self.direct_process_bif_argument_word(call, argument)?;
        scope
            .with_term_ref(word, |source| {
                if let Some(element) = element {
                    source
                        .with_tuple_element(element, |key| {
                            Self::parse_selected_introspect_shape(shape, Some(key))
                        })
                        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
                        .ok_or(ResidentStatelessBifFailure::TerminalInstall)?
                } else {
                    Self::parse_selected_introspect_shape(shape, Some(source))
                }
            })
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?
    }

    fn parse_selected_introspect_shape(
        shape: SelectedIntrospectShape,
        source: Option<dreamvm_term::RegionSetTermRef<'_>>,
    ) -> Result<SelectedIntrospectParsedRequest, ResidentStatelessBifFailure> {
        use dreamvm_term::{RegionSetListItem, RegionSetListVisit};

        let atom = |name: &'static str| erly_symbols::Atom::known(name);
        let mut keys = Vec::new();
        let mut pins = Vec::new();
        let mut push_static = |name| {
            keys.push(SelectedIntrospectParsedKey::Atom(atom(name)));
        };
        let omit_absent_registered_name = matches!(shape, SelectedIntrospectShape::DefaultList);
        let list_form = match shape {
            SelectedIntrospectShape::Debugger(_) => false,
            SelectedIntrospectShape::DefaultList => {
                for &name in dreamvm_bif_erlang::process::PROCESS_INFO_DEFAULT_KEYS {
                    push_static(name);
                }
                true
            }
            SelectedIntrospectShape::Named(name) => {
                push_static(name);
                false
            }
            SelectedIntrospectShape::DictionaryKey => {
                let pin = source
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?
                    .pin()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                pins.push(pin);
                keys.push(SelectedIntrospectParsedKey::DictionaryLookup { key_pin: 0 });
                false
            }
            SelectedIntrospectShape::OwnerRead => {
                let name = source
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?
                    .as_atom()
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                let name = name.ok_or(ResidentStatelessBifFailure::TerminalInstall)?;
                keys.push(SelectedIntrospectParsedKey::Atom(name));
                false
            }
            SelectedIntrospectShape::KeyList => {
                let mut rejected = false;
                let visit = source
                    .ok_or(ResidentStatelessBifFailure::StaleRequest)?
                    .visit_list(usize::MAX, |item| {
                        let RegionSetListItem::Element(item) = item else {
                            rejected = true;
                            return false;
                        };
                        match item.as_atom() {
                            Ok(Some(name)) => {
                                keys.push(SelectedIntrospectParsedKey::Atom(name));
                                true
                            }
                            Ok(None) => {
                                let pin = item
                                    .with_tuple(|tuple| {
                                        if tuple.arity() != 2 {
                                            return None;
                                        }
                                        let dictionary = tuple
                                            .with_element(0, |tag| tag.as_atom())
                                            .ok()
                                            .and_then(Result::ok)
                                            .flatten()
                                            .is_some_and(|tag| tag.as_str() == "dictionary");
                                        dictionary.then(|| {
                                            tuple
                                                .with_element(1, |key| key.pin())
                                                .ok()
                                                .and_then(Result::ok)
                                        })?
                                    })
                                    .ok()
                                    .flatten()
                                    .flatten();
                                let Some(pin) = pin else {
                                    rejected = true;
                                    return false;
                                };
                                let key_pin = pins.len();
                                pins.push(pin);
                                keys.push(SelectedIntrospectParsedKey::DictionaryLookup {
                                    key_pin,
                                });
                                true
                            }
                            Err(_) => {
                                rejected = true;
                                false
                            }
                        }
                    })
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                if rejected || !matches!(visit, RegionSetListVisit::Proper { .. }) {
                    return Err(ResidentStatelessBifFailure::TerminalInstall);
                }
                true
            }
        };
        Ok(SelectedIntrospectParsedRequest {
            keys,
            pins,
            list_form,
            omit_absent_registered_name,
            debugger: match shape {
                SelectedIntrospectShape::Debugger(query) => Some(query),
                _ => None,
            },
        })
    }

    /// Capture the execution-state half of one selected process-info answer.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn selected_introspect_execution_snapshot(
        &self,
        process_bifs: &ProcessBifTable,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        parsed: &SelectedIntrospectParsedRequest,
        pins: &mut Vec<dreamvm_term::RegionSetPinnedTerm>,
        sensitive: bool,
        backtrace_depth: usize,
        suspended: bool,
    ) -> Result<SelectedIntrospectExecutionSnapshot, ResidentStatelessBifFailure> {
        if let Some(query) = parsed.debugger {
            return Ok(SelectedIntrospectExecutionSnapshot {
                debugger_plan: Some(self.prepare_debugger_inspection(
                    process_bifs,
                    scope,
                    query,
                    suspended,
                    pins,
                )?),
                current: None,
                current_location: None,
                frames: Vec::new(),
                backtrace: Vec::new(),
                stack_size: 0,
                catch_level: 0,
                dictionary: Vec::new(),
                label_pin: None,
                lookup_value_pins: Vec::new(),
            });
        }
        let (current, current_location, frames, backtrace) = {
            let (mut wants_current, mut wants_stacktrace, mut wants_backtrace) =
                (false, false, false);
            for key in &parsed.keys {
                let SelectedIntrospectParsedKey::Atom(name) = key else {
                    continue;
                };
                match name.as_str() {
                    "current_function" | "current_location" => wants_current = true,
                    "current_stacktrace" => wants_stacktrace = true,
                    "backtrace" => wants_backtrace = true,
                    _ => {}
                }
            }
            let capture_frames = wants_backtrace || (wants_stacktrace && backtrace_depth != 0);
            let current_needed = wants_current || capture_frames;

            let current_module = self
                .dispatch_module
                .as_ref()
                .map(ExecutionModuleOwner::dispatch_borrow)
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let (current, current_location, fallback_call_stack_idx) = if current_needed {
                if self.hibernate_park == Some(HibernateParkKind::Mfa) {
                    (
                        Some((
                            erly_symbols::Atom::known("erlang"),
                            erly_symbols::Atom::known("hibernate"),
                            3,
                        )),
                        None,
                        None,
                    )
                } else if !current_module.is_native_process_entry()
                    && let Some(function) = current_module.function_at_ip(self.ip)
                {
                    let location = current_module
                        .location_at_ip_for_function(self.ip, function)
                        .map(|loc| (loc.file, loc.line));
                    (
                        Some((
                            current_module.atom(current_module.name).atom().clone(),
                            current_module.atom(function.name).atom().clone(),
                            function.arity,
                        )),
                        location,
                        None,
                    )
                } else {
                    let mut found = None;
                    let mut active_module = None;
                    for (idx, frame) in self.call_stack.iter().enumerate().rev() {
                        let module = match &frame.return_module {
                            Some(owner) => {
                                active_module = Some(owner.dispatch_borrow());
                                active_module
                                    .as_ref()
                                    .expect("a return owner was installed")
                            }
                            None => active_module.as_ref().unwrap_or(&current_module),
                        };
                        if frame.return_ip == TAIL_TRACE_RETURN_SENTINEL
                            || frame.return_ip == APPLY_FUN_RETURN_SENTINEL
                            || module.is_native_process_entry()
                        {
                            continue;
                        }
                        if let Some(function) = module.function_at_ip(frame.return_ip) {
                            let line_ip = frame.return_ip.saturating_sub(1);
                            let location = module
                                .location_at_ip_for_function(line_ip, function)
                                .map(|loc| (loc.file, loc.line));
                            found = Some((
                                Some((
                                    module.atom(module.name).atom().clone(),
                                    module.atom(function.name).atom().clone(),
                                    function.arity,
                                )),
                                location,
                                Some(idx),
                            ));
                            break;
                        }
                    }
                    found.unwrap_or_else(|| {
                        let mfa = current_module.function_at_ip(self.ip).map(|function| {
                            (
                                current_module.atom(current_module.name).atom().clone(),
                                current_module.atom(function.name).atom().clone(),
                                function.arity,
                            )
                        });
                        (mfa, None, None)
                    })
                }
            } else {
                (None, None, None)
            };

            let cap = if capture_frames {
                backtrace_depth.max(dreamvm_error::DEFAULT_BACKTRACE_SIZE)
            } else {
                0
            };
            let mut captured_frames = Vec::new();
            if capture_frames {
                captured_frames
                    .try_reserve_exact(cap)
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                if self.hibernate_park != Some(HibernateParkKind::Mfa)
                    && let Some(frame) = current.clone()
                {
                    captured_frames.push(frame);
                }
                let mut active_module = None;
                for (idx, frame) in self.call_stack.iter().enumerate().rev() {
                    if self.hibernate_park == Some(HibernateParkKind::Mfa) {
                        break;
                    }
                    if captured_frames.len() == cap {
                        break;
                    }
                    let module = match &frame.return_module {
                        Some(owner) => {
                            active_module = Some(owner.dispatch_borrow());
                            active_module
                                .as_ref()
                                .expect("a return owner was installed")
                        }
                        None => active_module.as_ref().unwrap_or(&current_module),
                    };
                    if Some(idx) == fallback_call_stack_idx {
                        continue;
                    }
                    if frame.return_ip == TAIL_TRACE_RETURN_SENTINEL
                        || frame.return_ip == APPLY_FUN_RETURN_SENTINEL
                        || module.is_native_process_entry()
                    {
                        continue;
                    }
                    if let Some(function) = module.function_at_ip(frame.return_ip) {
                        captured_frames.push((
                            module.atom(module.name).atom().clone(),
                            module.atom(function.name).atom().clone(),
                            function.arity,
                        ));
                    }
                }
            }

            // Build the textual prefix before boot-tail normalization, exactly
            // as the existing backtrace projection does.
            let mut backtrace = Vec::new();
            if wants_backtrace {
                for (module, function, arity) in captured_frames
                    .iter()
                    .take(dreamvm_error::DEFAULT_BACKTRACE_SIZE)
                {
                    use std::io::Write;
                    writeln!(
                        &mut backtrace,
                        "{}:{}/{}",
                        module.as_str(),
                        function.as_str(),
                        arity
                    )
                    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
                }
            }

            let frames = if wants_stacktrace {
                if backtrace_depth != 0 {
                    normalize_captured_boot_tail(
                        &mut captured_frames,
                        cap,
                        |(module, function, arity),
                         expected_module,
                         expected_function,
                         expected_arity| {
                            module.as_str() == expected_module
                                && function.as_str() == expected_function
                                && i64::from(*arity) == expected_arity
                        },
                        |function, arity| {
                            (Atom::known("init"), Atom::known(function), arity as u32)
                        },
                    );
                }
                captured_frames.truncate(backtrace_depth);
                captured_frames
            } else {
                Vec::new()
            };
            // A parked external BIF reports its selected export as current,
            // while stack frames keep the original caller PC and call stack.
            let (current, current_location) = if wants_current {
                if let Some((target, _)) = self.inspected_stateless_bif_call()? {
                    let (mod_name, func_name, arity) = match target {
                        ResidentBifTarget::Stateless(bif) => {
                            let entry = self
                                .bif_table
                                .as_ref()
                                .and_then(|table| table.entry_view(bif))
                                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                            (entry.module, entry.function, entry.arity)
                        }
                        other => {
                            let (m, f, a) = other
                                .inspected_mfa()
                                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
                            (m, f, a as u32)
                        }
                    };
                    (
                        Some((
                            Atom::from_utf8(mod_name.as_bytes())
                                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?,
                            Atom::from_utf8(func_name.as_bytes())
                                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?,
                            arity,
                        )),
                        None,
                    )
                } else if let Some((entry, _)) = self.inspected_process_bif_prebody(process_bifs)? {
                    (
                        Some((
                            Atom::from_utf8(entry.module.as_bytes())
                                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?,
                            Atom::from_utf8(entry.function.as_bytes())
                                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?,
                            entry.arity,
                        )),
                        None,
                    )
                } else if let Some(mfa) = self.resident_yielding_bif_scheduling_mfa() {
                    (Some((mfa.module, mfa.function, mfa.arity)), None)
                } else if self
                    .gates
                    .paid_call_source()
                    .as_ref()
                    .is_some_and(|source| source.ip == self.ip)
                {
                    match current_module.instructions.get(self.ip) {
                        Some(
                            Instruction::CallExt { dest, .. }
                            | Instruction::CallExtOnly { dest, .. },
                        ) => (
                            Some((
                                current_module.atom(dest.module).atom().clone(),
                                current_module.atom(dest.function).atom().clone(),
                                dest.arity,
                            )),
                            None,
                        ),
                        _ => (current, current_location),
                    }
                } else {
                    (current, current_location)
                }
            } else {
                (current, current_location)
            };
            (current, current_location, frames, backtrace)
        };
        let dictionary =
            prepare_process_dictionary_introspection(&self.pdict, scope, parsed, pins, sensitive)?;
        Ok(SelectedIntrospectExecutionSnapshot {
            debugger_plan: None,
            current,
            current_location,
            frames,
            backtrace,
            stack_size: self.stack_words,
            catch_level: self.catch_stack.len(),
            dictionary: dictionary.dictionary,
            label_pin: dictionary.label_pin,
            lookup_value_pins: dictionary.lookup_value_pins,
        })
    }
}
