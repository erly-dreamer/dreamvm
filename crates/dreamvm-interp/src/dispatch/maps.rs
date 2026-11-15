//! Map opcode handlers on the dispatcher.

use crate::resident::lexical::resolve_lexical_semantic_operand;
use crate::resident::stateless_prepare::FittingMapUpdate;
use crate::*;
use dreamvm_term::{
    ActivatedInlineMapQuery, ActivatedInlineMapValue,
    RegionSetInlineMapKey as ResidentInlineMapKey,
    RegionSetInlineMapQuery as ResidentInlineMapQuery,
};

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    /// `true` when a CallExt targets `maps:iterator/2` with a *fun* `Order`
    /// argument -- the higher-order form that must run on the maps HO table.
    ///
    /// `maps:iterator/2` is registered in two places: the regular `bif_table`
    /// (the atom-Order forms `undefined`/`ordered`/`reversed`, which need no
    /// process context) and the maps HO table (the fun-comparator form, which
    /// sorts the keys by calling the comparator via `apply_fun`). The regular
    /// `bif_table` lookup wins by position, so without this guard a fun-Order
    /// call would hit the non-HO BIF (which has no process context to evaluate
    /// the comparator and raises `badarg`). This predicate lets the CallExt /
    /// CallExtOnly `Some(bif_ref)` arms fall through to the maps HO fallback
    /// (Fallback 2b) when the second argument is a fun -- mirroring OTP's
    /// `iterator(M, CmpFun) when is_map(M), is_function(CmpFun, 2)` clause
    /// (`lib/stdlib/src/maps.erl`).
    ///
    /// The arity-2 / non-fun cases (atom Order, or a non-fun non-atom that must
    /// raise `badarg`) stay on the regular BIF fast path; only a `Repr::Fun`
    /// second argument is routed away.
    pub(crate) fn is_maps_iterator_fun_order(&self, module: &str, func: &str, arity: u32) -> bool {
        if module != "maps" || func != "iterator" || arity != 2 {
            return false;
        }

        {
            let Some(terms) = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context) else {
                return false;
            };
            with_selected_resident_term(terms, self.process.x_regs[1], |order| {
                order.callable_arity().map_err(|_| ())
            })
            .ok()
            .flatten()
            .is_some()
        }
    }

    /// Whether no resumable map or lexical state exists, so an inline query
    /// may run beside the engine without disturbing it.
    fn inline_map_query_admitted(&self) -> bool {
        self.process.resident_get_map_elements.is_none()
            && self.process.resident_lexical_semantic.identity().is_none()
            && self.proc_ctx.as_deref().is_some_and(|ctx| {
                ctx.term_context.is_some()
                    && self
                        .cur_module
                        .activated_module()
                        .belongs_to_vm(ctx.services.identity_domain())
                    && ctx.lexical_semantics.as_ref().is_none_or(|semantic| {
                        semantic.workspace.is_clear()
                            && !semantic.workspace.has_instruction_barrier()
                    })
            })
    }

    /// Decide one key against a resident map inside a single read loan.
    ///
    /// `None` leaves the question to the resumable engine. The call borrows
    /// the dispatcher immutably, so an undecided attempt cannot have created a
    /// holder, barrier, root or debit.
    fn inline_map_query(
        &self,
        map: &Operand,
        key: &Operand,
    ) -> Result<Option<ResidentInlineMapQuery>, InterpError> {
        let Some(ctx) = self.proc_ctx.as_deref() else {
            return Ok(None);
        };
        let Some(terms) = ctx.term_context else {
            return Ok(None);
        };
        self.process.inline_map_query_with(
            map,
            key,
            self.cur_module.activated_module(),
            terms,
            Some(ctx.atom_table),
        )
    }

    fn inline_bool_word(&self, value: bool) -> Option<ProcessWord> {
        let ctx = self.proc_ctx.as_deref()?;
        if let Some(atom) = ctx.atom_table.existing_bool(value) {
            return ctx.term_context?.atom_word(atom).ok();
        }
        let atom = ctx
            .atom_table
            .existing(if value { "true" } else { "false" })?;
        ctx.term_context?.atom_word(&atom).ok()
    }

    /// A word for an operand whose value is already resident or immediate.
    fn inline_operand_word(&self, operand: &Operand) -> Result<Option<ProcessWord>, InterpError> {
        if let Some(word) = resident_lexical_word(operand, &*self.process)? {
            return Ok(Some(word));
        }
        let Some(ctx) = self.proc_ctx.as_deref() else {
            return Ok(None);
        };
        let Some(terms) = ctx.term_context else {
            return Ok(None);
        };
        Ok(
            match selected_exact_probe(
                operand,
                &*self.process,
                self.cur_module.activated_module(),
                terms,
            )? {
                LexicalExactProbe::Immediate(LexicalExactImmediate::Small(value)) => {
                    terms.small_word(value).ok()
                }
                LexicalExactProbe::Immediate(LexicalExactImmediate::Atom(atom)) => ctx
                    .atom_table
                    .existing(atom.as_str())
                    .and_then(|index| terms.atom_word(&index).ok()),
                LexicalExactProbe::Immediate(LexicalExactImmediate::Nil) => {
                    Some(self.process.nil_word)
                }
                _ => None,
            },
        )
    }

    /// Settle a value-returning map query BIF inline, or decline untouched.
    ///
    /// Presence queries settle both ways. A value query settles only when
    /// the value is an owner-resident word; `badkey`, a Store-held value and
    /// every undecided case keep the engine's settlement.
    fn try_inline_map_query_bif(
        &mut self,
        operation: ResidentMapQueryBifOperation,
        operands: &[Operand],
        destination: Register,
        site: ResidentStatelessBifSite,
    ) -> Result<Option<DispatchStep>, InterpError> {
        if matches!(
            operation,
            ResidentMapQueryBifOperation::MapsFind | ResidentMapQueryBifOperation::MapsTake
        ) || !self.inline_map_query_admitted()
        {
            return Ok(None);
        }
        let Some(query) = self.inline_map_query(&operands[1], &operands[0])? else {
            return Ok(None);
        };
        let word = match (operation, query) {
            (
                ResidentMapQueryBifOperation::ErlangIsMapKey
                | ResidentMapQueryBifOperation::MapsIsKey,
                ResidentInlineMapQuery::Present(_),
            ) => self.inline_bool_word(true),
            (
                ResidentMapQueryBifOperation::ErlangIsMapKey
                | ResidentMapQueryBifOperation::MapsIsKey,
                ResidentInlineMapQuery::Absent,
            ) => self.inline_bool_word(false),
            (
                ResidentMapQueryBifOperation::ErlangMapGet
                | ResidentMapQueryBifOperation::MapsGet
                | ResidentMapQueryBifOperation::MapsGetDefault,
                ResidentInlineMapQuery::Present(Some(word)),
            ) => Some(word),
            (ResidentMapQueryBifOperation::MapsGetDefault, ResidentInlineMapQuery::Absent) => {
                self.inline_operand_word(&operands[2])?
            }
            _ => None,
        };
        let Some(word) = word else {
            return Ok(None);
        };
        self.process.write_process_word(destination, word)?;
        if matches!(
            site,
            ResidentStatelessBifSite::CallExtOnly | ResidentStatelessBifSite::TailApply
        ) {
            self.tail_return_step().map(Some)
        } else {
            self.process.ip += 1;
            Ok(Some(DispatchStep::Continue))
        }
    }

    fn selected_has_map_fields(
        &mut self,
        fail: Label,
        map: &Operand,
        keys: &[Operand],
    ) -> Result<(), InterpError> {
        if keys.is_empty() {
            if matches!(
                self.selected_operand_class(map)?,
                LexicalTermClass::Map { .. }
            ) {
                self.process.ip = self
                    .process
                    .ip
                    .checked_add(1)
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                return Ok(());
            }
            if fail != Label::NO_FAIL {
                self.process.ip = resolve_label(&self.cur_module, fail)
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?;
                return Ok(());
            }
            let owner = self.cur_module.owner().dispatch_borrow();
            return Err(self
                .process
                .request_tagged_operand_error_materialization(map, owner, "badmatch")
                .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed));
        }
        if self.inline_map_query_admitted() {
            let mut decided = true;
            let mut missing = false;
            for key in keys {
                match self.inline_map_query(map, key)? {
                    Some(ResidentInlineMapQuery::Present(_)) => {}
                    Some(ResidentInlineMapQuery::Absent) => {
                        missing = true;
                        break;
                    }
                    _ => {
                        decided = false;
                        break;
                    }
                }
            }
            if decided && (!missing || fail != Label::NO_FAIL) {
                self.process.ip = if missing {
                    resolve_label(&self.cur_module, fail)?
                } else {
                    self.process.ip + 1
                };
                return Ok(());
            }
        }
        let ip = self.process.ip;
        let owner = self.cur_module.owner().dispatch_borrow();
        let fail_ip = if fail == Label::NO_FAIL {
            None
        } else {
            Some(
                resolve_label(&self.cur_module, fail)
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?,
            )
        };
        if self.process.resident_get_map_elements.is_none() {
            let role_count = keys
                .len()
                .checked_add(1)
                .ok_or(GetMapElementsSettlementFailure::Allocation)?;
            let mut resident_coordinates = Vec::new();
            resident_coordinates
                .try_reserve_exact(role_count)
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            let mut activated_values = Vec::new();
            activated_values
                .try_reserve_exact(role_count)
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            let mut admit_operand = |operand: &Operand| -> Result<(), InterpError> {
                match operand {
                    Operand::Register(register) => {
                        self.process.resident_process_word(*register)?;
                        if !resident_coordinates.contains(register) {
                            resident_coordinates.push(*register);
                        }
                    }
                    Operand::Literal(value) => {
                        if owner.activated_module().operand(value).is_err() {
                            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
                        }
                        if !activated_values.contains(value.as_ref()) {
                            activated_values.push(**value);
                        }
                    }
                }
                Ok(())
            };
            admit_operand(map)?;
            for key in keys {
                admit_operand(key)?;
            }
            let locus = |operand: &Operand| -> Result<ResidentMapUpdateOperandLocus, InterpError> {
                match operand {
                    Operand::Register(register) => resident_coordinates
                        .iter()
                        .position(|candidate| candidate == register)
                        .map(ResidentMapUpdateOperandLocus::Resident)
                        .ok_or_else(|| GetMapElementsSettlementFailure::StaleRequest.into()),
                    Operand::Literal(value) => activated_values
                        .iter()
                        .position(|candidate| candidate == value.as_ref())
                        .map(ResidentMapUpdateOperandLocus::Activated)
                        .ok_or_else(|| GetMapElementsSettlementFailure::StaleRequest.into()),
                }
            };
            let source = locus(map)?;
            let mut key_loci = Vec::new();
            key_loci
                .try_reserve_exact(keys.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            for key in keys {
                key_loci.push(locus(key)?);
            }
            let mut roots = Vec::new();
            roots
                .try_reserve_exact(resident_coordinates.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            for coordinate in &resident_coordinates {
                roots.push(self.process.resident_process_word(*coordinate)?);
            }
            let generation = self
                .process
                .next_get_map_elements_generation
                .ok_or(GetMapElementsSettlementFailure::Allocation)?;
            let holder_storage = try_map_holder_storage()
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            self.process.resident_get_map_elements =
                Some(ResidentGetMapElementsOwner::from_reserved(
                    holder_storage,
                    ResidentGetMapElementsHolder {
                        generation,
                        resume_ip: ip,
                        owner: owner.shared_dispatch_borrow(),
                        kind: ResidentMapQueryKind::HasMapFields,
                        fail,
                        fail_ip,
                        source,
                        keys: key_loci.into_boxed_slice(),
                        default: None,
                        resident_coordinates: resident_coordinates.into_boxed_slice(),
                        activated_values: activated_values.into_boxed_slice(),
                        roots: roots.into_boxed_slice(),
                        semantic_roots: Vec::new(),
                        semantic_root_admission: None,
                        candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
                        destinations: Vec::new().into_boxed_slice(),
                        next_pair: 0,
                        selection: None,
                        missing: false,
                        result: self.process.nil_word,
                        result_initialized: false,
                        result_complete: false,
                    },
                ));
            self.process.next_get_map_elements_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
        }
        let holder = self
            .process
            .resident_get_map_elements
            .as_deref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.resume_ip != ip
            || holder.kind != ResidentMapQueryKind::HasMapFields
            || holder.fail != fail
            || holder.fail_ip != fail_ip
            || !holder.owner.same_dispatch_owner(&owner)
            || !holder.destinations.is_empty()
            || holder.keys.len() != keys.len()
            || holder.next_pair >= keys.len()
            || holder.roots.len() != holder.resident_coordinates.len()
            || !Self::selected_get_map_elements_locus_matches(holder, map, holder.source)
            || holder.keys.iter().zip(keys).any(|(locus, key)| {
                !Self::selected_get_map_elements_locus_matches(holder, key, *locus)
            })
            || holder.selection.is_some()
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
        }
        Err(InterpError::GetMapElementsSettlementRequested {
            request: GetMapElementsSettlementRequest {
                prepared_progress: None,
                generation: holder.generation,
                resume_ip: ip,
                owner: holder.owner.shared_dispatch_borrow(),
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    fn selected_map_query_bif_operation(
        module: &str,
        function: &str,
        arity: u32,
    ) -> Option<ResidentMapQueryBifOperation> {
        match (module, function, arity) {
            ("erlang", "map_get", 2) => Some(ResidentMapQueryBifOperation::ErlangMapGet),
            ("erlang", "is_map_key", 2) => Some(ResidentMapQueryBifOperation::ErlangIsMapKey),
            ("maps", "get", 2) => Some(ResidentMapQueryBifOperation::MapsGet),
            ("maps", "get", 3) => Some(ResidentMapQueryBifOperation::MapsGetDefault),
            ("maps", "find", 2) => Some(ResidentMapQueryBifOperation::MapsFind),
            ("maps", "take", 2) => Some(ResidentMapQueryBifOperation::MapsTake),
            ("maps", "is_key", 2) => Some(ResidentMapQueryBifOperation::MapsIsKey),
            _ => None,
        }
    }

    pub(crate) fn try_dispatch_selected_map_update_bif(
        &mut self,
        bif: BifRef,
        operands: &[Operand],
        destination: Register,
        fail: Label,
        live: u32,
        site: ResidentStatelessBifSite,
    ) -> Result<Option<DispatchStep>, InterpError> {
        let entry = self
            .bif_table
            .entry_view(bif)
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let operation = match (entry.module, entry.function, entry.arity) {
            ("maps", "put", 3) => ResidentMapUpdateOperation::Assoc,
            ("maps", "update", 3) => ResidentMapUpdateOperation::Exact,
            ("maps", "remove", 2) => ResidentMapUpdateOperation::Remove,
            _ => return Ok(None),
        };
        let (source, pair) = match (operation, operands) {
            (ResidentMapUpdateOperation::Remove, [key, source]) => {
                (source, (key.clone(), key.clone()))
            }
            (
                ResidentMapUpdateOperation::Assoc | ResidentMapUpdateOperation::Exact,
                [key, value, source],
            ) => (source, (key.clone(), value.clone())),
            _ => return Err(ResidentStatelessBifFailure::Dispatch.into()),
        };
        let bif_tail = match site {
            ResidentStatelessBifSite::CallExtOnly | ResidentStatelessBifSite::TailApply => true,
            ResidentStatelessBifSite::CallExt
            | ResidentStatelessBifSite::Bif
            | ResidentStatelessBifSite::GcBif => false,
            ResidentStatelessBifSite::NifStartBifIntercept => {
                return Err(ResidentStatelessBifFailure::Dispatch.into());
            }
        };
        self.admit_selected_map_update(
            operation,
            fail,
            live,
            source,
            destination,
            &[pair],
            bif_tail,
        )
        .map(Some)
    }

    pub(crate) fn try_dispatch_selected_map_query_bif(
        &mut self,
        bif: BifRef,
        operands: &[Operand],
        destination: Register,
        fail: Label,
        site: ResidentStatelessBifSite,
    ) -> Result<Option<DispatchStep>, InterpError> {
        let entry = self
            .bif_table
            .entry_view(bif)
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let Some(operation) =
            Self::selected_map_query_bif_operation(entry.module, entry.function, entry.arity)
        else {
            return Ok(None);
        };
        if operands.len() != operation.arity() {
            return Err(ResidentStatelessBifFailure::Dispatch.into());
        }
        if site != ResidentStatelessBifSite::NifStartBifIntercept
            && let Some(step) =
                self.try_inline_map_query_bif(operation, operands, destination, site)?
        {
            return Ok(Some(step));
        }
        let owner = self.cur_module.owner().dispatch_borrow();
        if operation == ResidentMapQueryBifOperation::MapsTake
            && let Some(holder) = self.process.resident_map_update.as_deref()
        {
            if !matches!(holder.completion, ResidentMapUpdateCompletion::Take { site: retained, .. } if retained == site)
                || holder.resume_ip != self.process.ip
                || !holder.owner.same_dispatch_owner(&owner)
                || holder.destination != destination
                || holder.fail != fail
                || holder.pairs.len() != 1
                || !Self::selected_map_update_locus_matches(holder, &operands[1], holder.source)
                || !Self::selected_map_update_locus_matches(holder, &operands[0], holder.pairs[0].0)
            {
                return Err(MapUpdateSettlementFailure::StaleRequest.into());
            }
            return Err(InterpError::MapUpdateSettlementRequested {
                request: MapUpdateSettlementRequest {
                    generation: holder.generation,
                    resume_ip: holder.resume_ip,
                    live: holder.live,
                    y_extent: holder.y_extent,
                    owner: holder.owner.shared_dispatch_borrow(),
                    _thread_bound: core::marker::PhantomData,
                },
            });
        }

        if self
            .process
            .resident_get_map_elements
            .as_deref()
            .is_some_and(|holder| holder.result_complete)
        {
            return self
                .finish_selected_map_query_bif_replay(
                    operation,
                    site,
                    destination,
                    fail,
                    operands,
                    &owner,
                )
                .map(Some);
        }
        if self.process.resident_get_map_elements.is_none()
            && !matches!(
                self.selected_operand_class(&operands[1])?,
                LexicalTermClass::Map { .. }
            )
        {
            return Ok(None);
        }
        self.prepare_selected_map_query_bif(operation, site, destination, fail, operands, owner)?;
        Err(GetMapElementsSettlementFailure::StaleRequest.into())
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_selected_map_query_bif(
        &mut self,
        operation: ResidentMapQueryBifOperation,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        operands: &[Operand],
        owner: ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        let key = operands
            .first()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let map = operands
            .get(1)
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let default = operands.get(2);
        if operands.len() != operation.arity()
            || default.is_some()
                != matches!(operation, ResidentMapQueryBifOperation::MapsGetDefault)
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
        }
        let ip = self.process.ip;
        let fail_ip = if fail == Label::NO_FAIL {
            None
        } else {
            Some(
                resolve_label(&self.cur_module, fail)
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?,
            )
        };
        if self.process.resident_get_map_elements.is_none() {
            let mut resident_coordinates = Vec::new();
            resident_coordinates
                .try_reserve_exact(operands.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            let mut activated_values = Vec::new();
            activated_values
                .try_reserve_exact(operands.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            for operand in operands {
                match operand {
                    Operand::Register(register) => {
                        self.process.resident_process_word(*register)?;
                        if !resident_coordinates.contains(register) {
                            resident_coordinates.push(*register);
                        }
                    }
                    Operand::Literal(value) => {
                        if owner.activated_module().operand(value).is_err() {
                            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
                        }
                        if !activated_values.contains(value.as_ref()) {
                            activated_values.push(**value);
                        }
                    }
                }
            }
            let locus = |operand: &Operand| -> Result<ResidentMapUpdateOperandLocus, InterpError> {
                match operand {
                    Operand::Register(register) => resident_coordinates
                        .iter()
                        .position(|candidate| candidate == register)
                        .map(ResidentMapUpdateOperandLocus::Resident)
                        .ok_or_else(|| GetMapElementsSettlementFailure::StaleRequest.into()),
                    Operand::Literal(value) => activated_values
                        .iter()
                        .position(|candidate| candidate == value.as_ref())
                        .map(ResidentMapUpdateOperandLocus::Activated)
                        .ok_or_else(|| GetMapElementsSettlementFailure::StaleRequest.into()),
                }
            };
            let key = locus(key)?;
            let source = locus(map)?;
            let default = default.map(locus).transpose()?;
            let mut roots = Vec::new();
            roots
                .try_reserve_exact(resident_coordinates.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            for coordinate in &resident_coordinates {
                roots.push(self.process.resident_process_word(*coordinate)?);
            }
            let prepared_destination = self.process.reserve_operand_destination(destination)?;
            let generation = self
                .process
                .next_get_map_elements_generation
                .ok_or(GetMapElementsSettlementFailure::Allocation)?;
            let mut keys = Vec::new();
            keys.try_reserve_exact(1)
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            if keys.capacity() != 1 {
                return Err(GetMapElementsSettlementFailure::Allocation.into());
            }
            keys.push(key);
            let mut destinations = Vec::new();
            destinations
                .try_reserve_exact(1)
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            if destinations.capacity() != 1 {
                return Err(GetMapElementsSettlementFailure::Allocation.into());
            }
            destinations.push((destination, prepared_destination));
            let holder_storage = try_map_holder_storage()
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            self.process.resident_get_map_elements =
                Some(ResidentGetMapElementsOwner::from_reserved(
                    holder_storage,
                    ResidentGetMapElementsHolder {
                        generation,
                        resume_ip: ip,
                        owner: owner.shared_dispatch_borrow(),
                        kind: ResidentMapQueryKind::Bif { operation, site },
                        fail,
                        fail_ip,
                        source,
                        keys: keys.into_boxed_slice(),
                        default,
                        resident_coordinates: resident_coordinates.into_boxed_slice(),
                        activated_values: activated_values.into_boxed_slice(),
                        roots: roots.into_boxed_slice(),
                        semantic_roots: Vec::new(),
                        semantic_root_admission: None,
                        candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
                        destinations: destinations.into_boxed_slice(),
                        next_pair: 0,
                        selection: None,
                        missing: false,
                        result: self.process.nil_word,
                        result_initialized: false,
                        result_complete: false,
                    },
                ));
            self.process.next_get_map_elements_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
        }
        let holder = self
            .process
            .resident_get_map_elements
            .as_deref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let initial_request = holder.next_pair == 0
            && !holder.missing
            && !holder.result_initialized
            && !holder.result_complete;
        let pending_find_miss = holder.next_pair == 0
            && holder.missing
            && !holder.result_initialized
            && !holder.result_complete
            && matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsFind
                        | ResidentMapQueryBifOperation::MapsTake,
                    ..
                }
            )
            && holder.selection.is_none()
            && holder.semantic_root_admission.is_none()
            && holder.semantic_roots.is_empty()
            && holder.candidate_semantics.is_clear();
        let pending_find_wrap = holder.next_pair == holder.keys.len()
            && !holder.missing
            && holder.result_initialized
            && !holder.result_complete
            && matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsFind
                        | ResidentMapQueryBifOperation::MapsTake,
                    ..
                }
            )
            && holder.selection.is_none()
            && holder.semantic_root_admission.is_none()
            && holder.semantic_roots.is_empty()
            && holder.candidate_semantics.is_clear();
        if holder.resume_ip != ip
            || holder.kind != (ResidentMapQueryKind::Bif { operation, site })
            || holder.fail != fail
            || holder.fail_ip != fail_ip
            || !holder.owner.same_dispatch_owner(&owner)
            || holder.destinations.len() != 1
            || holder.keys.len() != 1
            || !(initial_request || pending_find_wrap || pending_find_miss)
            || holder.roots.len() != holder.resident_coordinates.len()
            || !Self::selected_get_map_elements_locus_matches(holder, map, holder.source)
            || !Self::selected_get_map_elements_locus_matches(holder, key, holder.keys[0])
            || match (holder.default, default) {
                (None, None) => false,
                (Some(locus), Some(default)) => {
                    !Self::selected_get_map_elements_locus_matches(holder, default, locus)
                }
                _ => true,
            }
            || holder.destinations[0].0 != destination
            || !self
                .process
                .prepared_operand_destination_matches(destination, holder.destinations[0].1)
            || !(pending_find_wrap || pending_find_miss)
                && (holder.selection.is_some()
                    || holder.missing
                    || holder.result_initialized
                    || holder.result_complete)
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
        }
        Err(InterpError::GetMapElementsSettlementRequested {
            request: GetMapElementsSettlementRequest {
                prepared_progress: None,
                generation: holder.generation,
                resume_ip: ip,
                owner: holder.owner.shared_dispatch_borrow(),
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    fn finish_selected_map_query_bif_replay(
        &mut self,
        operation: ResidentMapQueryBifOperation,
        site: ResidentStatelessBifSite,
        destination: Register,
        fail: Label,
        operands: &[Operand],
        owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let holder = self
            .process
            .resident_get_map_elements
            .as_deref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if operands.len() != operation.arity()
            || holder.resume_ip != self.process.ip
            || holder.kind != (ResidentMapQueryKind::Bif { operation, site })
            || holder.fail != fail
            || !holder.owner.same_dispatch_owner(owner)
            || holder.keys.len() != 1
            || holder.destinations.len() != 1
            || holder.destinations[0].0 != destination
            || !self
                .process
                .prepared_operand_destination_matches(destination, holder.destinations[0].1)
            || !Self::selected_get_map_elements_locus_matches(holder, &operands[1], holder.source)
            || !Self::selected_get_map_elements_locus_matches(holder, &operands[0], holder.keys[0])
            || match (holder.default, operands.get(2)) {
                (None, None) => false,
                (Some(locus), Some(default)) => {
                    !Self::selected_get_map_elements_locus_matches(holder, default, locus)
                }
                _ => true,
            }
            || holder.next_pair != holder.keys.len()
            || holder.selection.is_some()
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
            || !holder.result_initialized
            || !holder.result_complete
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
        }
        let holder = self
            .process
            .resident_get_map_elements
            .take()
            .expect("a validated selected map BIF retains its holder");
        *self
            .process
            .prepared_operand_destination_slot(holder.destinations[0].1) = holder.result;
        match site {
            ResidentStatelessBifSite::CallExt => {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            }
            ResidentStatelessBifSite::CallExtOnly | ResidentStatelessBifSite::TailApply => {
                self.tail_return_step()
            }
            ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif => {
                self.process.ip += 1;
                Ok(DispatchStep::Continue)
            }
            ResidentStatelessBifSite::NifStartBifIntercept => {
                Err(ResidentStatelessBifFailure::Dispatch.into())
            }
        }
    }

    fn selected_map_update_locus_matches(
        holder: &ResidentMapUpdateHolder,
        operand: &Operand,
        locus: ResidentMapUpdateOperandLocus,
    ) -> bool {
        ProcessImpl::selected_map_update_locus_matches(holder, operand, locus)
    }

    fn selected_get_map_elements_locus_matches(
        holder: &ResidentGetMapElementsHolder,
        operand: &Operand,
        locus: ResidentMapUpdateOperandLocus,
    ) -> bool {
        ProcessImpl::selected_get_map_elements_locus_matches(holder, operand, locus)
    }

    // Preserve the bytecode and BIF call coordinates at their shared admission.
    #[allow(clippy::too_many_arguments)]
    fn admit_selected_map_update(
        &mut self,
        operation: ResidentMapUpdateOperation,
        fail: Label,
        live: u32,
        source: &Operand,
        destination: Register,
        pairs: &[(Operand, Operand)],
        bif_tail: bool,
    ) -> Result<DispatchStep, InterpError> {
        let owner = self.cur_module.owner().dispatch_borrow();
        if !bif_tail
            && self.process.resident_map_update.is_none()
            && self.process.resident_lexical_semantic.identity().is_none()
            && let Some(ctx) = self.proc_ctx.as_deref()
            && let Some(terms) = ctx.term_context
            && owner
                .activated_module()
                .belongs_to_vm(ctx.services.identity_domain())
            && ctx.lexical_semantics.as_ref().is_none_or(|semantic| {
                semantic.workspace.is_clear() && !semantic.workspace.has_instruction_barrier()
            })
            && let Some(update) = self.process.put_map_in_place(
                operation,
                fail,
                source,
                destination,
                pairs,
                &owner,
                terms,
            )?
        {
            let needed_words = match update {
                FittingMapUpdate::Committed { .. } => return Ok(DispatchStep::Continue),
                FittingMapUpdate::NeedCapacity { needed_words } => needed_words,
            };
            if self.preemptible {
                self.process.record_gc_live(live);
                if !dreamvm_gc::request_young_capacity(needed_words) {
                    return Ok(DispatchStep::Service {
                        resume_ip: self.process.ip,
                    });
                }
            }
        }
        self.process.admit_selected_map_update(
            operation,
            fail,
            live,
            source,
            destination,
            pairs,
            bif_tail,
            &owner,
        )
    }

    fn selected_get_map_elements(
        &mut self,
        fail: Label,
        source: &Operand,
        pairs: &[(Operand, Register)],
    ) -> Result<(), InterpError> {
        let owner = self.cur_module.owner().dispatch_borrow();
        if self.inline_map_query_admitted()
            && let Some(ctx) = self.proc_ctx.as_deref()
            && let Some(terms) = ctx.term_context
            && self.process.try_inline_get_map_elements(
                fail,
                source,
                pairs,
                &owner,
                terms,
                Some(ctx.atom_table),
            )?
        {
            return Ok(());
        }
        self.process
            .selected_get_map_elements(fail, source, pairs, &owner)
    }

    /// get_map_elements {fail, src, pairs} -- destructure a map by keys.
    ///
    /// For each (key, dst) pair: look up key in src map. If any key is
    /// absent, branch to fail. If fail == NO_FAIL, raise badmatch.
    ///
    /// OTP source: erts/emulator/beam/jit/x86/instr_map.cpp
    /// emit_i_get_map_elements (line 422): binary-search key lookup.
    #[allow(
        clippy::result_large_err,
        reason = "escape preserves the original request without allocating"
    )]
    pub(crate) fn try_settle_lexical_map_update(
        &mut self,
        request: MapUpdateSettlementRequest,
    ) -> Result<Result<(), MapUpdateSettlementFailure>, MapUpdateSettlementRequest> {
        if self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.lexical_semantics.as_ref())
            .is_none_or(|semantic| {
                !semantic.workspace.is_clear() || semantic.workspace.has_instruction_barrier()
            })
        {
            return Err(request);
        }
        let Some(ctx) = self.proc_ctx.as_deref_mut() else {
            return Err(request);
        };
        let Some(terms) = ctx.term_context else {
            return Err(request);
        };
        ctx.resident_ops.with_term_domain_lease(|lease| {
            self.process
                .try_settle_lexical_map_update(request, terms, lease)
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "escape retains the original request and source-free semantic admission without allocating"
    )]
    pub(crate) fn try_settle_lexical_get_map_elements(
        &mut self,
        request: GetMapElementsSettlementRequest,
    ) -> Result<Result<(), GetMapElementsSettlementFailure>, GetMapElementsSettlementRequest> {
        if self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.lexical_semantics.as_ref())
            .is_none_or(|semantic| {
                !semantic.workspace.is_clear() || semantic.workspace.has_instruction_barrier()
            })
        {
            return Err(request);
        }
        let Some(ctx) = self.proc_ctx.as_deref_mut() else {
            return Err(request);
        };
        let Some(terms) = ctx.term_context else {
            return Err(request);
        };
        ctx.resident_ops.with_term_domain_lease(|lease| {
            self.process
                .try_settle_lexical_get_map_elements(request, terms, lease)
        })
    }

    /// Opcode helper for [`Instruction::GetMapElements`].
    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_get_map_elements(
        &mut self,
        fail: &Label,
        src: &Operand,
        pairs: &Vec<(Operand, Register)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            self.selected_get_map_elements(*fail, src, pairs)?;
            Ok(DispatchStep::Continue)
        }
    }

    /// Opcode helper for [`Instruction::HasMapFields`].
    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_has_map_fields(
        &mut self,
        fail: &Label,
        src: &Operand,
        keys: &Vec<Operand>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            self.selected_has_map_fields(*fail, src, keys)?;
            Ok(DispatchStep::Continue)
        }
    }

    /// put_map_assoc {fail, src, dst, pairs} -- insert/update map keys.
    ///
    /// Builds a new sorted-Vec map from src with each (key, val) pair
    /// merged in (insert if absent, overwrite if present).
    ///
    /// OTP source: erts/emulator/beam/emu/ops.tab put_map_assoc ->
    /// i_put_map_assoc; erts_maps_put in erl_map.c.
    /// Opcode helper for [`Instruction::PutMapAssoc`].
    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_put_map_assoc(
        &mut self,
        fail: &Label,
        src: &Operand,
        dst: &Register,
        _live: &u32,
        pairs: &Vec<(Operand, Operand)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.admit_selected_map_update(
            ResidentMapUpdateOperation::Assoc,
            *fail,
            *_live,
            src,
            *dst,
            pairs,
            false,
        )
    }

    /// put_map_exact {fail, src, dst, pairs} -- update existing keys only.
    ///
    /// Like put_map_assoc but each key must already exist in src. If any
    /// key is absent, branch to fail (or raise badkey if NO_FAIL).
    ///
    /// OTP source: erts/emulator/beam/emu/ops.tab put_map_exact ->
    /// sorted_put_map_exact; erts_maps_update in erl_map.c.
    /// Opcode helper for [`Instruction::PutMapExact`].
    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_put_map_exact(
        &mut self,
        fail: &Label,
        src: &Operand,
        dst: &Register,
        _live: &u32,
        pairs: &Vec<(Operand, Operand)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.admit_selected_map_update(
            ResidentMapUpdateOperation::Exact,
            *fail,
            *_live,
            src,
            *dst,
            pairs,
            false,
        )
    }
}

