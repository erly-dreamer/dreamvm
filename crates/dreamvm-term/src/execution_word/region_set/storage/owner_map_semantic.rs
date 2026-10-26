//! Map-update semantic pairs, rooted hashes, snapshots and root fulfilment.

#![forbid(unsafe_code)]

use super::*;

impl RegionSetOwner {
    /// Compare one incoming key with one resident-overlay or immutable-base
    /// collision candidate.
    ///
    /// The exact route is rebuilt and revalidated for each bounded slice. Only
    /// sparse owner bindings and source-free semantic tasks persist. A child
    /// binding need is emitted before its task advances or charges work.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_candidate_equality(
        &self,
        lease: &SchedulerTermLease,
        receipt: &PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        resident_roots: Option<PreparedMapUpdateResidentRootSet<'_>>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        incoming: PreparedLexicalSemanticOperandRef<'_>,
        incoming_role: Option<usize>,
        resident_candidate: Option<ExecutionWord>,
        resident_candidate_role: Option<usize>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        if work_budget == 0 {
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::EmptyWorkBudget,
                ),
                work_charged: 0,
            });
        }
        let hash = MapKeyHash64::from_raw(hash);
        let mut work_charged = 0_usize;
        if let Some(roots) = resident_roots {
            if roots.word(source_role).map(ExecutionWord::raw) != Some(source.raw()) {
                workspace.clear();
                return Err(PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                    ),
                    work_charged,
                });
            }
            let incoming_matches = match incoming {
                PreparedLexicalSemanticOperandRef::Resident(word) => incoming_role
                    .and_then(|role| roots.word(role))
                    .is_some_and(|root| root.raw() == word.raw()),
                PreparedLexicalSemanticOperandRef::Activated(_) => incoming_role.is_none(),
            };
            let candidate_matches = match (resident_candidate, resident_candidate_role) {
                (None, None) => true,
                (Some(word), Some(role)) => roots
                    .word(role)
                    .is_some_and(|root| root.raw() == word.raw()),
                _ => false,
            };
            if !incoming_matches || !candidate_matches {
                workspace.clear();
                return Err(PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                    ),
                    work_charged,
                });
            }
            let observed = self.root_scan_identity(lease).map_err(|_| {
                workspace.clear();
                PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                    ),
                    work_charged,
                }
            })?;
            if workspace
                .resident_publication
                .as_ref()
                .is_some_and(|retained| !retained.same_publication(&observed))
            {
                workspace.clear();
                return Err(PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                    ),
                    work_charged,
                });
            }
            workspace.resident_publication = Some(observed);
        } else if incoming_role.is_some() || resident_candidate_role.is_some() {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged,
            });
        }
        loop {
            if let Some(role) = workspace.pending_resident_role {
                let Some(roots) = resident_roots else {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                        ),
                        work_charged,
                    });
                };
                match workspace.canonicalize_resident_role(self, roots, role) {
                    Ok(PreparedResidentRoleCanonicalization::Canonical(canonical))
                        if canonical != role =>
                    {
                        if !workspace.replace_pending_resident_role(role, canonical) {
                            workspace.clear();
                            return Err(PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                    PreparedMapUpdateSemanticPlanRejection::Candidate,
                                ),
                                work_charged,
                            });
                        }
                        workspace.pending_resident_role = None;
                        workspace.pending_resident_root = None;
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                                work_charged,
                                duplicate_role: role,
                                canonical_role: canonical,
                            },
                        );
                    }
                    Ok(
                        PreparedResidentRoleCanonicalization::Scalar
                        | PreparedResidentRoleCanonicalization::Canonical(_),
                    ) => {
                        workspace.pending_resident_role = None;
                        workspace.pending_resident_root = None;
                    }
                    Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                                work_charged,
                            },
                        );
                    }
                    Err(rejection) => {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                            work_charged,
                        });
                    }
                }
            }
            let (plan, base_route, overlay_route) = self
                .revalidate_map_update_candidate_route(
                    lease,
                    receipt,
                    source,
                    update_generation,
                    source_role,
                    hash,
                    candidate,
                    workspace,
                )
                .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                    work_charged,
                })?;

            // A published overlay origin can prove exact equality between
            // immediate resident keys without admitting another semantic
            // root. Keep a started comparison on the ordinary workspace path:
            // its pending root and charged progress must settle there.
            if candidate < overlay_route.candidate_count()
                && resident_roots.is_some()
                && incoming_role.is_some()
                && resident_candidate.is_none()
                && workspace.pending_resident_root.is_none()
                && workspace.pending_resident_role.is_none()
                && workspace.semantic.is_clear()
                && workspace.bindings.is_empty()
                && let PreparedLexicalSemanticOperandRef::Resident(incoming_word) = incoming
                && is_immediate_execution_word(incoming_word)
            {
                let token = overlay_route
                    .candidate(candidate)
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                map_map_update_plan_rejection(map_overlay_query_rejection(
                                    rejection,
                                )),
                            ),
                            work_charged,
                        }
                    })?
                    .ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                            ),
                            work_charged,
                        }
                    })?
                    .key();
                let descriptor = self.map_update_hamt_descriptor(source).ok_or_else(|| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                        ),
                        work_charged,
                    }
                })?;
                let live = LiveB5Source::open_region_set_detach(self).map_err(|_| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                        ),
                        work_charged,
                    }
                })?;
                let qualified = live
                    .qualify_resident_map_origin(
                        descriptor,
                        *token,
                        ResidentMapOriginRole::Key,
                        RelocationWordLocation::Root(source_role),
                    )
                    .map_err(|_| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                            ),
                            work_charged,
                        }
                    })?;
                let candidate_word =
                    qualified
                        .descriptor
                        .child(qualified.offset)
                        .ok_or_else(|| {
                            workspace.clear();
                            PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                    PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                                ),
                                work_charged,
                            }
                        })?;
                if is_immediate_execution_word(candidate_word) {
                    workspace.clear();
                    return Ok(PreparedMapUpdateCandidateSemanticProgress::Ready {
                        work_charged: 1,
                        equal: incoming_word.raw() == candidate_word.raw(),
                    });
                }
            }
            let overlay_count = overlay_route.candidate_count();
            let base_candidate = candidate.checked_sub(overlay_count);
            let base_root = if let Some(base_candidate) = base_candidate {
                Some(
                    base_route
                        .candidate_key(base_candidate)
                        .map_err(|rejection| {
                            workspace.clear();
                            PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                    map_map_update_plan_rejection(rejection),
                                ),
                                work_charged,
                            }
                        })?,
                )
            } else {
                None
            };
            // The current route lends the exact retained base key. Only a
            // never-started comparison can bypass descendant binding, and an
            // inline candidate is required before a false scalar result is final.
            if resident_roots.is_some()
                && incoming_role.is_some()
                && resident_candidate.is_none()
                && workspace.pending_resident_root.is_none()
                && workspace.pending_resident_role.is_none()
                && !workspace.pending_resident_identity_capacity
                && workspace.pending_root_binding.is_none()
                && workspace.pending_binding_need.is_none()
                && workspace.pending_binding_parent_role.is_none()
                && workspace.pending_binding_task_target.is_none()
                && workspace.pending_hybrid_schedule.is_none()
                && workspace.semantic.is_clear()
                && workspace.bindings.is_empty()
                && let Some(root) = base_root
                && root.as_inline().is_some()
                && let PreparedLexicalSemanticOperandRef::Resident(incoming_word) = incoming
                && matches!(
                    incoming_word.decode(),
                    Ok(DecodedExecutionWord::Small(_) | DecodedExecutionWord::Nil)
                )
            {
                self.lexical_root_scan_identity(capability.vm())
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::TermDomain(rejection),
                            ),
                            work_charged,
                        }
                    })?;
                let equal = map_update_same_portable_word(incoming_word, root);
                workspace.clear();
                return Ok(PreparedMapUpdateCandidateSemanticProgress::Ready {
                    work_charged: 1,
                    equal,
                });
            }
            if let Some(root) = base_root {
                if workspace.pending_binding_parent_role.is_some() {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::Candidate,
                        ),
                        work_charged,
                    });
                }
                if let Some(family) = workspace
                    .bindings
                    .missing_capacity_for_root(plan, root)
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                map_map_update_plan_rejection(rejection),
                            ),
                            work_charged,
                        }
                    })?
                {
                    workspace.pending_binding_parent_role = None;
                    workspace.pending_root_binding = Some(family);
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                            work_charged,
                            family: match family {
                                ReachableSemanticBindingFamily::Fragment => {
                                    PreparedMapUpdateSemanticBindingCapacity::Fragment
                                }
                                ReachableSemanticBindingFamily::NestedStore => {
                                    PreparedMapUpdateSemanticBindingCapacity::NestedStore
                                }
                            },
                        },
                    );
                }
                if let Err(rejection) = workspace.bindings.bind_root_no_growth(plan, root) {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            map_map_update_plan_rejection(rejection),
                        ),
                        work_charged,
                    });
                }
                workspace.pending_root_binding = None;
                workspace.pending_binding_parent_role = None;
            } else if workspace.pending_root_binding.is_some()
                || workspace.pending_binding_need.is_some()
                || workspace.pending_binding_parent_role.is_some()
            {
                workspace.clear();
                return Err(PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::Candidate,
                    ),
                    work_charged,
                });
            }

            if base_root.is_some()
                && let Some(need) = workspace.pending_binding_need
            {
                if workspace.bindings.need_still_requires_capacity(need) {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                            work_charged,
                            family: match need.family() {
                                ReachableSemanticBindingFamily::Fragment => {
                                    PreparedMapUpdateSemanticBindingCapacity::Fragment
                                }
                                ReachableSemanticBindingFamily::NestedStore => {
                                    PreparedMapUpdateSemanticBindingCapacity::NestedStore
                                }
                            },
                        },
                    );
                }
                let current = workspace.semantic.pending_candidate_child();
                let rederived = current
                    .filter(|(object, field)| need.matches_parent(*object, *field))
                    .and_then(|(object, field)| {
                        workspace
                            .bindings
                            .binding_need_for_child(plan, object, field)
                            .ok()
                            .flatten()
                    });
                if rederived != Some(need) {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch,
                        ),
                        work_charged,
                    });
                }
                if let Err(rejection) = workspace.bindings.bind_need_no_growth(plan, need) {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            map_map_update_plan_rejection(rejection),
                        ),
                        work_charged,
                    });
                }
                workspace.pending_binding_need = None;
                workspace.pending_binding_parent_role = None;
            }

            if base_root.is_some()
                && let Some((object, field)) = workspace.semantic.pending_candidate_child()
            {
                let need = workspace
                    .bindings
                    .binding_need_for_child(plan, object, field)
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                map_map_update_plan_rejection(rejection),
                            ),
                            work_charged,
                        }
                    })?;
                if let Some(need) = need {
                    if workspace.bindings.need_still_requires_capacity(need) {
                        let family = need.family();
                        workspace.pending_binding_parent_role = None;
                        workspace.pending_binding_need = Some(need);
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                                work_charged,
                                family: match family {
                                    ReachableSemanticBindingFamily::Fragment => {
                                        PreparedMapUpdateSemanticBindingCapacity::Fragment
                                    }
                                    ReachableSemanticBindingFamily::NestedStore => {
                                        PreparedMapUpdateSemanticBindingCapacity::NestedStore
                                    }
                                },
                            },
                        );
                    }
                    if let Err(rejection) = workspace.bindings.bind_need_no_growth(plan, need) {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                map_map_update_plan_rejection(rejection),
                            ),
                            work_charged,
                        });
                    }
                }
            }
            if let Some((required_tasks, required_seen)) =
                workspace.semantic.pending_pair_capacity()
            {
                return Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                        work_charged,
                        required_tasks,
                        required_seen,
                    },
                );
            }
            if !workspace.semantic.is_active() && workspace.semantic.pair_tasks.capacity() == 0 {
                workspace.semantic.pending_pair_capacity = Some((1, 0));
                return Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                        work_charged,
                        required_tasks: 1,
                        required_seen: 0,
                    },
                );
            }

            let mut rooted_incoming_role = None;
            let mut rooted_candidate_role = None;
            if let Some(roots) = resident_roots {
                if let Some(role) = incoming_role {
                    match workspace.canonicalize_resident_role(self, roots, role) {
                        Ok(PreparedResidentRoleCanonicalization::Scalar) => {
                            rooted_incoming_role = Some(role);
                        }
                        Ok(PreparedResidentRoleCanonicalization::Canonical(canonical)) => {
                            rooted_incoming_role = Some(canonical);
                        }
                        Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                            return Ok(
                                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                                    work_charged,
                                },
                            );
                        }
                        Err(rejection) => {
                            workspace.clear();
                            return Err(PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                    rejection,
                                ),
                                work_charged,
                            });
                        }
                    }
                }
                if let Some(role) = resident_candidate_role {
                    match workspace.canonicalize_resident_role(self, roots, role) {
                        Ok(PreparedResidentRoleCanonicalization::Scalar) => {
                            rooted_candidate_role = Some(role);
                        }
                        Ok(PreparedResidentRoleCanonicalization::Canonical(canonical)) => {
                            if canonical != role {
                                return Ok(
                                    PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                                        work_charged,
                                        duplicate_role: role,
                                        canonical_role: canonical,
                                    },
                                );
                            }
                            rooted_candidate_role = Some(canonical);
                        }
                        Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                            return Ok(
                                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                                    work_charged,
                                },
                            );
                        }
                        Err(rejection) => {
                            workspace.clear();
                            return Err(PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                    rejection,
                                ),
                                work_charged,
                            });
                        }
                    }
                }
                match workspace.preflight_rooted_pair_child(
                    self,
                    roots,
                    update_generation,
                    capability,
                    PreparedMapUpdateSemanticTaskTarget::Main,
                    false,
                ) {
                    Ok(PreparedRootedSemanticChildPreflight::Ready) => {}
                    Ok(PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule) => {
                        work_charged = work_charged.checked_add(1).ok_or_else(|| {
                            workspace.clear();
                            PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                    PreparedLexicalSemanticWorkspaceRejection::Capacity,
                                ),
                                work_charged,
                            }
                        })?;
                        if work_charged == work_budget {
                            return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                                work_charged,
                            });
                        }
                        continue;
                    }
                    Ok(PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                        required_tasks,
                        required_seen,
                    }) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                                work_charged,
                                required_tasks,
                                required_seen,
                            },
                        );
                    }
                    Ok(PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                                work_charged,
                            },
                        );
                    }
                    Ok(PreparedRootedSemanticChildPreflight::NeedBindingCapacity(family)) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                                work_charged,
                                family,
                            },
                        );
                    }
                    Ok(PreparedRootedSemanticChildPreflight::NeedResidentRoot(need)) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                                work_charged,
                                need,
                            },
                        );
                    }
                    Ok(PreparedRootedSemanticChildPreflight::NeedResidentRootPair(needs)) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                                work_charged,
                                needs,
                            },
                        );
                    }
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                                work_charged,
                            },
                        );
                    }
                    Err(rejection) => {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                            work_charged,
                        });
                    }
                }
            }
            let bound_candidate = if let Some(root) = base_root {
                Some(match workspace.bindings.prepared_source(plan, root) {
                    Ok(source) => source,
                    Err(rejection) => {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                map_map_update_plan_rejection(rejection),
                            ),
                            work_charged,
                        });
                    }
                })
            } else {
                None
            };
            let candidate_source = if let Some(bound_candidate) = bound_candidate.as_ref() {
                if resident_candidate.is_some() || workspace.pending_resident_root.is_some() {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::Candidate,
                        ),
                        work_charged,
                    });
                }
                PreparedLexicalSemanticSource::Candidate(bound_candidate)
            } else {
                let need = PreparedMapUpdateResidentSemanticRootNeed {
                    update_generation,
                    source_role,
                    locus: PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                        hash,
                        candidate,
                        base_candidate_count: base_route.candidate_count(),
                        base_depth: base_route.route_depth(),
                        overlay_candidate_count: overlay_route.candidate_count(),
                        overlay_depth: overlay_route.report().route_depth,
                        plan: Arc::downgrade(plan),
                        store: receipt.source_store.clone(),
                    },
                };
                if workspace
                    .pending_resident_root
                    .as_ref()
                    .is_some_and(|pending| !pending.matches(&need))
                {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::Candidate,
                        ),
                        work_charged,
                    });
                }
                let Some(resident_candidate) = resident_candidate else {
                    workspace.pending_resident_root = Some(need.clone());
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                            work_charged,
                            need,
                        },
                    );
                };
                let token = overlay_route
                    .candidate(candidate)
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                map_map_update_plan_rejection(map_overlay_query_rejection(
                                    rejection,
                                )),
                            ),
                            work_charged,
                        }
                    })?
                    .ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                            ),
                            work_charged,
                        }
                    })?
                    .key();
                let descriptor = self.map_update_hamt_descriptor(source).ok_or_else(|| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                        ),
                        work_charged,
                    }
                })?;
                let live = LiveB5Source::open_region_set_detach(self).map_err(|_| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                        ),
                        work_charged,
                    }
                })?;
                let qualified = live
                    .qualify_resident_map_origin(
                        descriptor,
                        *token,
                        ResidentMapOriginRole::Key,
                        RelocationWordLocation::Root(0),
                    )
                    .map_err(|_| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                            ),
                            work_charged,
                        }
                    })?;
                let word = qualified
                    .descriptor
                    .child(qualified.offset)
                    .ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                PreparedMapUpdateSemanticPlanRejection::BindingExpired,
                            ),
                            work_charged,
                        }
                    })?;
                if word.raw() != resident_candidate.raw() {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                        ),
                        work_charged,
                    });
                }
                workspace.pending_resident_root = None;
                let source =
                    if let (Some(roots), Some(role)) = (resident_roots, rooted_candidate_role) {
                        RootedLiveRegionSemanticSource::new(
                            self,
                            roots,
                            role,
                            &workspace.resident_identities,
                            &workspace.map_schedules,
                            &workspace.map_schedule_indices,
                        )
                        .map(PreparedLexicalSemanticSource::RootedResident)
                    } else {
                        self.lexical_semantic_source(PreparedLexicalSemanticOperandRef::Resident(
                            resident_candidate,
                        ))
                    };
                match source {
                    Ok(source) => source,
                    Err(rejection) => {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                map_lexical_semantic_rejection(rejection),
                            ),
                            work_charged,
                        });
                    }
                }
            };
            let incoming_source =
                if let (Some(roots), Some(role)) = (resident_roots, rooted_incoming_role) {
                    RootedLiveRegionSemanticSource::new(
                        self,
                        roots,
                        role,
                        &workspace.resident_identities,
                        &workspace.map_schedules,
                        &workspace.map_schedule_indices,
                    )
                    .map(PreparedLexicalSemanticSource::RootedResident)
                } else {
                    self.lexical_semantic_source(incoming)
                };
            let incoming_source = match incoming_source {
                Ok(source) => source,
                Err(rejection) => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            map_lexical_semantic_rejection(rejection),
                        ),
                        work_charged,
                    });
                }
            };
            let mut slice_failure_work = 0_usize;
            let progress = self
                .start_or_resume_lexical_semantic_sources_inner(
                    &mut workspace.semantic,
                    PreparedLexicalSemanticAuthority::Activated(capability),
                    PreparedLexicalSemanticPurpose::ExactEquality,
                    incoming_source,
                    candidate_source,
                    1,
                    &mut slice_failure_work,
                    None,
                )
                .map_err(|rejection| {
                    let total = work_charged.saturating_add(slice_failure_work);
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged: total,
                    }
                })?;
            match progress {
                PreparedLexicalSemanticWorkspaceProgress::Pending {
                    work_charged: slice,
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    if work_charged == work_budget {
                        return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                            work_charged,
                        });
                    }
                    continue;
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                    work_charged: slice,
                    required_tasks,
                    required_seen,
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                            work_charged,
                            required_tasks,
                            required_seen,
                        },
                    );
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: slice,
                    result: PreparedLexicalSemanticResult::Equality(equal),
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    return Ok(PreparedMapUpdateCandidateSemanticProgress::Ready {
                        work_charged,
                        equal,
                    });
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready { .. } => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                        ),
                        work_charged,
                    });
                }
            }
        }
    }

    /// Hash one inventoried map-update operand without retaining its word.
    ///
    /// Canonical resident roles, semantic tasks, and charged progress remain
    /// in the candidate workspace across scheduler slices. Compound child
    /// reads stop at the same typed root-admission seam as candidate equality;
    /// no live object coordinate survives outside the current publication.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_rooted_hash(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        root_role: usize,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        if work_budget == 0 {
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::EmptyWorkBudget,
                ),
                work_charged: 0,
            });
        }
        if workspace
            .receipt_update_generation
            .is_some_and(|retained| retained != update_generation)
            || workspace.receipt_pair.is_some()
            || workspace.receipt_source.is_some_and(|retained| {
                retained != PreparedMapUpdateSemanticReceiptSource::ResidentRole(root_role)
            })
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            });
        }
        if roots.word(root_role).is_none() {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            });
        }
        let observed = self.root_scan_identity(lease).map_err(|_| {
            workspace.clear();
            PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                ),
                work_charged: 0,
            }
        })?;
        if workspace
            .resident_publication
            .as_ref()
            .is_some_and(|retained| !retained.same_publication(&observed))
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                ),
                work_charged: 0,
            });
        }
        workspace.receipt_update_generation = Some(update_generation);
        workspace.receipt_source = Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(
            root_role,
        ));
        workspace.resident_publication = Some(observed);

        // Immediate roots have no child schedule or retained semantic cursor.
        // Keep the ordinary receipt stamps above and the activated VM check,
        // then use the same scalar digest as the generic lexical engine.
        if workspace.semantic.is_clear()
            && workspace.pending_resident_role.is_none()
            && workspace.pending_resident_root.is_none()
        {
            let immediate = match roots.word(root_role).and_then(|word| word.decode().ok()) {
                Some(DecodedExecutionWord::Small(value)) => {
                    Some(CanonicalSmall::new(value).map(SemanticScalar::Small))
                }
                Some(DecodedExecutionWord::Nil) => Some(Ok(SemanticScalar::Nil)),
                _ => None,
            };
            if let Some(immediate) = immediate {
                self.lexical_root_scan_identity(capability.vm())
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::TermDomain(rejection),
                            ),
                            work_charged: 0,
                        }
                    })?;
                let scalar = immediate.map_err(|rejection| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            map_lexical_semantic_rejection(rejection),
                        ),
                        work_charged: 1,
                    }
                })?;
                let hash = hash_scalar(&FixedMapKeyState, &scalar, &mut SemanticWork::default())
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                map_lexical_semantic_rejection(rejection),
                            ),
                            work_charged: 1,
                        }
                    })?;
                return Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyHash {
                    work_charged: 1,
                    hash,
                });
            }
        }

        let mut work_charged = 0_usize;
        loop {
            if let Some(role) = workspace.pending_resident_role {
                match workspace.canonicalize_resident_role(self, roots, role) {
                    Ok(PreparedResidentRoleCanonicalization::Canonical(canonical))
                        if canonical != role =>
                    {
                        if !workspace.replace_pending_resident_role(role, canonical) {
                            workspace.clear();
                            return Err(PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                    PreparedMapUpdateSemanticPlanRejection::Candidate,
                                ),
                                work_charged,
                            });
                        }
                        workspace.pending_resident_role = None;
                        workspace.pending_resident_root = None;
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                                work_charged,
                                duplicate_role: role,
                                canonical_role: canonical,
                            },
                        );
                    }
                    Ok(
                        PreparedResidentRoleCanonicalization::Scalar
                        | PreparedResidentRoleCanonicalization::Canonical(_),
                    ) => {
                        workspace.pending_resident_role = None;
                        workspace.pending_resident_root = None;
                    }
                    Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                                work_charged,
                            },
                        );
                    }
                    Err(rejection) => {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                            work_charged,
                        });
                    }
                }
            }

            let canonical_root = match workspace.canonicalize_resident_role(self, roots, root_role)
            {
                Ok(PreparedResidentRoleCanonicalization::Scalar) => root_role,
                Ok(PreparedResidentRoleCanonicalization::Canonical(role)) => role,
                Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                            work_charged,
                        },
                    );
                }
                Err(rejection) => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                        work_charged,
                    });
                }
            };

            if let Some((required_tasks, required_seen)) =
                workspace.semantic.pending_hash_capacity()
            {
                return Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                        work_charged,
                        required_tasks,
                        required_seen,
                    },
                );
            }
            if !workspace.semantic.is_active() && workspace.semantic.hash_tasks.capacity() == 0 {
                workspace.semantic.pending_hash_capacity = Some((1, 0));
                return Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                        work_charged,
                        required_tasks: 1,
                        required_seen: 0,
                    },
                );
            }
            match workspace.preflight_rooted_pair_child(
                self,
                roots,
                update_generation,
                capability,
                PreparedMapUpdateSemanticTaskTarget::Main,
                false,
            ) {
                Ok(PreparedRootedSemanticChildPreflight::Ready) => {}
                Ok(PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule) => {
                    work_charged = work_charged.checked_add(1).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    if work_charged == work_budget {
                        return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                            work_charged,
                        });
                    }
                    continue;
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                    required_tasks,
                    required_seen,
                }) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                            work_charged,
                            required_tasks,
                            required_seen,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                            work_charged,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedBindingCapacity(family)) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                            work_charged,
                            family,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedResidentRoot(need)) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                            work_charged,
                            need,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedResidentRootPair(needs)) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                            work_charged,
                            needs,
                        },
                    );
                }
                Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                            work_charged,
                        },
                    );
                }
                Err(rejection) => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                        work_charged,
                    });
                }
            }

            let source = match RootedLiveRegionSemanticSource::new(
                self,
                roots,
                canonical_root,
                &workspace.resident_identities,
                &workspace.map_schedules,
                &workspace.map_schedule_indices,
            ) {
                Ok(source) => PreparedLexicalSemanticSource::RootedResident(source),
                Err(rejection) => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            map_lexical_semantic_rejection(rejection),
                        ),
                        work_charged,
                    });
                }
            };
            let progress = self
                .start_or_resume_lexical_semantic_hash_source(
                    &mut workspace.semantic,
                    capability,
                    source,
                    1,
                )
                .map_err(|failure| {
                    let total = work_charged.saturating_add(failure.work_charged);
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            failure.rejection,
                        ),
                        work_charged: total,
                    }
                })?;
            match progress {
                PreparedLexicalSemanticWorkspaceProgress::Pending {
                    work_charged: slice,
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    if work_charged == work_budget {
                        return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                            work_charged,
                        });
                    }
                    continue;
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                    work_charged: slice,
                    required_tasks,
                    required_seen,
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                            work_charged,
                            required_tasks,
                            required_seen,
                        },
                    );
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: slice,
                    result: PreparedLexicalSemanticResult::Hash(hash),
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    return Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyHash {
                        work_charged,
                        hash,
                    });
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready { .. } => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                        ),
                        work_charged,
                    });
                }
            }
        }
    }

    /// Advance one source-free resident map snapshot schedule.
    ///
    /// The retained workspace owns only logical checkpoints and inventoried
    /// role ordinals. Store roots and resident overlay tokens are rederived
    /// under the current source role on every call. Capacity is requested
    /// before any corresponding schedule or semantic mutation.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_resident_map_snapshot(
        &self,
        lease: &SchedulerTermLease,
        snapshot_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        source_role: usize,
        position: usize,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        order: PreparedResidentMapSnapshotOrder,
        work_budget: usize,
    ) -> Result<PreparedResidentMapSnapshotProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        if !lease.belongs_to_vm(capability.vm()) {
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::TermDomain(
                        TermDomainClockRejection::DomainMismatch,
                    ),
                ),
                work_charged: 0,
            });
        }
        self.start_or_resume_resident_map_snapshot_inner(
            lease,
            snapshot_generation,
            workspace,
            roots,
            Some(capability),
            source_role,
            position,
            direction,
            role,
            order,
            work_budget,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "root inventory, version, source role, position, projection role and budget remain distinct"
    )]
    pub(super) fn start_or_resume_resident_map_representation_snapshot(
        &self,
        lease: &SchedulerTermLease,
        snapshot_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        source_role: usize,
        position: usize,
        role: RegionSetPersistentMapSnapshotRole,
        work_budget: usize,
    ) -> Result<PreparedResidentMapSnapshotProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        self.start_or_resume_resident_map_snapshot_inner(
            lease,
            snapshot_generation,
            workspace,
            roots,
            None,
            source_role,
            position,
            RegionSetPersistentMapSnapshotDirection::Forward,
            role,
            PreparedResidentMapSnapshotOrder::Representation,
            work_budget,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_resident_map_snapshot_inner(
        &self,
        lease: &SchedulerTermLease,
        snapshot_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: Option<&crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>>,
        source_role: usize,
        position: usize,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        order: PreparedResidentMapSnapshotOrder,
        work_budget: usize,
    ) -> Result<PreparedResidentMapSnapshotProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        let fail = |rejection, work_charged| PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
            work_charged,
        };
        if work_budget == 0 {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::EmptyWorkBudget,
                ),
                work_charged: 0,
            });
        }
        let identity = PreparedMapUpdateSemanticReceiptSource::ResidentRole(source_role);
        if workspace
            .receipt_update_generation
            .is_some_and(|retained| retained != snapshot_generation)
            || workspace.receipt_pair.is_some()
            || workspace
                .receipt_source
                .is_some_and(|retained| retained != identity)
        {
            workspace.clear();
            return Err(fail(
                PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                0,
            ));
        }
        let observed = match capability {
            Some(capability) => self.lexical_root_scan_identity(capability.vm()),
            None => self.root_scan_identity(lease),
        }
        .map_err(|_| {
            workspace.clear();
            fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged, 0)
        })?;
        if workspace
            .resident_publication
            .as_ref()
            .is_some_and(|retained| !retained.same_publication(&observed))
        {
            workspace.clear();
            return Err(fail(
                PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                0,
            ));
        }
        workspace.receipt_update_generation = Some(snapshot_generation);
        workspace.receipt_source = Some(identity);
        workspace.resident_publication = Some(observed);
        let mode = match order {
            PreparedResidentMapSnapshotOrder::Representation => {
                PreparedMapUpdateHybridScheduleMode::UnorderedHash
            }
            PreparedResidentMapSnapshotOrder::ExactKey => {
                PreparedMapUpdateHybridScheduleMode::Ordered
            }
        };
        let mut work_charged = 0_usize;
        // The owner stays immutable through this invocation. Share only its
        // scoped reader; every role and projection retains its own checks.
        let mut open_source = None;
        loop {
            if let Some(pending_role) = workspace.pending_resident_role {
                match workspace.canonicalize_resident_role_with_open_source(
                    self,
                    roots,
                    pending_role,
                    &mut open_source,
                ) {
                    Ok(PreparedResidentRoleCanonicalization::Canonical(canonical))
                        if canonical != pending_role =>
                    {
                        if !workspace.replace_pending_resident_role(pending_role, canonical) {
                            workspace.clear();
                            return Err(fail(
                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                                work_charged,
                            ));
                        }
                        workspace.pending_resident_role = None;
                        workspace.pending_resident_root = None;
                        return Ok(
                            PreparedResidentMapSnapshotProgress::RetireDuplicateResidentRoot {
                                work_charged,
                                duplicate_role: pending_role,
                                canonical_role: canonical,
                            },
                        );
                    }
                    Ok(
                        PreparedResidentRoleCanonicalization::Scalar
                        | PreparedResidentRoleCanonicalization::Canonical(_),
                    ) => {
                        workspace.pending_resident_role = None;
                        workspace.pending_resident_root = None;
                    }
                    Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                        return Ok(
                            PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                                work_charged,
                            },
                        );
                    }
                    Err(rejection) => {
                        workspace.clear();
                        return Err(fail(rejection, work_charged));
                    }
                }
            }
            match workspace.canonicalize_resident_role_with_open_source(
                self,
                roots,
                source_role,
                &mut open_source,
            ) {
                Ok(PreparedResidentRoleCanonicalization::Scalar) => {
                    workspace.clear();
                    return Err(fail(
                        PreparedMapUpdateSemanticPlanRejection::MapRoot,
                        work_charged,
                    ));
                }
                Ok(PreparedResidentRoleCanonicalization::Canonical(canonical))
                    if canonical != source_role =>
                {
                    workspace.clear();
                    return Err(fail(
                        PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                        work_charged,
                    ));
                }
                Ok(PreparedResidentRoleCanonicalization::Canonical(_)) => {}
                Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                    return Ok(
                        PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                            work_charged,
                        },
                    );
                }
                Err(rejection) => {
                    workspace.clear();
                    return Err(fail(rejection, work_charged));
                }
            }

            let source = roots.word(source_role).ok_or_else(|| {
                workspace.clear();
                fail(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                    work_charged,
                )
            })?;
            if open_source.is_none() {
                open_source = Some(LiveB5Source::open_region_set_detach(self).map_err(|_| {
                    workspace.clear();
                    fail(
                        map_map_update_plan_rejection(
                            PersistentMapRejection::InvalidFragmentProjection,
                        ),
                        work_charged,
                    )
                })?);
            }
            let semantic = LiveRegionSemanticSource::from_open_source(
                self,
                open_source
                    .as_ref()
                    .expect("the map snapshot opened its source"),
                source,
            )
            .map_err(|rejection| {
                workspace.clear();
                fail(map_map_update_plan_rejection(rejection), work_charged)
            })?;
            let pair_count = semantic.flat_map_root_pair_count().map_err(|rejection| {
                workspace.clear();
                let rejection =
                    if matches!(rejection, PersistentMapRejection::SemanticContract { .. }) {
                        PreparedMapUpdateSemanticPlanRejection::SourceChanged
                    } else {
                        map_map_update_plan_rejection(rejection)
                    };
                fail(rejection, work_charged)
            })?;
            if let Some(pair_count) = pair_count {
                if position == pair_count {
                    return Ok(PreparedResidentMapSnapshotProgress::End { work_charged });
                }
                if position > pair_count {
                    workspace.clear();
                    return Err(fail(
                        PreparedMapUpdateSemanticPlanRejection::Candidate,
                        work_charged,
                    ));
                }
                let pair = match direction {
                    RegionSetPersistentMapSnapshotDirection::Forward => position,
                    RegionSetPersistentMapSnapshotDirection::Reverse => pair_count - position - 1,
                };
                return workspace
                    .step_flat_snapshot(
                        snapshot_generation,
                        source_role,
                        pair,
                        pair_count,
                        role,
                        order,
                        position + 1 < pair_count,
                    )
                    .map_err(|rejection| {
                        workspace.clear();
                        fail(rejection, work_charged)
                    });
            }
            if workspace.flat_snapshot_entry.is_some() {
                workspace.clear();
                return Err(fail(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                    work_charged,
                ));
            }

            let direct_hamt = match semantic.root_value().map_err(|rejection| {
                workspace.clear();
                fail(map_map_update_plan_rejection(rejection), work_charged)
            })? {
                SemanticValue::Object(object) => {
                    semantic.direct_hamt_root(object).map_err(|rejection| {
                        workspace.clear();
                        fail(map_map_update_plan_rejection(rejection), work_charged)
                    })?
                }
                SemanticValue::Scalar(_) => None,
            };
            if let Some((root, pair_count)) = direct_hamt {
                if workspace
                    .direct_schedule(source_role)
                    .is_some_and(|schedule| schedule.selected.is_some())
                {
                    if direction != RegionSetPersistentMapSnapshotDirection::Forward
                        || role != RegionSetPersistentMapSnapshotRole::Association
                        || order != PreparedResidentMapSnapshotOrder::Representation
                    {
                        workspace.clear();
                        return Err(fail(
                            PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                            work_charged,
                        ));
                    }
                    return workspace
                        .step_direct_hamt_iteration_entry(
                            snapshot_generation,
                            source_role,
                            pair_count,
                            position,
                        )
                        .map_err(|rejection| {
                            workspace.clear();
                            fail(rejection, work_charged)
                        });
                }
                let authority = match capability {
                    Some(capability) => PreparedLexicalSemanticAuthority::Activated(capability),
                    None => PreparedLexicalSemanticAuthority::Resident(lease),
                };
                let mut wire_identity = None;
                return workspace
                    .step_direct_hamt_snapshot(
                        self,
                        roots,
                        snapshot_generation,
                        authority,
                        source_role,
                        root,
                        pair_count,
                        position,
                        direction,
                        role,
                        order,
                        work_budget,
                        &mut open_source,
                        &mut wire_identity,
                    )
                    .map_err(|rejection| {
                        workspace.clear();
                        fail(rejection, work_charged)
                    });
            }

            let schedule_budget = work_budget.saturating_sub(work_charged).clamp(1, 64);
            match workspace.step_hybrid_schedule_with_open_source(
                self,
                roots,
                source_role,
                mode,
                PreparedMapUpdateSemanticTaskTarget::Snapshot,
                schedule_budget,
                &mut open_source,
            ) {
                Ok((PreparedHybridScheduleStep::Advanced, drained)) => {
                    work_charged = work_charged.checked_add(drained).ok_or_else(|| {
                        workspace.clear();
                        fail(
                            PreparedMapUpdateSemanticPlanRejection::Candidate,
                            work_charged,
                        )
                    })?;
                    if work_charged >= work_budget {
                        return Ok(PreparedResidentMapSnapshotProgress::Pending { work_charged });
                    }
                    continue;
                }
                Ok((PreparedHybridScheduleStep::NeedCapacity, _)) => {
                    return Ok(PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                        work_charged,
                    });
                }
                Ok((PreparedHybridScheduleStep::Ready, _)) => {}
                Err(rejection) => {
                    workspace.clear();
                    return Err(fail(rejection, work_charged));
                }
            }
            if mode == PreparedMapUpdateHybridScheduleMode::Ordered {
                let capability = capability.ok_or_else(|| {
                    workspace.clear();
                    fail(
                        PreparedMapUpdateSemanticPlanRejection::Candidate,
                        work_charged,
                    )
                })?;
                let remaining_budget = work_budget
                    .checked_sub(work_charged)
                    .ok_or_else(|| {
                        workspace.clear();
                        fail(
                            PreparedMapUpdateSemanticPlanRejection::Candidate,
                            work_charged,
                        )
                    })?
                    .max(1);
                let (preflight, drained) = match workspace.step_hybrid_schedule_order_with_budget(
                    self,
                    roots,
                    snapshot_generation,
                    PreparedLexicalSemanticAuthority::Activated(capability),
                    source_role,
                    remaining_budget,
                    &mut open_source,
                ) {
                    Ok(result) => result,
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        return Ok(
                            PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                                work_charged,
                            },
                        );
                    }
                    Err(rejection) => {
                        workspace.clear();
                        return Err(fail(rejection, work_charged));
                    }
                };
                work_charged = work_charged.checked_add(drained).ok_or_else(|| {
                    workspace.clear();
                    fail(
                        PreparedMapUpdateSemanticPlanRejection::Candidate,
                        work_charged,
                    )
                })?;
                match preflight {
                    PreparedRootedSemanticChildPreflight::Ready => {}
                    PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule => {
                        if work_charged >= work_budget {
                            return Ok(PreparedResidentMapSnapshotProgress::Pending {
                                work_charged,
                            });
                        }
                        continue;
                    }
                    PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                        required_tasks,
                        required_seen,
                    } => {
                        return Ok(PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                            work_charged,
                            required_tasks,
                            required_seen,
                        });
                    }
                    PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity => {
                        return Ok(PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                            work_charged,
                        });
                    }
                    PreparedRootedSemanticChildPreflight::NeedBindingCapacity(family) => {
                        return Ok(PreparedResidentMapSnapshotProgress::NeedBindingCapacity {
                            work_charged,
                            family,
                        });
                    }
                    PreparedRootedSemanticChildPreflight::NeedResidentRoot(need) => {
                        return Ok(
                            PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                                work_charged,
                                need,
                            },
                        );
                    }
                    PreparedRootedSemanticChildPreflight::NeedResidentRootPair(_) => {
                        workspace.clear();
                        return Err(fail(
                            PreparedMapUpdateSemanticPlanRejection::Candidate,
                            work_charged,
                        ));
                    }
                }
            }

            let schedule_index = workspace.map_schedule_indices.get(&source_role).copied();
            let selected = schedule_index
                .and_then(|index| workspace.map_schedules.get(index))
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                .filter(|schedule| {
                    schedule.parent_role == source_role
                        && schedule.requester == PreparedMapUpdateSemanticTaskTarget::Snapshot
                        && schedule.mode == mode
                        && match mode {
                            PreparedMapUpdateHybridScheduleMode::Ordered => {
                                schedule.state == PreparedMapUpdateHybridScheduleState::ReadyOrdered
                            }
                            PreparedMapUpdateHybridScheduleMode::UnorderedHash => {
                                schedule.state
                                    == PreparedMapUpdateHybridScheduleState::ReadyUnordered
                            }
                        }
                });
            let Some(schedule) = selected else {
                workspace.clear();
                return Err(fail(
                    PreparedMapUpdateSemanticPlanRejection::Candidate,
                    work_charged,
                ));
            };
            let pair_count = schedule.entries.len();
            if position == pair_count {
                return Ok(PreparedResidentMapSnapshotProgress::End { work_charged });
            }
            if position > pair_count {
                workspace.clear();
                return Err(fail(
                    PreparedMapUpdateSemanticPlanRejection::Candidate,
                    work_charged,
                ));
            }
            let pair = match direction {
                RegionSetPersistentMapSnapshotDirection::Forward => position,
                RegionSetPersistentMapSnapshotDirection::Reverse => pair_count - position - 1,
            };
            let pair = if order == PreparedResidentMapSnapshotOrder::ExactKey {
                *schedule.permutation.get(pair).ok_or_else(|| {
                    fail(
                        PreparedMapUpdateSemanticPlanRejection::Candidate,
                        work_charged,
                    )
                })?
            } else {
                pair
            };
            let entry = schedule.entries.get(pair).copied().ok_or_else(|| {
                fail(
                    PreparedMapUpdateSemanticPlanRejection::Candidate,
                    work_charged,
                )
            })?;
            let version = schedule.version.clone();
            if matches!(
                entry.checkpoint,
                PreparedMapUpdateHybridEntryCheckpoint::Overlay(_)
            ) {
                let needed_side = match role {
                    RegionSetPersistentMapSnapshotRole::Association if entry.key_role.is_none() => {
                        Some(PreparedMapUpdateHybridEntrySide::Key)
                    }
                    RegionSetPersistentMapSnapshotRole::Association
                        if entry.value_role.is_none() =>
                    {
                        Some(PreparedMapUpdateHybridEntrySide::Value)
                    }
                    RegionSetPersistentMapSnapshotRole::Key if entry.key_role.is_none() => {
                        Some(PreparedMapUpdateHybridEntrySide::Key)
                    }
                    RegionSetPersistentMapSnapshotRole::Value if entry.value_role.is_none() => {
                        Some(PreparedMapUpdateHybridEntrySide::Value)
                    }
                    _ => None,
                };
                if let Some(side) = needed_side {
                    let need = PreparedMapUpdateResidentSemanticRootNeed {
                        update_generation: snapshot_generation,
                        source_role,
                        locus: PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
                            parent_role: source_role,
                            pair,
                            pair_count,
                            side,
                            checkpoint: entry.checkpoint,
                            version,
                        },
                    };
                    match workspace.pending_resident_root.as_ref() {
                        None => workspace.pending_resident_root = Some(need.clone()),
                        Some(pending) if pending.matches(&need) => {}
                        Some(_) => {
                            workspace.clear();
                            return Err(fail(
                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                                work_charged,
                            ));
                        }
                    }
                    return Ok(
                        PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                            work_charged,
                            need,
                        },
                    );
                }
            }
            return Ok(PreparedResidentMapSnapshotProgress::Ready {
                work_charged,
                entry: PreparedResidentMapSnapshotEntry {
                    checkpoint: Some(entry.checkpoint),
                    key_role: entry.key_role,
                    value_role: entry.value_role,
                },
                has_more: position + 1 < pair_count,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_direct_routed_map_equality(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        map_role: usize,
        receipt: &PreparedDirectHamtPointCandidates,
        candidate: usize,
        candidate_role: Option<usize>,
        incoming: PreparedLexicalSemanticOperandRef<'_>,
        incoming_role: Option<usize>,
        incoming_activated: Option<usize>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        let fail = |rejection| PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
            work_charged: 0,
        };
        let map = roots
            .word(map_role)
            .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch))?;
        let candidate_word = self
            .direct_hamt_point_candidate_key(
                lease,
                map,
                update_generation,
                map_role,
                receipt,
                candidate,
            )
            .map_err(fail)?;
        let Some(candidate_role) = candidate_role else {
            // Route qualification above proves which actual key is compared.
            // A never-started immediate comparison needs no descendant root.
            if workspace.pending_resident_root.is_none()
                && workspace.pending_resident_role.is_none()
                && workspace.semantic.is_clear()
                && let PreparedLexicalSemanticOperandRef::Resident(incoming) = incoming
                && is_immediate_execution_word(incoming)
                && is_immediate_execution_word(candidate_word)
            {
                return Ok(PreparedMapUpdateCandidateSemanticProgress::Ready {
                    work_charged: 1,
                    equal: incoming.raw() == candidate_word.raw(),
                });
            }
            let need = PreparedMapUpdateResidentSemanticRootNeed {
                update_generation,
                source_role: map_role,
                locus: PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate {
                    receipt: *receipt,
                    candidate,
                },
            };
            match workspace.pending_resident_root.as_ref() {
                None => workspace.pending_resident_root = Some(need.clone()),
                Some(pending) if pending.matches(&need) => {}
                Some(_) => return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate)),
            }
            return Ok(
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged: 0,
                    need,
                },
            );
        };
        if roots.word(candidate_role) != Some(candidate_word) {
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged));
        }
        // Canonicalize the newly admitted route key before the equality pair
        // captures its roles. Its actual query-key alias can retire the new
        // slot without changing an already-started comparison's identity.
        if workspace
            .pending_resident_root
            .as_ref()
            .is_some_and(|need| {
                matches!(
                    need.locus,
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate { .. }
                )
            })
        {
            if workspace.pending_resident_role != Some(candidate_role) {
                return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate));
            }
            if let Some(incoming_role) = incoming_role
                && matches!(
                    workspace
                        .canonicalize_resident_role(self, roots, incoming_role)
                        .map_err(fail)?,
                    PreparedResidentRoleCanonicalization::NeedCapacity
                )
            {
                return Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                        work_charged: 0,
                    },
                );
            }
            let canonical = workspace
                .canonicalize_resident_role(self, roots, candidate_role)
                .map_err(fail)?;
            match canonical {
                PreparedResidentRoleCanonicalization::NeedCapacity => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                            work_charged: 0,
                        },
                    );
                }
                PreparedResidentRoleCanonicalization::Canonical(canonical)
                    if canonical != candidate_role =>
                {
                    workspace.pending_resident_root = None;
                    workspace.pending_resident_role = None;
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                            work_charged: 0,
                            duplicate_role: candidate_role,
                            canonical_role: canonical,
                        },
                    );
                }
                PreparedResidentRoleCanonicalization::Scalar
                | PreparedResidentRoleCanonicalization::Canonical(_) => {
                    workspace.pending_resident_root = None;
                    workspace.pending_resident_role = None;
                }
            }
        }
        self.start_or_resume_map_update_semantic_pair(
            lease,
            update_generation,
            workspace,
            roots,
            capability,
            PreparedLexicalSemanticPurpose::ExactEquality,
            incoming,
            incoming_role,
            incoming_activated,
            PreparedLexicalSemanticOperandRef::Resident(candidate_word),
            Some(candidate_role),
            None,
            work_budget,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_or_resume_routed_map_lookup(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        map_role: usize,
        incoming: PreparedLexicalSemanticOperandRef<'_>,
        incoming_role: Option<usize>,
        incoming_activated: Option<usize>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        let fail = |rejection| PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
            work_charged: 0,
        };
        if work_budget == 0 {
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate));
        }
        let source = roots
            .word(map_role)
            .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch))?;
        let key = match (incoming, incoming_role, incoming_activated) {
            (PreparedLexicalSemanticOperandRef::Resident(word), Some(role), None)
                if roots.word(role).map(ExecutionWord::raw) == Some(word.raw()) =>
            {
                PreparedMapUpdateSemanticReceiptSource::ResidentRole(role)
            }
            (PreparedLexicalSemanticOperandRef::Activated(_), None, Some(ordinal)) => {
                PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(ordinal)
            }
            _ => {
                workspace.clear();
                return Err(fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch));
            }
        };
        let observed = self
            .root_scan_identity(lease)
            .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
        if workspace
            .resident_publication
            .as_ref()
            .is_some_and(|retained| !retained.same_publication(&observed))
        {
            workspace.clear();
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged));
        }
        let mut query = if let Some(query) = workspace.routed_lookup.take() {
            if query.generation != update_generation
                || query.map_role != map_role
                || query.key != key
                || query.purpose != purpose
                || !Arc::ptr_eq(&query.qualification, capability.qualification())
            {
                workspace.clear();
                return Err(fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch));
            }
            query
        } else {
            if !workspace.is_clear() {
                workspace.clear();
                return Err(fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch));
            }
            let source_receipt = if self.map_update_hamt_descriptor(source).is_some() {
                PreparedRoutedMapLookupSource::Store(
                    self.prepare_map_update_semantic_plan_receipt(
                        lease,
                        source,
                        update_generation,
                        map_role,
                    )
                    .map_err(fail)?,
                )
            } else {
                let (_, pair_count) = self
                    .map_update_direct_hamt_shape(source)
                    .map_err(fail)?
                    .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::MapRoot))?;
                PreparedRoutedMapLookupSource::Direct {
                    pair_count,
                    candidates: None,
                    root_prefix: roots
                        .roots
                        .len()
                        .checked_add(roots.semantic_roots.len())
                        .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?,
                }
            };
            if purpose == PreparedLexicalSemanticPurpose::GetMapElements {
                let barrier = usize::try_from(update_generation)
                    .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
                workspace
                    .semantic
                    .begin_instruction_barrier(barrier, purpose)
                    .and_then(|()| workspace.semantic.begin_get_map_elements_selection(1))
                    .and_then(|()| workspace.semantic.begin_operand_sequence(1).map(drop))
                    .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged: 0,
                    })?;
                workspace
                    .semantic
                    .revalidate_get_map_elements_selection(&observed, capability.qualification())
                    .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged: 0,
                    })?;
            }
            PreparedRoutedMapLookup {
                generation: update_generation,
                map_role,
                key,
                purpose,
                qualification: Arc::clone(capability.qualification()),
                source: source_receipt,
                stage: PreparedRoutedMapLookupStage::Hash,
                candidate_role: None,
            }
        };
        match &query.source {
            PreparedRoutedMapLookupSource::Store(receipt) => {
                self.revalidate_map_update_semantic_plan(
                    lease,
                    receipt,
                    source,
                    update_generation,
                    map_role,
                )
                .map_err(|rejection| fail(map_map_update_plan_rejection(rejection)))?;
            }
            PreparedRoutedMapLookupSource::Direct {
                pair_count,
                candidates,
                ..
            } => {
                let (_, observed_count) = self
                    .map_update_direct_hamt_shape(source)
                    .map_err(fail)?
                    .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
                if observed_count != *pair_count {
                    workspace.clear();
                    return Err(fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged));
                }
                if let Some(receipt) = candidates {
                    self.revalidate_direct_hamt_point_route(
                        lease,
                        source,
                        update_generation,
                        map_role,
                        receipt,
                    )
                    .map_err(fail)?;
                }
            }
        }
        if let PreparedRoutedMapLookupStage::RetireRoots { hash, candidate } = query.stage {
            let PreparedRoutedMapLookupSource::Direct { root_prefix, .. } = &query.source else {
                workspace.clear();
                return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate));
            };
            if roots.roots.len().checked_add(roots.semantic_roots.len()) != Some(*root_prefix) {
                workspace.clear();
                return Err(fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch));
            }
            query.stage = PreparedRoutedMapLookupStage::Collision { hash, candidate };
        }
        // The outer selection envelope is temporarily moved out while the
        // existing hash or collision engine owns operation-local state.
        let barrier = workspace.semantic.instruction_barrier.take();
        let sequence = workspace.semantic.operand_sequence.take();
        let selection = workspace.semantic.get_map_elements.take();
        let progress = match query.stage {
            PreparedRoutedMapLookupStage::Hash => match incoming {
                PreparedLexicalSemanticOperandRef::Resident(_) => self
                    .start_or_resume_map_update_rooted_hash(
                        lease,
                        update_generation,
                        incoming_role.expect("a qualified resident key has a role"),
                        roots,
                        workspace,
                        capability,
                        work_budget,
                    ),
                PreparedLexicalSemanticOperandRef::Activated(operand) => self
                    .start_or_resume_map_update_activated_hash(
                        lease,
                        update_generation,
                        incoming_activated.expect("a qualified activated key has an ordinal"),
                        workspace,
                        capability,
                        operand,
                        work_budget,
                    ),
            },
            PreparedRoutedMapLookupStage::Collision { hash, candidate } => match &query.source {
                PreparedRoutedMapLookupSource::Store(receipt) => {
                    let count = self
                        .map_update_candidate_count(
                            lease,
                            receipt,
                            source,
                            update_generation,
                            map_role,
                            hash,
                        )
                        .map_err(fail);
                    match count {
                        Err(failure) => Err(failure),
                        Ok(count) if candidate == count => Ok(
                            PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership {
                                work_charged: 1,
                                found: false,
                            },
                        ),
                        Ok(count) if candidate < count => self
                            .start_or_resume_map_update_candidate_equality(
                                lease,
                                receipt,
                                source,
                                update_generation,
                                map_role,
                                hash,
                                candidate,
                                workspace,
                                Some(roots),
                                capability,
                                incoming,
                                incoming_role,
                                query.candidate_role.and_then(|role| roots.word(role)),
                                query.candidate_role,
                                work_budget,
                            ),
                        Ok(_) => Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate)),
                    }
                }
                PreparedRoutedMapLookupSource::Direct { candidates, .. } => {
                    let receipt = candidates
                        .as_ref()
                        .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
                    if receipt.hash != hash || candidate > receipt.candidate_count {
                        Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate))
                    } else if candidate == receipt.candidate_count {
                        Ok(
                            PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership {
                                work_charged: 1,
                                found: false,
                            },
                        )
                    } else {
                        self.start_or_resume_direct_routed_map_equality(
                            lease,
                            update_generation,
                            workspace,
                            roots,
                            capability,
                            map_role,
                            receipt,
                            candidate,
                            query.candidate_role,
                            incoming,
                            incoming_role,
                            incoming_activated,
                            work_budget,
                        )
                    }
                }
            },
            PreparedRoutedMapLookupStage::RetireRoots { .. }
            | PreparedRoutedMapLookupStage::Matched { .. } => {
                Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate))
            }
        };
        match progress {
            Err(failure) => {
                workspace.clear();
                Err(failure)
            }
            Ok(progress) => {
                workspace.semantic.instruction_barrier = barrier;
                workspace.semantic.operand_sequence = sequence;
                workspace.semantic.get_map_elements = selection;
                workspace.resident_publication = Some(observed.clone());
                let progress = match progress {
                    PreparedMapUpdateCandidateSemanticProgress::ReadyHash {
                        work_charged,
                        hash,
                    } => {
                        if let PreparedRoutedMapLookupSource::Direct {
                            pair_count,
                            candidates,
                            ..
                        } = &mut query.source
                        {
                            let receipt = self
                                .prepare_direct_hamt_point_candidates(
                                    lease,
                                    source,
                                    update_generation,
                                    map_role,
                                    hash,
                                )
                                .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                        rejection,
                                    ),
                                    work_charged,
                                })?;
                            if receipt.pair_count != *pair_count {
                                workspace.clear();
                                return Err(PreparedMapUpdateCandidateSemanticFailure {
                                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                                    ),
                                    work_charged,
                                });
                            }
                            *candidates = Some(receipt);
                        }
                        // Move only the outer envelope across the hash-to-route
                        // handoff; the old key operation and receipts are retired.
                        let barrier = workspace.semantic.instruction_barrier.take();
                        let sequence = workspace.semantic.operand_sequence.take();
                        let selection = workspace.semantic.get_map_elements.take();
                        workspace.clear();
                        workspace.semantic.instruction_barrier = barrier;
                        workspace.semantic.operand_sequence = sequence;
                        workspace.semantic.get_map_elements = selection;
                        workspace.resident_publication = Some(observed.clone());
                        query.stage =
                            if matches!(query.source, PreparedRoutedMapLookupSource::Direct { .. })
                            {
                                PreparedRoutedMapLookupStage::RetireRoots { hash, candidate: 0 }
                            } else {
                                PreparedRoutedMapLookupStage::Collision { hash, candidate: 0 }
                            };
                        PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged }
                    }
                    PreparedMapUpdateCandidateSemanticProgress::Ready {
                        work_charged,
                        equal,
                    } => {
                        let PreparedRoutedMapLookupStage::Collision { hash, candidate } =
                            query.stage
                        else {
                            workspace.clear();
                            return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate));
                        };
                        if equal {
                            query.stage = PreparedRoutedMapLookupStage::Matched { hash, candidate };
                            PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership {
                                work_charged,
                                found: true,
                            }
                        } else {
                            if matches!(query.source, PreparedRoutedMapLookupSource::Direct { .. })
                            {
                                let barrier = workspace.semantic.instruction_barrier.take();
                                let sequence = workspace.semantic.operand_sequence.take();
                                let selection = workspace.semantic.get_map_elements.take();
                                workspace.clear();
                                workspace.semantic.instruction_barrier = barrier;
                                workspace.semantic.operand_sequence = sequence;
                                workspace.semantic.get_map_elements = selection;
                                workspace.resident_publication = Some(observed.clone());
                            }
                            query.candidate_role = None;
                            let candidate = candidate.checked_add(1).ok_or_else(|| {
                                fail(PreparedMapUpdateSemanticPlanRejection::Candidate)
                            })?;
                            query.stage = if matches!(
                                query.source,
                                PreparedRoutedMapLookupSource::Direct { .. }
                            ) {
                                PreparedRoutedMapLookupStage::RetireRoots { hash, candidate }
                            } else {
                                PreparedRoutedMapLookupStage::Collision { hash, candidate }
                            };
                            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged }
                        }
                    }
                    PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                        work_charged,
                        duplicate_role,
                        canonical_role,
                    } => {
                        if query.candidate_role == Some(duplicate_role) {
                            query.candidate_role = Some(canonical_role);
                        }
                        PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                            work_charged,
                            duplicate_role,
                            canonical_role,
                        }
                    }
                    other => other,
                };
                workspace.routed_lookup = Some(query);
                Ok(progress)
            }
        }
    }

    /// Compare two holder-qualified map-update operands without retaining
    /// either execution word.
    ///
    /// Resident operands name exact category-local roles and use the same
    /// canonical descendant-root admission as rooted hashing. Activated
    /// operands name exact module-literal ordinals. The typed pair receipt is
    /// refreshed after collection together with the semantic operation, so a
    /// charged scalar cursor or object task never replays.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_semantic_pair(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        let mut open_source = None;
        let mut parent_projection_cache = RootedSemanticParentProjectionCache::new();
        let mut wire_identity = None;
        self.start_or_resume_map_update_semantic_pair_inner(
            lease,
            update_generation,
            workspace,
            roots,
            PreparedLexicalSemanticAuthority::Activated(capability),
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
            false,
            &mut open_source,
            &mut parent_projection_cache,
            &mut wire_identity,
        )
    }

    /// Compare a yielding semantic pair that may admit both resident children
    /// together when its exact task and slice budget permit it.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_yielding_map_update_semantic_pair(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        let mut open_source = None;
        let mut parent_projection_cache = RootedSemanticParentProjectionCache::new();
        let mut wire_identity = None;
        self.start_or_resume_map_update_semantic_pair_inner(
            lease,
            update_generation,
            workspace,
            roots,
            PreparedLexicalSemanticAuthority::Activated(capability),
            purpose,
            left,
            left_resident_role,
            left_activated_ordinal,
            right,
            right_resident_role,
            right_activated_ordinal,
            work_budget,
            true,
            &mut open_source,
            &mut parent_projection_cache,
            &mut wire_identity,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_or_resume_map_update_semantic_pair_inner<'owner>(
        &'owner self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
        allow_root_pair: bool,
        open_source: &mut Option<LiveB5Source<'owner>>,
        parent_projection_cache: &mut RootedSemanticParentProjectionCache,
        wire_identity: &mut Option<(erly_symbols::Atom, u32)>,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        if matches!(authority, PreparedLexicalSemanticAuthority::Resident(_))
            && (!matches!(
                purpose,
                PreparedLexicalSemanticPurpose::ExactEquality
                    | PreparedLexicalSemanticPurpose::EquivalentEquality
                    | PreparedLexicalSemanticPurpose::ArithmeticOrder
                    | PreparedLexicalSemanticPurpose::TotalOrder
            ) || !matches!(
                (left, left_resident_role, left_activated_ordinal),
                (
                    PreparedLexicalSemanticOperandRef::Resident(_),
                    Some(_),
                    None
                )
            ) || !matches!(
                (right, right_resident_role, right_activated_ordinal),
                (
                    PreparedLexicalSemanticOperandRef::Resident(_),
                    Some(_),
                    None
                )
            ))
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            });
        }

        // Direct MapMembership consumers can require physical pair ordinals
        // for mutation. Value selection and key-only queries use GetMapElements
        // and consume a routed presence result without that whole-map scan.
        if matches!(
            purpose,
            PreparedLexicalSemanticPurpose::MapMembership
                | PreparedLexicalSemanticPurpose::GetMapElements
        ) && let (PreparedLexicalSemanticOperandRef::Resident(map), Some(map_role), None) =
            (left, left_resident_role, left_activated_ordinal)
            && roots.word(map_role).map(ExecutionWord::raw) == Some(map.raw())
            && (self.map_update_hamt_descriptor(map).is_some()
                || (purpose == PreparedLexicalSemanticPurpose::GetMapElements
                    && self
                        .map_update_direct_hamt_shape(map)
                        .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                            work_charged: 0,
                        })?
                        .is_some()))
        {
            let result = self.start_or_resume_routed_map_lookup(
                lease,
                update_generation,
                workspace,
                roots,
                authority
                    .activated()
                    .ok_or(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                        ),
                        work_charged: 0,
                    })?,
                purpose,
                map_role,
                right,
                right_resident_role,
                right_activated_ordinal,
                work_budget,
            );
            if result.is_err() {
                workspace.clear();
            }
            return result;
        }
        if work_budget == 0 {
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::EmptyWorkBudget,
                ),
                work_charged: 0,
            });
        }
        let starting_clear = workspace.is_clear();
        if !matches!(
            purpose,
            PreparedLexicalSemanticPurpose::ExactEquality
                | PreparedLexicalSemanticPurpose::EquivalentEquality
                | PreparedLexicalSemanticPurpose::ArithmeticOrder
                | PreparedLexicalSemanticPurpose::MapMembership
                | PreparedLexicalSemanticPurpose::GetMapElements
                | PreparedLexicalSemanticPurpose::TotalOrder
                | PreparedLexicalSemanticPurpose::FlatMapKeyOrder
                | PreparedLexicalSemanticPurpose::LoaderMapKeyOrder
        ) {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                ),
                work_charged: 0,
            });
        }
        let operand_identity = |operand: PreparedLexicalSemanticOperandRef<'_>,
                                resident_role: Option<usize>,
                                activated_ordinal: Option<usize>|
         -> Option<PreparedMapUpdateSemanticReceiptSource> {
            match (operand, resident_role, activated_ordinal) {
                (PreparedLexicalSemanticOperandRef::Resident(word), Some(role), None)
                    if roots.word(role).map(ExecutionWord::raw) == Some(word.raw()) =>
                {
                    Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(role))
                }
                (PreparedLexicalSemanticOperandRef::Activated(_), None, Some(ordinal)) => Some(
                    PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(ordinal),
                ),
                _ => None,
            }
        };
        let Some(left_identity) =
            operand_identity(left, left_resident_role, left_activated_ordinal)
        else {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            });
        };
        let Some(right_identity) =
            operand_identity(right, right_resident_role, right_activated_ordinal)
        else {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            });
        };
        if purpose == PreparedLexicalSemanticPurpose::LoaderMapKeyOrder
            && (!matches!(
                left_identity,
                PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(_)
            ) || !matches!(
                right_identity,
                PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(_)
            ))
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                ),
                work_charged: 0,
            });
        }
        let pair_identity = (left_identity, right_identity);
        if workspace
            .receipt_update_generation
            .is_some_and(|retained| retained != update_generation)
            || workspace.receipt_source.is_some()
            || workspace
                .receipt_pair
                .is_some_and(|retained| retained != pair_identity)
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            });
        }
        let observed = self.root_scan_identity(lease).map_err(|_| {
            workspace.clear();
            PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                ),
                work_charged: 0,
            }
        })?;
        if workspace
            .resident_publication
            .as_ref()
            .is_some_and(|retained| !retained.same_publication(&observed))
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                ),
                work_charged: 0,
            });
        }
        workspace.receipt_update_generation = Some(update_generation);
        workspace.receipt_pair = Some(pair_identity);
        workspace.resident_publication = Some(observed);
        if purpose == PreparedLexicalSemanticPurpose::GetMapElements && starting_clear {
            let barrier = usize::try_from(update_generation).map_err(|_| {
                workspace.clear();
                PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                        PreparedLexicalSemanticWorkspaceRejection::Capacity,
                    ),
                    work_charged: 0,
                }
            })?;
            workspace
                .semantic
                .begin_instruction_barrier(barrier, purpose)
                .and_then(|()| workspace.semantic.begin_get_map_elements_selection(1))
                .and_then(|()| workspace.semantic.begin_operand_sequence(1).map(drop))
                .map_err(|rejection| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged: 0,
                    }
                })?;
        }

        let root_atom_registry_index =
            |operand: PreparedLexicalSemanticOperandRef<'_>| match operand {
                PreparedLexicalSemanticOperandRef::Resident(word) => match word.decode() {
                    Ok(DecodedExecutionWord::Atom(index)) => Some(index),
                    _ => None,
                },
                PreparedLexicalSemanticOperandRef::Activated(source) => {
                    source.loader_root_atom_registry_index()
                }
            };
        if matches!(
            purpose,
            PreparedLexicalSemanticPurpose::FlatMapKeyOrder
                | PreparedLexicalSemanticPurpose::LoaderMapKeyOrder
        ) && starting_clear
            && let (Some(left), Some(right)) = (
                root_atom_registry_index(left),
                root_atom_registry_index(right),
            )
        {
            workspace.clear();
            return Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                work_charged: 1,
                order: left.cmp(&right),
            });
        }

        // A positive Flat atom lookup needs no descendant-root admission.
        // Bound the probe by this invocation's work allowance; failed probes
        // keep the original membership continuation and refusal ordering.
        if purpose == PreparedLexicalSemanticPurpose::MapMembership
            && starting_clear
            && let Some(query) = root_atom_registry_index(right)
            && let PreparedLexicalSemanticOperandRef::Resident(word) = left
            && let Some((_, map)) =
                self.map_update_flat_descriptor_with_open_source(word, open_source)
            && map.order == FlatMapPhysicalOrder::CanonicalAtBuild
            && let Some(selected) = (0..map.pair_count.min(work_budget)).position(|candidate| {
                LiveRegionSemanticSource::flat_map_field_word(map, candidate).is_ok_and(
                    |key_word| {
                        matches!(
                            key_word.decode(),
                            Ok(DecodedExecutionWord::Atom(index)) if index == query
                        )
                    },
                )
            })
        {
            workspace.clear();
            return Ok(
                PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                    work_charged: selected + 1,
                    selected: Some(selected),
                },
            );
        }

        if starting_clear
            && matches!(
                purpose,
                PreparedLexicalSemanticPurpose::ExactEquality
                    | PreparedLexicalSemanticPurpose::EquivalentEquality
                    | PreparedLexicalSemanticPurpose::TotalOrder
                    | PreparedLexicalSemanticPurpose::ArithmeticOrder
                    | PreparedLexicalSemanticPurpose::FlatMapKeyOrder
                    | PreparedLexicalSemanticPurpose::LoaderMapKeyOrder
            )
        {
            let root_small = |operand: PreparedLexicalSemanticOperandRef<'_>| match operand {
                PreparedLexicalSemanticOperandRef::Resident(word) => match word.decode() {
                    Ok(DecodedExecutionWord::Small(value)) => Some(value),
                    _ => None,
                },
                PreparedLexicalSemanticOperandRef::Activated(source) => {
                    source.as_small().ok().flatten()
                }
            };
            if let (Some(left), Some(right)) = (root_small(left), root_small(right)) {
                workspace.clear();
                return Ok(
                    if matches!(
                        purpose,
                        PreparedLexicalSemanticPurpose::ExactEquality
                            | PreparedLexicalSemanticPurpose::EquivalentEquality
                    ) {
                        PreparedMapUpdateCandidateSemanticProgress::Ready {
                            work_charged: 1,
                            equal: left == right,
                        }
                    } else {
                        PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                            work_charged: 1,
                            order: left.cmp(&right),
                        }
                    },
                );
            }
        }

        let mut work_charged = 0_usize;
        // The owner and role slices are immutably borrowed for this invocation.
        // Canonical identities only gain descendants while its tasks advance;
        // a duplicate-role rebind returns before the upper holder can change.
        // Requalify both roots on the next invocation, including after movement.
        let mut canonical_roots = None;
        // The ordinary call owns these values locally. A scoped pair loan may
        // instead retain the immutable source and projection cache across
        // nonmoving root admissions. Wire identity is refreshed per advance.
        *wire_identity = None;
        loop {
            // A paired root admission publishes both exact roles together.
            // Drain their canonicalization receipts before advancing the
            // semantic task, so the right child is never read before its
            // resident identity has been installed.
            while let Some(role) = workspace.pending_resident_role {
                match workspace.canonicalize_resident_role_with_open_source(
                    self,
                    roots,
                    role,
                    open_source,
                ) {
                    Ok(PreparedResidentRoleCanonicalization::Canonical(canonical))
                        if canonical != role =>
                    {
                        if !workspace.replace_pending_resident_role(role, canonical) {
                            workspace.clear();
                            return Err(PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                    PreparedMapUpdateSemanticPlanRejection::Candidate,
                                ),
                                work_charged,
                            });
                        }
                        workspace.advance_pending_resident_role_after_pair();
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                                work_charged,
                                duplicate_role: role,
                                canonical_role: canonical,
                            },
                        );
                    }
                    Ok(
                        PreparedResidentRoleCanonicalization::Scalar
                        | PreparedResidentRoleCanonicalization::Canonical(_),
                    ) => {
                        workspace.advance_pending_resident_role_after_pair();
                    }
                    Ok(PreparedResidentRoleCanonicalization::NeedCapacity) => {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                                work_charged,
                            },
                        );
                    }
                    Err(rejection) => {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                            work_charged,
                        });
                    }
                }
            }

            let (canonical_left, canonical_right) = if let Some(canonical) = canonical_roots {
                canonical
            } else {
                let mut canonicalize = |workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
                                    identity: PreparedMapUpdateSemanticReceiptSource|
                 -> Result<
                    Option<usize>,
                    PreparedMapUpdateSemanticPlanRejection,
                > {
                    match identity {
                        PreparedMapUpdateSemanticReceiptSource::ResidentRole(role) => {
                            match workspace.canonicalize_resident_role_with_open_source(self, roots, role, open_source)? {
                                PreparedResidentRoleCanonicalization::Scalar => Ok(Some(role)),
                                PreparedResidentRoleCanonicalization::Canonical(role) => {
                                    Ok(Some(role))
                                }
                                PreparedResidentRoleCanonicalization::NeedCapacity => Ok(None),
                            }
                        }
                        PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(_) => Ok(None),
                    }
                };
                let canonical_left =
                    canonicalize(workspace, left_identity).map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                            work_charged,
                        }
                    })?;
                if matches!(
                    left_identity,
                    PreparedMapUpdateSemanticReceiptSource::ResidentRole(_)
                ) && canonical_left.is_none()
                {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                            work_charged,
                        },
                    );
                }
                let canonical_right =
                    canonicalize(workspace, right_identity).map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                            work_charged,
                        }
                    })?;
                if matches!(
                    right_identity,
                    PreparedMapUpdateSemanticReceiptSource::ResidentRole(_)
                ) && canonical_right.is_none()
                {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                            work_charged,
                        },
                    );
                }
                let canonical = (canonical_left, canonical_right);
                canonical_roots = Some(canonical);
                canonical
            };

            if let Some((required_tasks, required_seen)) =
                workspace.semantic.pending_pair_capacity()
            {
                return Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                        work_charged,
                        required_tasks,
                        required_seen,
                    },
                );
            }
            if !workspace.semantic.is_active() && workspace.semantic.pair_tasks.capacity() == 0 {
                workspace.semantic.pending_pair_capacity = Some((1, 0));
                return Ok(
                    PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                        work_charged,
                        required_tasks: 1,
                        required_seen: 0,
                    },
                );
            }

            // A qualified immediate Flat key uses OTP's same-word point
            // comparison. Keep the existing membership cursor, selection
            // receipt and pair task so a boxed candidate resumes unchanged.
            if matches!(
                purpose,
                PreparedLexicalSemanticPurpose::MapMembership
                    | PreparedLexicalSemanticPurpose::GetMapElements
            ) && work_charged < work_budget
                && workspace.semantic.scalar_cursor.is_none()
                && workspace.semantic.pair_tasks.len() == 1
                && let Some(source) = open_source.as_ref()
                && let PreparedLexicalSemanticOperandRef::Resident(query) = right
                && is_immediate_execution_word(query)
                && let Some(membership) = workspace.semantic.map_membership
                && let PreparedLexicalSemanticObjectLocus::RootedResident(map_role) = membership.map
                && matches!(workspace.semantic.pair_tasks.last(),
                    Some(PreparedLexicalSemanticPairTask::Values {
                        left: PreparedLexicalSemanticValueLocus::Child { object, index },
                        right: PreparedLexicalSemanticValueLocus::Root,
                        relation: PreparedLexicalSemanticRelation::ExactEquality,
                    }) if *object == membership.map && *index == membership.next_candidate)
                && workspace
                    .semantic
                    .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairLeft)
                    .is_none()
                && workspace
                    .semantic
                    .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairRight)
                    .is_none()
            {
                let map_word = roots.word(map_role).ok_or_else(|| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                        ),
                        work_charged,
                    }
                })?;
                let attempt = (|| {
                    if purpose == PreparedLexicalSemanticPurpose::GetMapElements {
                        workspace.semantic.revalidate_get_map_elements_selection(
                            workspace.resident_publication.as_ref().ok_or(
                                PreparedLexicalSemanticWorkspaceRejection::PublicationChanged,
                            )?,
                            authority
                                .activated()
                                .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?
                                .qualification(),
                        )?;
                    }
                    let operation = workspace
                        .semantic
                        .operation
                        .as_ref()
                        .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
                    if operation.purpose != purpose {
                        return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
                    }
                    if !operation.identity.same_publication(
                        workspace
                            .resident_publication
                            .as_ref()
                            .expect("qualified publication"),
                    ) {
                        return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
                    }
                    if !operation.qualification.matches_authority(authority) {
                        return Err(
                            PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged,
                        );
                    }
                    if wire_identity.is_none() {
                        *wire_identity =
                            Some(source.marker().current_vm_wire_identity().map_err(|_| {
                                map_lexical_semantic_rejection(
                                    PersistentMapRejection::InvalidFragmentProjection,
                                )
                            })?);
                    }
                    compare_flat_lookup_immediate_word(
                        self,
                        source,
                        wire_identity.as_ref().expect("captured wire identity"),
                        map_word,
                        membership.next_candidate,
                        query,
                    )
                    .map_err(map_lexical_semantic_rejection)
                })()
                .map_err(|rejection| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged,
                    }
                })?;
                if let Some(equal) = attempt {
                    work_charged = work_charged.checked_add(1).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    if equal {
                        workspace.semantic.pair_tasks.pop();
                        if work_charged == work_budget {
                            return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                                work_charged,
                            });
                        }
                        let result = finish_lexical_semantic_pair(
                            &mut workspace.semantic,
                            purpose,
                            PreparedLexicalSemanticRelation::ExactEquality,
                        )
                        .map_err(|rejection| {
                            workspace.clear();
                            PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                    rejection,
                                ),
                                work_charged,
                            }
                        })?;
                        let PreparedLexicalSemanticResult::Membership(selected) = result else {
                            unreachable!("a qualified lookup finishes its membership receipt");
                        };
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                                work_charged,
                                selected,
                            },
                        );
                    }
                    let progress =
                        reject_lexical_semantic_pair(&mut workspace.semantic, work_charged)
                            .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                    rejection,
                                ),
                                work_charged,
                            })?;
                    if progress.is_some() {
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                                work_charged,
                                selected: None,
                            },
                        );
                    }
                    if work_charged == work_budget {
                        return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                            work_charged,
                        });
                    }
                    continue;
                }
            }

            // A Flat candidate with immediate tuple fields needs no extra
            // descendant root. Keep the normal selection receipt and miss path.
            if matches!(
                purpose,
                PreparedLexicalSemanticPurpose::MapMembership
                    | PreparedLexicalSemanticPurpose::GetMapElements
            ) && workspace.semantic.scalar_cursor.is_none()
                && workspace.semantic.pair_tasks.len() == 1
                && let Some(source) = open_source.as_ref()
                && let PreparedLexicalSemanticOperandRef::Resident(query) = right
                && let Some(membership) = workspace.semantic.map_membership
                && let PreparedLexicalSemanticObjectLocus::RootedResident(map_role) = membership.map
                && matches!(workspace.semantic.pair_tasks.last(),
                    Some(PreparedLexicalSemanticPairTask::Values {
                        left: PreparedLexicalSemanticValueLocus::Child { object, index },
                        right: PreparedLexicalSemanticValueLocus::Root,
                        relation: PreparedLexicalSemanticRelation::ExactEquality,
                    }) if *object == membership.map && *index == membership.next_candidate)
                && workspace
                    .semantic
                    .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairLeft)
                    .is_none()
                && workspace
                    .semantic
                    .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairRight)
                    .is_none()
            {
                let map_word = roots.word(map_role).ok_or_else(|| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                            PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                        ),
                        work_charged,
                    }
                })?;
                let attempt = (|| {
                    if purpose == PreparedLexicalSemanticPurpose::GetMapElements {
                        workspace.semantic.revalidate_get_map_elements_selection(
                            workspace.resident_publication.as_ref().ok_or(
                                PreparedLexicalSemanticWorkspaceRejection::PublicationChanged,
                            )?,
                            authority
                                .activated()
                                .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?
                                .qualification(),
                        )?;
                    }
                    let operation = workspace
                        .semantic
                        .operation
                        .as_ref()
                        .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
                    if operation.purpose != purpose {
                        return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
                    }
                    if !operation.identity.same_publication(
                        workspace
                            .resident_publication
                            .as_ref()
                            .expect("qualified publication"),
                    ) {
                        return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
                    }
                    if !operation.qualification.matches_authority(authority) {
                        return Err(
                            PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged,
                        );
                    }
                    compare_flat_lookup_immediate_tuple(
                        self,
                        source,
                        map_word,
                        membership.next_candidate,
                        query,
                        work_budget.saturating_sub(work_charged).saturating_sub(1),
                        &mut work_charged,
                    )
                    .map_err(map_lexical_semantic_rejection)
                })()
                .map_err(|rejection| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged,
                    }
                })?;
                match attempt {
                    Some(true) => {
                        workspace.semantic.pair_tasks.pop();
                        if work_charged == work_budget {
                            return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                                work_charged,
                            });
                        }
                        let result = finish_lexical_semantic_pair(
                            &mut workspace.semantic,
                            purpose,
                            PreparedLexicalSemanticRelation::ExactEquality,
                        )
                        .map_err(|rejection| {
                            workspace.clear();
                            PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                    rejection,
                                ),
                                work_charged,
                            }
                        })?;
                        let PreparedLexicalSemanticResult::Membership(selected) = result else {
                            unreachable!("a qualified lookup finishes its membership receipt");
                        };
                        return Ok(
                            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                                work_charged,
                                selected,
                            },
                        );
                    }
                    Some(false) => {
                        let progress =
                            reject_lexical_semantic_pair(&mut workspace.semantic, work_charged)
                                .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                                    rejection:
                                        PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                            rejection,
                                        ),
                                    work_charged,
                                })?;
                        if progress.is_some() {
                            return Ok(
                                PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                                    work_charged,
                                    selected: None,
                                },
                            );
                        }
                        if work_charged < work_budget {
                            continue;
                        }
                    }
                    None => {}
                }
                if work_charged == work_budget {
                    return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                        work_charged,
                    });
                }
            }

            // Discharge fitting resident tuples in the same qualified loan.
            // Arithmetic tuple descendants use ordinary total order; the
            // immediate helper covers only Small, Atom and Nil fields.
            let scoped_tuple_relation = match purpose {
                PreparedLexicalSemanticPurpose::FlatMapKeyOrder => {
                    Some(PreparedLexicalSemanticRelation::LoaderMapKeyOrder)
                }
                PreparedLexicalSemanticPurpose::ArithmeticOrder => {
                    Some(PreparedLexicalSemanticRelation::ArithmeticOrder)
                }
                _ => None,
            };
            // Initialize the original task without changing its relation.
            if scoped_tuple_relation.is_some()
                && workspace.semantic.operation.is_none()
                && workspace.semantic.pending_pair_capacity.is_none()
                && workspace.semantic.pair_tasks.is_empty()
                && workspace.semantic.scalar_cursor.is_none()
                && open_source.is_some()
                && matches!(left, PreparedLexicalSemanticOperandRef::Resident(word)
                    if matches!(word.decode(), Ok(DecodedExecutionWord::Direct(reference))
                        if reference.kind() == DirectKind::Boxed))
                && matches!(right, PreparedLexicalSemanticOperandRef::Resident(word)
                    if matches!(word.decode(), Ok(DecodedExecutionWord::Direct(reference))
                        if reference.kind() == DirectKind::Boxed))
            {
                let initialized = (|| {
                    // Preserve the ordinary two source qualifications before
                    // authority-bound operation admission. No source escapes.
                    self.map_update_semantic_operand_source(
                        roots,
                        left,
                        canonical_left,
                        &workspace.resident_identities,
                        &workspace.map_schedules,
                        &workspace.map_schedule_indices,
                        open_source.as_ref(),
                        wire_identity,
                    )
                    .map_err(map_lexical_semantic_rejection)?;
                    self.map_update_semantic_operand_source(
                        roots,
                        right,
                        canonical_right,
                        &workspace.resident_identities,
                        &workspace.map_schedules,
                        &workspace.map_schedule_indices,
                        open_source.as_ref(),
                        wire_identity,
                    )
                    .map_err(map_lexical_semantic_rejection)?;
                    let observed = self
                        .lexical_root_scan_identity(&authority.vm())
                        .map_err(PreparedLexicalSemanticWorkspaceRejection::TermDomain)?;
                    if workspace.semantic.pair_tasks.capacity() == 0 {
                        return Err(
                            PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch,
                        );
                    }
                    workspace.semantic.clear();
                    workspace.semantic.operation = Some(PreparedLexicalSemanticOperation {
                        identity: observed,
                        qualification: authority.retain_qualification(),
                        purpose,
                    });
                    workspace
                        .semantic
                        .pair_tasks
                        .push(PreparedLexicalSemanticPairTask::Values {
                            left: PreparedLexicalSemanticValueLocus::Root,
                            right: PreparedLexicalSemanticValueLocus::Root,
                            relation: scoped_tuple_relation.expect("qualified tuple order purpose"),
                        });
                    Ok::<_, PreparedLexicalSemanticWorkspaceRejection>(())
                })();
                if let Err(rejection) = initialized {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged,
                    });
                }
            }

            // Flat insertion's direct-root Atom ordinal rule does not apply
            // to descendants. Arithmetic tuple fields share this exact order.
            if scoped_tuple_relation.is_some()
                && workspace.semantic.scalar_cursor.is_none()
                && workspace.semantic.pair_tasks.len() == 1
                && matches!(
                    workspace.semantic.pair_tasks.last(),
                    Some(PreparedLexicalSemanticPairTask::Values {
                        left: PreparedLexicalSemanticValueLocus::Root,
                        right: PreparedLexicalSemanticValueLocus::Root,
                        relation,
                    }) if Some(*relation) == scoped_tuple_relation
                )
                && workspace.semantic.operation.is_some()
                && let Some(source) = open_source.as_ref()
                && let (
                    PreparedLexicalSemanticOperandRef::Resident(left),
                    PreparedLexicalSemanticOperandRef::Resident(right),
                ) = (left, right)
                && workspace
                    .semantic
                    .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairLeft)
                    .is_none()
                && workspace
                    .semantic
                    .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairRight)
                    .is_none()
            {
                let attempt = (|| {
                    let operation = workspace
                        .semantic
                        .operation
                        .as_ref()
                        .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
                    if operation.purpose != purpose {
                        return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
                    }
                    let publication = workspace
                        .resident_publication
                        .as_ref()
                        .ok_or(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged)?;
                    if !operation.identity.same_publication(publication) {
                        return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
                    }
                    if !operation.qualification.matches_authority(authority) {
                        return Err(
                            PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged,
                        );
                    }
                    compare_flat_point_immediate_tuple_order(
                        self,
                        source,
                        left,
                        right,
                        work_budget.saturating_sub(work_charged).saturating_sub(1),
                        &mut work_charged,
                    )
                    .map_err(map_lexical_semantic_rejection)
                })()
                .map_err(|rejection| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged,
                    }
                })?;
                if let Some(order) = attempt {
                    if order == Ordering::Equal {
                        workspace.semantic.pair_tasks.pop();
                        finish_lexical_semantic_pair(
                            &mut workspace.semantic,
                            purpose,
                            scoped_tuple_relation.expect("qualified original tuple relation"),
                        )
                        .map_err(|rejection| {
                            workspace.clear();
                            PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                    rejection,
                                ),
                                work_charged,
                            }
                        })?;
                    } else {
                        workspace.semantic.clear();
                    }
                    return Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                        work_charged,
                        order,
                    });
                }
            }

            match workspace.preflight_rooted_pair_child_in_source(
                self,
                roots,
                update_generation,
                authority,
                PreparedMapUpdateSemanticTaskTarget::Main,
                allow_root_pair && work_budget >= work_charged.max(1).saturating_add(1),
                open_source,
                wire_identity,
                Some(&mut *parent_projection_cache),
            ) {
                Ok(PreparedRootedSemanticChildPreflight::Ready) => {}
                Ok(PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule) => {
                    work_charged = work_charged.checked_add(1).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    if work_charged == work_budget {
                        return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                            work_charged,
                        });
                    }
                    continue;
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                    required_tasks,
                    required_seen,
                }) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                            work_charged,
                            required_tasks,
                            required_seen,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                            work_charged,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedBindingCapacity(family)) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                            work_charged,
                            family,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedResidentRoot(need)) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                            work_charged,
                            need,
                        },
                    );
                }
                Ok(PreparedRootedSemanticChildPreflight::NeedResidentRootPair(needs)) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                            work_charged,
                            needs,
                        },
                    );
                }
                Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                            work_charged,
                        },
                    );
                }
                Err(rejection) => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
                        work_charged,
                    });
                }
            }

            // Only this immutable invocation borrows the opened reader. Each
            // step reborrows the current identity and schedule tables; no
            // reader enters the workspace or survives a root-admission return.
            if open_source.is_none()
                && (matches!(left, PreparedLexicalSemanticOperandRef::Resident(_))
                    || matches!(right, PreparedLexicalSemanticOperandRef::Resident(_)))
            {
                match LiveB5Source::open_region_set_detach(self) {
                    Ok(source) => *open_source = Some(source),
                    Err(_) => {
                        workspace.clear();
                        return Err(PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                map_lexical_semantic_rejection(
                                    PersistentMapRejection::InvalidFragmentProjection,
                                ),
                            ),
                            work_charged,
                        });
                    }
                }
            }
            let sources = (|| {
                Ok::<_, PersistentMapRejection>((
                    self.map_update_semantic_operand_source(
                        roots,
                        left,
                        canonical_left,
                        &workspace.resident_identities,
                        &workspace.map_schedules,
                        &workspace.map_schedule_indices,
                        open_source.as_ref(),
                        wire_identity,
                    )?,
                    self.map_update_semantic_operand_source(
                        roots,
                        right,
                        canonical_right,
                        &workspace.resident_identities,
                        &workspace.map_schedules,
                        &workspace.map_schedule_indices,
                        open_source.as_ref(),
                        wire_identity,
                    )?,
                ))
            })();
            let (left_source, right_source) = match sources {
                Ok(sources) => sources,
                Err(rejection) => {
                    workspace.clear();
                    return Err(PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            map_lexical_semantic_rejection(rejection),
                        ),
                        work_charged,
                    });
                }
            };
            if matches!(
                purpose,
                PreparedLexicalSemanticPurpose::MapMembership
                    | PreparedLexicalSemanticPurpose::GetMapElements
            ) && workspace.semantic.operation.is_none()
            {
                let membership = match left_source.value(PreparedLexicalSemanticValueLocus::Root) {
                    Ok(SemanticValue::Object(map)) => match left_source.object_header(map) {
                        Ok(SemanticObjectHeader::Map { pair_count, .. }) => {
                            Ok(Some((map, pair_count)))
                        }
                        Ok(_) => Ok(None),
                        Err(rejection) => Err(rejection),
                    },
                    Ok(SemanticValue::Scalar(_)) => Ok(None),
                    Err(rejection) => Err(rejection),
                };
                drop(left_source);
                drop(right_source);
                let Some((map, pair_count)) = membership.map_err(|rejection| {
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            map_lexical_semantic_rejection(rejection),
                        ),
                        work_charged,
                    }
                })?
                else {
                    workspace.clear();
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                            work_charged: work_charged + 1,
                            selected: None,
                        },
                    );
                };
                if pair_count == 0 {
                    workspace.clear();
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                            work_charged: work_charged + 1,
                            selected: None,
                        },
                    );
                }
                let identity = self
                    .lexical_root_scan_identity(&authority.vm())
                    .map_err(|_| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                                PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                            ),
                            work_charged,
                        }
                    })?;
                let mut probe_work = 0;
                let next_candidate = if let (
                    PreparedLexicalSemanticOperandRef::Resident(map_word),
                    PreparedLexicalSemanticOperandRef::Resident(query),
                    Some(source),
                ) = (left, right, open_source.as_ref())
                {
                    find_flat_lookup_immediate_key(
                        self,
                        source,
                        map_word,
                        query,
                        work_budget - work_charged,
                        &mut probe_work,
                    )
                    .map_err(|rejection| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                map_lexical_semantic_rejection(rejection),
                            ),
                            work_charged: work_charged + probe_work,
                        }
                    })?
                    .unwrap_or(0)
                } else {
                    0
                };
                work_charged += probe_work;
                workspace.semantic.operation = Some(PreparedLexicalSemanticOperation {
                    identity,
                    qualification: authority.retain_qualification(),
                    purpose,
                });
                workspace.semantic.map_membership = Some(PreparedLexicalSemanticMapMembership {
                    map,
                    next_candidate,
                    pair_count,
                });
                workspace
                    .semantic
                    .pair_tasks
                    .push(PreparedLexicalSemanticPairTask::Values {
                        left: PreparedLexicalSemanticValueLocus::Child {
                            object: map,
                            index: next_candidate,
                        },
                        right: PreparedLexicalSemanticValueLocus::Root,
                        relation: PreparedLexicalSemanticRelation::ExactEquality,
                    });
                if work_charged == work_budget {
                    return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                        work_charged,
                    });
                }
                continue;
            }
            // Reuse this qualified pair through charged bookkeeping and
            // scalar work. The engine returns before the next distinct child
            // so its owner and capacity are admitted by the loop above.
            let slice_budget = work_budget - work_charged;
            let mut slice_failure_work = 0_usize;
            let progress = self
                .start_or_resume_lexical_semantic_sources_inner(
                    &mut workspace.semantic,
                    authority,
                    purpose,
                    left_source,
                    right_source,
                    slice_budget,
                    &mut slice_failure_work,
                    Some((
                        lease,
                        workspace
                            .resident_publication
                            .as_ref()
                            .expect("the current lease qualified this publication"),
                    )),
                )
                .map_err(|rejection| {
                    let total = work_charged.saturating_add(slice_failure_work);
                    workspace.clear();
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                        work_charged: total,
                    }
                })?;
            match progress {
                PreparedLexicalSemanticWorkspaceProgress::Pending {
                    work_charged: slice,
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    if work_charged == work_budget {
                        return Ok(PreparedMapUpdateCandidateSemanticProgress::Pending {
                            work_charged,
                        });
                    }
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                    work_charged: slice,
                    required_tasks,
                    required_seen,
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    return Ok(
                        PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                            work_charged,
                            required_tasks,
                            required_seen,
                        },
                    );
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: slice,
                    result,
                } => {
                    work_charged = work_charged.checked_add(slice).ok_or_else(|| {
                        workspace.clear();
                        PreparedMapUpdateCandidateSemanticFailure {
                            rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                            ),
                            work_charged,
                        }
                    })?;
                    return match result {
                        PreparedLexicalSemanticResult::Equality(equal) => {
                            Ok(PreparedMapUpdateCandidateSemanticProgress::Ready {
                                work_charged,
                                equal,
                            })
                        }
                        PreparedLexicalSemanticResult::Membership(selected) => Ok(
                            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                                work_charged,
                                selected,
                            },
                        ),
                        PreparedLexicalSemanticResult::Ordering(order) => {
                            Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                                work_charged,
                                order,
                            })
                        }
                        PreparedLexicalSemanticResult::Hash(_) => {
                            workspace.clear();
                            Err(PreparedMapUpdateCandidateSemanticFailure {
                                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                                ),
                                work_charged,
                            })
                        }
                    };
                }
            }
        }
    }

    /// Reproject the one matched map value after rooted membership completes.
    ///
    /// The yielding continuation retains only the map/key holder roles and
    /// source-free semantic coordinates. Resident pins and persistent import
    /// roots are created in this final same-publication call, after the exact
    /// match is known, and the instruction barrier is retired on success.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    fn finish_routed_get_map_elements_selection(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        map_role: usize,
    ) -> Result<PreparedGetMapElementsSelectionBatch, PreparedMapUpdateCandidateSemanticFailure>
    {
        let fail = |rejection| PreparedMapUpdateCandidateSemanticFailure {
            rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(rejection),
            work_charged: 0,
        };
        let query = workspace
            .routed_lookup
            .take()
            .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
        let source = roots
            .word(map_role)
            .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch))?;
        let PreparedRoutedMapLookupStage::Matched { hash, candidate } = query.stage else {
            workspace.clear();
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate));
        };
        let barrier = usize::try_from(update_generation)
            .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
        if query.generation != update_generation
            || query.map_role != map_role
            || query.purpose != PreparedLexicalSemanticPurpose::GetMapElements
            || !Arc::ptr_eq(&query.qualification, capability.qualification())
            || !workspace
                .semantic
                .instruction_barrier_matches(barrier, query.purpose)
            || !matches!(
                workspace.semantic.operand_sequence,
                Some(PreparedLexicalSemanticOperandSequence { total: 1, next: 0 })
            )
            || workspace.semantic.get_map_elements.is_none()
            || workspace.semantic.operation.is_some()
            || !workspace.semantic.pair_tasks.is_empty()
            || workspace.pending_resident_root.is_some()
            || workspace.pending_resident_role.is_some()
        {
            workspace.clear();
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::RoleMismatch));
        }
        let observed = self
            .root_scan_identity(lease)
            .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
        if workspace
            .resident_publication
            .as_ref()
            .is_none_or(|retained| !retained.same_publication(&observed))
        {
            workspace.clear();
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged));
        }
        workspace
            .semantic
            .revalidate_get_map_elements_selection(&observed, capability.qualification())
            .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                work_charged: 0,
            })?;
        let value = match &query.source {
            PreparedRoutedMapLookupSource::Direct {
                pair_count,
                candidates,
                ..
            } => {
                let receipt = candidates
                    .as_ref()
                    .filter(|receipt| receipt.hash == hash && receipt.pair_count == *pair_count)
                    .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
                let (live, route) = self
                    .revalidate_direct_hamt_point_route(
                        lease,
                        source,
                        update_generation,
                        map_role,
                        receipt,
                    )
                    .map_err(fail)?;
                let word = route
                    .candidate_value(&live, candidate)
                    .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
                let pin = self
                    .with_owner_term_ref(word, |term| term.pin())
                    .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?
                    .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
                PreparedGetMapElementsValueSelection::Resident(pin)
            }
            PreparedRoutedMapLookupSource::Store(receipt) => {
                self.revalidate_map_update_semantic_plan(
                    lease,
                    receipt,
                    source,
                    update_generation,
                    map_role,
                )
                .map_err(|rejection| fail(map_map_update_plan_rejection(rejection)))?;
                let descriptor = self
                    .map_update_hamt_descriptor(source)
                    .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
                let hash = MapKeyHash64::from_raw(hash);
                let overlay =
                    descriptor
                        .origins
                        .map
                        .prepare_query_route(hash)
                        .map_err(|rejection| {
                            fail(map_map_update_plan_rejection(map_overlay_query_rejection(
                                rejection,
                            )))
                        })?;
                if candidate < overlay.candidate_count() {
                    let selected = overlay
                        .candidate(candidate)
                        .map_err(|rejection| {
                            fail(map_map_update_plan_rejection(map_overlay_query_rejection(
                                rejection,
                            )))
                        })?
                        .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
                    let live = LiveB5Source::open_region_set_detach(self)
                        .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
                    let child = live
                        .qualify_resident_map_origin(
                            descriptor,
                            *selected.value(),
                            ResidentMapOriginRole::Value,
                            RelocationWordLocation::Root(map_role),
                        )
                        .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
                    let word = child
                        .descriptor
                        .child(child.offset)
                        .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
                    let pin = self
                        .with_owner_term_ref(word, |term| term.pin())
                        .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?
                        .map_err(|_| fail(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
                    PreparedGetMapElementsValueSelection::Resident(pin)
                } else {
                    let base = descriptor
                        .store
                        .prepare_map_update_query_route(hash)
                        .map_err(|rejection| fail(map_map_update_plan_rejection(rejection)))?;
                    let ordinal = candidate
                        .checked_sub(overlay.candidate_count())
                        .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
                    PreparedGetMapElementsValueSelection::Imported(
                        base.candidate_value_import(ordinal)
                            .map_err(|rejection| fail(map_map_update_plan_rejection(rejection)))?,
                    )
                }
            }
        };
        let mut state = workspace
            .semantic
            .get_map_elements
            .take()
            .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?;
        if state.expected != 1
            || !state.matches.as_slice().is_empty()
            || !state.values.is_empty()
            || state.values.capacity() == 0
        {
            workspace.clear();
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate));
        }
        state.values.push(value);
        if !workspace
            .semantic
            .advance_operand_sequence()
            .map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(rejection),
                work_charged: 0,
            })?
        {
            workspace.clear();
            return Err(fail(PreparedMapUpdateSemanticPlanRejection::Candidate));
        }
        let selection = PreparedGetMapElementsSelectionBatch {
            identity: state
                .identity
                .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?,
            qualification: state
                .qualification
                .ok_or_else(|| fail(PreparedMapUpdateSemanticPlanRejection::Candidate))?,
            values: state.values,
        };
        workspace.clear();
        Ok(selection)
    }

    /// Consume the qualified completed map selection without replaying lookup.
    ///
    /// # Errors
    /// Rejects changed publication, source roles, or semantic completion state.
    #[allow(
        clippy::too_many_arguments,
        reason = "the terminal qualifies each retained source and root role"
    )]
    pub fn finish_map_update_get_map_elements_selection(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        map: PreparedLexicalSemanticOperandRef<'_>,
        map_resident_role: Option<usize>,
        map_activated_ordinal: Option<usize>,
    ) -> Result<PreparedGetMapElementsSelectionBatch, PreparedMapUpdateCandidateSemanticFailure>
    {
        if workspace.routed_lookup.is_some() {
            let result = match (map, map_resident_role, map_activated_ordinal) {
                (PreparedLexicalSemanticOperandRef::Resident(word), Some(role), None)
                    if roots.word(role).map(ExecutionWord::raw) == Some(word.raw()) =>
                {
                    self.finish_routed_get_map_elements_selection(
                        lease,
                        update_generation,
                        workspace,
                        roots,
                        capability,
                        role,
                    )
                }
                _ => Err(PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                    ),
                    work_charged: 0,
                }),
            };
            if result.is_err() {
                workspace.clear();
            }
            return result;
        }
        let fail = |rejection| PreparedMapUpdateCandidateSemanticFailure {
            rejection,
            work_charged: 0,
        };
        let map_identity = match (map, map_resident_role, map_activated_ordinal) {
            (PreparedLexicalSemanticOperandRef::Resident(word), Some(role), None)
                if roots.word(role).map(ExecutionWord::raw) == Some(word.raw()) =>
            {
                PreparedMapUpdateSemanticReceiptSource::ResidentRole(role)
            }
            (PreparedLexicalSemanticOperandRef::Activated(_), None, Some(ordinal)) => {
                PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(ordinal)
            }
            _ => {
                workspace.clear();
                return Err(fail(PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                )));
            }
        };
        let barrier = usize::try_from(update_generation).map_err(|_| {
            workspace.clear();
            fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                PreparedLexicalSemanticWorkspaceRejection::Capacity,
            ))
        })?;
        let sequence_matches = matches!(
            workspace.semantic.operand_sequence,
            Some(PreparedLexicalSemanticOperandSequence { total: 1, next: 0 })
        );
        if workspace.receipt_update_generation != Some(update_generation)
            || workspace.receipt_source.is_some()
            || workspace.receipt_pair.map(|pair| pair.0) != Some(map_identity)
            || !workspace.semantic.instruction_barrier_matches(
                barrier,
                PreparedLexicalSemanticPurpose::GetMapElements,
            )
            || !sequence_matches
            || workspace.semantic.operation.is_some()
            || workspace.semantic.map_membership.is_some()
            || !workspace.semantic.pair_tasks.is_empty()
            || workspace.semantic.scalar_cursor.is_some()
        {
            workspace.clear();
            return Err(fail(PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
            )));
        }
        let observed = self.root_scan_identity(lease).map_err(|_| {
            workspace.clear();
            fail(PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::SourceChanged,
            ))
        })?;
        if workspace
            .resident_publication
            .as_ref()
            .is_none_or(|retained| !retained.same_publication(&observed))
        {
            workspace.clear();
            return Err(fail(PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::SourceChanged,
            )));
        }
        workspace
            .semantic
            .revalidate_get_map_elements_selection(&observed, capability.qualification())
            .map_err(|rejection| {
                workspace.clear();
                fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    rejection,
                ))
            })?;
        let matched = workspace
            .semantic
            .get_map_elements
            .as_ref()
            .and_then(|state| {
                (state.expected == 1 && state.values.is_empty())
                    .then(|| state.matches.as_slice().first().copied())
                    .flatten()
            })
            .ok_or_else(|| {
                workspace.clear();
                fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                ))
            })?;
        let canonical_role = match map_identity {
            PreparedMapUpdateSemanticReceiptSource::ResidentRole(role) => {
                let object = PreparedMapUpdateCandidateSemanticWorkspace::live_object_for_role(
                    self, roots, role,
                )
                .map_err(|rejection| {
                    workspace.clear();
                    fail(PreparedMapUpdateCandidateSemanticRejection::Plan(rejection))
                })?
                .ok_or_else(|| {
                    workspace.clear();
                    fail(PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                    ))
                })?;
                let Some(canonical) = workspace.resident_identities.get(&object).copied() else {
                    workspace.clear();
                    return Err(fail(PreparedMapUpdateCandidateSemanticRejection::Plan(
                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                    )));
                };
                Some(canonical)
            }
            PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(_) => None,
        };
        let projected = self
            .map_update_semantic_operand_source(
                roots,
                map,
                canonical_role,
                &workspace.resident_identities,
                &workspace.map_schedules,
                &workspace.map_schedule_indices,
                None,
                &mut None,
            )
            .and_then(|source| {
                source.prepare_get_map_elements_value_selection(
                    matched.map,
                    matched.pair,
                    matched.pair_count,
                )
            });
        let value = match projected {
            Ok(value) => value,
            Err(rejection) => {
                workspace.clear();
                return Err(fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    map_lexical_semantic_rejection(rejection),
                )));
            }
        };
        let state = workspace
            .semantic
            .get_map_elements
            .as_mut()
            .ok_or_else(|| {
                fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                ))
            })?;
        if state.values.len() == state.values.capacity() {
            workspace.clear();
            return Err(fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch,
            )));
        }
        state.values.push(value);
        workspace
            .semantic
            .advance_operand_sequence()
            .and_then(|complete| {
                complete
                    .then_some(())
                    .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)
            })
            .map_err(|rejection| {
                workspace.clear();
                fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    rejection,
                ))
            })?;
        let selection = workspace
            .semantic
            .take_get_map_elements_selection()
            .map_err(|rejection| {
                workspace.clear();
                fail(PreparedMapUpdateCandidateSemanticRejection::Semantic(
                    rejection,
                ))
            })?;
        workspace.clear();
        Ok(selection)
    }

    /// Hash one activated map-update operand in the GC-refreshed workspace.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "activated operand, capability, ordinal and retained workspace have separate borrow roles"
    )]
    pub fn start_or_resume_map_update_activated_hash(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        activated_ordinal: usize,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: &crate::execution_word::ActivatedModuleLiteralTermRef<'_>,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        if workspace
            .receipt_update_generation
            .is_some_and(|retained| retained != update_generation)
            || workspace.receipt_pair.is_some()
            || workspace.receipt_source.is_some_and(|retained| {
                retained
                    != PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(activated_ordinal)
            })
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::RoleMismatch,
                ),
                work_charged: 0,
            });
        }
        let observed = self.root_scan_identity(lease).map_err(|_| {
            workspace.clear();
            PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                ),
                work_charged: 0,
            }
        })?;
        if workspace
            .resident_publication
            .as_ref()
            .is_some_and(|retained| !retained.same_publication(&observed))
        {
            workspace.clear();
            return Err(PreparedMapUpdateCandidateSemanticFailure {
                rejection: PreparedMapUpdateCandidateSemanticRejection::Plan(
                    PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                ),
                work_charged: 0,
            });
        }
        workspace.receipt_update_generation = Some(update_generation);
        workspace.receipt_source = Some(PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(
            activated_ordinal,
        ));
        workspace.resident_publication = Some(observed);
        match self.start_or_resume_lexical_semantic_hash(
            &mut workspace.semantic,
            capability,
            PreparedLexicalSemanticOperandRef::Activated(operand),
            work_budget,
        ) {
            Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged }) => {
                Ok(PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged })
            }
            Ok(PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            }) => Ok(
                PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                    work_charged,
                    required_tasks,
                    required_seen,
                },
            ),
            Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                work_charged,
                result: PreparedLexicalSemanticResult::Hash(hash),
            }) => Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyHash { work_charged, hash }),
            Ok(PreparedLexicalSemanticWorkspaceProgress::Ready { work_charged, .. }) => {
                workspace.clear();
                Err(PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                        PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                    ),
                    work_charged,
                })
            }
            Err(failure) => {
                workspace.clear();
                Err(PreparedMapUpdateCandidateSemanticFailure {
                    rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                        failure.rejection,
                    ),
                    work_charged: failure.work_charged,
                })
            }
        }
    }

    /// Rebuild publication-relative resident identities after stopped GC.
    ///
    /// The caller supplies the rewritten map-update category immediately
    /// after collection. Canonical roles and semantic tasks remain logical;
    /// this pass only rebuilds the raw current-publication lookup table. Its
    /// capacity was reserved before each canonical role was admitted, so the
    /// postcollection pass performs no allocation.
    #[doc(hidden)]
    pub fn refresh_map_update_candidate_semantics_after_collection(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: &[ExecutionWord],
        semantic_roots: &[ExecutionWord],
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        let roots = PreparedMapUpdateResidentRootSet::new(roots, semantic_roots);
        Self::validate_map_update_candidate_semantics_refresh(
            update_generation,
            workspace,
            &roots,
        )?;
        let observed = self
            .root_scan_identity(lease)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        workspace.refresh_resident_identities_after_collection(self, roots, &observed)
    }

    /// Rebuild lexical snapshot identities under same-VM scheduler authority.
    #[doc(hidden)]
    pub fn refresh_lexical_map_update_candidate_semantics_after_collection(
        &self,
        lease: &SchedulerTermLease,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        roots: &[ExecutionWord],
        semantic_roots: &[ExecutionWord],
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        let roots = PreparedMapUpdateResidentRootSet::new(roots, semantic_roots);
        Self::validate_map_update_candidate_semantics_refresh(
            update_generation,
            workspace,
            &roots,
        )?;
        if !lease.belongs_to_vm(capability.vm()) {
            return Err(PreparedMapUpdateSemanticPlanRejection::TermDomain(
                TermDomainClockRejection::DomainMismatch,
            ));
        }
        let observed = self
            .lexical_root_scan_identity(capability.vm())
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        workspace.refresh_resident_identities_after_collection(self, roots, &observed)
    }

    fn validate_map_update_candidate_semantics_refresh(
        update_generation: u64,
        workspace: &PreparedMapUpdateCandidateSemanticWorkspace,
        roots: &PreparedMapUpdateResidentRootSet<'_>,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if let Some(query) = &workspace.routed_lookup
            && (query.generation != update_generation
                || roots.word(query.map_role).is_none()
                || matches!(query.key, PreparedMapUpdateSemanticReceiptSource::ResidentRole(role) if roots.word(role).is_none())
                || query
                    .candidate_role
                    .is_some_and(|role| roots.word(role).is_none()))
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
        }
        if workspace
            .receipt_update_generation
            .is_some_and(|retained| retained != update_generation)
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
        }
        if workspace.receipt_source.is_some_and(|source| match source {
            PreparedMapUpdateSemanticReceiptSource::ResidentRole(role) => {
                roots.word(role).is_none()
            }
            PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(_) => false,
        }) {
            return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
        }
        if workspace.receipt_pair.is_some_and(|pair| {
            [pair.0, pair.1].into_iter().any(|source| match source {
                PreparedMapUpdateSemanticReceiptSource::ResidentRole(role) => {
                    roots.word(role).is_none()
                }
                PreparedMapUpdateSemanticReceiptSource::ActivatedOrdinal(_) => false,
            })
        }) {
            return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
        }
        Ok(())
    }

    /// Resolve one current overlay key into an opaque inventoried root.
    ///
    /// The caller must lend `source` and its purpose-qualified nil placeholder
    /// from the same stopped holder or exact running root inventory. Only the
    /// placeholder changes; no resident storage or other root can move. The
    /// logical need is safe to retain across collection because this method
    /// rebuilds both routes and qualifies the rewritten origin
    /// token under the current RegionSet owner.
    #[doc(hidden)]
    pub fn fulfill_map_update_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        Self::validate_map_update_resident_semantic_root_fulfillment(
            update_generation,
            source_role,
            need,
            placeholder,
        )?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        let mut open_source = None;
        self.fulfill_map_update_resident_semantic_root_with_identity(
            &identity,
            source,
            source_role,
            need,
            placeholder,
            &mut open_source,
        )
    }

    /// Resolve one lexical resident map child under same-VM scheduler authority.
    ///
    /// A lexical snapshot is admitted by the activated module rather than the
    /// scheduler's exact term domain. Fulfillment repeats that same authority
    /// check while still requiring the current scheduler lease to belong to
    /// the activated module's VM. The source and destination remain confined
    /// to the caller's stopped root inventory.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "source, destination root and activated capability have independent qualification contracts"
    )]
    pub fn fulfill_lexical_map_update_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        Self::validate_map_update_resident_semantic_root_fulfillment(
            update_generation,
            source_role,
            need,
            placeholder,
        )?;
        if !lease.belongs_to_vm(capability.vm()) {
            return Err(PreparedMapUpdateSemanticPlanRejection::TermDomain(
                TermDomainClockRejection::DomainMismatch,
            ));
        }
        let identity = self
            .lexical_root_scan_identity(capability.vm())
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        let mut open_source = None;
        self.fulfill_map_update_resident_semantic_root_with_identity(
            &identity,
            source,
            source_role,
            need,
            placeholder,
            &mut open_source,
        )
    }

    pub(super) fn validate_map_update_resident_semantic_root_fulfillment(
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &ExecutionWord,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if placeholder.raw() != ExecutionWord::nil().raw() {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if update_generation != need.update_generation || source_role != need.source_role {
            return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
        }
        Ok(())
    }

    pub(super) fn fulfill_map_update_resident_semantic_root_with_identity<'owner>(
        &'owner self,
        identity: &RegionRootScanIdentity,
        source: ExecutionWord,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        self.fulfill_map_update_resident_semantic_root_with_identity_inner(
            identity,
            source,
            source_role,
            need,
            placeholder,
            open_source,
            true,
        )
    }

    pub(super) fn fulfill_map_update_resident_semantic_root_with_identity_prequalified<'owner>(
        &'owner self,
        identity: &RegionRootScanIdentity,
        source: ExecutionWord,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        self.fulfill_map_update_resident_semantic_root_with_identity_inner(
            identity,
            source,
            source_role,
            need,
            placeholder,
            open_source,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn fulfill_map_update_resident_semantic_root_with_identity_inner<'owner>(
        &'owner self,
        identity: &RegionRootScanIdentity,
        source: ExecutionWord,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        placeholder: &mut ExecutionWord,
        open_source: &mut Option<LiveB5Source<'owner>>,
        validate_identity: bool,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        // The HAMT branches qualify their exact boxed source below. Check
        // the publication identity through an immediate here, so resolving
        // each overlay key does not rebuild the entire cold directory.
        let validation_word = if matches!(
            &need.locus,
            PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate { .. }
                | PreparedMapUpdateResidentSemanticRootLocus::HybridEntry { .. }
                | PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry { .. }
                | PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry { .. }
        ) {
            ExecutionWord::nil()
        } else {
            source
        };
        let validation = if validate_identity {
            self.shallow_validate_root_word_with_open_source(identity, validation_word, open_source)
        } else {
            self.shallow_validate_root_word_with_open_source_after_identity(
                identity,
                validation_word,
                open_source,
            )
        };
        validation.map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        let word = match &need.locus {
            PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate {
                receipt,
                candidate,
            } => {
                if open_source.is_none() {
                    *open_source = Some(
                        LiveB5Source::open_region_set_detach(self)
                            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?,
                    );
                }
                let live = open_source
                    .as_ref()
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                let route = self.revalidate_direct_hamt_point_route_in_source(
                    live,
                    source,
                    need.update_generation,
                    source_role,
                    receipt,
                )?;
                route
                    .candidate_key(live, *candidate)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Candidate)?
            }
            PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                hash,
                candidate,
                base_candidate_count,
                base_depth,
                overlay_candidate_count,
                overlay_depth,
                plan,
                store,
            } => {
                let descriptor = self
                    .map_update_hamt_descriptor_with_open_source(source, open_source)
                    .map(|(_, descriptor)| descriptor)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if !std::ptr::eq(plan.as_ptr(), Arc::as_ptr(descriptor.semantic_plan()))
                    || !std::ptr::eq(store.as_ptr(), Arc::as_ptr(&descriptor.store))
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch);
                }
                let base_route = descriptor
                    .store
                    .prepare_map_update_query_route(*hash)
                    .map_err(map_map_update_plan_rejection)?;
                let overlay_route =
                    descriptor
                        .origins
                        .map
                        .prepare_query_route(*hash)
                        .map_err(|rejection| {
                            map_map_update_plan_rejection(map_overlay_query_rejection(rejection))
                        })?;
                if base_route.candidate_count() != *base_candidate_count
                    || base_route.route_depth() != *base_depth
                    || overlay_route.candidate_count() != *overlay_candidate_count
                    || overlay_route.report().route_depth != *overlay_depth
                    || *candidate >= *overlay_candidate_count
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                }
                let token = overlay_route
                    .candidate(*candidate)
                    .map_err(|rejection| {
                        map_map_update_plan_rejection(map_overlay_query_rejection(rejection))
                    })?
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                    .key();
                let live = open_source
                    .as_ref()
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::BindingExpired)?;
                let qualified = live
                    .qualify_resident_map_origin(
                        descriptor,
                        *token,
                        ResidentMapOriginRole::Key,
                        RelocationWordLocation::Root(0),
                    )
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::BindingExpired)?;
                qualified
                    .descriptor
                    .child(qualified.offset)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::BindingExpired)?
            }
            PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                parent_role,
                field,
                loader_order,
                map_checkpoint,
                ..
            } => {
                if *parent_role != source_role {
                    return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
                }
                let semantic = match open_source.as_ref() {
                    Some(opened) => {
                        LiveRegionSemanticSource::from_open_source(self, opened, source)
                    }
                    None => LiveRegionSemanticSource::new(self, source),
                }
                .map_err(map_map_update_plan_rejection)?;
                let SemanticValue::Object(LiveSemanticObject::Resident(parent)) = semantic
                    .root_value()
                    .map_err(map_map_update_plan_rejection)?
                else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                };
                if let Some((count, checkpoint)) = map_checkpoint {
                    let Some((root, observed)) = semantic
                        .direct_hamt_root(LiveSemanticObject::Resident(parent))
                        .map_err(map_map_update_plan_rejection)?
                    else {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    };
                    if observed != *count || *field >= count.saturating_mul(2) {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    }
                    let pair = checkpoint
                        .pair(&semantic.source, root, observed)
                        .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                    Ok(pair[usize::from(*field >= *count)])
                } else if *loader_order {
                    semantic.resident_loader_field_word(parent, *field)
                } else {
                    semantic.resident_field_word(parent, *field)
                }
                .map_err(map_map_update_plan_rejection)?
            }
            PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                parent_role,
                pair,
                pair_count,
                side,
                checkpoint,
                version,
                ..
            }
            | PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
                parent_role,
                pair,
                pair_count,
                side,
                checkpoint,
                version,
            } => {
                if *parent_role != source_role {
                    return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
                }
                if (*pair_count != version.logical_len
                    && !(*pair_count == 1 && checkpoint.is_selected_iteration()))
                    || *pair >= *pair_count
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                }
                let PreparedMapUpdateHybridEntryCheckpoint::Overlay(checkpoint) = checkpoint else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                };
                let descriptor = self
                    .map_update_hamt_descriptor_with_open_source(source, open_source)
                    .map(|(_, descriptor)| descriptor)
                    .filter(|descriptor| version.matches_logical_after_collection(descriptor))
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                let entry = descriptor
                    .origins
                    .map
                    .entry_from_checkpoint(*checkpoint)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                let (token, role) = match side {
                    PreparedMapUpdateHybridEntrySide::Key => {
                        (*entry.key(), ResidentMapOriginRole::Key)
                    }
                    PreparedMapUpdateHybridEntrySide::Value => {
                        (*entry.value(), ResidentMapOriginRole::Value)
                    }
                };
                let live = open_source
                    .as_ref()
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::BindingExpired)?;
                let qualified = live
                    .qualify_resident_map_origin(
                        descriptor,
                        token,
                        role,
                        RelocationWordLocation::Root(0),
                    )
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::BindingExpired)?;
                qualified
                    .descriptor
                    .child(qualified.offset)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::BindingExpired)?
            }
            PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
                parent_role,
                pair,
                pair_count,
                ..
            }
            | PreparedMapUpdateResidentSemanticRootLocus::FlatEntry {
                parent_role,
                pair,
                pair_count,
            } => {
                if *parent_role != source_role || *pair >= *pair_count {
                    return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
                }
                let live = open_source.as_ref().ok_or_else(|| {
                    map_map_update_plan_rejection(PersistentMapRejection::InvalidFragmentProjection)
                })?;
                let semantic = LiveRegionSemanticSource::from_open_source(self, live, source)
                    .map_err(map_map_update_plan_rejection)?;
                let SemanticValue::Object(LiveSemanticObject::Resident(map)) = semantic
                    .root_value()
                    .map_err(map_map_update_plan_rejection)?
                else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                };
                let SemanticObjectHeader::Map {
                    pair_count: observed_pair_count,
                    ..
                } = semantic
                    .object_header(LiveSemanticObject::Resident(map))
                    .map_err(map_map_update_plan_rejection)?
                else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                };
                if observed_pair_count != *pair_count {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
                let value = matches!(
                    &need.locus,
                    PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
                        side: PreparedMapUpdateHybridEntrySide::Value,
                        ..
                    }
                );
                let field = if value {
                    pair_count.checked_add(*pair).ok_or_else(|| {
                        map_map_update_plan_rejection(PersistentMapRejection::CounterOverflow)
                    })?
                } else {
                    *pair
                };
                let word = if matches!(
                    &need.locus,
                    PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
                        order: PreparedResidentMapSnapshotOrder::ExactKey,
                        ..
                    }
                ) {
                    semantic.resident_field_word(map, field)
                } else {
                    semantic.resident_loader_field_word(map, field)
                };
                word.map_err(map_map_update_plan_rejection)?
            }
            PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                parent_role,
                pair,
                pair_count,
                checkpoint,
                side,
                ..
            } => {
                if *parent_role != source_role || *pair >= *pair_count {
                    return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
                }
                if open_source.is_none() {
                    *open_source =
                        Some(LiveB5Source::open_region_set_detach(self).map_err(|_| {
                            map_map_update_plan_rejection(
                                PersistentMapRejection::InvalidFragmentProjection,
                            )
                        })?);
                }
                let live = open_source.as_ref().ok_or_else(|| {
                    map_map_update_plan_rejection(PersistentMapRejection::InvalidFragmentProjection)
                })?;
                let semantic = LiveRegionSemanticSource::from_open_source(self, live, source)
                    .map_err(map_map_update_plan_rejection)?;
                let SemanticValue::Object(object) = semantic
                    .root_value()
                    .map_err(map_map_update_plan_rejection)?
                else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                };
                let Some((root, observed_count)) = semantic
                    .direct_hamt_root(object)
                    .map_err(map_map_update_plan_rejection)?
                else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                };
                if observed_count != *pair_count {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
                let pair = checkpoint
                    .pair(live, root, observed_count)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                match side {
                    PreparedMapUpdateHybridEntrySide::Key => pair[0],
                    PreparedMapUpdateHybridEntrySide::Value => pair[1],
                }
            }
        };
        *placeholder = word;
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_semantic_child_root_admission();
        Ok(())
    }

    pub(super) fn revalidate_map_update_semantic_plan<'receipt>(
        &self,
        lease: &SchedulerTermLease,
        receipt: &'receipt PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<&'receipt Arc<PersistentSemanticPlan>, PersistentMapRejection> {
        self.root_scan_identity(lease)
            .map_err(|_| PersistentMapRejection::SemanticPlanSourceChanged)?;
        if update_generation != receipt.update_generation || source_role != receipt.source_role {
            return Err(PersistentMapRejection::SemanticPlanRoleMismatch);
        }
        // The receipt is bound to this exact descriptor's plan and store, and
        // the targeted projection validates the source root in the live owner.
        let descriptor = self
            .map_update_hamt_descriptor(source)
            .ok_or(PersistentMapRejection::SemanticPlanSourceChanged)?;
        if !Arc::ptr_eq(descriptor.semantic_plan(), &receipt.plan)
            || !std::ptr::eq(
                receipt.source_store.as_ptr(),
                Arc::as_ptr(&descriptor.store),
            )
        {
            return Err(PersistentMapRejection::SemanticPlanIdentityMismatch);
        }
        Ok(&receipt.plan)
    }

    pub(super) fn map_update_hamt_descriptor(
        &self,
        source: ExecutionWord,
    ) -> Option<&HamtDescriptor> {
        self.map_update_hamt_descriptor_with_reference(source)
            .map(|(_, descriptor)| descriptor)
    }

    fn map_update_hamt_descriptor_with_reference(
        &self,
        source: ExecutionWord,
    ) -> Option<(DescriptorReference, &HamtDescriptor)> {
        self.map_update_hamt_descriptor_with_open_source(source, &mut None)
    }

    pub(super) fn map_update_flat_descriptor(
        &self,
        source: ExecutionWord,
    ) -> Option<(DescriptorReference, &ResidentFlatMapDescriptor)> {
        self.map_update_flat_descriptor_with_open_source(source, &mut None)
    }
}
