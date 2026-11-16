//! Signal publication recipes and their prepared targets.

use super::*;

/// Exact term-bearing recipe for one process-local resident signal.
///
/// The recipe owns one same-backing cohort in semantic role order. It carries
/// no resident word and cannot publish itself. The destination inbox converts
/// it into an allocation-complete [`PreparedResidentSignalPublication`]; the
/// scheduler must then supply the exact ProcessTermScope and complete
/// RootInventory transaction before publication becomes possible.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a resident signal recipe must prepare, stage, or retire"]
pub struct ResidentSignalPublicationRecipe {
    pub(super) roots: Option<ResidentSignalOwnedRoots>,
    pub(super) kind: ResidentSignalRecipeKind,
    pub(crate) accepted_placement: Option<SelectedMessagePlacement>,
}

/// Owned roles retained by one staged resident signal.
///
/// Portable small alias messages carry a source-free recipe. Other ordinary
/// producers keep the one-backing cohort law. A deferred owner-exit
/// replacement is the sole exception: it combines a newly detached reason
/// with the already frozen sequential-trace label without cloning or viewing
/// either graph. Destination installation consumes that pair through the
/// guarded multi-backing import transaction.
#[derive(Debug)]
pub(super) enum ResidentSignalOwnedRoots {
    Cohort(OwnedTermCohort),
    Batch(Vec<OwnedTerm>),
    PortableSmall(dreamvm_term::PortableSmallMessage),
    ExitReasonAndTrace { reason: OwnedTerm, label: OwnedTerm },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ResidentSignalExitKind {
    Normal,
    SystemLimit,
    Kill,
    Killed,
    Abnormal,
}

/// Root schema selected for one inbound distribution exit reason.
///
/// The sentinel variants carry no term owner. `Abnormal` requires the first
/// role in the accompanying purpose batch to be the exact decoded reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedInboundDistExitReasonKind {
    /// The canonical `normal` sentinel.
    Normal,
    /// The canonical `kill` sentinel.
    Kill,
    /// One arbitrary canonical reason owner.
    Abnormal,
}

#[derive(Debug)]
pub(super) enum ResidentSignalRecipeKind {
    Exit {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
        reason: ResidentSignalExitKind,
        link_exit: bool,
        normal_kills: bool,
        trace: Option<ResidentSeqTraceMetadata>,
        priority: bool,
    },
    PortExit {
        from: dreamvm_term::Port,
        reason: ResidentSignalExitKind,
    },
    Down {
        ref_id: Ref,
        object: MonitorObject,
        tagged: bool,
    },
    TimeOffsetChange {
        ref_id: Ref,
        tagged: bool,
    },
    SystemTask {
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    AliasMessage {
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        token: ResidentStagedSeqTrace,
        priority: bool,
    },
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "the preallocated signal target must retain its exact publication carrier without another allocation"
)]
pub(super) enum PreparedSignalTarget {
    Zero {
        storage: Box<Signal>,
        signal: Signal,
    },
    One {
        storage: Box<Signal>,
        purpose: PreparedOneRootSignal,
    },
    Two {
        storage: Box<Signal>,
        purpose: PreparedTwoRootSignal,
    },
}

#[derive(Debug)]
pub(super) enum PreparedOneRootSignal {
    ExitReason {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    },
    ExitTrace {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
        reason: PreparedScalarExitReason,
        link_exit: bool,
        normal_kills: bool,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
    PortExitReason {
        from: dreamvm_term::Port,
    },
    Down {
        ref_id: Ref,
        object: MonitorObject,
    },
    TimeOffsetChange {
        ref_id: Ref,
    },
    SystemTask {
        requester: dreamvm_term::Pid,
        kind: StagedSystemTaskKind,
    },
    AliasMessage {
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        token: PreparedScalarMessageToken,
        priority: bool,
    },
}

#[derive(Debug)]
pub(super) enum PreparedScalarExitReason {
    Normal,
    SystemLimit,
    Kill,
    Killed,
}

#[derive(Debug)]
pub(super) enum PreparedScalarMessageToken {
    Preserve,
    Reset,
}

#[derive(Debug)]
pub(super) enum PreparedTwoRootSignal {
    TimeOffsetChange {
        ref_id: Ref,
    },
    DownTagAndReason {
        ref_id: Ref,
        object: MonitorObject,
    },
    ExitReasonAndTrace {
        from: dreamvm_term::Pid,
        origin: ResidentSignalExitOrigin,
        link_exit: bool,
        normal_kills: bool,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
    AliasMessageAndTrace {
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        metadata: ResidentSeqTraceMetadata,
        priority: bool,
    },
}

impl PreparedSignalTarget {
    pub(super) fn storage() -> Box<Signal> {
        Box::new(Signal::DeferredMessage {
            id: 0,
            publication: None,
        })
    }

    pub(super) fn root_count(&self) -> usize {
        match self {
            Self::Zero { .. } => 0,
            Self::One { .. } => 1,
            Self::Two { .. } => 2,
        }
    }

    pub(super) fn install(self, outputs: [ExecutionWord; 2]) -> Box<Signal> {
        let [first, second] = outputs;
        match self {
            Self::Zero {
                mut storage,
                signal,
            } => {
                *storage = signal;
                storage
            }
            Self::One {
                mut storage,
                purpose,
            } => {
                *storage = purpose.install(first);
                storage
            }
            Self::Two {
                mut storage,
                purpose,
            } => {
                *storage = purpose.install(first, second);
                storage
            }
        }
    }

