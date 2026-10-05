//! Bounded ordered pagination analysis over the program's original clause roles.
use super::*;

#[derive(Clone, Copy)]
enum Phase {
    Clause,
    Key,
    Project,
    Lesser,
    Greater,
    Advance,
    Equal,
    Retire,
}

pub(super) struct OrderedBounds {
    cursor: Option<dreamvm_ets::SelectedTraceOrderedClauseSource>,
    children: Option<dreamvm_ets::SelectedTraceOrderedChildren>,
    remaining: usize,
    node: Option<dreamvm_ets::SelectedTraceProgramNode>,
    key: Option<OwnedTerm>,
    least: Option<OwnedTerm>,
    most: Option<OwnedTerm>,
    all_bound: bool,
    unbound: bool,
    same_key: bool,
    phase: Phase,
}

impl OrderedBounds {
    pub(super) fn new(program: &dreamvm_ets::SelectedTraceMatchProgram) -> Self {
        Self {
            cursor: program.ordered_clause_source(),
            children: None,
            remaining: 0,
            node: None,
            key: None,
            least: None,
            most: None,
            all_bound: true,
            unbound: false,
            same_key: false,
            phase: Phase::Clause,
        }
    }

    pub(super) fn retire(mut self) -> std::thread::Result<()> {
        let mut incident = None;
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(self.cursor.take().map(|cursor| cursor.into_source()));
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.key.take()))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.least.take()))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.most.take()))),
        ] {
            if let Err(error) = result {
                if incident.is_none() {
                    incident = Some(error);
                } else {
                    contain_inline_owned_drop(error);
                }
            }
        }
        incident.map_or(Ok(()), Err)
    }
}

