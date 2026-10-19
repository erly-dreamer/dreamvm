//! Authored atomic-loading inputs retained by the selected call holder.

use super::{
    AtomicLoadInput, CodeServiceHandle, CodeServiceOperation, ResidentStatelessBifFailure,
};
use dreamvm_term::{OwnedTerm, OwnedTermRolePath, PreparedTermBuildPlan};
use erly_symbols::Atom;

pub(super) enum AtomicLoadPart {
    Module {
        module: Atom,
    },
    Binary {
        module: Atom,
        bytes: Vec<u8>,
        binary_len: usize,
    },
}

pub(super) enum AtomicLoadInvalid {
    Element,
    Partition { tail_depth: usize },
}

pub(super) struct AtomicLoadInputs {
    pub(super) parts: Vec<AtomicLoadPart>,
    pub(super) invalid: Option<AtomicLoadInvalid>,
}

pub(super) struct AtomicLoadContext {
    pub(super) service: CodeServiceHandle,
    pub(super) caller: dreamvm_term::Pid,
    pub(super) code: std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

pub(super) struct AtomicLoadCall {
    code: std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    frame_ip: Option<usize>,
    pub(super) service: CodeServiceHandle,
    pub(super) caller: dreamvm_term::Pid,
    pub(super) inputs: AtomicLoadInputs,
    pub(super) cursor: dreamvm_term::ExecutionWord,
    pub(super) head: dreamvm_term::ExecutionWord,
    pub(super) depth: usize,
    pub(super) head_pending: bool,
    pub(super) pending_part: Option<AtomicLoadPart>,
    pub(super) scan_done: bool,
    pub(super) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    pub(super) source: Option<OwnedTerm>,
    pub(super) error_build: Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>,
}

pub(super) struct AtomicLoadCallOwner(Box<[AtomicLoadCall; 1]>);

impl AtomicLoadCallOwner {
    pub(super) fn prepare(
        service: CodeServiceHandle,
        caller: dreamvm_term::Pid,
        inputs: AtomicLoadInputs,
        cursor: dreamvm_term::ExecutionWord,
        nil: dreamvm_term::ExecutionWord,
        code: std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    ) -> Result<Self, ResidentStatelessBifFailure> {
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if storage.capacity() != 1 {
            return Err(ResidentStatelessBifFailure::HolderAllocation);
        }
        storage.push(AtomicLoadCall {
            code,
            frame_ip: None,
            service,
            caller,
            inputs,
            cursor,
            head: nil,
            depth: 0,
            head_pending: false,
            pending_part: None,
            scan_done: false,
            detach: None,
            source: None,
            error_build: None,
        });
        let storage = storage
            .into_boxed_slice()
            .try_into()
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        Ok(Self(storage))
    }
}

impl std::ops::Deref for AtomicLoadCallOwner {
    type Target = AtomicLoadCall;
    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl std::ops::DerefMut for AtomicLoadCallOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

impl AtomicLoadCall {
    pub(super) fn frame_scan_work(&self) -> usize {
        if self.inputs.invalid.is_some() && self.frame_ip.is_none() {
            self.code.module().instructions.len().saturating_mul(128)
        } else {
            0
        }
    }

    pub(super) fn prepare_frame_location(&mut self) -> Result<usize, ResidentStatelessBifFailure> {
        if self.inputs.invalid.is_some() && self.frame_ip.is_none() {
            let partition = matches!(
                self.inputs.invalid,
                Some(AtomicLoadInvalid::Partition { .. })
            );
            self.frame_ip = Some(self.resolve_error_ip(partition)?);
        }
        Ok(self
            .frame_ip
            .and_then(|ip| self.code.module().line_map.location_at_ip_borrowed(ip))
            .map_or(0, |(file, _)| file.len().saturating_mul(128)))
    }

    fn resolve_error_ip(&self, partition: bool) -> Result<usize, ResidentStatelessBifFailure> {
        let module = self.code.module();
        let name = if partition {
            "partition_load"
        } else {
            "atomic_load"
        };
        let arity = if partition { 3 } else { 1 };
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == arity
                    && self
                        .code
                        .atom(function.name)
                        .is_some_and(|atom| atom.atom().as_str() == name)
            })
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let mut selected = None;
        let mut in_function = false;
        for (ip, instruction) in module.instructions.iter().enumerate() {
            if let dreamvm_ir::Instruction::FuncInfo {
                function: candidate,
                arity: candidate_arity,
                ..
            } = instruction
            {
                in_function = *candidate == function.name && *candidate_arity == arity;
            }
            let matches = if partition {
                matches!(instruction, dreamvm_ir::Instruction::FuncInfo {
                    function: candidate, arity: 3, ..
                } if *candidate == function.name)
            } else {
                in_function
                    && match instruction {
                        dreamvm_ir::Instruction::CallExt { dest, .. }
                        | dreamvm_ir::Instruction::CallExtOnly { dest, .. } => {
                            dest.arity == 2
                                && self
                                    .code
                                    .atom(dest.module)
                                    .is_some_and(|atom| atom.atom().as_str() == "erlang")
                                && self
                                    .code
                                    .atom(dest.function)
                                    .is_some_and(|atom| atom.atom().as_str() == "error")
                        }
                        _ => false,
                    }
            };
            if matches && selected.replace(ip).is_some() {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
        }
        let ip = selected.ok_or(ResidentStatelessBifFailure::Dispatch)?;
        Ok(ip)
    }