    pub(super) fn into_recipe_kind(self) -> ResidentSignalRecipeKind {
        match self {
            Self::Zero { storage: _, signal } => match signal {
                Signal::Exit {
                    from,
                    origin,
                    reason,
                    link_exit,
                    normal_kills,
                    trace_token: None,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: match reason {
                        ExitReason::Normal => ResidentSignalExitKind::Normal,
                        ExitReason::SystemLimit => ResidentSignalExitKind::SystemLimit,
                        ExitReason::Kill | ExitReason::LinkedKill => ResidentSignalExitKind::Kill,
                        ExitReason::Killed => ResidentSignalExitKind::Killed,
                        ExitReason::Abnormal(_) => {
                            unreachable!("a zero-root exit cannot retain an abnormal reason")
                        }
                    },
                    link_exit,
                    normal_kills,
                    trace: None,
                    priority,
                },
                Signal::PortExit { from, reason } => ResidentSignalRecipeKind::PortExit {
                    from,
                    reason: match reason {
                        ExitReason::Normal => ResidentSignalExitKind::Normal,
                        ExitReason::SystemLimit => ResidentSignalExitKind::SystemLimit,
                        ExitReason::Kill | ExitReason::LinkedKill => ResidentSignalExitKind::Kill,
                        ExitReason::Killed => ResidentSignalExitKind::Killed,
                        ExitReason::Abnormal(_) => {
                            unreachable!("a zero-root port exit cannot retain an abnormal reason")
                        }
                    },
                },
                _ => unreachable!("a zero-root prepared target retains its exact scalar signal"),
            },
            Self::One {
                storage: _,
                purpose,
            } => match purpose {
                PreparedOneRootSignal::ExitReason {
                    from,
                    origin,
                    link_exit,
                    normal_kills,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: ResidentSignalExitKind::Abnormal,
                    link_exit,
                    normal_kills,
                    trace: None,
                    priority,
                },
                PreparedOneRootSignal::ExitTrace {
                    from,
                    origin,
                    reason,
                    link_exit,
                    normal_kills,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: match reason {
                        PreparedScalarExitReason::Normal => ResidentSignalExitKind::Normal,
                        PreparedScalarExitReason::SystemLimit => {
                            ResidentSignalExitKind::SystemLimit
                        }
                        PreparedScalarExitReason::Kill => ResidentSignalExitKind::Kill,
                        PreparedScalarExitReason::Killed => ResidentSignalExitKind::Killed,
                    },
                    link_exit,
                    normal_kills,
                    trace: Some(metadata),
                    priority,
                },
                PreparedOneRootSignal::PortExitReason { from } => {
                    ResidentSignalRecipeKind::PortExit {
                        from,
                        reason: ResidentSignalExitKind::Abnormal,
                    }
                }
                PreparedOneRootSignal::Down { ref_id, object } => ResidentSignalRecipeKind::Down {
                    ref_id,
                    object,
                    tagged: false,
                },
                PreparedOneRootSignal::TimeOffsetChange { ref_id } => {
                    ResidentSignalRecipeKind::TimeOffsetChange {
                        ref_id,
                        tagged: false,
                    }
                }
                PreparedOneRootSignal::SystemTask { requester, kind } => {
                    ResidentSignalRecipeKind::SystemTask { requester, kind }
                }
                PreparedOneRootSignal::AliasMessage {
                    alias,
                    from,
                    token,
                    priority,
                } => ResidentSignalRecipeKind::AliasMessage {
                    alias,
                    from,
                    token: match token {
                        PreparedScalarMessageToken::Preserve => ResidentStagedSeqTrace::Preserve,
                        PreparedScalarMessageToken::Reset => ResidentStagedSeqTrace::Reset,
                    },
                    priority,
                },
            },
            Self::Two {
                storage: _,
                purpose,
            } => match purpose {
                PreparedTwoRootSignal::TimeOffsetChange { ref_id } => {
                    ResidentSignalRecipeKind::TimeOffsetChange {
                        ref_id,
                        tagged: true,
                    }
                }
                PreparedTwoRootSignal::DownTagAndReason { ref_id, object } => {
                    ResidentSignalRecipeKind::Down {
                        ref_id,
                        object,
                        tagged: true,
                    }
                }
                PreparedTwoRootSignal::ExitReasonAndTrace {
                    from,
                    origin,
                    link_exit,
                    normal_kills,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::Exit {
                    from,
                    origin,
                    reason: ResidentSignalExitKind::Abnormal,
                    link_exit,
                    normal_kills,
                    trace: Some(metadata),
                    priority,
                },
                PreparedTwoRootSignal::AliasMessageAndTrace {
                    alias,
                    from,
                    metadata,
                    priority,
                } => ResidentSignalRecipeKind::AliasMessage {
                    alias,
                    from,
                    token: ResidentStagedSeqTrace::Live(metadata),
                    priority,
                },
            },
        }
    }
}

impl PreparedOneRootSignal {
    fn install(self, root: ExecutionWord) -> Signal {
        match self {
            Self::ExitReason {
                from,
                origin,
                link_exit,
                normal_kills,
                priority,
            } => Signal::Exit {
                from,
                origin,
                reason: ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
                    root,
                )),
                link_exit,
                normal_kills,
                trace_token: None,
                priority,
            },
            Self::ExitTrace {
                from,
                origin,
                reason,
                link_exit,
                normal_kills,
                metadata,
                priority,
            } => Signal::Exit {
                from,
                origin,
                reason: match reason {
                    PreparedScalarExitReason::Normal => ExitReason::Normal,
                    PreparedScalarExitReason::SystemLimit => ExitReason::SystemLimit,
                    PreparedScalarExitReason::Kill => ExitReason::Kill,
                    PreparedScalarExitReason::Killed => ExitReason::Killed,
                },
                link_exit,
                normal_kills,
                trace_token: Some(ResidentSeqTraceToken {
                    label: root,
                    metadata,
                }),
                priority,
            },
            Self::PortExitReason { from } => Signal::PortExit {
                from,
                reason: ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
                    root,
                )),
            },
            Self::Down { ref_id, object } => Signal::Down {
                ref_id,
                object,
                reason: crate::signal_queue::ResidentSignalRoot::unpublished(root),
                tag: None,
            },
            Self::TimeOffsetChange { ref_id } => Signal::TimeOffsetChange {
                ref_id,
                offset: crate::signal_queue::ResidentSignalRoot::unpublished(root),
                tag: None,
            },
            Self::SystemTask { requester, kind } => Signal::SystemTask {
                request_id: crate::signal_queue::ResidentSignalRoot::unpublished(root),
                requester,
                kind: match kind {
                    StagedSystemTaskKind::GarbageCollect { mode } => {
                        SystemTaskKind::GarbageCollect { mode }
                    }
                    StagedSystemTaskKind::CheckProcessCode { module } => {
                        SystemTaskKind::CheckProcessCode { module }
                    }
                },
            },
            Self::AliasMessage {
                alias,
                from,
                token,
                priority,
            } => Signal::AliasMsg {
                alias,
                from,
                msg: crate::signal_queue::ResidentSignalRoot::unpublished(root),
                token: match token {
                    PreparedScalarMessageToken::Preserve => ResidentInboxMsgToken::Undefined,
                    PreparedScalarMessageToken::Reset => ResidentInboxMsgToken::Nil,
                },
                message_data: crate::signal_queue::ResidentSignalMessageData::empty(
                    crate::inbox::InboxMessageDataMode::OnHeap,
                ),
                priority,
                publication_epoch: None,
            },
        }
    }
}