fn compile_failure(error: dreamvm_ets::SelectedTraceMatchCompileRejection) -> ResidentEtsFailure {
    match error {
        dreamvm_ets::SelectedTraceMatchCompileRejection::Storage => ResidentEtsFailure::Allocation,
        _ => ResidentEtsFailure::Projection,
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    pub(super) fn advance_ets_ordered_bounds(&mut self) -> Result<(), ResidentEtsFailure> {
        if self.fcalls <= 0 {
            return Ok(());
        }
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if holder.match_retirement.is_some() {
            return Ok(());
        }
        let program = holder
            .match_program
            .as_ref()
            .ok_or(ResidentEtsFailure::Projection)?;
        let page = holder
            .pagination
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let bounds = page
            .ordered_bounds
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        self.fcalls = self.fcalls.saturating_sub(1);
        match bounds.phase {
            Phase::Clause => {
                let Some(cursor) = bounds.cursor.as_ref() else {
                    bounds.phase = if bounds.all_bound && bounds.least.is_some() {
                        Phase::Equal
                    } else {
                        Phase::Retire
                    };
                    return Ok(());
                };
                let head = program
                    .ordered_source_head(cursor)
                    .ok_or(ResidentEtsFailure::Projection)?;
                match program
                    .program_node_shape(head)
                    .ok_or(ResidentEtsFailure::Projection)?
                {
                    SelectedTraceProgramNodeShape::Atom(atom)
                        if program.ordered_endpoint_atom_is_variable(atom.as_str()) =>
                    {
                        bounds.unbound = true;
                        bounds.phase = Phase::Retire;
                    }
                    SelectedTraceProgramNodeShape::Tuple { arity }
                        if arity >= page.table.keypos() =>
                    {
                        bounds.children = program.ordered_children(head);
                        bounds.remaining = page.table.keypos();
                        bounds.phase = Phase::Key;
                    }
                    _ => bounds.phase = Phase::Advance,
                }
            }
            Phase::Key => {
                let node = program
                    .ordered_next_child(
                        bounds
                            .children
                            .as_mut()
                            .ok_or(ResidentEtsFailure::Projection)?,
                    )
                    .ok_or(ResidentEtsFailure::Projection)?;
                bounds.remaining = bounds
                    .remaining
                    .checked_sub(1)
                    .ok_or(ResidentEtsFailure::Projection)?;
                if bounds.remaining == 0 {
                    bounds.node = Some(node);
                    let (variable, map) = program
                        .ordered_key_properties(node)
                        .ok_or(ResidentEtsFailure::Projection)?;
                    let root_variable = matches!(program.program_node_shape(node),
                        Some(SelectedTraceProgramNodeShape::Atom(atom))
                            if program.ordered_endpoint_atom_is_variable(atom.as_str()));
                    if map || root_variable {
                        bounds.unbound = true;
                        bounds.phase = Phase::Retire;
                    } else {
                        bounds.all_bound &= !variable;
                        bounds.phase = Phase::Project;
                    }
                }
            }
            Phase::Project => {
                bounds.key = Some(
                    program
                        .ordered_source_key(
                            bounds
                                .cursor
                                .as_ref()
                                .ok_or(ResidentEtsFailure::Projection)?,
                            bounds.node.ok_or(ResidentEtsFailure::Projection)?,
                        )
                        .map_err(compile_failure)?,
                );
                self.fcalls = self.fcalls.saturating_sub(3);
                if bounds.least.is_none() {
                    bounds.least = bounds.key.clone();
                    bounds.most = bounds.key.clone();
                    bounds.phase = Phase::Advance;
                } else {
                    bounds.phase = Phase::Lesser;
                }
            }
            Phase::Lesser | Phase::Greater | Phase::Equal => {
                let (left, right, mode) = match bounds.phase {
                    Phase::Lesser => (
                        bounds.key.as_ref(),
                        bounds.least.as_ref(),
                        ResidentEtsEndpointMode::Lesser,
                    ),
                    Phase::Greater => (
                        bounds.key.as_ref(),
                        bounds.most.as_ref(),
                        ResidentEtsEndpointMode::Greater,
                    ),
                    Phase::Equal => (
                        bounds.least.as_ref(),
                        bounds.most.as_ref(),
                        ResidentEtsEndpointMode::BoundEqual,
                    ),
                    _ => unreachable!(),
                };
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(2)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                owned.push(left.ok_or(ResidentEtsFailure::Projection)?.clone());
                owned.push(right.ok_or(ResidentEtsFailure::Projection)?.clone());
                let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
                    let left = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let right = builder.existing(
                        roots
                            .get(1)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let pair = builder.tuple(&[left, right])?;
                    builder.select_result(pair)
                })
                .map_err(|_| ResidentEtsFailure::Allocation)?;
                page.endpoint_compare = Some(ResidentEtsEndpointCompare {
                    mode,
                    ..Default::default()
                });
                holder.fold_fun_root = None;
                holder.fold_acc_root = None;
                let table = Arc::clone(&page.table);
                holder.stage = ResidentEtsStage::CandidateImport {
                    continuation: Some(ResidentEtsCandidateContinuation::PageBoundsCompare {
                        table,
                    }),
                    owned: Some(owned),
                    plan: Some(plan),
                };
            }
            Phase::Advance => {
                if let Some(key) = bounds.key.take() {
                    holder.match_retirement = Some(key);
                    return Ok(());
                }
                let next = match bounds.cursor.as_ref() {
                    Some(cursor) => program
                        .ordered_next_source(cursor)
                        .map_err(compile_failure)?,
                    None => None,
                };
                holder.match_retirement = bounds.cursor.take().map(|cursor| cursor.into_source());
                bounds.cursor = next;
                bounds.children = None;
                bounds.node = None;
                bounds.phase = Phase::Clause;
                self.fcalls = self.fcalls.saturating_sub(3);
            }
            Phase::Retire => {
                if let Some(key) = bounds.key.take() {
                    holder.match_retirement = Some(key);
                    return Ok(());
                }
                if let Some(cursor) = bounds.cursor.take() {
                    holder.match_retirement = Some(cursor.into_source());
                    return Ok(());
                }
                if bounds.unbound {
                    if let Some(least) = bounds.least.take() {
                        holder.match_retirement = Some(least);
                        return Ok(());
                    }
                    if let Some(most) = bounds.most.take() {
                        holder.match_retirement = Some(most);
                        return Ok(());
                    }
                } else if page.end_condition.is_none() && !bounds.same_key {
                    page.end_condition = if page.reverse {
                        bounds.least.take()
                    } else {
                        bounds.most.take()
                    };
                    // OTP begins beyond the predecessor of least (forward),
                    // or before the successor of most (reverse). The initial
                    // inclusive seek consumes this exact original source role.
                    page.resume_key = if page.reverse {
                        bounds.most.take()
                    } else {
                        bounds.least.take()
                    };
                    page.initial_seek = page.resume_key.is_some();
                    page.seek_complete = !page.initial_seek;
                }
                if let Some(least) = bounds.least.take() {
                    holder.match_retirement = Some(least);
                    return Ok(());
                }
                if let Some(most) = bounds.most.take() {
                    holder.match_retirement = Some(most);
                    return Ok(());
                }
                let impossible =
                    !bounds.unbound && !bounds.same_key && page.end_condition.is_none();
                page.single_bound_key = bounds.same_key;
                page.stopped = impossible;
                page.exhausted = impossible;
                page.ordered_bounds = None;
                holder.stage = ResidentEtsStage::FoldStart {
                    table: Arc::clone(&page.table),
                };
            }
        }
        Ok(())
    }

    pub(super) fn finish_ets_bounds_decision(
        &mut self,
        improves: bool,
        done: bool,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let page = holder
            .pagination
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let compare = page
            .endpoint_compare
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !improves && !done && !compare.path.is_empty() {
            compare.leaf_ready = false;
            compare.equal_pending = true;
            return Ok(());
        }
        let old = core::mem::replace(&mut holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::PageBoundsCompare { table } = old else {
            holder.stage = old;
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let bounds = page
            .ordered_bounds
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        match bounds.phase {
            Phase::Lesser => {
                if improves {
                    holder.match_retirement = bounds.least.replace(
                        bounds
                            .key
                            .as_ref()
                            .ok_or(ResidentEtsFailure::Projection)?
                            .clone(),
                    );
                }
                bounds.phase = Phase::Greater;
            }
            Phase::Greater => {
                if improves {
                    holder.match_retirement = bounds.most.replace(
                        bounds
                            .key
                            .as_ref()
                            .ok_or(ResidentEtsFailure::Projection)?
                            .clone(),
                    );
                }
                bounds.phase = Phase::Advance;
            }
            Phase::Equal => {
                bounds.same_key = improves;
                bounds.phase = Phase::Retire;
            }
            _ => return Err(ResidentEtsFailure::StaleRequest),
        }
        page.endpoint_compare = None;
        holder.candidate_root = None;
        holder.fold_fun_root = None;
        holder.fold_acc_root = None;
        holder.stage = ResidentEtsStage::MatchPatternCompile { table: Some(table) };
        Ok(())
    }
}