    pub(super) fn root_count(&self) -> usize {
        self.detach.as_ref().map_or(2, |detach| {
            detach
                .root_count()
                .checked_add(2)
                .expect("atomic-load root count fits usize")
        })
    }

    pub(super) fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut dreamvm_term::ExecutionWord),
    ) {
        visit(&mut self.cursor);
        visit(&mut self.head);
        if let Some(detach) = self.detach.as_mut() {
            detach.visit_roots_mut(visit);
        }
    }

    pub(super) fn advance_input(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        byte_budget: usize,
        charged: &mut usize,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        use dreamvm_term::RegionSetResidentListCell;
        if self.scan_done {
            return Ok(true);
        }
        *charged = charged.saturating_add(self.depth.saturating_add(1).saturating_mul(4));
        if !self.head_pending {
            match scope
                .project_list_cell_into(&mut self.cursor, &mut self.head)
                .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
            {
                RegionSetResidentListCell::Nil => {
                    self.scan_done = true;
                    return Ok(true);
                }
                RegionSetResidentListCell::Improper => {
                    self.inputs.invalid = Some(AtomicLoadInvalid::Partition {
                        tail_depth: self.depth,
                    });
                    self.scan_done = true;
                    return Ok(true);
                }
                RegionSetResidentListCell::Cons => self.head_pending = true,
            }
        }
        if self.pending_part.is_none() {
            let context = dreamvm_process::ProcessTermContext::new(scope);
            self.pending_part =
                super::selected_atomic_load_input::decode_part(&context, self.head, |work| {
                    *charged = charged.saturating_add(work)
                })?;
            if self.pending_part.is_none() {
                self.inputs.invalid = Some(AtomicLoadInvalid::Element);
                self.scan_done = true;
                return Ok(true);
            }
        }
        if let Some(AtomicLoadPart::Binary {
            bytes, binary_len, ..
        }) = self.pending_part.as_mut()
        {
            let remaining = binary_len
                .checked_sub(bytes.len())
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let len = remaining.min(byte_budget.max(1));
            if len != 0 {
                *charged = charged.saturating_add(len);
                let context = dreamvm_process::ProcessTermContext::new(scope);
                super::with_selected_resident_term(&context, self.head, |item| {
                    item.with_tuple_element(2, |binary| {
                        binary
                            .with_binary_window(bytes.len(), len, |chunk| {
                                bytes.extend_from_slice(chunk)
                            })
                            .map_err(|_| ())?
                            .ok_or(())
                    })
                    .map_err(|_| ())?
                    .ok_or(())?
                })
                .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?;
            }
            if bytes.len() != *binary_len {
                return Ok(false);
            }
        }
        self.inputs
            .parts
            .try_reserve(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        self.inputs.parts.push(
            self.pending_part
                .take()
                .expect("the current item remains prepared"),
        );
        self.depth = self
            .depth
            .checked_add(1)
            .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
        self.head = scope.nil();
        self.head_pending = false;
        Ok(false)
    }

    pub(super) fn prepare_completion(
        &mut self,
    ) -> Result<Option<dreamvm_error::TrapFuture>, ResidentStatelessBifFailure> {
        let source = self
            .source
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if let Some(invalid) = self.inputs.invalid.as_ref() {
            if self.error_build.is_some() {
                return Ok(None);
            }
            let mut paths = Vec::new();
            let partition = matches!(
                self.inputs.invalid,
                Some(AtomicLoadInvalid::Partition { .. })
            );
            let count = if partition {
                self.inputs
                    .parts
                    .len()
                    .checked_add(1)
                    .ok_or(ResidentStatelessBifFailure::HolderAllocation)?
            } else {
                1
            };
            paths
                .try_reserve_exact(count)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            match invalid {
                AtomicLoadInvalid::Element => paths.push(OwnedTermRolePath::root()),
                AtomicLoadInvalid::Partition { tail_depth } => {
                    paths.push(OwnedTermRolePath::root());
                    let mut tail_path = OwnedTermRolePath::root();
                    let mut current_depth = 0usize;
                    for depth in 0..self.inputs.parts.len() {
                        while current_depth < depth {
                            tail_path = tail_path
                                .cons_tail()
                                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                            current_depth += 1;
                        }
                        let head = tail_path
                            .cons_head()
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                        paths.push(head);
                    }
                    while current_depth < *tail_depth {
                        tail_path = tail_path
                            .cons_tail()
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                        current_depth += 1;
                    }
                    paths[0] = tail_path;
                }
            }
            let roles = source
                .clone()
                .select_same_backing_roles(paths.into_boxed_slice())
                .map_err(|failure| {
                    if matches!(
                        failure.rejection,
                        dreamvm_term::OwnedTermRoleSelectionRejection::Storage
                    ) {
                        ResidentStatelessBifFailure::HolderAllocation
                    } else {
                        ResidentStatelessBifFailure::ForeignOperand
                    }
                })?
                .into_roles();
            let mut binary_parts = Vec::new();
            binary_parts
                .try_reserve_exact(self.inputs.parts.len())
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            binary_parts.extend(
                self.inputs
                    .parts
                    .iter()
                    .map(|part| matches!(part, AtomicLoadPart::Binary { .. })),
            );
            let ip = self
                .frame_ip
                .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
            let location = if let Some((file, line)) =
                self.code.module().line_map.location_at_ip_borrowed(ip)
            {
                let mut copied = String::new();
                copied
                    .try_reserve_exact(file.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                copied.push_str(file);
                Some(dreamvm_ir::ResolvedLocation { file: copied, line })
            } else {
                None
            };
            let plan =
                PreparedTermBuildPlan::build(count, move |builder, roots| {
                    let first =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let mut args = builder.nil()?;
                    if partition {
                        let mut binaries = builder.nil()?;
                        let mut modules = builder.nil()?;
                        for (index, binary) in binary_parts.into_iter().enumerate() {
                            let item = builder.existing(roots.get(index + 1).ok_or(
                                dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                            )?)?;
                            if binary {
                                binaries = builder.cons(item, binaries)?;
                            } else {
                                modules = builder.cons(item, modules)?;
                            }
                        }
                        args = builder.cons(modules, args)?;
                        args = builder.cons(binaries, args)?;
                    }
                    args = builder.cons(first, args)?;
                    let reason = builder.atom(Atom::known("function_clause"))?;
                    let module = builder.atom(Atom::from_utf8(b"code").map_err(|_| {
                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm
                    })?)?;
                    let function = builder.atom(
                        Atom::from_utf8(if partition {
                            b"partition_load"
                        } else {
                            b"atomic_load"
                        })
                        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let mut location_term = builder.nil()?;
                    if let Some(location) = location {
                        let line_key = builder.atom(Atom::known("line"))?;
                        let line = builder.small(i64::from(location.line))?;
                        let line = builder.tuple(&[line_key, line])?;
                        location_term = builder.cons(line, location_term)?;
                        let file_key = builder.atom(Atom::known("file"))?;
                        let mut file = builder.nil()?;
                        for character in location.file.chars().rev() {
                            let character = builder.small(i64::from(u32::from(character)))?;
                            file = builder.cons(character, file)?;
                        }
                        let file = builder.tuple(&[file_key, file])?;
                        location_term = builder.cons(file, location_term)?;
                    }
                    let frame = builder.tuple(&[module, function, args, location_term])?;
                    let result = builder.tuple(&[reason, frame])?;
                    builder.select_result(result)
                })
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            self.error_build = Some((roles, plan));
            return Ok(None);
        }
        let mut paths = Vec::new();
        let binaries = self
            .inputs
            .parts
            .iter()
            .filter(|part| matches!(part, AtomicLoadPart::Binary { .. }))
            .count();
        paths
            .try_reserve_exact(binaries)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if binaries > 0 {
            let mut tail_path = OwnedTermRolePath::root();
            let mut current_depth = 0usize;
            for (depth, part) in self.inputs.parts.iter().enumerate() {
                if let AtomicLoadPart::Binary { .. } = part {
                    while current_depth < depth {
                        tail_path = tail_path
                            .cons_tail()
                            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                        current_depth += 1;
                    }
                    let filename = tail_path
                        .cons_head()
                        .and_then(|head| head.tuple_field(1))
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                    paths.push(filename);
                }
            }
        }
        let mut filenames = if paths.is_empty() {
            Vec::new().into_iter()
        } else {
            source
                .clone()
                .select_same_backing_roles(paths.into_boxed_slice())
                .map_err(|failure| {
                    if matches!(
                        failure.rejection,
                        dreamvm_term::OwnedTermRoleSelectionRejection::Storage
                    ) {
                        ResidentStatelessBifFailure::HolderAllocation
                    } else {
                        ResidentStatelessBifFailure::ForeignOperand
                    }
                })?
                .into_roles()
                .into_iter()
        };
        let mut inputs = Vec::new();
        inputs
            .try_reserve_exact(self.inputs.parts.len())
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        for part in std::mem::take(&mut self.inputs.parts) {
            inputs.push(match part {
                AtomicLoadPart::Module { module } => AtomicLoadInput::Module(module),
                AtomicLoadPart::Binary { module, bytes, .. } => AtomicLoadInput::Binary {
                    module,
                    filename: dreamvm_code_server::LoadedFilename::Term(
                        filenames
                            .next()
                            .expect("each binary retains one filename role"),
                    ),
                    bytes,
                },
            });
        }
        assert!(filenames.next().is_none());
        Ok(Some(self.service.submit(
            self.caller.clone(),
            CodeServiceOperation::AtomicLoad(inputs),
        )))
    }
}

/// Immutable authored inputs and partial outputs withdrawn from a cancelled call.
/// No cursor, head, frame coordinate or resumable detach session leaves its owner.
pub(super) struct AtomicLoadCancellation {
    code: std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    service: CodeServiceHandle,
    inputs: AtomicLoadInputs,
    pending_part: Option<AtomicLoadPart>,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    source: Option<OwnedTerm>,
    error_build: Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>,
}

impl AtomicLoadCallOwner {
    pub(super) fn into_cancellation(self) -> AtomicLoadCancellation {
        let [call] = *self.0;
        let AtomicLoadCall {
            code,
            frame_ip: _,
            service,
            caller: _,
            inputs,
            cursor: _,
            head: _,
            depth: _,
            head_pending: _,
            pending_part,
            scan_done: _,
            detach,
            source,
            error_build,
        } = call;
        AtomicLoadCancellation {
            code,
            service,
            inputs,
            pending_part,
            detach: detach.map(dreamvm_gc::ProcessOwnedTermCohortDetachSession::into_cancellation),
            source,
            error_build,
        }
    }
}

impl AtomicLoadCancellation {
    pub(super) fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        macro_rules! retire {
            ($value:expr) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($value)))
                {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        super::contain_inline_owned_drop(incident);
                    }
                }
            };
        }
        if let Some(detach) = self.detach {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| detach.retire())) {
                Ok(Ok(())) => {}
                Ok(Err(incident)) | Err(incident) => {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        super::contain_inline_owned_drop(incident);
                    }
                }
            }
        }
        retire!(self.source);
        if let Some((values, plan)) = self.error_build {
            for value in values {
                retire!(value);
            }
            retire!(plan);
        }
        retire!(self.pending_part);
        for part in self.inputs.parts {
            retire!(part);
        }
        retire!(self.service);
        retire!(self.code);
        first.map_or(Ok(()), Err)
    }
}