impl PreparedTwoRootSignal {
    fn install(self, first: ExecutionWord, second: ExecutionWord) -> Signal {
        match self {
            Self::TimeOffsetChange { ref_id } => Signal::TimeOffsetChange {
                ref_id,
                offset: crate::signal_queue::ResidentSignalRoot::unpublished(second),
                tag: Some(crate::signal_queue::ResidentSignalRoot::unpublished(first)),
            },
            Self::DownTagAndReason { ref_id, object } => Signal::Down {
                ref_id,
                object,
                tag: Some(crate::signal_queue::ResidentSignalRoot::unpublished(first)),
                reason: crate::signal_queue::ResidentSignalRoot::unpublished(second),
            },
            Self::ExitReasonAndTrace {
                from,
                origin,
                link_exit,
                normal_kills,
                metadata,
                priority,
            } => Signal::Exit {
                from,
                origin,
                reason: ExitReason::Abnormal(crate::signal_queue::ResidentSignalRoot::unpublished(
                    first,
                )),
                link_exit,
                normal_kills,
                trace_token: Some(ResidentSeqTraceToken {
                    label: second,
                    metadata,
                }),
                priority,
            },
            Self::AliasMessageAndTrace {
                alias,
                from,
                metadata,
                priority,
            } => Signal::AliasMsg {
                alias,
                from,
                msg: crate::signal_queue::ResidentSignalRoot::unpublished(first),
                token: ResidentInboxMsgToken::Token(ResidentSeqTraceToken {
                    label: second,
                    metadata,
                }),
                message_data: crate::signal_queue::ResidentSignalMessageData::empty(
                    crate::inbox::InboxMessageDataMode::OnHeap,
                ),
                priority,
                publication_epoch: None,
            },
        }
    }
}