#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn inline_map_query_with(
        &self,
        map: &Operand,
        key: &Operand,
        activated_module: &ActivatedExecutionModule,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: Option<&AtomTable>,
    ) -> Result<Option<ResidentInlineMapQuery>, InterpError> {
        let map = resolve_lexical_semantic_operand(map, self, activated_module)?;
        let key = resolve_lexical_semantic_operand(key, self, activated_module)?;
        Ok(match &map {
            LexicalSemanticOperand::Resident(map) => terms.with_term_read_loan(|loan| match &key {
                LexicalSemanticOperand::Resident(key) => loan
                    .with_term_ref_pair(*map, *key, |map, key| {
                        map.exact_map_query_bounded(ResidentInlineMapKey::Resident(&key))
                    })
                    .ok(),
                LexicalSemanticOperand::Activated(literal) => loan
                    .with_term_ref(*map, |map| {
                        literal
                            .with_term_ref(|literal| {
                                map.exact_map_query_bounded(ResidentInlineMapKey::Activated(
                                    &literal,
                                ))
                            })
                            .ok()
                    })
                    .ok()
                    .flatten(),
            }),
            LexicalSemanticOperand::Activated(map_literal) => {
                let project_value = |query: ActivatedInlineMapQuery<'_>| match query {
                    ActivatedInlineMapQuery::Absent => ResidentInlineMapQuery::Absent,
                    ActivatedInlineMapQuery::Undecided => ResidentInlineMapQuery::Undecided,
                    ActivatedInlineMapQuery::Present(value) => {
                        let word = match value {
                            ActivatedInlineMapValue::Small(v) => terms.small_word(v).ok(),
                            ActivatedInlineMapValue::Nil => Some(self.nil_word),
                            ActivatedInlineMapValue::Atom(name) => atom_table
                                .and_then(|table| table.existing(name))
                                .and_then(|idx| terms.atom_word(&idx).ok()),
                            ActivatedInlineMapValue::Resident(word) => Some(word),
                            ActivatedInlineMapValue::Compound => None,
                        };
                        ResidentInlineMapQuery::Present(word)
                    }
                };
                match &key {
                    LexicalSemanticOperand::Resident(key) => terms.with_term_read_loan(|loan| {
                        loan.with_term_ref(*key, |key| {
                            map_literal
                                .with_term_ref(|map| {
                                    project_value(loan.exact_activated_map_query_bounded(
                                        &map,
                                        ResidentInlineMapKey::Resident(&key),
                                    ))
                                })
                                .ok()
                        })
                        .ok()
                        .flatten()
                    }),
                    LexicalSemanticOperand::Activated(key_literal) => {
                        terms.with_term_read_loan(|loan| {
                            map_literal
                                .with_term_ref(|map| {
                                    key_literal
                                        .with_term_ref(|key| {
                                            project_value(loan.exact_activated_map_query_bounded(
                                                &map,
                                                ResidentInlineMapKey::Activated(&key),
                                            ))
                                        })
                                        .ok()
                                })
                                .ok()
                                .flatten()
                        })
                    }
                }
            }
        })
    }

    pub(crate) fn try_inline_get_map_elements(
        &mut self,
        fail: Label,
        source: &Operand,
        pairs: &[(Operand, Register)],
        owner: &ExecutionModuleDispatchBorrow,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        atom_table: Option<&AtomTable>,
    ) -> Result<bool, InterpError> {
        if pairs.is_empty()
            || pairs.len() > 32
            || self.resident_get_map_elements.is_some()
            || self.resident_lexical_semantic.identity().is_some()
        {
            return Ok(false);
        }
        let activated = owner.activated_module();
        let mut answers = [self.nil_word; 32];
        let mut matched = 0;
        let mut decided = true;
        let mut missing = false;
        for (ordinal, (key, _)) in pairs.iter().enumerate() {
            match self.inline_map_query_with(source, key, activated, terms, atom_table)? {
                Some(ResidentInlineMapQuery::Present(Some(word))) => {
                    answers[ordinal] = word;
                    matched += 1;
                }
                Some(ResidentInlineMapQuery::Absent) => {
                    missing = true;
                    break;
                }
                _ => {
                    decided = false;
                    break;
                }
            }
        }
        if decided && (!missing || fail != Label::NO_FAIL) {
            let next_ip = if missing {
                resolve_label(owner.module(), fail)?
            } else {
                self.ip + 1
            };
            for (ordinal, (_, destination)) in pairs[..matched].iter().enumerate() {
                self.write_process_word(*destination, answers[ordinal])?;
            }
            self.ip = next_ip;
            return Ok(true);
        }
        Ok(false)
    }
}