pub(crate) struct AtomicLoadCallOwnerFlight {
    code: std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    frame_ip: Option<usize>,
    service: CodeServiceHandle,
    caller: dreamvm_term::Pid,
    inputs: AtomicLoadInputs,
    cursor: dreamvm_term::ExecutionWord,
    head: dreamvm_term::ExecutionWord,
    depth: usize,
    head_pending: bool,
    pending_part: Option<AtomicLoadPart>,
    scan_done: bool,
    detach: crate::resident_owner_transfer::Flight<
        Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    >,
    source: Option<OwnedTerm>,
    error_build:
        crate::resident_owner_transfer::Flight<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
}
impl crate::resident_owner_transfer::Custody for AtomicLoadCall {
    type Flight = AtomicLoadCallOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
        crate::resident_owner_transfer::Forward<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<
            Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
        >,
        crate::resident_owner_transfer::Inverse<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
    );
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (detach_forward, detach_inverse) = <Option<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        > as crate::resident_owner_transfer::Custody>::prepare(
            &self.detach, scope, lease
        )?;
        let (error_build_forward, error_build_inverse) = <Option<(
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
        )> as crate::resident_owner_transfer::Custody>::prepare(
            &self.error_build, scope, lease
        )?;
        Ok((
            (detach_forward, error_build_forward),
            (detach_inverse, error_build_inverse),
        ))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let detach_storage = <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.detach, scope, lease)?;
        let error_build_storage = <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.error_build, scope, lease)?;
        Ok((detach_storage, error_build_storage))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::validate_restore(&source.detach, scope, lease)?;
        <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::validate_restore(&source.error_build, scope, lease)?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (detach_storage, error_build_storage) = storage;
        let AtomicLoadCall {
            code,
            frame_ip,
            service,
            caller,
            inputs,
            cursor,
            head,
            depth,
            head_pending,
            pending_part,
            scan_done,
            detach,
            source,
            error_build,
        } = self;
        AtomicLoadCallOwnerFlight { code, frame_ip, service, caller, inputs, cursor, head, depth, head_pending, pending_part, scan_done, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::withdraw(detach, detach_storage), source, error_build: <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::withdraw(error_build, error_build_storage) }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (detach_storage, error_build_storage) = storage;
        let AtomicLoadCallOwnerFlight {
            code,
            frame_ip,
            service,
            caller,
            inputs,
            cursor,
            head,
            depth,
            head_pending,
            pending_part,
            scan_done,
            detach,
            source,
            error_build,
        } = source;
        AtomicLoadCall { code, frame_ip, service, caller, inputs, cursor, head, depth, head_pending, pending_part, scan_done, detach: <Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession> as crate::resident_owner_transfer::Custody>::restore(detach, detach_storage), source, error_build: <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::restore(error_build, error_build_storage) }
    }
}