impl ResidentSignalPublicationRecipe {
    /// Prepare an untraced alias payload without detached term owners.
    #[doc(hidden)]
    #[must_use = "a portable alias payload must prepare, stage, or retire"]
    pub fn from_portable_small_alias(
        alias: Ref,
        small: dreamvm_term::PortableSmallMessage,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
    ) -> Self {
        Self {
            roots: Some(ResidentSignalOwnedRoots::PortableSmall(small)),
            kind: ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token: ResidentStagedSeqTrace::Reset,
                priority,
            },
            accepted_placement: None,
        }
    }

    pub(crate) fn selected_send_alias_shape(&self) -> (&Ref, bool) {
        let ResidentSignalRecipeKind::AliasMessage {
            alias, priority, ..
        } = &self.kind
        else {
            unreachable!("selected signal delivery retains its alias recipe");
        };
        (alias, *priority)
    }
    pub(crate) fn selected_send_has_token(&self) -> bool {
        let ResidentSignalRecipeKind::AliasMessage { token, .. } = &self.kind else {
            unreachable!("selected signal delivery retains its alias recipe");
        };
        matches!(token, ResidentStagedSeqTrace::Live(_))
    }
    pub(crate) fn take_selected_send_roles(&mut self) -> Vec<OwnedTerm> {
        let Some(ResidentSignalOwnedRoots::Batch(roles)) = &mut self.roots else {
            unreachable!("a selected alias retains its detached roles");
        };
        std::mem::take(roles)
    }

    pub(crate) fn restore_selected_send_roles(&mut self, replacement: Vec<OwnedTerm>) {
        let ResidentSignalRecipeKind::AliasMessage { token, .. } = &self.kind else {
            unreachable!("selected signal delivery retains its alias recipe");
        };
        let Some(ResidentSignalOwnedRoots::Batch(roles)) = &mut self.roots else {
            unreachable!("a selected alias retains its detached roles");
        };
        assert!(roles.is_empty(), "the selected roles are withdrawn once");
        assert_eq!(
            replacement.len(),
            1 + usize::from(matches!(token, ResidentStagedSeqTrace::Live(_)))
        );
        *roles = replacement;
    }

    pub(crate) fn reset_selected_send_token(&mut self) {
        let ResidentSignalRecipeKind::AliasMessage { token, .. } = &mut self.kind else {
            unreachable!("selected signal delivery retains its alias recipe");
        };
        assert!(matches!(token, ResidentStagedSeqTrace::Live(_)));
        *token = ResidentStagedSeqTrace::Reset;
    }

    pub(crate) fn set_selected_alias_fragment_mode(&mut self, mode: InboxMessageDataMode) {
        assert!(matches!(
            self.kind,
            ResidentSignalRecipeKind::AliasMessage { .. }
        ));
        assert!(
            self.accepted_placement
                .replace(SelectedMessagePlacement::new(mode, true))
                .is_none()
        );
    }

    /// Recover the exact detached reason at the selected fatal signal terminal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "mismatch preserves the original recipe"
    )]
    pub fn into_abnormal_exit_reason(self) -> Result<OwnedTerm, Self> {
        if !matches!(
            &self.kind,
            ResidentSignalRecipeKind::Exit {
                reason: ResidentSignalExitKind::Abnormal,
                ..
            } | ResidentSignalRecipeKind::PortExit {
                reason: ResidentSignalExitKind::Abnormal,
                ..
            }
        ) {
            return Err(self);
        }
        match self.roots {
            Some(ResidentSignalOwnedRoots::Cohort(cohort)) => Ok(cohort
                .into_terms()
                .next()
                .expect("an abnormal exit owns its reason")),
            Some(ResidentSignalOwnedRoots::Batch(roles)) => Ok(roles
                .into_iter()
                .next()
                .expect("an abnormal exit owns its reason")),
            Some(ResidentSignalOwnedRoots::ExitReasonAndTrace { reason, label: _ }) => Ok(reason),
            Some(ResidentSignalOwnedRoots::PortableSmall(_)) => {
                unreachable!("an abnormal exit never carries a portable small alias payload")
            }
            None => unreachable!("an admitted abnormal exit owns its reason"),
        }
    }

    pub(crate) fn system_task_kind(&self) -> Option<bool> {
        match &self.kind {
            ResidentSignalRecipeKind::SystemTask {
                kind: StagedSystemTaskKind::GarbageCollect { .. },
                ..
            } => Some(true),
            ResidentSignalRecipeKind::SystemTask { .. } => Some(false),
            _ => None,
        }
    }

    pub(crate) fn into_system_task_parts(self) -> (dreamvm_term::Pid, OwnedTerm, SystemTaskKind) {
        let ResidentSignalRecipeKind::SystemTask { requester, kind } = self.kind else {
            unreachable!()
        };
        let Some(ResidentSignalOwnedRoots::Cohort(cohort)) = self.roots else {
            unreachable!("an admitted system task retains its exact ID cohort")
        };
        let mut roles = cohort.into_terms();
        let id = roles
            .next()
            .expect("the system request retains its original ID");
        assert!(
            roles.next().is_none(),
            "one system request owns exactly one ID"
        );
        let kind = match kind {
            StagedSystemTaskKind::GarbageCollect { mode } => {
                SystemTaskKind::GarbageCollect { mode }
            }
            StagedSystemTaskKind::CheckProcessCode { module } => {
                SystemTaskKind::CheckProcessCode { module }
            }
        };
        (requester, id, kind)
    }

    pub(crate) fn admit_trace_destination(&mut self, service: &crate::SeqTraceResetGeneration) {
        match &mut self.kind {
            ResidentSignalRecipeKind::Exit {
                trace: Some(metadata),
                ..
            }
            | ResidentSignalRecipeKind::AliasMessage {
                token: ResidentStagedSeqTrace::Live(metadata),
                ..
            } => metadata.admit_destination(service),
            _ => {}
        }
    }

    pub(crate) fn normalize_fold_roles(&mut self) -> Result<(), ()> {
        if matches!(
            self.roots,
            Some(ResidentSignalOwnedRoots::ExitReasonAndTrace { .. })
        ) {
            let mut roles = Vec::new();
            roles.try_reserve_exact(2).map_err(|_| ())?;
            let Some(ResidentSignalOwnedRoots::ExitReasonAndTrace { reason, label }) =
                self.roots.take()
            else {
                unreachable!()
            };
            roles.push(reason);
            roles.push(label);
            self.roots = Some(ResidentSignalOwnedRoots::Batch(roles));
        }
        Ok(())
    }

    pub(crate) fn into_deferred_message_parts(
        self,
    ) -> (
        Vec<OwnedTerm>,
        ResidentStagedSeqTrace,
        Option<dreamvm_term::PortableSmallMessage>,
    ) {
        let (roles, recipe) = match self.roots {
            None => (Vec::new(), None),
            Some(ResidentSignalOwnedRoots::Cohort(cohort)) => (cohort.into_exact_terms(), None),
            Some(ResidentSignalOwnedRoots::Batch(roles)) => (roles, None),
            Some(ResidentSignalOwnedRoots::PortableSmall(small)) => (Vec::new(), Some(small)),
            Some(ResidentSignalOwnedRoots::ExitReasonAndTrace { .. }) => {
                unreachable!("fold roles normalize before source transit")
            }
        };
        let token = match self.kind {
            ResidentSignalRecipeKind::Exit { trace, .. } => {
                trace.map_or(ResidentStagedSeqTrace::Reset, ResidentStagedSeqTrace::Live)
            }
            ResidentSignalRecipeKind::PortExit { .. } => ResidentStagedSeqTrace::Reset,
            ResidentSignalRecipeKind::Down { .. }
            | ResidentSignalRecipeKind::TimeOffsetChange { .. } => ResidentStagedSeqTrace::Preserve,
            ResidentSignalRecipeKind::AliasMessage { token, .. } => token,
            ResidentSignalRecipeKind::SystemTask { .. } => {
                unreachable!("system tasks retain their original pending request holder")
            }
        };
        (roles, token, recipe)
    }

    pub(crate) fn deferred_message_root_count(&self) -> usize {
        match &self.kind {
            ResidentSignalRecipeKind::Exit { trace, .. } => 1 + usize::from(trace.is_some()),
            ResidentSignalRecipeKind::AliasMessage { token, .. } => {
                1 + usize::from(matches!(token, ResidentStagedSeqTrace::Live(_)))
            }
            ResidentSignalRecipeKind::PortExit { .. }
            | ResidentSignalRecipeKind::Down { .. }
            | ResidentSignalRecipeKind::TimeOffsetChange { .. } => 1,
            ResidentSignalRecipeKind::SystemTask { .. } => 0,
        }
    }

    pub(crate) fn fold_snapshot(&self) -> Option<crate::ResidentSignalFoldSnapshot> {
        use crate::{ResidentSignalFoldReason as Reason, ResidentSignalFoldSnapshot as Snapshot};
        let reason = |reason: ResidentSignalExitKind| match reason {
            ResidentSignalExitKind::Normal => Reason::Normal,
            ResidentSignalExitKind::SystemLimit => Reason::SystemLimit,
            ResidentSignalExitKind::Kill => Reason::Kill,
            ResidentSignalExitKind::Killed => Reason::Killed,
            ResidentSignalExitKind::Abnormal => Reason::Abnormal,
        };
        Some(match &self.kind {
            ResidentSignalRecipeKind::Exit {
                from,
                origin,
                reason: exit_reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            } => Snapshot::Exit {
                from: from.clone(),
                origin: origin.clone(),
                reason: reason(*exit_reason),
                link_exit: *link_exit,
                normal_kills: *normal_kills,
                has_trace_token: trace.is_some(),
                alias_priority: *priority,
            },
            ResidentSignalRecipeKind::PortExit {
                from,
                reason: exit_reason,
            } => Snapshot::PortExit {
                from: from.clone(),
                reason: reason(*exit_reason),
            },
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged,
            } => Snapshot::Down {
                ref_id: ref_id.clone(),
                object: object.clone(),
                tagged: *tagged,
            },
            ResidentSignalRecipeKind::TimeOffsetChange { ref_id, tagged } => {
                Snapshot::TimeOffsetChange {
                    ref_id: ref_id.clone(),
                    tagged: *tagged,
                }
            }
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                priority,
                ..
            } => Snapshot::AliasMessage {
                alias: alias.clone(),
                from: from.clone(),
                priority: *priority,
            },
            ResidentSignalRecipeKind::SystemTask { .. } => return None,
        })
    }

    /// Exact persistent origin qualification before destination installation.
    #[doc(hidden)]
    pub fn time_offset_reference(&self) -> Option<&Ref> {
        match &self.kind {
            ResidentSignalRecipeKind::TimeOffsetChange { ref_id, .. } => Some(ref_id),
            _ => None,
        }
    }

    pub(crate) fn untagged_down_ref(&self) -> Option<&Ref> {
        match &self.kind {
            ResidentSignalRecipeKind::Down {
                ref_id,
                tagged: false,
                ..
            }
            | ResidentSignalRecipeKind::TimeOffsetChange {
                ref_id,
                tagged: false,
            } => Some(ref_id),
            _ => None,
        }
    }

    /// Attach one immutable observer-owned tag to an untagged DOWN recipe.
    ///
    /// Storage is reserved before the original reason cohort is moved. On
    /// failure the guarded producer front and its exact reason remain intact.
    pub(crate) fn try_attach_down_tag(&mut self, tag: OwnedTerm) -> Result<(), ()> {
        if self.untagged_down_ref().is_none()
            || !matches!(&self.roots, Some(ResidentSignalOwnedRoots::Cohort(roots)) if roots.len() == 1)
        {
            return Err(());
        }
        let mut roots = Vec::new();
        roots.try_reserve_exact(2).map_err(|_| ())?;
        let Some(ResidentSignalOwnedRoots::Cohort(reason)) = self.roots.take() else {
            unreachable!("one qualified untagged DOWN retains its reason cohort")
        };
        roots.push(tag);
        roots.extend(reason.into_terms());
        debug_assert_eq!(roots.len(), 2);
        self.roots = Some(ResidentSignalOwnedRoots::Batch(roots));
        let tagged = match &mut self.kind {
            ResidentSignalRecipeKind::Down { tagged, .. }
            | ResidentSignalRecipeKind::TimeOffsetChange { tagged, .. } => tagged,
            _ => unreachable!("one qualified untagged notification retains its purpose"),
        };
        *tagged = true;
        Ok(())
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn exact_owned_roots(
        roots: Option<ResidentSignalOwnedRoots>,
        expected: usize,
        kind: ResidentSignalRecipeKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let observed = roots.as_ref().map_or(0, |roots| match roots {
            ResidentSignalOwnedRoots::Cohort(cohort) => cohort.len(),
            ResidentSignalOwnedRoots::Batch(roots) => roots.len(),
            ResidentSignalOwnedRoots::PortableSmall(_) => 1,
            ResidentSignalOwnedRoots::ExitReasonAndTrace { .. } => 2,
        });
        if observed != expected {
            return Err(ResidentSignalRecipeRejection::RootArity {
                expected,
                observed,
                draft: ResidentSignalPublicationDraft { roots, kind },
            });
        }
        Ok(Self {
            roots,
            kind,
            accepted_placement: None,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn exact(
        roots: Option<OwnedTermCohort>,
        expected: usize,
        kind: ResidentSignalRecipeKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let roots = roots.map(ResidentSignalOwnedRoots::Cohort);
        Self::exact_owned_roots(roots, expected, kind)
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn exit(
        from: dreamvm_term::Pid,
        roots: Option<OwnedTermCohort>,
        reason: ResidentSignalExitKind,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = usize::from(matches!(reason, ResidentSignalExitKind::Abnormal))
            + usize::from(trace.is_some());
        Self::exact(
            roots,
            expected,
            ResidentSignalRecipeKind::Exit {
                from,
                origin: ResidentSignalExitOrigin::LocalSource,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            },
        )
    }

    /// Prepare a scalar normal exit and its optional trace label.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn normal_exit(
        from: dreamvm_term::Pid,
        trace_roots: Option<OwnedTermCohort>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            trace_roots,
            ResidentSignalExitKind::Normal,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Prepare scalar `system_limit` containment and its optional trace label.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn system_limit_exit(
        from: dreamvm_term::Pid,
        trace_roots: Option<OwnedTermCohort>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            trace_roots,
            ResidentSignalExitKind::SystemLimit,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Prepare a scalar kill exit and its optional trace label.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn kill_exit(
        from: dreamvm_term::Pid,
        trace_roots: Option<OwnedTermCohort>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            trace_roots,
            ResidentSignalExitKind::Kill,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Publish a scalar `killed` reason from a direct-kill owner terminal.
    /// The linked recipient may trap it and must not treat it as a new kill.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn killed_exit(
        from: dreamvm_term::Pid,
        trace_roots: Option<OwnedTermCohort>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            trace_roots,
            ResidentSignalExitKind::Killed,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    /// Prepare an abnormal exit. Roots are ordered as reason, then optional
    /// sequential-trace label.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn abnormal_exit(
        from: dreamvm_term::Pid,
        roots: OwnedTermCohort,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        normal_kills: bool,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exit(
            from,
            Some(roots),
            ResidentSignalExitKind::Abnormal,
            trace,
            link_exit,
            normal_kills,
            priority,
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn selected_exact_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
        origin: ResidentSignalExitOrigin,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = usize::from(reason == SelectedInboundDistExitReasonKind::Abnormal)
            + usize::from(trace.is_some());
        let roots = (!roots.is_empty()).then_some(ResidentSignalOwnedRoots::Batch(roots));
        let reason = match reason {
            SelectedInboundDistExitReasonKind::Normal => ResidentSignalExitKind::Normal,
            SelectedInboundDistExitReasonKind::Kill => ResidentSignalExitKind::Kill,
            SelectedInboundDistExitReasonKind::Abnormal => ResidentSignalExitKind::Abnormal,
        };
        let kind = ResidentSignalRecipeKind::Exit {
            from,
            origin,
            reason,
            link_exit,
            normal_kills: false,
            trace,
            // Plain pid-targeted EXIT/EXIT2 has no EEP-76 priority bit. A
            // linked receiver derives priority from its exact relationship.
            priority: false,
        };
        Self::exact_owned_roots(roots, expected, kind)
    }

    /// Bind one selected VM-local exit from canonical owned roles.
    ///
    /// The later destination fold still validates `from` against its VM
    /// identity domain. This constructor is therefore the only valid route for
    /// cross-scheduler and other local producers.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_local_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::selected_exact_exit(
            from,
            reason,
            roots,
            trace,
            link_exit,
            ResidentSignalExitOrigin::LocalSource,
        )
    }

    /// Bind a failed selected link to its exact caller-owned relationship.
    /// The destination fold validates the active link before accepting the
    /// synthetic source, including an external-shaped stale or disconnected PID.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_link_failure(
        from: dreamvm_term::Pid,
        roots: Vec<OwnedTerm>,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::selected_exact_exit(
            from,
            SelectedInboundDistExitReasonKind::Abnormal,
            roots,
            None,
            true,
            ResidentSignalExitOrigin::SelectedLinkFailure,
        )
    }

    /// Bind one selected inbound `EXIT` or `EXIT2` from canonical owned roles.
    ///
    /// Roles are ordered as an abnormal reason first and a sequence-trace
    /// label second. Distribution ingress validates the remote source before
    /// selecting this constructor. The scheduler reserves exact role storage
    /// before materializing either immutable ETF recipe, so this constructor
    /// performs no allocation and cannot split signal publication from token
    /// install.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_inbound_dist_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<ResidentSeqTraceMetadata>,
        link_exit: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::selected_exact_exit(
            from,
            reason,
            roots,
            trace,
            link_exit,
            ResidentSignalExitOrigin::ValidatedInboundDistribution,
        )
    }

    /// Bind one selected ALTACT process-alias exit from canonical owned roles.
    ///
    /// Initial resolution selects the receiver route. The authored alias stays
    /// in the recipe so its lifetime and EEP-76 priority gate are requalified
    /// at the ordered receiver fold, matching OTP's `handle_exit_signal`.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_inbound_dist_alias_exit(
        from: dreamvm_term::Pid,
        alias: Ref,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<ResidentSeqTraceMetadata>,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let mut recipe = Self::selected_inbound_dist_exit(from, reason, roots, trace, false)?;
        let ResidentSignalRecipeKind::Exit {
            priority: recipe_priority,
            origin,
            ..
        } = &mut recipe.kind
        else {
            unreachable!("an inbound exit constructor always binds an exit recipe")
        };
        *recipe_priority = priority;
        *origin = ResidentSignalExitOrigin::ValidatedInboundAlias(alias);
        Ok(recipe)
    }

    /// Bind a selected local direct exit with prequalified priority.
    ///
    /// This scalar cross-scheduler envelope has already resolved its target;
    /// authored aliases use `selected_local_alias_exit` instead.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_local_priority_exit(
        from: dreamvm_term::Pid,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        trace: Option<ResidentSeqTraceMetadata>,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let mut recipe = Self::selected_local_exit(from, reason, roots, trace, false)?;
        let ResidentSignalRecipeKind::Exit {
            priority: recipe_priority,
            ..
        } = &mut recipe.kind
        else {
            unreachable!("a local alias-exit constructor always binds an exit recipe")
        };
        *recipe_priority = priority;
        Ok(recipe)
    }

    /// Bind an authored local alias to its exact exit recipe.
    ///
    /// The receiver requalifies alias lifetime and priority at the ordered
    /// signal fold, as OTP does in `handle_exit_signal`.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn selected_local_alias_exit(
        from: dreamvm_term::Pid,
        alias: Ref,
        reason: SelectedInboundDistExitReasonKind,
        roots: Vec<OwnedTerm>,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let mut recipe = Self::selected_local_priority_exit(from, reason, roots, None, priority)?;
        let ResidentSignalRecipeKind::Exit { origin, .. } = &mut recipe.kind else {
            unreachable!("an alias exit constructor always binds an exit recipe")
        };
        *origin = ResidentSignalExitOrigin::LocalAlias(alias);
        Ok(recipe)
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    fn port_exit(
        from: dreamvm_term::Port,
        roots: Option<OwnedTermCohort>,
        reason: ResidentSignalExitKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = usize::from(matches!(reason, ResidentSignalExitKind::Abnormal));
        Self::exact(
            roots,
            expected,
            ResidentSignalRecipeKind::PortExit { from, reason },
        )
    }

    /// Prepare one scalar normal port exit.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn normal_port_exit(
        from: dreamvm_term::Port,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::port_exit(from, None, ResidentSignalExitKind::Normal)
    }

    /// Prepare one abnormal port-exit reason.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn abnormal_port_exit(
        from: dreamvm_term::Port,
        roots: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::port_exit(from, Some(roots), ResidentSignalExitKind::Abnormal)
    }

    /// Prepare the canonical offset source for one persistent clock notification.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original offset source"
    )]
    pub fn time_offset_change(
        ref_id: Ref,
        offset: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exact_owned_roots(
            Some(ResidentSignalOwnedRoots::Cohort(offset)),
            1,
            ResidentSignalRecipeKind::TimeOffsetChange {
                ref_id,
                tagged: false,
            },
        )
    }

    /// Prepare one monitor DOWN reason.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn down(
        ref_id: Ref,
        object: MonitorObject,
        roots: OwnedTermCohort,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exact(
            Some(roots),
            1,
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged: false,
            },
        )
    }

    /// Prepare one custom-tag monitor DOWN. Roots are ordered as tag, reason.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn tagged_down(
        ref_id: Ref,
        object: MonitorObject,
        roots: Vec<OwnedTerm>,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        Self::exact_owned_roots(
            Some(ResidentSignalOwnedRoots::Batch(roots)),
            2,
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged: true,
            },
        )
    }

    /// Recover one rejected custom-tag DOWN into its exact tag and reason.
    ///
    /// Destination batch admission is the only caller. Returning the tag first
    /// lets the monitor origin reinstall it before the newly-built reason is
    /// retired and the durable distribution event retries.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "a mismatched recipe returns unchanged with its tag and reason owners intact"
    )]
    pub fn into_tagged_down_sources(self) -> Result<(OwnedTerm, OwnedTerm), Self> {
        let Self {
            roots,
            kind,
            accepted_placement,
        } = self;
        if !matches!(kind, ResidentSignalRecipeKind::Down { tagged: true, .. }) {
            return Err(Self {
                roots,
                kind,
                accepted_placement,
            });
        }
        let Some(ResidentSignalOwnedRoots::Batch(mut roots)) = roots else {
            return Err(Self {
                roots,
                kind,
                accepted_placement,
            });
        };
        if roots.len() != 2 {
            return Err(Self {
                roots: Some(ResidentSignalOwnedRoots::Batch(roots)),
                kind,
                accepted_placement,
            });
        }
        let reason = roots.pop().expect("a tagged DOWN retains its reason");
        let tag = roots.pop().expect("a tagged DOWN retains its custom tag");
        Ok((tag, reason))
    }

    /// Prepare one system-task request identifier.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub fn system_task(
        roots: OwnedTermCohort,
        requester: dreamvm_term::Pid,
        kind: SystemTaskKind,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let kind = match kind {
            SystemTaskKind::GarbageCollect { mode } => {
                StagedSystemTaskKind::GarbageCollect { mode }
            }
            SystemTaskKind::CheckProcessCode { module } => {
                StagedSystemTaskKind::CheckProcessCode { module }
            }
        };
        Self::exact(
            Some(roots),
            1,
            ResidentSignalRecipeKind::SystemTask { requester, kind },
        )
    }

    /// Prepare an alias-message payload. Roots are ordered as message, then
    /// optional live sequential-trace label.
    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact roots and purpose metadata for retry or retirement"
    )]
    pub(crate) fn alias_message(
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        roots: OwnedTermCohort,
        token: ResidentStagedSeqTrace,
        priority: bool,
    ) -> Result<Self, ResidentSignalRecipeRejection> {
        let expected = 1 + usize::from(matches!(token, ResidentStagedSeqTrace::Live(_)));
        Self::exact(
            Some(roots),
            expected,
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            },
        )
    }

    /// Validate that this recipe owns one destination reason selected by the
    /// enclosing owner-exit transaction.
    #[doc(hidden)]
    pub(crate) fn owns_selected_owner_exit_reason(&self) -> bool {
        matches!(
            self.kind,
            ResidentSignalRecipeKind::Exit {
                link_exit: true,
                ..
            } | ResidentSignalRecipeKind::Down { .. }
        )
    }

    /// Replace the owner-exit reason while retaining exact trace metadata.
    ///
    /// The replacement arrives as one preallocated one-role cohort. An
    /// untraced signal keeps that cohort intact. A traced link retires its old
    /// reason, preserves its already-clocked label, and stores the two opaque
    /// owners separately for the guarded multi-backing destination import.
    #[doc(hidden)]
    pub(crate) fn replace_selected_owner_exit_reason(&mut self, replacement: OwnedTermCohort) {
        assert_eq!(
            replacement.len(),
            1,
            "one owner-exit replacement destination retains one new reason"
        );
        assert!(
            self.owns_selected_owner_exit_reason(),
            "only established owner-exit recipes replace their reason"
        );
        match &mut self.kind {
            ResidentSignalRecipeKind::Exit { reason, trace, .. } => {
                if trace.is_none() {
                    drop(
                        self.roots
                            .replace(ResidentSignalOwnedRoots::Cohort(replacement)),
                    );
                    *reason = ResidentSignalExitKind::Abnormal;
                    return;
                }

                let mut replacement_terms = replacement.into_terms();
                let replacement = replacement_terms
                    .next()
                    .expect("one replacement cohort retains one reason");
                debug_assert!(replacement_terms.next().is_none());
                let old = self
                    .roots
                    .take()
                    .expect("a traced owner-exit recipe retains its label");
                let label = match old {
                    ResidentSignalOwnedRoots::Cohort(cohort) => {
                        let mut terms = cohort.into_terms();
                        if matches!(reason, ResidentSignalExitKind::Abnormal) {
                            drop(
                                terms
                                    .next()
                                    .expect("an abnormal traced exit retains its old reason"),
                            );
                        }
                        let label = terms.next().expect("a traced owner exit retains its label");
                        debug_assert!(terms.next().is_none());
                        label
                    }
                    ResidentSignalOwnedRoots::ExitReasonAndTrace {
                        reason: old_reason,
                        label,
                    } => {
                        drop(old_reason);
                        label
                    }
                    ResidentSignalOwnedRoots::Batch(_)
                    | ResidentSignalOwnedRoots::PortableSmall(_) => {
                        unreachable!("an owner-exit recipe never owns an alias payload")
                    }
                };
                self.roots = Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                    reason: replacement,
                    label,
                });
                *reason = ResidentSignalExitKind::Abnormal;
            }
            ResidentSignalRecipeKind::Down { .. } => {
                drop(
                    self.roots
                        .replace(ResidentSignalOwnedRoots::Cohort(replacement)),
                );
            }
            ResidentSignalRecipeKind::TimeOffsetChange { .. }
            | ResidentSignalRecipeKind::PortExit { .. }
            | ResidentSignalRecipeKind::SystemTask { .. }
            | ResidentSignalRecipeKind::AliasMessage { .. } => {
                unreachable!("the owner-exit replacement census excludes this recipe")
            }
        }
    }

    pub(super) fn is_high_priority(&self) -> bool {
        if matches!(
            &self.kind,
            ResidentSignalRecipeKind::Exit {
                origin: ResidentSignalExitOrigin::LocalAlias(_)
                    | ResidentSignalExitOrigin::ValidatedInboundAlias(_),
                ..
            }
        ) {
            return false;
        }
        matches!(
            &self.kind,
            ResidentSignalRecipeKind::Exit {
                reason: ResidentSignalExitKind::Kill,
                link_exit: false,
                ..
            }
        )
    }

    pub(super) fn into_prepared_signal(
        self,
    ) -> (Option<ResidentSignalOwnedRoots>, PreparedSignalTarget) {
        let Self {
            roots,
            kind,
            accepted_placement: _,
        } = self;
        let storage = PreparedSignalTarget::storage();
        let target = match kind {
            ResidentSignalRecipeKind::Exit {
                from,
                origin,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            } => match (reason, trace) {
                (ResidentSignalExitKind::Normal, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        origin,
                        reason: ExitReason::Normal,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::SystemLimit, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        origin,
                        reason: ExitReason::SystemLimit,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Kill, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        origin,
                        reason: ExitReason::Kill,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Killed, None) => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::Exit {
                        from,
                        origin,
                        reason: ExitReason::Killed,
                        link_exit,
                        normal_kills,
                        trace_token: None,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Abnormal, None) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitReason {
                        from,
                        origin,
                        link_exit,
                        normal_kills,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Normal, Some(metadata)) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitTrace {
                        from,
                        origin,
                        reason: PreparedScalarExitReason::Normal,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
                (ResidentSignalExitKind::SystemLimit, Some(metadata)) => {
                    PreparedSignalTarget::One {
                        storage,
                        purpose: PreparedOneRootSignal::ExitTrace {
                            from,
                            origin,
                            reason: PreparedScalarExitReason::SystemLimit,
                            link_exit,
                            normal_kills,
                            metadata,
                            priority,
                        },
                    }
                }
                (ResidentSignalExitKind::Kill, Some(metadata)) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitTrace {
                        from,
                        origin,
                        reason: PreparedScalarExitReason::Kill,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Killed, Some(metadata)) => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::ExitTrace {
                        from,
                        origin,
                        reason: PreparedScalarExitReason::Killed,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
                (ResidentSignalExitKind::Abnormal, Some(metadata)) => PreparedSignalTarget::Two {
                    storage,
                    purpose: PreparedTwoRootSignal::ExitReasonAndTrace {
                        from,
                        origin,
                        link_exit,
                        normal_kills,
                        metadata,
                        priority,
                    },
                },
            },
            ResidentSignalRecipeKind::PortExit { from, reason } => match reason {
                ResidentSignalExitKind::Normal => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::Normal,
                    },
                },
                ResidentSignalExitKind::SystemLimit => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::SystemLimit,
                    },
                },
                ResidentSignalExitKind::Kill => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::Kill,
                    },
                },
                ResidentSignalExitKind::Killed => PreparedSignalTarget::Zero {
                    storage,
                    signal: Signal::PortExit {
                        from,
                        reason: ExitReason::Killed,
                    },
                },
                ResidentSignalExitKind::Abnormal => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::PortExitReason { from },
                },
            },
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged,
            } => {
                if tagged {
                    PreparedSignalTarget::Two {
                        storage,
                        purpose: PreparedTwoRootSignal::DownTagAndReason { ref_id, object },
                    }
                } else {
                    PreparedSignalTarget::One {
                        storage,
                        purpose: PreparedOneRootSignal::Down { ref_id, object },
                    }
                }
            }
            ResidentSignalRecipeKind::TimeOffsetChange { ref_id, tagged } => {
                if tagged {
                    PreparedSignalTarget::Two {
                        storage,
                        purpose: PreparedTwoRootSignal::TimeOffsetChange { ref_id },
                    }
                } else {
                    PreparedSignalTarget::One {
                        storage,
                        purpose: PreparedOneRootSignal::TimeOffsetChange { ref_id },
                    }
                }
            }
            ResidentSignalRecipeKind::SystemTask { requester, kind } => PreparedSignalTarget::One {
                storage,
                purpose: PreparedOneRootSignal::SystemTask { requester, kind },
            },
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            } => match token {
                ResidentStagedSeqTrace::Preserve => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::AliasMessage {
                        alias,
                        from,
                        token: PreparedScalarMessageToken::Preserve,
                        priority,
                    },
                },
                ResidentStagedSeqTrace::Reset => PreparedSignalTarget::One {
                    storage,
                    purpose: PreparedOneRootSignal::AliasMessage {
                        alias,
                        from,
                        token: PreparedScalarMessageToken::Reset,
                        priority,
                    },
                },
                ResidentStagedSeqTrace::Live(metadata) => PreparedSignalTarget::Two {
                    storage,
                    purpose: PreparedTwoRootSignal::AliasMessageAndTrace {
                        alias,
                        from,
                        metadata,
                        priority,
                    },
                },
            },
        };
        (roots, target)
    }

    pub(super) fn retain_scalar_contract(&self) {
        match &self.kind {
            ResidentSignalRecipeKind::Exit {
                from,
                origin,
                reason,
                link_exit,
                normal_kills,
                trace,
                priority,
            } => {
                let _: &dreamvm_term::Pid = from;
                let _: &ResidentSignalExitOrigin = origin;
                let _: &ResidentSignalExitKind = reason;
                let _: &bool = link_exit;
                let _: &bool = normal_kills;
                let _: &Option<ResidentSeqTraceMetadata> = trace;
                let _: &bool = priority;
            }
            ResidentSignalRecipeKind::PortExit { from, reason } => {
                let _: &dreamvm_term::Port = from;
                let _: &ResidentSignalExitKind = reason;
            }
            ResidentSignalRecipeKind::Down {
                ref_id,
                object,
                tagged,
            } => {
                let _: &Ref = ref_id;
                let _: &MonitorObject = object;
                let _: &bool = tagged;
            }
            ResidentSignalRecipeKind::TimeOffsetChange { ref_id, tagged } => {
                let _: &Ref = ref_id;
                let _: &bool = tagged;
            }
            ResidentSignalRecipeKind::SystemTask { requester, kind } => {
                let _: &dreamvm_term::Pid = requester;
                let _: &StagedSystemTaskKind = kind;
            }
            ResidentSignalRecipeKind::AliasMessage {
                alias,
                from,
                token,
                priority,
            } => {
                let _: &Ref = alias;
                let _: &dreamvm_resources::SelectedMessageFrom = from;
                let _: &ResidentStagedSeqTrace = token;
                let _: &bool = priority;
            }
        }
    }
}

/// Complete unvalidated signal purpose retained across typed arity rejection.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSignalPublicationDraft {
    #[allow(
        dead_code,
        reason = "the unconsumed rejection draft owns root retirement"
    )]
    roots: Option<ResidentSignalOwnedRoots>,
    #[allow(
        dead_code,
        reason = "the rejection retains the complete original purpose metadata"
    )]
    kind: ResidentSignalRecipeKind,
}

/// Typed mismatch between one purpose recipe and its detached root cohort.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentSignalRecipeRejection {
    /// The cohort does not contain the exact semantic role arity.
    RootArity {
        /// Required role count for the purpose recipe.
        expected: usize,
        /// Supplied cohort length.
        observed: usize,
        /// Complete unconsumed purpose draft, including scalar metadata.
        draft: ResidentSignalPublicationDraft,
    },
}

impl ResidentSignalRecipeRejection {
    /// Recover the exact unconsumed purpose draft.
    #[must_use]
    pub fn into_draft(self) -> ResidentSignalPublicationDraft {
        match self {
            Self::RootArity { draft, .. } => draft,
        }
    }
}

/// Failure to reserve one exclusive resident inbox publication epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentInboxPublicationReservationRejection {
    /// Another prepared or committed publication still owns the inbox.
    Busy,
    /// This inbox exhausted its checked, never-reused epoch space.
    EpochExhausted,
}

/// Why a scheduler-built message could not reserve its exact mailbox shape.
#[derive(Debug)]
#[doc(hidden)]
pub enum InboxMessageInsertionReservationRejection {
    RootArity,
    CounterOverflow,
    Reservation(ResidentInboxPublicationReservationRejection),
    Allocation(std::collections::TryReserveError),
}