pub(crate) struct AtomicLoadCallOwnerOwnerFlight(
    crate::resident_owner_transfer::Flight<Box<[AtomicLoadCall; 1]>>,
);
impl crate::resident_owner_transfer::Custody for AtomicLoadCallOwner {
    type Flight = AtomicLoadCallOwnerOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<Box<[AtomicLoadCall; 1]>>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<Box<[AtomicLoadCall; 1]>>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (f0_forward, f0_inverse) =
            <Box<[AtomicLoadCall; 1]> as crate::resident_owner_transfer::Custody>::prepare(
                &self.0, scope, lease,
            )?;
        Ok(((f0_forward,), (f0_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let f0_storage =
            <Box<[AtomicLoadCall; 1]> as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.0, scope, lease,
            )?;
        Ok((f0_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Box<[AtomicLoadCall; 1]> as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.0, scope, lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (f0_storage,) = storage;
        let AtomicLoadCallOwner(f0) = self;
        AtomicLoadCallOwnerOwnerFlight(
            <Box<[AtomicLoadCall; 1]> as crate::resident_owner_transfer::Custody>::withdraw(
                f0, f0_storage,
            ),
        )
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (f0_storage,) = storage;
        let AtomicLoadCallOwnerOwnerFlight(f0) = source;
        AtomicLoadCallOwner(
            <Box<[AtomicLoadCall; 1]> as crate::resident_owner_transfer::Custody>::restore(
                f0, f0_storage,
            ),
        )
    }
}

pub(crate) struct AtomicLoadCancellationOwnerFlight {
    code: std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    service: CodeServiceHandle,
    inputs: AtomicLoadInputs,
    pending_part: Option<AtomicLoadPart>,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    source: Option<OwnedTerm>,
    error_build:
        crate::resident_owner_transfer::Flight<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
}
impl crate::resident_owner_transfer::Custody for AtomicLoadCancellation {
    type Flight = AtomicLoadCancellationOwnerFlight;
    type Forward = (
        crate::resident_owner_transfer::Forward<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
    );
    type Inverse = (
        crate::resident_owner_transfer::Inverse<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>>,
    );
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (error_build_forward, error_build_inverse) = <Option<(
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
        )> as crate::resident_owner_transfer::Custody>::prepare(
            &self.error_build, scope, lease
        )?;
        Ok(((error_build_forward,), (error_build_inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let error_build_storage = <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::prepare_restore(&source.error_build, scope, lease)?;
        Ok((error_build_storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::validate_restore(&source.error_build, scope, lease)?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (error_build_storage,) = storage;
        let AtomicLoadCancellation {
            code,
            service,
            inputs,
            pending_part,
            detach,
            source,
            error_build,
        } = self;
        AtomicLoadCancellationOwnerFlight { code, service, inputs, pending_part, detach, source, error_build: <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::withdraw(error_build, error_build_storage) }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (error_build_storage,) = storage;
        let AtomicLoadCancellationOwnerFlight {
            code,
            service,
            inputs,
            pending_part,
            detach,
            source,
            error_build,
        } = source;
        AtomicLoadCancellation { code, service, inputs, pending_part, detach, source, error_build: <Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)> as crate::resident_owner_transfer::Custody>::restore(error_build, error_build_storage) }
    }
}
