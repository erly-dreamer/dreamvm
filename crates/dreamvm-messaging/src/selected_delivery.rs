//! Bounded selected mailbox classification over one canonical owned source.

use dreamvm_bif_traits::{KernelMask, Sig};
use dreamvm_nif::{
    Decode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeRejection,
    OwnedDecodeSession, OwnedTerm,
};
use dreamvm_term::{OwnedTermRolePath, OwnedTermRoleSelectionFailure, Pid, Ref};
use erly_symbols::{Atom, NodeName};

use crate::kernel::{NodeDownReason, NodeInfo, NodeType};
use crate::reply::{ReplyScope, ReplyTo};

/// The object reported by an OTP process monitor's `DOWN` message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownObject {
    /// A process monitored directly by pid.
    Pid(Pid),
    /// A registered process name monitored on a specific node.
    NameOnNode {
        /// Original registered name.
        name: Atom,
        /// Original node name.
        node: NodeName,
    },
}

/// A received message after bounded selected envelope classification.
#[derive(Debug)]
pub enum Delivery<T> {
    /// One decoded OTP gen-call request.
    Call {
        /// Decoded request body.
        msg: T,
        /// Exact reply capability from the request envelope.
        from: ReplyTo,
    },
    /// One decoded OTP gen-cast request.
    Cast(T),
    /// One decoded ordinary message.
    Info(T),
    /// One process monitor-down notification.
    Down {
        /// Monitor reference that fired.
        mref: Ref,
        /// Original monitored object.
        object: DownObject,
        /// Exact monitor-down reason child owner.
        reason: OwnedTerm,
    },
    /// One trapped link exit.
    Exit {
        /// Process that exited.
        pid: Pid,
        /// Exact exit reason child owner.
        reason: OwnedTerm,
    },
    /// One subscribed OS signal.
    Signal(Sig),
    /// One node-up notification.
    NodeUp {
        /// Connected node.
        node: NodeName,
        /// Exact topology metadata.
        info: NodeInfo,
    },
    /// One node-down notification.
    NodeDown {
        /// Disconnected node.
        node: NodeName,
        /// Exact topology metadata.
        info: NodeInfo,
    },
    /// One pg membership join.
    PgJoin {
        /// Subscription reference returned by pg.
        subscription: Ref,
        /// Arbitrary group identity as a same-backing child owner.
        group: OwnedTerm,
        /// Joined members.
        pids: Vec<Pid>,
    },
    /// One pg membership leave.
    PgLeave {
        /// Subscription reference returned by pg.
        subscription: Ref,
        /// Arbitrary group identity as a same-backing child owner.
        group: OwnedTerm,
        /// Departed members.
        pids: Vec<Pid>,
    },
    /// An unrecognized envelope or typed protocol mismatch.
    Foreign(OwnedTerm),
    /// The selected payload could not be projected or retained by its decoder.
    ///
    /// `source` is the complete original envelope, so callers can inspect it
    /// or retry another decoder. A storage refusal is terminal for this
    /// delivery and does not cause the mailbox owner to retry indefinitely.
    DecodeRejected {
        /// Exact original envelope whose payload could not be decoded.
        source: OwnedTerm,
        /// Existing codec rejection that prevented delivery.
        rejection: OwnedDecodeRejection,
    },
}

/// One open OTP gen-server envelope with every arbitrary payload retained as
/// an exact canonical owner.
///
/// Runtime adapters use this before selecting a callback protocol. It keeps
/// envelope parsing independent from a particular typed message set while
/// preserving the reply tag and payload as same-backing child owners.
#[derive(Debug)]
#[doc(hidden)]
pub enum OpenGenServerDelivery {
    /// One decoded OTP gen-call request.
    Call {
        /// Exact request payload owner.
        msg: OwnedTerm,
        /// Exact reply capability from the request envelope.
        from: ReplyTo,
    },
    /// One decoded OTP gen-cast payload.
    Cast(OwnedTerm),
    /// One decoded OTP system request.
    System {
        /// Exact system request payload owner.
        request: OwnedTerm,
        /// Exact reply capability from the system envelope.
        from: ReplyTo,
        /// Exact full envelope retained for malformed-system info fallback.
        source: OwnedTerm,
    },
    /// One receive-timeout fire emitted by the substrate timer.
    Timeout {
        /// Timer reference carried by the fire.
        reference: Ref,
        /// Exact `timeout` atom child retained from the fire envelope.
        message: OwnedTerm,
    },
    /// Envelope projection or role storage was refused before a callback
    /// protocol could be selected.
    DecodeRejected {
        /// Exact original mailbox source.
        source: OwnedTerm,
        /// Canonical codec rejection that prevented envelope selection.
        rejection: OwnedDecodeRejection,
    },
    /// One ordinary or malformed protocol message.
    Info(OwnedTerm),
}

#[derive(Debug)]
enum OpenGenServerDraftKind {
    Call {
        reply: ReplyDraft,
        payload_role: usize,
    },
    Cast {
        payload_role: usize,
    },
    System {
        reply: ReplyDraft,
        payload_role: usize,
        source_role: usize,
    },
    Timeout {
        reference: Ref,
        message_role: usize,
    },
    Info {
        source_role: usize,
    },
}

#[derive(Debug)]
#[doc(hidden)]
pub struct OpenGenServerDeliveryDraft {
    roles: Vec<OwnedTermRolePath>,
    kind: OpenGenServerDraftKind,
}

impl OpenGenServerDeliveryDraft {
    fn info() -> Self {
        Self {
            roles: vec![OwnedTermRolePath::root()],
            kind: OpenGenServerDraftKind::Info { source_role: 0 },
        }
    }

    fn finish(self, roles: Vec<OwnedTerm>) -> Option<OpenGenServerDelivery> {
        if !self.roles.is_empty() && roles.len() != self.roles.len() {
            return None;
        }
        let mut roles = roles.into_iter().map(Some).collect::<Vec<_>>();
        let take = |roles: &mut [Option<OwnedTerm>], role: usize| {
            roles.get_mut(role).and_then(Option::take)
        };
        match self.kind {
            OpenGenServerDraftKind::Call {
                reply,
                payload_role,
            } => Some(OpenGenServerDelivery::Call {
                msg: take(&mut roles, payload_role)?,
                from: ReplyTo::from_selected_parts(
                    reply.from_pid,
                    reply.reply_ref,
                    take(&mut roles, reply.tag_role)?,
                    reply.alias,
                ),
            }),
            OpenGenServerDraftKind::Cast { payload_role } => {
                Some(OpenGenServerDelivery::Cast(take(&mut roles, payload_role)?))
            }
            OpenGenServerDraftKind::System {
                reply,
                payload_role,
                source_role,
            } => Some(OpenGenServerDelivery::System {
                request: take(&mut roles, payload_role)?,
                from: ReplyTo::from_selected_parts(
                    reply.from_pid,
                    reply.reply_ref,
                    take(&mut roles, reply.tag_role)?,
                    reply.alias,
                ),
                source: take(&mut roles, source_role)?,
            }),
            OpenGenServerDraftKind::Timeout {
                reference,
                message_role,
            } => Some(OpenGenServerDelivery::Timeout {
                reference,
                message: take(&mut roles, message_role)?,
            }),
            OpenGenServerDraftKind::Info { source_role } => {
                Some(OpenGenServerDelivery::Info(take(&mut roles, source_role)?))
            }
        }
    }
}

fn finish_open_role_selection(
    result: Result<Vec<OwnedTerm>, OwnedTermRoleSelectionFailure>,
    draft: OpenGenServerDeliveryDraft,
    work_charged: usize,
) -> OpenGenServerDeliveryProgress {
    match result {
        Ok(roles) => OpenGenServerDeliveryProgress::Ready {
            delivery: draft
                .finish(roles)
                .expect("role selection matches open gen-server draft"),
            retired_source: None,
            work_charged,
        },
        Err(failure)
            if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
        {
            let OwnedTermRoleSelectionFailure { source, paths, .. } = failure;
            drop(paths);
            drop(draft);
            OpenGenServerDeliveryProgress::Ready {
                delivery: OpenGenServerDelivery::DecodeRejected {
                    source,
                    rejection: OwnedDecodeRejection::Storage,
                },
                retired_source: None,
                work_charged,
            }
        }
        Err(failure) => OpenGenServerDeliveryProgress::RoleSelectionFailed {
            failure,
            draft,
            work_charged,
        },
    }
}

/// Bounded open gen-server classifier retaining one exact mailbox source.
#[must_use = "open gen-server classification must resume or recover its source"]
#[doc(hidden)]
pub struct OpenGenServerDeliverySession {
    source: OwnedTerm,
    probe: EnvelopeProbe,
}

/// Progress from one open gen-server envelope classification.
#[must_use = "pending classification and exact source ownership must be settled"]
#[doc(hidden)]
pub enum OpenGenServerDeliveryProgress {
    /// More semantic source work remains.
    Pending {
        /// Exact retained classification session.
        session: OpenGenServerDeliverySession,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// A non-storage child-root selection invariant failed after the source walk.
    RoleSelectionFailed {
        /// Original source and paths.
        failure: OwnedTermRoleSelectionFailure,
        /// Source-free delivery draft.
        draft: OpenGenServerDeliveryDraft,
        /// Work charged by the completed source walk.
        work_charged: usize,
    },
    /// Classification completed.
    Ready {
        /// Decoded open delivery.
        delivery: OpenGenServerDelivery,
        /// Unselected source to retire when the delivery needed no child role.
        retired_source: Option<OwnedTerm>,
        /// Work charged in the terminal slice.
        work_charged: usize,
    },
    /// Source projection failed before a delivery draft existed.
    Failed {
        /// Exact original source.
        source: OwnedTerm,
        /// Work charged before failure.
        work_charged: usize,
    },
}

#[derive(Clone)]
enum EnvelopeHeader {
    Tuple(usize),
    Cons,
    Atom(Atom),
    Pid(Pid),
    Ref(Ref),
    MagicRef(Ref),
    Nil,
    Small(i64),
    Map(usize),
    Other,
}

struct EnvelopeProbe {
    headers: Vec<(OwnedTermRolePath, EnvelopeHeader)>,
}

enum EnvelopeProbeNext {
    Header(OwnedTermRolePath),
    ReferenceHeader(OwnedTermRolePath),
    Storage,
}

fn reserve_role_paths(count: usize) -> Result<Vec<OwnedTermRolePath>, EnvelopeProbeNext> {
    let mut roles = Vec::new();
    roles
        .try_reserve_exact(count)
        .map_err(|_| EnvelopeProbeNext::Storage)?;
    Ok(roles)
}

impl EnvelopeProbeNext {
    /// The header path to read and whether the envelope retains its reference.
    fn header_request(self) -> Option<(OwnedTermRolePath, bool)> {
        match self {
            Self::Header(path) => Some((path, false)),
            Self::ReferenceHeader(path) => Some((path, true)),
            Self::Storage => None,
        }
    }
}

impl EnvelopeProbe {
    fn get(&self, path: OwnedTermRolePath) -> Result<EnvelopeHeader, EnvelopeProbeNext> {
        self.headers
            .iter()
            .find(|(known, _)| *known == path)
            .map(|(_, header)| match header {
                EnvelopeHeader::MagicRef(reference) => EnvelopeHeader::Ref(reference.clone()),
                header => header.clone(),
            })
            .ok_or(EnvelopeProbeNext::Header(path))
    }

    /// Remember one probed header. A reference header the envelope will retain
    /// (`publish_reference`) publishes its recovery edges now; any other
    /// MagicRef stays marked so a mismatch publishes nothing.
    fn record(
        &mut self,
        path: OwnedTermRolePath,
        mut header: EnvelopeHeader,
        deferred_magic: Vec<dreamvm_term::DeferredMagicReferenceSave>,
        publish_reference: bool,
    ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
        if publish_reference {
            for publication in deferred_magic {
                publication.publish()?;
            }
            self.headers.retain(|(known, _)| *known != path);
        } else if !deferred_magic.is_empty()
            && let EnvelopeHeader::Ref(reference) = header
        {
            header = EnvelopeHeader::MagicRef(reference);
        }
        self.headers.push((path, header));
        Ok(())
    }

    fn get_reference(&self, path: OwnedTermRolePath) -> Result<EnvelopeHeader, EnvelopeProbeNext> {
        if self
            .headers
            .iter()
            .any(|(known, header)| *known == path && matches!(header, EnvelopeHeader::MagicRef(_)))
        {
            return Err(EnvelopeProbeNext::ReferenceHeader(path));
        }
        self.get(path)
    }

    // `ReferenceHeader` is still only a request; the resume loop publishes
    // its deferred edge when it records that reread. Reserve transient role
    // capacity only before that special request, never for an ordinary miss.
    fn get_retained_reference(
        &self,
        path: OwnedTermRolePath,
        role_count: usize,
    ) -> Result<EnvelopeHeader, EnvelopeProbeNext> {
        match self.get_reference(path) {
            Err(EnvelopeProbeNext::ReferenceHeader(path)) => {
                let _guard = reserve_role_paths(role_count)?;
                Err(EnvelopeProbeNext::ReferenceHeader(path))
            }
            result => result,
        }
    }

    fn call_header(
        &self,
        root: &OwnedTermRolePath,
        role_count: usize,
    ) -> Result<Option<OpenGenServerCallHeader>, EnvelopeProbeNext> {
        let storage = |_| EnvelopeProbeNext::Storage;
        let from_path = root.tuple_field(1).map_err(storage)?;
        if !matches!(self.get(from_path.clone())?, EnvelopeHeader::Tuple(2)) {
            return Ok(None);
        }
        let from_pid = match self.get(from_path.tuple_field(0).map_err(storage)?)? {
            EnvelopeHeader::Pid(pid) => pid,
            _ => return Ok(None),
        };
        let tag_path = from_path.tuple_field(1).map_err(storage)?;
        let (reply_ref, alias) = match self.get_retained_reference(tag_path.clone(), role_count)? {
            EnvelopeHeader::Ref(reference) => (reference, false),
            EnvelopeHeader::Cons => {
                let head_path = tag_path.cons_head().map_err(storage)?;
                let reference_path = match self.get(head_path.clone())? {
                    EnvelopeHeader::Atom(atom) if atom.as_str() == "alias" => {
                        tag_path.cons_tail().map_err(storage)?
                    }
                    EnvelopeHeader::Cons => {
                        match self.get(head_path.cons_head().map_err(storage)?)? {
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "alias" => {}
                            _ => return Ok(None),
                        }
                        head_path.cons_tail().map_err(storage)?
                    }
                    _ => return Ok(None),
                };
                match self.get_retained_reference(reference_path, role_count)? {
                    EnvelopeHeader::Ref(reference) => (reference, true),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(OpenGenServerCallHeader {
            reply: ReplyDraft {
                from_pid,
                reply_ref,
                tag_role: 0,
                alias,
            },
            tag_path,
        }))
    }

    fn draft(&self) -> Result<OpenGenServerDeliveryDraft, EnvelopeProbeNext> {
        let storage = |_| EnvelopeProbeNext::Storage;
        let root = OwnedTermRolePath::root();
        let arity = match self.get(root.clone())? {
            EnvelopeHeader::Tuple(arity) => arity,
            _ => return Ok(OpenGenServerDeliveryDraft::info()),
        };
        if arity != 2 && arity != 3 {
            return Ok(OpenGenServerDeliveryDraft::info());
        }
        let tag = match self.get(root.tuple_field(0).map_err(storage)?)? {
            EnvelopeHeader::Atom(atom) => atom,
            _ => return Ok(OpenGenServerDeliveryDraft::info()),
        };
        let mut roles = Vec::new();
        let kind = match (arity, tag.as_str()) {
            (3, "$gen_call" | "system") => {
                let system = tag.as_str() == "system";
                let role_count = if system { 3 } else { 2 };
                let Some(call) = self.call_header(&root, role_count)? else {
                    return Ok(OpenGenServerDeliveryDraft::info());
                };
                roles
                    .try_reserve_exact(role_count)
                    .map_err(|_| EnvelopeProbeNext::Storage)?;
                roles.push(call.tag_path);
                roles.push(root.tuple_field(2).map_err(storage)?);
                if system {
                    roles.push(root);
                    OpenGenServerDraftKind::System {
                        reply: call.reply,
                        payload_role: 1,
                        source_role: 2,
                    }
                } else {
                    OpenGenServerDraftKind::Call {
                        reply: call.reply,
                        payload_role: 1,
                    }
                }
            }
            (2, "$gen_cast") => {
                roles
                    .try_reserve_exact(1)
                    .map_err(|_| EnvelopeProbeNext::Storage)?;
                roles.push(root.tuple_field(1).map_err(storage)?);
                OpenGenServerDraftKind::Cast { payload_role: 0 }
            }
            (3, "timeout") => {
                match self.get(root.tuple_field(2).map_err(storage)?)? {
                    EnvelopeHeader::Atom(atom) if atom.as_str() == "$gen_timeout" => {}
                    _ => return Ok(OpenGenServerDeliveryDraft::info()),
                }
                let reference =
                    match self.get_retained_reference(root.tuple_field(1).map_err(storage)?, 1)? {
                        EnvelopeHeader::Ref(reference) => reference,
                        _ => return Ok(OpenGenServerDeliveryDraft::info()),
                    };
                roles
                    .try_reserve_exact(1)
                    .map_err(|_| EnvelopeProbeNext::Storage)?;
                roles.push(root.tuple_field(0).map_err(storage)?);
                OpenGenServerDraftKind::Timeout {
                    reference,
                    message_role: 0,
                }
            }
            _ => return Ok(OpenGenServerDeliveryDraft::info()),
        };
        Ok(OpenGenServerDeliveryDraft { roles, kind })
    }
}

struct EnvelopeHeaderVisitor(Option<EnvelopeHeader>);
impl dreamvm_term::OwnedTermBoundedVisitor for EnvelopeHeaderVisitor {
    type Error = ();
    fn visit(&mut self, event: dreamvm_term::OwnedTermBoundedVisitEvent) -> Result<(), ()> {
        use dreamvm_term::OwnedTermBoundedVisitEvent as Event;
        self.0 = Some(match event {
            Event::BeginTuple { arity } => EnvelopeHeader::Tuple(arity),
            Event::BeginCons => EnvelopeHeader::Cons,
            Event::Atom(atom) => EnvelopeHeader::Atom(atom),
            Event::Pid(pid) => EnvelopeHeader::Pid(pid),
            Event::Reference(reference) => EnvelopeHeader::Ref(reference),
            Event::Nil => EnvelopeHeader::Nil,
            Event::Small(value) => EnvelopeHeader::Small(value),
            Event::BeginMap { pair_count } => EnvelopeHeader::Map(pair_count),
            _ => EnvelopeHeader::Other,
        });
        // Only the selected root announcement belongs to envelope parsing.
        // Payloads and arbitrary reply-tag suffixes remain canonical owners.
        Err(())
    }
}

impl OpenGenServerDeliverySession {
    /// Read at most one bounded root announcement per work unit.
    ///
    /// # Panics
    ///
    /// Panics if an internally constructed envelope draft disagrees with its
    /// selected role count or schema.
    pub fn resume(mut self, work_budget: usize) -> OpenGenServerDeliveryProgress {
        let mut charged = 0;
        while charged < work_budget {
            match self.probe.draft() {
                Ok(mut draft) => {
                    let paths = std::mem::take(&mut draft.roles).into_boxed_slice();
                    if paths.is_empty() {
                        return OpenGenServerDeliveryProgress::Ready {
                            delivery: draft.finish(Vec::new()).expect("zero-role envelope"),
                            retired_source: Some(self.source),
                            work_charged: charged,
                        };
                    }
                    return finish_open_role_selection(
                        self.source
                            .select_same_backing_roles(paths)
                            .map(|selection| selection.into_roles()),
                        draft,
                        charged,
                    );
                }
                Err(request) => {
                    let Some((path, publish_reference)) = request.header_request() else {
                        return OpenGenServerDeliveryProgress::Ready {
                            delivery: OpenGenServerDelivery::DecodeRejected {
                                source: self.source,
                                rejection: OwnedDecodeRejection::Storage,
                            },
                            retired_source: None,
                            work_charged: charged,
                        };
                    };
                    if self.probe.headers.try_reserve(1).is_err() {
                        return OpenGenServerDeliveryProgress::Ready {
                            delivery: OpenGenServerDelivery::DecodeRejected {
                                source: self.source,
                                rejection: OwnedDecodeRejection::Storage,
                            },
                            retired_source: None,
                            work_charged: charged,
                        };
                    }
                    let (header, deferred_magic) = match read_header(&self.source, path.clone()) {
                        HeaderRead::Header(header, deferred_magic) => (header, deferred_magic),
                        HeaderRead::Storage => {
                            return OpenGenServerDeliveryProgress::Ready {
                                delivery: OpenGenServerDelivery::DecodeRejected {
                                    source: self.source,
                                    rejection: OwnedDecodeRejection::Storage,
                                },
                                retired_source: None,
                                work_charged: charged,
                            };
                        }
                        HeaderRead::Failed => {
                            return OpenGenServerDeliveryProgress::Failed {
                                source: self.source,
                                work_charged: charged,
                            };
                        }
                    };
                    if self
                        .probe
                        .record(path, header, deferred_magic, publish_reference)
                        .is_err()
                    {
                        return OpenGenServerDeliveryProgress::Ready {
                            delivery: OpenGenServerDelivery::DecodeRejected {
                                source: self.source,
                                rejection: OwnedDecodeRejection::MagicReference,
                            },
                            retired_source: None,
                            work_charged: charged + 1,
                        };
                    }
                    charged += 1;
                }
            }
        }
        OpenGenServerDeliveryProgress::Pending {
            session: self,
            work_charged: charged,
        }
    }
}

/// Begin classifying one exact canonical gen-server mailbox owner.
#[doc(hidden)]
pub fn classify_open_gen_server(msg: OwnedTerm) -> OpenGenServerDeliverySession {
    OpenGenServerDeliverySession {
        source: msg,
        probe: EnvelopeProbe {
            headers: Vec::new(),
        },
    }
}

impl<T> Delivery<T> {
    /// Borrow the canonical owner retained by the foreign arm.
    #[must_use]
    pub fn as_foreign_term(&self) -> Option<&OwnedTerm> {
        match self {
            Self::Foreign(term) => Some(term),
            _ => None,
        }
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub struct ReplyDraft {
    from_pid: Pid,
    reply_ref: Ref,
    tag_role: usize,
    alias: bool,
}

struct OpenGenServerCallHeader {
    reply: ReplyDraft,
    tag_path: OwnedTermRolePath,
}

#[derive(Debug)]
enum NodeReasonDraft {
    Disconnect,
    NetTickTimeout,
    SendNetTickFailed,
    ConnectionClosed,
    Foreign(usize),
    ForeignOwned(OwnedTerm),
}

#[derive(Debug, Default)]
struct NodeInfoDraft {
    connection_id: Option<u64>,
    node_type: Option<NodeType>,
    reason: Option<NodeReasonDraft>,
}

impl NodeInfoDraft {
    fn finish(self, roles: &mut [Option<OwnedTerm>]) -> Option<NodeInfo> {
        let reason = match self.reason {
            None => None,
            Some(NodeReasonDraft::Disconnect) => Some(NodeDownReason::Disconnect),
            Some(NodeReasonDraft::NetTickTimeout) => Some(NodeDownReason::NetTickTimeout),
            Some(NodeReasonDraft::SendNetTickFailed) => Some(NodeDownReason::SendNetTickFailed),
            Some(NodeReasonDraft::ConnectionClosed) => Some(NodeDownReason::ConnectionClosed),
            Some(NodeReasonDraft::Foreign(role)) => {
                Some(NodeDownReason::Foreign(roles.get_mut(role)?.take()?))
            }
            Some(NodeReasonDraft::ForeignOwned(owner)) => Some(NodeDownReason::Foreign(owner)),
        };
        Some(NodeInfo {
            connection_id: self.connection_id,
            node_type: self.node_type,
            reason,
        })
    }
}

#[derive(Debug)]
enum DraftKind<T> {
    Call {
        msg: T,
        reply: ReplyDraft,
    },
    Cast(T),
    Info(T),
    Down {
        mref: Ref,
        object: DownObject,
        reason_role: usize,
    },
    Exit {
        pid: Pid,
        reason_role: usize,
    },
    Signal(Sig),
    NodeUp {
        node: NodeName,
        info: NodeInfoDraft,
    },
    NodeDown {
        node: NodeName,
        info: NodeInfoDraft,
    },
    PgJoin {
        subscription: Ref,
        group_role: usize,
        pids: Vec<Pid>,
    },
    PgLeave {
        subscription: Ref,
        group_role: usize,
        pids: Vec<Pid>,
    },
    Foreign {
        source_role: usize,
    },
}

/// Source-free selected delivery draft returned by the typed decoder.
#[doc(hidden)]
pub struct SelectedDeliveryDraft<T> {
    roles: Vec<OwnedTermRolePath>,
    kind: DraftKind<T>,
}

impl<T> SelectedDeliveryDraft<T> {
    fn foreign() -> Self {
        Self {
            roles: vec![OwnedTermRolePath::root()],
            kind: DraftKind::Foreign { source_role: 0 },
        }
    }

    fn kernel(roles: Vec<OwnedTermRolePath>, kind: DraftKind<T>) -> Self {
        Self { roles, kind }
    }

    fn finish(self, roles: Vec<OwnedTerm>) -> Option<Delivery<T>> {
        if !self.roles.is_empty() && roles.len() != self.roles.len() {
            return None;
        }
        let mut roles = roles.into_iter().map(Some).collect::<Vec<_>>();
        let take = |roles: &mut [Option<OwnedTerm>], role: usize| {
            roles.get_mut(role).and_then(Option::take)
        };
        match self.kind {
            DraftKind::Call { msg, reply } => Some(Delivery::Call {
                msg,
                from: ReplyTo::from_selected_parts(
                    reply.from_pid,
                    reply.reply_ref,
                    take(&mut roles, reply.tag_role)?,
                    reply.alias,
                ),
            }),
            DraftKind::Cast(value) => Some(Delivery::Cast(value)),
            DraftKind::Info(value) => Some(Delivery::Info(value)),
            DraftKind::Down {
                mref,
                object,
                reason_role,
            } => Some(Delivery::Down {
                mref,
                object,
                reason: take(&mut roles, reason_role)?,
            }),
            DraftKind::Exit { pid, reason_role } => Some(Delivery::Exit {
                pid,
                reason: take(&mut roles, reason_role)?,
            }),
            DraftKind::Signal(signal) => Some(Delivery::Signal(signal)),
            DraftKind::NodeUp { node, info } => Some(Delivery::NodeUp {
                node,
                info: info.finish(&mut roles)?,
            }),
            DraftKind::NodeDown { node, info } => Some(Delivery::NodeDown {
                node,
                info: info.finish(&mut roles)?,
            }),
            DraftKind::PgJoin {
                subscription,
                group_role,
                pids,
            } => Some(Delivery::PgJoin {
                subscription,
                group: take(&mut roles, group_role)?,
                pids,
            }),
            DraftKind::PgLeave {
                subscription,
                group_role,
                pids,
            } => Some(Delivery::PgLeave {
                subscription,
                group: take(&mut roles, group_role)?,
                pids,
            }),
            DraftKind::Foreign { source_role } => {
                Some(Delivery::Foreign(take(&mut roles, source_role)?))
            }
        }
    }
}

#[doc(hidden)]
enum DecodeFinish {
    Call(ReplyDraft),
    Cast,
    Info,
}

enum SelectedEnvelopePlan<T> {
    Ready(SelectedDeliveryDraft<T>),
    Metadata(SelectedMetadata),
    Typed {
        payload: OwnedTermRolePath,
        finish: DecodeFinish,
        roles: Vec<OwnedTermRolePath>,
    },
}

impl EnvelopeProbe {
    fn selected_plan<T>(
        &self,
        mask: KernelMask,
    ) -> Result<SelectedEnvelopePlan<T>, EnvelopeProbeNext> {
        let storage = |_| EnvelopeProbeNext::Storage;
        let root = OwnedTermRolePath::root();
        let info = || SelectedEnvelopePlan::Typed {
            payload: root.clone(),
            finish: DecodeFinish::Info,
            roles: Vec::new(),
        };
        let arity = match self.get(root.clone())? {
            EnvelopeHeader::Tuple(arity) => arity,
            _ => return Ok(info()),
        };
        if arity == 0 {
            return Ok(info());
        }
        let tag = match self.get(root.tuple_field(0).map_err(storage)?)? {
            EnvelopeHeader::Atom(atom) => Some(atom),
            _ => None,
        };
        let mut roles = Vec::new();
        if arity == 5 && tag.as_ref().is_some_and(|tag| tag.as_str() == "DOWN") {
            if !matches!(self.get(root.tuple_field(2).map_err(storage)?)?, EnvelopeHeader::Atom(atom) if atom.as_str() == "process")
            {
                return Ok(info());
            }
            let mref =
                match self.get_retained_reference(root.tuple_field(1).map_err(storage)?, 1)? {
                    EnvelopeHeader::Ref(reference) => reference,
                    _ => return Ok(SelectedEnvelopePlan::Ready(SelectedDeliveryDraft::foreign())),
                };
            let object_path = root.tuple_field(3).map_err(storage)?;
            let object = match self.get(object_path.clone())? {
                EnvelopeHeader::Pid(pid) => DownObject::Pid(pid),
                EnvelopeHeader::Tuple(2) => {
                    let name = match self.get(object_path.tuple_field(0).map_err(storage)?)? {
                        EnvelopeHeader::Atom(atom) => atom,
                        _ => {
                            return Ok(SelectedEnvelopePlan::Ready(
                                SelectedDeliveryDraft::foreign(),
                            ));
                        }
                    };
                    let node = match self.get(object_path.tuple_field(1).map_err(storage)?)? {
                        EnvelopeHeader::Atom(atom) => match NodeName::parse(atom.as_str()) {
                            Ok(node) => node,
                            Err(_) => {
                                return Ok(SelectedEnvelopePlan::Ready(
                                    SelectedDeliveryDraft::foreign(),
                                ));
                            }
                        },
                        _ => {
                            return Ok(SelectedEnvelopePlan::Ready(
                                SelectedDeliveryDraft::foreign(),
                            ));
                        }
                    };
                    DownObject::NameOnNode { name, node }
                }
                _ => return Ok(SelectedEnvelopePlan::Ready(SelectedDeliveryDraft::foreign())),
            };
            roles
                .try_reserve_exact(1)
                .map_err(|_| EnvelopeProbeNext::Storage)?;
            roles.push(root.tuple_field(4).map_err(storage)?);
            return Ok(SelectedEnvelopePlan::Ready(SelectedDeliveryDraft {
                roles,
                kind: DraftKind::Down {
                    mref,
                    object,
                    reason_role: 0,
                },
            }));
        }
        if arity == 3 && tag.as_ref().is_some_and(|tag| tag.as_str() == "EXIT") {
            let pid = match self.get(root.tuple_field(1).map_err(storage)?)? {
                EnvelopeHeader::Pid(pid) => pid,
                _ => return Ok(SelectedEnvelopePlan::Ready(SelectedDeliveryDraft::foreign())),
            };
            roles
                .try_reserve_exact(1)
                .map_err(|_| EnvelopeProbeNext::Storage)?;
            roles.push(root.tuple_field(2).map_err(storage)?);
            return Ok(SelectedEnvelopePlan::Ready(SelectedDeliveryDraft {
                roles,
                kind: DraftKind::Exit {
                    pid,
                    reason_role: 0,
                },
            }));
        }
        // The existing call probe preserves all accepted alias-tag forms and
        // never visits an arbitrary payload or tag suffix.
        if (arity == 3 && tag.as_ref().is_some_and(|tag| tag.as_str() == "$gen_call"))
            || (arity == 2 && tag.as_ref().is_some_and(|tag| tag.as_str() == "$gen_cast"))
        {
            if arity == 3 {
                let call = self.call_header(&root, 1)?;
                let payload = root.tuple_field(2).map_err(storage)?;
                let _ = self.get(payload.clone())?;
                let Some(call) = call else {
                    return Ok(SelectedEnvelopePlan::Ready(SelectedDeliveryDraft::foreign()));
                };
                let mut roles = Vec::new();
                roles
                    .try_reserve_exact(1)
                    .map_err(|_| EnvelopeProbeNext::Storage)?;
                roles.push(call.tag_path);
                return Ok(SelectedEnvelopePlan::Typed {
                    payload,
                    finish: DecodeFinish::Call(call.reply),
                    roles,
                });
            }
            let payload = root.tuple_field(1).map_err(storage)?;
            let _ = self.get(payload.clone())?;
            return Ok(SelectedEnvelopePlan::Typed {
                payload,
                finish: DecodeFinish::Cast,
                roles: Vec::new(),
            });
        }
        if arity == 2
            && tag.as_ref().is_some_and(|tag| tag.as_str() == "notify")
            && let EnvelopeHeader::Atom(atom) = self.get(root.tuple_field(1).map_err(storage)?)?
            && let Some(signal) = Sig::from_atom_name(atom.as_str())
        {
            return Ok(if mask.contains(KernelMask::SIGNALS) {
                SelectedEnvelopePlan::Ready(SelectedDeliveryDraft::kernel(
                    roles,
                    DraftKind::Signal(signal),
                ))
            } else {
                info()
            });
        }
        if (arity == 2 || arity == 3)
            && tag
                .as_ref()
                .is_some_and(|tag| matches!(tag.as_str(), "nodeup" | "nodedown"))
        {
            let node = match self.get(root.tuple_field(1).map_err(storage)?)? {
                EnvelopeHeader::Atom(atom) => match NodeName::parse(atom.as_str()) {
                    Ok(node) => node,
                    Err(_) => return Ok(info()),
                },
                _ => return Ok(info()),
            };
            if !mask.contains(KernelMask::NODES) {
                return Ok(info());
            }
            let down = tag.as_ref().unwrap().as_str() == "nodedown";
            if arity == 3 {
                return Ok(SelectedEnvelopePlan::Metadata(SelectedMetadata::new(
                    MetadataKind::Node {
                        node,
                        down,
                        info: NodeInfoDraft::default(),
                    },
                    MetadataTask::NodeStart(root.tuple_field(2).map_err(storage)?),
                    roles,
                )?));
            }
            let kind = if down {
                DraftKind::NodeDown {
                    node,
                    info: NodeInfoDraft::default(),
                }
            } else {
                DraftKind::NodeUp {
                    node,
                    info: NodeInfoDraft::default(),
                }
            };
            return Ok(SelectedEnvelopePlan::Ready(SelectedDeliveryDraft::kernel(
                roles, kind,
            )));
        }

        if arity == 4 {
            let subscription =
                match self.get_retained_reference(root.tuple_field(0).map_err(storage)?, 1)? {
                    EnvelopeHeader::Ref(reference) => reference,
                    _ => return Ok(info()),
                };
            let join = match self.get(root.tuple_field(1).map_err(storage)?)? {
                EnvelopeHeader::Atom(atom) if atom.as_str() == "join" => true,
                EnvelopeHeader::Atom(atom) if atom.as_str() == "leave" => false,
                _ => return Ok(info()),
            };
            if !mask.contains(KernelMask::PG) {
                return Ok(info());
            }
            roles
                .try_reserve_exact(1)
                .map_err(|_| EnvelopeProbeNext::Storage)?;
            roles.push(root.tuple_field(2).map_err(storage)?);
            return Ok(SelectedEnvelopePlan::Metadata(SelectedMetadata::new(
                MetadataKind::Pg {
                    subscription,
                    join,
                    pids: Vec::new(),
                },
                MetadataTask::PgList(root.tuple_field(3).map_err(storage)?),
                roles,
            )?));
        }
        Ok(info())
    }
}

enum MetadataKind {
    Node {
        node: NodeName,
        down: bool,
        info: NodeInfoDraft,
    },
    Pg {
        subscription: Ref,
        join: bool,
        pids: Vec<Pid>,
    },
}

#[derive(Clone)]
enum MetadataTask {
    NodeStart(OwnedTermRolePath),
    NodeListCursor(OwnedTerm),
    NodePairCursor(OwnedTerm),
    NodeKeyCursor(OwnedTerm),
    NodeValueCursor {
        key: Atom,
        pair: OwnedTerm,
    },
    NodeMap {
        root: OwnedTermRolePath,
        index: usize,
        count: usize,
    },
    NodeKey {
        key: OwnedTermRolePath,
        value: OwnedTermRolePath,
    },
    NodeValue {
        key: Atom,
        value: OwnedTermRolePath,
    },
    PgList(OwnedTermRolePath),
    PgHead(OwnedTermRolePath),
    PgListCursor(OwnedTerm),
    PgHeadCursor(OwnedTerm),
}

struct SelectedMetadata {
    kind: MetadataKind,
    tasks: Vec<MetadataTask>,
    roles: Vec<OwnedTermRolePath>,
}

impl SelectedMetadata {
    fn new(
        kind: MetadataKind,
        first: MetadataTask,
        roles: Vec<OwnedTermRolePath>,
    ) -> Result<Self, EnvelopeProbeNext> {
        let mut tasks = Vec::new();
        tasks
            .try_reserve_exact(1)
            .map_err(|_| EnvelopeProbeNext::Storage)?;
        tasks.push(first);
        Ok(Self { kind, tasks, roles })
    }

    fn finish<T>(self) -> SelectedDeliveryDraft<T> {
        let kind = match self.kind {
            MetadataKind::Node {
                node,
                down: true,
                info,
            } => DraftKind::NodeDown { node, info },
            MetadataKind::Node {
                node,
                down: false,
                info,
            } => DraftKind::NodeUp { node, info },
            MetadataKind::Pg {
                subscription,
                join: true,
                pids,
            } => DraftKind::PgJoin {
                subscription,
                group_role: 0,
                pids,
            },
            MetadataKind::Pg {
                subscription,
                join: false,
                pids,
            } => DraftKind::PgLeave {
                subscription,
                group_role: 0,
                pids,
            },
        };
        SelectedDeliveryDraft::kernel(self.roles, kind)
    }

    // Each call consumes one parser transition. Allocation refusal leaves the
    // current task intact so the owner can reject the exact source terminally.
    fn advance(&mut self, source: &OwnedTerm) -> Result<MetadataStep, MetadataRejection> {
        let Some(task) = self.tasks.last().cloned() else {
            return Ok(MetadataStep::Done);
        };
        if self.tasks.try_reserve(2).is_err() || self.roles.try_reserve(1).is_err() {
            return Ok(MetadataStep::Storage);
        }
        if let MetadataKind::Pg { pids, .. } = &mut self.kind
            && pids.try_reserve(1).is_err()
        {
            return Ok(MetadataStep::Storage);
        }
        let path = match &task {
            MetadataTask::NodeStart(path)
            | MetadataTask::PgList(path)
            | MetadataTask::PgHead(path) => Some(path.clone()),
            MetadataTask::NodeKey { key, .. } => Some(key.clone()),
            MetadataTask::NodeValue { value, .. } => Some(value.clone()),
            MetadataTask::NodeMap { .. } => None,
            MetadataTask::NodeListCursor(_)
            | MetadataTask::NodePairCursor(_)
            | MetadataTask::NodeKeyCursor(_)
            | MetadataTask::NodeValueCursor { .. } => None,
            MetadataTask::PgListCursor(_) | MetadataTask::PgHeadCursor(_) => None,
        };
        let header = if let Some(path) = path {
            match read_metadata_header(source, path).map_err(|()| MetadataRejection::Projection)? {
                Some(header) => Some(header),
                None => return Ok(MetadataStep::Storage),
            }
        } else {
            match &task {
                MetadataTask::NodeMap { .. } => None,
                MetadataTask::NodeListCursor(owner) | MetadataTask::NodePairCursor(owner) => {
                    Some(read_metadata_root_header(owner)?)
                }
                MetadataTask::NodeKeyCursor(pair) => {
                    Some(read_metadata_tuple_field_header(pair, 0)?)
                }
                MetadataTask::NodeValueCursor { pair, .. } => {
                    Some(read_metadata_tuple_field_header(pair, 1)?)
                }
                MetadataTask::PgListCursor(owner) | MetadataTask::PgHeadCursor(owner) => {
                    Some(read_metadata_root_header(owner)?)
                }
                _ => unreachable!("metadata task without a source path has an owned cursor"),
            }
        };
        let storage = |_| MetadataRejection::Storage;
        // Prepare every successor path before changing the pending task.
        let mut next = Vec::new();
        if next.try_reserve_exact(2).is_err() {
            return Ok(MetadataStep::Storage);
        }
        match task {
            MetadataTask::NodeStart(root) => match header.unwrap() {
                EnvelopeHeader::Map(count) => next.push(MetadataTask::NodeMap {
                    root,
                    index: 0,
                    count,
                }),
                EnvelopeHeader::Nil => {}
                EnvelopeHeader::Cons => {
                    let tail_path = root.cons_tail().map_err(storage)?;
                    let head_path = root.cons_head().map_err(storage)?;
                    let [tail, head] = select_metadata_roles(source, [tail_path, head_path])?;
                    next.push(MetadataTask::NodeListCursor(tail));
                    next.push(MetadataTask::NodePairCursor(head));
                }
                _ => return Ok(MetadataStep::Mismatch),
            },
            MetadataTask::NodeListCursor(root) => match header.unwrap() {
                EnvelopeHeader::Nil => {}
                EnvelopeHeader::Cons => {
                    let root_path = OwnedTermRolePath::root();
                    let head_path = root_path.cons_head().map_err(storage)?;
                    let tail_path = root_path.cons_tail().map_err(storage)?;
                    let [head, tail] = select_metadata_roles(&root, [head_path, tail_path])?;
                    next.push(MetadataTask::NodeListCursor(tail));
                    next.push(MetadataTask::NodePairCursor(head));
                }
                _ => return Ok(MetadataStep::Mismatch),
            },
            MetadataTask::NodePairCursor(pair) => {
                if !matches!(header.unwrap(), EnvelopeHeader::Tuple(2)) {
                    return Ok(MetadataStep::Mismatch);
                }
                next.push(MetadataTask::NodeKeyCursor(pair));
            }
            MetadataTask::NodeKeyCursor(pair) => {
                if let EnvelopeHeader::Atom(key) = header.unwrap()
                    && matches!(
                        key.as_str(),
                        "connection_id" | "node_type" | "nodedown_reason"
                    )
                {
                    next.push(MetadataTask::NodeValueCursor { key, pair });
                }
            }
            MetadataTask::NodeValueCursor { key, pair } => {
                let header = header.unwrap();
                let foreign_reason = if key.as_str() == "nodedown_reason"
                    && !matches!(
                        &header,
                        EnvelopeHeader::Atom(atom)
                            if matches!(
                                atom.as_str(),
                                "disconnect"
                                    | "net_tick_timeout"
                                    | "send_net_tick_failed"
                                    | "connection_closed"
                            )
                    ) {
                    let path = OwnedTermRolePath::root().tuple_field(1).map_err(storage)?;
                    let [value] = select_metadata_roles(&pair, [path])?;
                    Some(value)
                } else {
                    None
                };
                let MetadataKind::Node { info, .. } = &mut self.kind else {
                    unreachable!("node metadata task");
                };
                match key.as_str() {
                    "connection_id" => {
                        info.connection_id = match header {
                            EnvelopeHeader::Small(value) => u64::try_from(value).ok(),
                            _ => None,
                        }
                    }
                    "node_type" => {
                        info.node_type = match header {
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "visible" => {
                                Some(NodeType::Visible)
                            }
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "hidden" => {
                                Some(NodeType::Hidden)
                            }
                            _ => None,
                        }
                    }
                    "nodedown_reason" => {
                        info.reason = Some(match header {
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "disconnect" => {
                                NodeReasonDraft::Disconnect
                            }
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "net_tick_timeout" => {
                                NodeReasonDraft::NetTickTimeout
                            }
                            EnvelopeHeader::Atom(atom)
                                if atom.as_str() == "send_net_tick_failed" =>
                            {
                                NodeReasonDraft::SendNetTickFailed
                            }
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "connection_closed" => {
                                NodeReasonDraft::ConnectionClosed
                            }
                            _ => NodeReasonDraft::ForeignOwned(
                                foreign_reason.expect("foreign node reason owns its value"),
                            ),
                        })
                    }
                    _ => unreachable!("selected metadata key"),
                }
            }
            MetadataTask::NodeMap { root, index, count } => {
                if index < count {
                    let key = root.map_key(index).map_err(storage)?;
                    let value = root.map_value(index).map_err(storage)?;
                    next.push(MetadataTask::NodeMap {
                        root,
                        index: index + 1,
                        count,
                    });
                    next.push(MetadataTask::NodeKey { key, value });
                }
            }
            MetadataTask::NodeKey { value, .. } => {
                if let EnvelopeHeader::Atom(key) = header.unwrap()
                    && matches!(
                        key.as_str(),
                        "connection_id" | "node_type" | "nodedown_reason"
                    )
                {
                    next.push(MetadataTask::NodeValue { key, value });
                }
            }
            MetadataTask::NodeValue { key, value } => {
                let MetadataKind::Node { info, .. } = &mut self.kind else {
                    unreachable!("node metadata task");
                };
                match key.as_str() {
                    "connection_id" => {
                        info.connection_id = match header.unwrap() {
                            EnvelopeHeader::Small(value) => u64::try_from(value).ok(),
                            _ => None,
                        }
                    }
                    "node_type" => {
                        info.node_type = match header.unwrap() {
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "visible" => {
                                Some(NodeType::Visible)
                            }
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "hidden" => {
                                Some(NodeType::Hidden)
                            }
                            _ => None,
                        }
                    }
                    "nodedown_reason" => {
                        info.reason = Some(match header.unwrap() {
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "disconnect" => {
                                NodeReasonDraft::Disconnect
                            }
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "net_tick_timeout" => {
                                NodeReasonDraft::NetTickTimeout
                            }
                            EnvelopeHeader::Atom(atom)
                                if atom.as_str() == "send_net_tick_failed" =>
                            {
                                NodeReasonDraft::SendNetTickFailed
                            }
                            EnvelopeHeader::Atom(atom) if atom.as_str() == "connection_closed" => {
                                NodeReasonDraft::ConnectionClosed
                            }
                            _ => {
                                let role = self.roles.len();
                                self.roles.push(value);
                                NodeReasonDraft::Foreign(role)
                            }
                        })
                    }
                    _ => unreachable!("selected metadata key"),
                }
            }
            MetadataTask::PgList(root) => match header.unwrap() {
                EnvelopeHeader::Nil => {}
                EnvelopeHeader::Cons => {
                    let tail_path = root.cons_tail().map_err(storage)?;
                    let [tail] = select_metadata_roles(source, [tail_path])?;
                    next.push(MetadataTask::PgListCursor(tail));
                    next.push(MetadataTask::PgHead(root.cons_head().map_err(storage)?));
                }
                _ => return Ok(MetadataStep::Mismatch),
            },
            MetadataTask::PgHead(_) => {
                let EnvelopeHeader::Pid(pid) = header.unwrap() else {
                    return Ok(MetadataStep::Mismatch);
                };
                let MetadataKind::Pg { pids, .. } = &mut self.kind else {
                    unreachable!("pg metadata task");
                };
                pids.push(pid);
            }
            MetadataTask::PgListCursor(root) => match header.unwrap() {
                EnvelopeHeader::Nil => {}
                EnvelopeHeader::Cons => {
                    let root_path = OwnedTermRolePath::root();
                    let [head, tail] = select_metadata_roles(
                        &root,
                        [
                            root_path.cons_head().map_err(storage)?,
                            root_path.cons_tail().map_err(storage)?,
                        ],
                    )?;
                    next.push(MetadataTask::PgListCursor(tail));
                    next.push(MetadataTask::PgHeadCursor(head));
                }
                _ => return Ok(MetadataStep::Mismatch),
            },
            MetadataTask::PgHeadCursor(_) => {
                let EnvelopeHeader::Pid(pid) = header.unwrap() else {
                    return Ok(MetadataStep::Mismatch);
                };
                let MetadataKind::Pg { pids, .. } = &mut self.kind else {
                    unreachable!("pg metadata task");
                };
                pids.push(pid);
            }
        }
        self.tasks.pop();
        self.tasks.extend(next);
        Ok(MetadataStep::Advanced)
    }
}

enum MetadataRejection {
    Storage,
    Projection,
}

enum MetadataStep {
    Advanced,
    Done,
    Mismatch,
    Storage,
}

fn read_metadata_header(
    source: &OwnedTerm,
    path: OwnedTermRolePath,
) -> Result<Option<EnvelopeHeader>, ()> {
    match read_header(source, path) {
        // Metadata never retains the deferred recovery edges: it only classifies.
        HeaderRead::Header(header, _) => Ok(Some(header)),
        HeaderRead::Storage => Ok(None),
        HeaderRead::Failed => Err(()),
    }
}

fn read_metadata_root_header(source: &OwnedTerm) -> Result<EnvelopeHeader, MetadataRejection> {
    read_metadata_header(source, OwnedTermRolePath::root())
        .map_err(|()| MetadataRejection::Projection)?
        .ok_or(MetadataRejection::Storage)
}

fn read_metadata_tuple_field_header(
    source: &OwnedTerm,
    index: usize,
) -> Result<EnvelopeHeader, MetadataRejection> {
    let path = OwnedTermRolePath::root()
        .tuple_field(index)
        .map_err(|_| MetadataRejection::Storage)?;
    read_metadata_header(source, path)
        .map_err(|()| MetadataRejection::Projection)?
        .ok_or(MetadataRejection::Storage)
}

fn select_metadata_roles<const N: usize>(
    source: &OwnedTerm,
    roles: [OwnedTermRolePath; N],
) -> Result<[OwnedTerm; N], MetadataRejection> {
    let mut paths = Vec::new();
    if paths.try_reserve_exact(N).is_err() || paths.capacity() != N {
        return Err(MetadataRejection::Storage);
    }
    paths.extend(roles);
    let selection = source
        .clone()
        .select_same_backing_roles(paths.into_boxed_slice())
        .map_err(|failure| {
            if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage {
                MetadataRejection::Storage
            } else {
                MetadataRejection::Projection
            }
        })?;
    selection
        .into_roles()
        .try_into()
        .map_err(|_| MetadataRejection::Projection)
}

enum HeaderRead {
    Header(
        EnvelopeHeader,
        Vec<dreamvm_term::DeferredMagicReferenceSave>,
    ),
    /// Transient work storage could not be reserved; the caller retries later.
    Storage,
    Failed,
}

/// Read the root announcement at `path`, holding any MagicRef recovery edges
/// back so a probe of an untouched foreign owner publishes nothing.
fn read_header(source: &OwnedTerm, path: OwnedTermRolePath) -> HeaderRead {
    use dreamvm_term::OwnedTermVisitCursorRejection as Rejection;

    let mut paths = Vec::new();
    if paths.try_reserve_exact(1).is_err() {
        return HeaderRead::Storage;
    }
    paths.push(path);
    let selection = match source
        .clone()
        .select_same_backing_roles(paths.into_boxed_slice())
    {
        Ok(selection) => selection,
        Err(failure)
            if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
        {
            return HeaderRead::Storage;
        }
        Err(_) => return HeaderRead::Failed,
    };
    let mut cursor = dreamvm_term::OwnedTermVisitCursor::new_with_deferred_magic(
        selection.into_roles().pop().expect("one header role"),
    );
    let mut visitor = EnvelopeHeaderVisitor(None);
    loop {
        match cursor.resume(&mut visitor, 1) {
            Ok(dreamvm_term::OwnedTermVisitCursorProgress::NeedCapacity { required, .. }) => {
                if cursor.reserve_work_capacity(required).is_err() {
                    return HeaderRead::Storage;
                }
            }
            Err(failure) => {
                match failure.rejection {
                    Rejection::Storage => return HeaderRead::Storage,
                    Rejection::Resource | Rejection::PrivateTerm => {
                        visitor.0 = Some(EnvelopeHeader::Other)
                    }
                    Rejection::Visitor(()) => {}
                    _ => return HeaderRead::Failed,
                }
                break;
            }
            // A representation redirect (a HAMT map's persistent store) is
            // charged without emitting the root announcement; keep stepping.
            Ok(dreamvm_term::OwnedTermVisitCursorProgress::Pending { .. }) => {}
            Ok(dreamvm_term::OwnedTermVisitCursorProgress::Ready { .. }) => break,
        }
    }
    let Some(header) = visitor.0 else {
        return HeaderRead::Failed;
    };
    let (_, deferred_magic) = cursor.into_source_and_deferred_magic();
    HeaderRead::Header(header, deferred_magic)
}

#[allow(
    clippy::large_enum_variant,
    reason = "inline decoder state keeps suspension and exact-source recovery free of extra allocation"
)]
enum SelectedDeliveryPhase<T: Decode> {
    Metadata {
        source: OwnedTerm,
        state: SelectedMetadata,
    },
    Probe {
        source: OwnedTerm,
        probe: EnvelopeProbe,
    },
    Typed {
        source: OwnedTerm,
        decode: OwnedDecodeSession<T>,
        finish: DecodeFinish,
        roles: Vec<OwnedTermRolePath>,
    },
    Rejected {
        source: OwnedTerm,
        rejection: OwnedDecodeRejection,
    },
}

/// One bounded selected mailbox-classification workspace.
#[must_use = "selected mailbox classification must resume or recover its source"]
pub struct SelectedDeliverySession<T: Decode> {
    phase: SelectedDeliveryPhase<T>,
    mask: KernelMask,
    scope: Option<ReplyScope>,
}

/// Progress from selected mailbox classification.
#[must_use = "pending classification and exact source ownership must be settled"]
pub enum SelectedDeliveryProgress<T: Decode> {
    /// More source projection or typed decode work remains.
    Pending {
        /// Exact retained classification session.
        session: SelectedDeliverySession<T>,
        /// Work charged by this slice.
        work_charged: usize,
    },
    /// Source-free host capacity must grow before retry.
    NeedCapacity {
        /// Exact retained classification session.
        session: SelectedDeliverySession<T>,
        /// Required total source-cursor work capacity.
        required_cursor_work: usize,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// A non-storage child-root selection invariant failed after the source walk.
    RoleSelectionFailed {
        /// Original source, paths, and typed rejection.
        failure: OwnedTermRoleSelectionFailure,
        /// Draft detached from the original root owner, with any selected child owners retained.
        draft: SelectedDeliveryDraft<T>,
        /// Optional reply capability scope.
        scope: Option<ReplyScope>,
        /// Work charged by the completed source walk.
        work_charged: usize,
    },
    /// Classification completed.
    Ready {
        /// Decoded delivery.
        delivery: Delivery<T>,
        /// Original source left unselected by root-role selection. A selected
        /// child owner in the delivery may still share its backing.
        retired_source: Option<OwnedTerm>,
        /// Work charged in the terminal slice.
        work_charged: usize,
    },
    /// Source projection failed before a delivery draft existed.
    Failed {
        /// Exact original source.
        source: OwnedTerm,
        /// Work charged before failure.
        work_charged: usize,
    },
}

impl<T: Decode> SelectedDeliverySession<T> {
    /// Grow only the opaque owned-term cursor between bounded slices.
    ///
    /// If the requested capacity cannot be reserved, the session becomes a
    /// terminal source-preserving decode rejection. The next resume returns
    /// that outcome, including when its work budget is zero.
    pub fn reserve_cursor_capacity(self, required: usize) -> Self {
        let Self { phase, mask, scope } = self;
        let phase = match phase {
            SelectedDeliveryPhase::Typed {
                source,
                decode,
                finish,
                roles,
            } => match decode.reserve_cursor_capacity(required) {
                Ok(decode) => SelectedDeliveryPhase::Typed {
                    source,
                    decode,
                    finish,
                    roles,
                },
                Err(failure) => {
                    drop(failure.session);
                    SelectedDeliveryPhase::Rejected {
                        source,
                        rejection: OwnedDecodeRejection::Storage,
                    }
                }
            },
            phase => phase,
        };
        Self { phase, mask, scope }
    }

    fn finish_source(
        source: OwnedTerm,
        draft: SelectedDeliveryDraft<T>,
        scope: Option<ReplyScope>,
        work_charged: usize,
    ) -> SelectedDeliveryProgress<T> {
        let mut draft = draft;
        if draft.roles.is_empty() {
            return SelectedDeliveryProgress::Ready {
                delivery: bind_scope(
                    draft.finish(Vec::new()).expect("zero-role delivery"),
                    scope.as_ref(),
                ),
                retired_source: Some(source),
                work_charged,
            };
        }
        let paths = std::mem::take(&mut draft.roles).into_boxed_slice();
        Self::finish_role_selection(
            source
                .select_same_backing_roles(paths)
                .map(|selection| selection.into_roles()),
            draft,
            scope,
            work_charged,
        )
    }

    fn finish_role_selection(
        result: Result<Vec<OwnedTerm>, OwnedTermRoleSelectionFailure>,
        draft: SelectedDeliveryDraft<T>,
        scope: Option<ReplyScope>,
        work_charged: usize,
    ) -> SelectedDeliveryProgress<T> {
        match result {
            Ok(roles) => SelectedDeliveryProgress::Ready {
                delivery: bind_scope(
                    draft
                        .finish(roles)
                        .expect("role selection matches selected delivery draft"),
                    scope.as_ref(),
                ),
                retired_source: None,
                work_charged,
            },
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                let OwnedTermRoleSelectionFailure { source, paths, .. } = failure;
                drop(paths);
                drop((draft, scope));
                SelectedDeliveryProgress::Ready {
                    delivery: Delivery::DecodeRejected {
                        source,
                        rejection: OwnedDecodeRejection::Storage,
                    },
                    retired_source: None,
                    work_charged,
                }
            }
            Err(failure) => SelectedDeliveryProgress::RoleSelectionFailed {
                failure,
                draft,
                scope,
                work_charged,
            },
        }
    }

    fn storage_rejected(source: OwnedTerm, work_charged: usize) -> SelectedDeliveryProgress<T> {
        SelectedDeliveryProgress::Ready {
            delivery: Delivery::DecodeRejected {
                source,
                rejection: OwnedDecodeRejection::Storage,
            },
            retired_source: None,
            work_charged,
        }
    }

    /// Advance opaque envelope probes or the selected typed payload decoder.
    ///
    /// # Panics
    ///
    /// Panics if an internally constructed delivery draft disagrees with its
    /// selected role count or schema.
    pub fn resume(mut self, work_budget: usize) -> SelectedDeliveryProgress<T> {
        if work_budget == 0 {
            return match self.phase {
                SelectedDeliveryPhase::Rejected { source, rejection } => {
                    SelectedDeliveryProgress::Ready {
                        delivery: Delivery::DecodeRejected { source, rejection },
                        retired_source: None,
                        work_charged: 0,
                    }
                }
                SelectedDeliveryPhase::Probe { source, .. }
                | SelectedDeliveryPhase::Metadata { source, .. }
                | SelectedDeliveryPhase::Typed { source, .. } => SelectedDeliveryProgress::Failed {
                    source,
                    work_charged: 0,
                },
            };
        }
        let mut charged = 0;
        loop {
            match self.phase {
                SelectedDeliveryPhase::Rejected { source, rejection } => {
                    return SelectedDeliveryProgress::Ready {
                        delivery: Delivery::DecodeRejected { source, rejection },
                        retired_source: None,
                        work_charged: charged,
                    };
                }
                SelectedDeliveryPhase::Probe { source, mut probe } => {
                    if charged == work_budget {
                        self.phase = SelectedDeliveryPhase::Probe { source, probe };
                        return SelectedDeliveryProgress::Pending {
                            session: self,
                            work_charged: charged,
                        };
                    }
                    match probe.selected_plan(self.mask) {
                        Ok(SelectedEnvelopePlan::Ready(draft)) => {
                            return Self::finish_source(source, draft, self.scope, charged);
                        }
                        Ok(SelectedEnvelopePlan::Metadata(state)) => {
                            self.phase = SelectedDeliveryPhase::Metadata { source, state };
                        }
                        Ok(SelectedEnvelopePlan::Typed {
                            payload,
                            finish,
                            roles,
                        }) => {
                            let mut paths = Vec::new();
                            if paths.try_reserve_exact(1).is_err() {
                                return Self::storage_rejected(source, charged);
                            }
                            paths.push(payload.clone());
                            let selection = match source
                                .clone()
                                .select_same_backing_roles(paths.into_boxed_slice())
                            {
                                Ok(selection) => selection,
                                Err(failure)
                                    if failure.rejection
                                        == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
                                {
                                    drop((failure.source, failure.paths));
                                    return Self::storage_rejected(source, charged);
                                }
                                Err(failure) => {
                                    drop((failure.source, failure.paths));
                                    return SelectedDeliveryProgress::Failed {
                                        source,
                                        work_charged: charged,
                                    };
                                }
                            };
                            let payload_source = selection
                                .into_roles()
                                .pop()
                                .expect("one typed payload role");
                            self.phase = SelectedDeliveryPhase::Typed {
                                source,
                                decode: OwnedDecodeSession::new(payload_source),
                                finish,
                                roles,
                            };
                        }
                        Err(request) => {
                            let Some((path, publish_reference)) = request.header_request() else {
                                return Self::storage_rejected(source, charged);
                            };
                            if probe.headers.try_reserve(1).is_err() {
                                return Self::storage_rejected(source, charged);
                            }
                            let (header, deferred_magic) = match read_header(&source, path.clone())
                            {
                                HeaderRead::Header(header, deferred_magic) => {
                                    (header, deferred_magic)
                                }
                                HeaderRead::Storage => {
                                    return Self::storage_rejected(source, charged);
                                }
                                HeaderRead::Failed => {
                                    return SelectedDeliveryProgress::Failed {
                                        source,
                                        work_charged: charged,
                                    };
                                }
                            };
                            if probe
                                .record(path, header, deferred_magic, publish_reference)
                                .is_err()
                            {
                                return SelectedDeliveryProgress::Ready {
                                    delivery: Delivery::DecodeRejected {
                                        source,
                                        rejection: OwnedDecodeRejection::MagicReference,
                                    },
                                    retired_source: None,
                                    work_charged: charged + 1,
                                };
                            }
                            charged += 1;
                            self.phase = SelectedDeliveryPhase::Probe { source, probe };
                        }
                    }
                }
                SelectedDeliveryPhase::Metadata { source, mut state } => {
                    if charged == work_budget {
                        self.phase = SelectedDeliveryPhase::Metadata { source, state };
                        return SelectedDeliveryProgress::Pending {
                            session: self,
                            work_charged: charged,
                        };
                    }
                    match state.advance(&source) {
                        Ok(MetadataStep::Advanced) => {
                            charged += 1;
                            self.phase = SelectedDeliveryPhase::Metadata { source, state };
                        }
                        Ok(MetadataStep::Done) => {
                            return Self::finish_source(
                                source,
                                state.finish(),
                                self.scope,
                                charged,
                            );
                        }
                        Ok(MetadataStep::Mismatch) => {
                            charged += 1;
                            self.phase = SelectedDeliveryPhase::Typed {
                                decode: OwnedDecodeSession::new(source.clone()),
                                source,
                                finish: DecodeFinish::Info,
                                roles: Vec::new(),
                            };
                        }
                        Ok(MetadataStep::Storage) => {
                            return Self::storage_rejected(source, charged);
                        }
                        Err(MetadataRejection::Storage) => {
                            return Self::storage_rejected(source, charged);
                        }
                        Err(MetadataRejection::Projection) => {
                            return SelectedDeliveryProgress::Failed {
                                source,
                                work_charged: charged,
                            };
                        }
                    }
                }
                SelectedDeliveryPhase::Typed {
                    source,
                    decode,
                    finish,
                    roles,
                } => {
                    if charged == work_budget {
                        self.phase = SelectedDeliveryPhase::Typed {
                            source,
                            decode,
                            finish,
                            roles,
                        };
                        return SelectedDeliveryProgress::Pending {
                            session: self,
                            work_charged: charged,
                        };
                    }
                    match decode.resume(work_budget - charged) {
                        OwnedDecodeProgress::Pending {
                            session,
                            work_charged,
                        } => {
                            self.phase = SelectedDeliveryPhase::Typed {
                                source,
                                decode: session,
                                finish,
                                roles,
                            };
                            return SelectedDeliveryProgress::Pending {
                                session: self,
                                work_charged: charged + work_charged,
                            };
                        }
                        OwnedDecodeProgress::NeedCapacity {
                            session,
                            request,
                            work_charged,
                        } => {
                            let work_charged = charged + work_charged;
                            let OwnedDecodeCapacityRequest::CursorWork(required) = request else {
                                drop(session);
                                return SelectedDeliveryProgress::Ready {
                                    delivery: Delivery::DecodeRejected {
                                        source,
                                        rejection: OwnedDecodeRejection::Storage,
                                    },
                                    retired_source: None,
                                    work_charged,
                                };
                            };
                            self.phase = SelectedDeliveryPhase::Typed {
                                source,
                                decode: session,
                                finish,
                                roles,
                            };
                            return SelectedDeliveryProgress::NeedCapacity {
                                session: self,
                                required_cursor_work: required,
                                work_charged,
                            };
                        }
                        OwnedDecodeProgress::Ready {
                            source: payload,
                            value,
                            work_charged,
                        } => {
                            drop(payload);
                            let kind = match finish {
                                DecodeFinish::Call(reply) => DraftKind::Call { msg: value, reply },
                                DecodeFinish::Cast => DraftKind::Cast(value),
                                DecodeFinish::Info => DraftKind::Info(value),
                            };
                            return Self::finish_source(
                                source,
                                SelectedDeliveryDraft { roles, kind },
                                self.scope,
                                charged + work_charged,
                            );
                        }
                        OwnedDecodeProgress::Failed {
                            source: payload,
                            rejection,
                            work_charged,
                        } => {
                            drop(payload);
                            return match rejection {
                                OwnedDecodeRejection::Typed(_) => Self::finish_source(
                                    source,
                                    SelectedDeliveryDraft::foreign(),
                                    self.scope,
                                    charged + work_charged,
                                ),
                                rejection => SelectedDeliveryProgress::Ready {
                                    delivery: Delivery::DecodeRejected { source, rejection },
                                    retired_source: None,
                                    work_charged: charged + work_charged,
                                },
                            };
                        }
                    }
                }
            }
        }
    }
}

fn bind_scope<T>(delivery: Delivery<T>, scope: Option<&ReplyScope>) -> Delivery<T> {
    match (delivery, scope) {
        (Delivery::Call { msg, from }, Some(scope)) => Delivery::Call {
            msg,
            from: from.bind_scope(scope),
        },
        (delivery, _) => delivery,
    }
}

/// Begin classifying one exact canonical mailbox owner.
pub fn classify<T: Decode>(msg: OwnedTerm, mask: KernelMask) -> SelectedDeliverySession<T> {
    SelectedDeliverySession {
        phase: SelectedDeliveryPhase::Probe {
            source: msg,
            probe: EnvelopeProbe {
                headers: Vec::new(),
            },
        },
        mask,
        scope: None,
    }
}

/// Begin one VM-scoped selected mailbox classification.
#[doc(hidden)]
pub fn classify_scoped<T: Decode>(
    msg: OwnedTerm,
    mask: KernelMask,
    scope: &ReplyScope,
) -> SelectedDeliverySession<T> {
    SelectedDeliverySession {
        phase: SelectedDeliveryPhase::Probe {
            source: msg,
            probe: EnvelopeProbe {
                headers: Vec::new(),
            },
        },
        mask,
        scope: Some(scope.clone()),
    }
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_nif::{DecodeCursor, DecodeProgress, OwnedDecodeRejection};
    use dreamvm_term::{
        AtomIndex, NodeIdentityReservation, PreparedTermBuildPlan, SchedulerTermLease,
        TermBuildRootMap, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
    };
    use erly_symbols::NodeName;

    use super::*;

    struct OwnedFixture {
        _runtime: VmIdentityRuntimeOwner,
        _owner: TermDomainOwner,
        _lease: SchedulerTermLease,
    }

    fn materialize(
        domain: VmIdentityDomain,
        plan: PreparedTermBuildPlan,
    ) -> (OwnedTerm, OwnedFixture) {
        let runtime = VmIdentityRuntimeOwner::new(domain);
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
        let mut detach_retirement = None;
        let detached = heap.with_term_scope(|mut scope| {
            scope.detach_owned_term(&lease, output, &mut detach_retirement)
        });
        if let Some(cancellation) = detach_retirement.take() {
            cancellation
                .retire()
                .expect("selected-delivery fixture cancellation retires after heap scope");
        }
        let owned = detached.result.unwrap();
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

    fn drive<T: Decode>(mut session: SelectedDeliverySession<T>) -> Delivery<T> {
        loop {
            match session.resume(2) {
                SelectedDeliveryProgress::Pending {
                    session: pending, ..
                } => session = pending,
                SelectedDeliveryProgress::NeedCapacity {
                    session: pending,
                    required_cursor_work,
                    ..
                } => session = pending.reserve_cursor_capacity(required_cursor_work),
                SelectedDeliveryProgress::Ready {
                    delivery,
                    retired_source,
                    ..
                } => {
                    drop(retired_source);
                    return delivery;
                }
                SelectedDeliveryProgress::RoleSelectionFailed { failure, .. } => {
                    panic!("role selection rejected: {:?}", failure.rejection)
                }
                SelectedDeliveryProgress::Failed { .. } => panic!("delivery decode failed"),
            }
        }
    }

    fn assert_session_retains_source<T: Decode>(
        session: &SelectedDeliverySession<T>,
        source: &OwnedTerm,
    ) {
        let retained = match &session.phase {
            SelectedDeliveryPhase::Probe { source, .. }
            | SelectedDeliveryPhase::Metadata { source, .. }
            | SelectedDeliveryPhase::Typed { source, .. }
            | SelectedDeliveryPhase::Rejected { source, .. } => source,
        };
        assert!(retained.has_same_retained_root(source));
    }

    fn drive_one_unit<T: Decode>(
        source: OwnedTerm,
        mask: KernelMask,
        mut observe: impl FnMut(&SelectedDeliverySession<T>),
    ) -> Delivery<T> {
        let original = source.clone();
        let mut session = classify(source, mask);
        let mut slices = 0;
        loop {
            slices += 1;
            assert!(slices <= 64, "bounded source walk exceeded its test limit");
            match session.resume(1) {
                SelectedDeliveryProgress::Pending {
                    session: pending,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    assert_session_retains_source(&pending, &original);
                    observe(&pending);
                    session = pending;
                }
                SelectedDeliveryProgress::NeedCapacity {
                    session: pending,
                    required_cursor_work,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    assert_session_retains_source(&pending, &original);
                    observe(&pending);
                    session = pending.reserve_cursor_capacity(required_cursor_work);
                }
                SelectedDeliveryProgress::Ready {
                    delivery,
                    retired_source,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    drop(retired_source);
                    return delivery;
                }
                SelectedDeliveryProgress::RoleSelectionFailed { .. } => {
                    panic!("one-unit source selection unexpectedly refused")
                }
                SelectedDeliveryProgress::Failed { source, .. } => {
                    assert!(source.has_same_retained_root(&original));
                    panic!("one-unit source classification failed")
                }
            }
        }
    }

    fn drive_open(mut session: OpenGenServerDeliverySession) -> OpenGenServerDelivery {
        loop {
            match session.resume(2) {
                OpenGenServerDeliveryProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OpenGenServerDeliveryProgress::Ready {
                    delivery,
                    retired_source,
                    ..
                } => {
                    drop(retired_source);
                    return delivery;
                }
                OpenGenServerDeliveryProgress::RoleSelectionFailed { failure, .. } => {
                    panic!("open role selection rejected: {:?}", failure.rejection)
                }
                OpenGenServerDeliveryProgress::Failed { .. } => {
                    panic!("open gen-server classification failed")
                }
            }
        }
    }

    #[test]
    fn selected_storage_role_refusal_becomes_source_preserving_delivery() {
        let source = OwnedTerm::portable_atom(Atom::known("complete_source"));
        let failure = OwnedTermRoleSelectionFailure {
            source,
            paths: vec![OwnedTermRolePath::root()].into_boxed_slice(),
            rejection: dreamvm_term::OwnedTermRoleSelectionRejection::Storage,
        };

        let progress = SelectedDeliverySession::<Atom>::finish_role_selection(
            Err(failure),
            SelectedDeliveryDraft::foreign(),
            None,
            2,
        );
        let SelectedDeliveryProgress::Ready {
            delivery:
                Delivery::DecodeRejected {
                    source,
                    rejection: OwnedDecodeRejection::Storage,
                },
            retired_source: None,
            work_charged: 2,
        } = progress
        else {
            panic!("storage role refusal must be one terminal delivery")
        };
        assert_eq!(
            decode_owned::<Atom>(OwnedDecodeSession::new(source)).as_str(),
            "complete_source"
        );
    }

    #[test]
    fn open_storage_role_refusal_becomes_source_preserving_delivery() {
        let source = OwnedTerm::portable_atom(Atom::known("complete_source"));
        let failure = OwnedTermRoleSelectionFailure {
            source,
            paths: vec![OwnedTermRolePath::root()].into_boxed_slice(),
            rejection: dreamvm_term::OwnedTermRoleSelectionRejection::Storage,
        };

        let progress =
            finish_open_role_selection(Err(failure), OpenGenServerDeliveryDraft::info(), 2);
        let OpenGenServerDeliveryProgress::Ready {
            delivery:
                OpenGenServerDelivery::DecodeRejected {
                    source,
                    rejection: OwnedDecodeRejection::Storage,
                },
            retired_source: None,
            work_charged: 2,
        } = progress
        else {
            panic!("storage role refusal must be one terminal open delivery")
        };
        assert_eq!(
            decode_owned::<Atom>(OwnedDecodeSession::new(source)).as_str(),
            "complete_source"
        );
    }

    fn decode_owned<T: Decode>(mut session: OwnedDecodeSession<T>) -> T {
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
                        .unwrap_or_else(|failure| failure.session)
                }
                OwnedDecodeProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                OwnedDecodeProgress::Ready { value, .. } => return value,
                OwnedDecodeProgress::Failed { rejection, .. } => match rejection {
                    OwnedDecodeRejection::Typed(error) => panic!("typed decode: {error}"),
                    other => panic!("source decode: {other:?}"),
                },
            }
        }
    }

    struct OutputRefusal;

    impl Decode for OutputRefusal {
        type State = ();

        fn begin_decode() -> Self::State {}

        fn resume_decode(
            _state: &mut Self::State,
            _cursor: &mut DecodeCursor,
            work_budget: usize,
        ) -> DecodeProgress<Self> {
            if work_budget == 0 {
                return DecodeProgress::Pending { work_charged: 0 };
            }
            DecodeProgress::NeedCapacity {
                work_charged: 1,
                additional: 1,
            }
        }
    }

    struct PendingDecode;

    impl Decode for PendingDecode {
        type State = ();

        fn begin_decode() -> Self::State {}

        fn resume_decode(
            _state: &mut Self::State,
            _cursor: &mut DecodeCursor,
            _work_budget: usize,
        ) -> DecodeProgress<Self> {
            DecodeProgress::Pending { work_charged: 0 }
        }
    }

    fn info_source() -> (OwnedTerm, OwnedFixture) {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let marker = builder.atom(Atom::known("decode_source_marker"))?;
            let payload = builder.small(73)?;
            let message = builder.tuple(&[marker, payload])?;
            builder.select_result(message)
        })
        .expect("canonical selected info message");
        materialize(VmIdentityDomain::new(), plan)
    }

    #[test]
    fn typed_output_refusal_returns_one_delivery_with_the_complete_source() {
        let (source, _fixture) = info_source();
        let original = source.clone();
        let progress = classify::<OutputRefusal>(source, KernelMask::EMPTY).resume(4);
        let SelectedDeliveryProgress::Ready {
            delivery:
                Delivery::DecodeRejected {
                    source,
                    rejection: OwnedDecodeRejection::Storage,
                },
            retired_source: None,
            ..
        } = progress
        else {
            panic!("typed output refusal must settle as one source-preserving delivery")
        };
        assert!(source.has_same_retained_root(&original));
    }

    #[test]
    fn refused_cursor_growth_returns_one_delivery_even_with_zero_resume_budget() {
        let (source, _fixture) = info_source();
        let original = source.clone();
        let pending = match classify::<PendingDecode>(source, KernelMask::EMPTY).resume(4) {
            SelectedDeliveryProgress::Pending { session, .. } => session,
            _ => panic!("custom decoder must leave a selected session pending"),
        };
        let progress = pending.reserve_cursor_capacity(usize::MAX).resume(0);
        let SelectedDeliveryProgress::Ready {
            delivery:
                Delivery::DecodeRejected {
                    source,
                    rejection: OwnedDecodeRejection::Storage,
                },
            retired_source: None,
            ..
        } = progress
        else {
            panic!("cursor refusal must settle as one source-preserving delivery")
        };
        assert!(source.has_same_retained_root(&original));
    }

    #[test]
    fn signal_mask_is_decided_after_one_bounded_source_walk() {
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let notify = builder.atom(Atom::known("notify"))?;
            let signal = builder.atom(Atom::known("sigterm"))?;
            let tuple = builder.tuple(&[notify, signal])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let (source, _fixture) = materialize(VmIdentityDomain::new(), plan);
        let enabled = drive::<(Atom, Atom)>(classify(source.clone(), KernelMask::SIGNALS));
        assert!(
            matches!(enabled, Delivery::Signal(Sig::Term)),
            "{enabled:?}"
        );
        let disabled = drive::<(Atom, Atom)>(classify(source, KernelMask::EMPTY));
        assert!(matches!(
            disabled,
            Delivery::Info((tag, signal))
                if tag.as_str() == "notify" && signal.as_str() == "sigterm"
        ));
    }

    #[test]
    fn open_gen_server_classifier_retains_call_and_timeout_sources() {
        let domain = VmIdentityDomain::new();
        let incarnation = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::select(
            NodeName::parse("gen-server@delivery.test").unwrap(),
            0,
        );
        domain
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        drop(incarnation);
        let caller = domain.mint_pid(61, 0).unwrap();
        let reply_ref = domain.mint_ref_words(&[67, 71, 73]).unwrap();
        let call_plan = PreparedTermBuildPlan::build(0, {
            let caller = caller.clone();
            let reply_ref = reply_ref.clone();
            move |builder, roots| {
                assert!(roots.is_empty());
                let gen_call = builder.atom(Atom::known("$gen_call"))?;
                let caller = builder.pid(caller)?;
                let reply_ref = builder.reference(reply_ref)?;
                let from = builder.tuple(&[caller, reply_ref])?;
                let request_tag = builder.atom(Atom::known("request"))?;
                let request_value = builder.small(79)?;
                let request = builder.tuple(&[request_tag, request_value])?;
                let call = builder.tuple(&[gen_call, from, request])?;
                builder.select_result(call)
            }
        })
        .unwrap();
        let (call, call_fixture) = materialize(domain.clone(), call_plan);
        for path in [
            OwnedTermRolePath::root().tuple_field(2).unwrap(),
            OwnedTermRolePath::root()
                .tuple_field(1)
                .unwrap()
                .tuple_field(1)
                .unwrap(),
        ] {
            let _ = call
                .clone()
                .select_same_backing_roles(vec![path].into_boxed_slice())
                .unwrap();
        }
        let OpenGenServerDelivery::Call { msg, from } = drive_open(classify_open_gen_server(call))
        else {
            panic!("expected an open gen-call")
        };
        assert_eq!(from.caller(), &caller);
        let (from_pid, from_ref, reply_tag, alias) =
            from.into_unscoped_wire_parts().expect("unscoped reply");
        assert_eq!(from_pid, caller);
        assert_eq!(from_ref, reply_ref);
        assert!(!alias);
        assert_eq!(
            decode_owned::<Ref>(OwnedDecodeSession::new(reply_tag)),
            from_ref
        );
        let (tag, value) = decode_owned::<(Atom, i64)>(OwnedDecodeSession::new(msg));
        assert_eq!((tag.as_str(), value), ("request", 79));
        drop(call_fixture);

        let timeout_domain = VmIdentityDomain::new();
        let timer_ref = timeout_domain.mint_ref_words(&[83, 89, 97]).unwrap();
        let timeout_plan = PreparedTermBuildPlan::build(0, {
            let timer_ref = timer_ref.clone();
            move |builder, roots| {
                assert!(roots.is_empty());
                let timeout = builder.atom(Atom::known("timeout"))?;
                let timer_ref = builder.reference(timer_ref)?;
                let payload = builder.atom(Atom::known("$gen_timeout"))?;
                let fire = builder.tuple(&[timeout, timer_ref, payload])?;
                builder.select_result(fire)
            }
        })
        .unwrap();
        let (timeout, _timeout_fixture) = materialize(timeout_domain, timeout_plan);
        let OpenGenServerDelivery::Timeout { reference, message } =
            drive_open(classify_open_gen_server(timeout))
        else {
            panic!("expected an open receive timeout")
        };
        assert_eq!(reference, timer_ref);
        assert_eq!(
            decode_owned::<Atom>(OwnedDecodeSession::new(message)).as_str(),
            "timeout"
        );
    }

    /// Probing an envelope header must not publish a MagicRef recovery edge for a
    /// message that stays an untouched foreign owner.
    #[test]
    fn open_gen_server_probe_publishes_no_recovery_for_foreign_magic_ref() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static SAVES: AtomicUsize = AtomicUsize::new(0);
        fn count_save(
            _payload: &Arc<dyn std::any::Any + Send + Sync>,
            _reference: &Ref,
        ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
            SAVES.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        let domain = VmIdentityDomain::new();
        let identity = domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(9_002))
            .unwrap();
        let payload = dreamvm_term::MagicPayload::with_save_hook(Arc::new(0_u8), count_save);
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let magic = builder.magic_reference(identity.clone(), payload.clone())?;
            let payload = builder.small(1)?;
            let message = builder.tuple(&[magic, payload])?;
            builder.select_result(message)
        })
        .unwrap();
        let (message, _fixture) = materialize(domain, plan);
        assert_eq!(SAVES.load(Ordering::SeqCst), 0);
        let OpenGenServerDelivery::Info(_) = drive_open(classify_open_gen_server(message)) else {
            panic!("a magic-ref-tagged tuple is an ordinary info message")
        };
        assert_eq!(SAVES.load(Ordering::SeqCst), 0);
    }

    /// The reply reference an open gen-call retains is the one probe that does
    /// publish its recovery edge.
    #[test]
    fn open_gen_server_call_publishes_recovery_for_its_magic_reply_ref() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static SAVES: AtomicUsize = AtomicUsize::new(0);
        fn count_save(
            _payload: &Arc<dyn std::any::Any + Send + Sync>,
            _reference: &Ref,
        ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
            SAVES.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        let domain = VmIdentityDomain::new();
        let caller = domain.mint_pid(61, 0).unwrap();
        let identity = domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(9_003))
            .unwrap();
        let payload = dreamvm_term::MagicPayload::with_save_hook(Arc::new(0_u8), count_save);
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let gen_call = builder.atom(Atom::known("$gen_call"))?;
            let caller = builder.pid(caller.clone())?;
            let magic = builder.magic_reference(identity.clone(), payload.clone())?;
            let from = builder.tuple(&[caller, magic])?;
            let request = builder.small(1)?;
            let call = builder.tuple(&[gen_call, from, request])?;
            builder.select_result(call)
        })
        .unwrap();
        let (call, _fixture) = materialize(domain, plan);
        assert_eq!(SAVES.load(Ordering::SeqCst), 0);
        let OpenGenServerDelivery::Call { .. } = drive_open(classify_open_gen_server(call)) else {
            panic!("expected an open gen-call")
        };
        assert_eq!(SAVES.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn magic_reference_publication_refusal_preserves_open_and_selected_sources() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        static SAVES: AtomicUsize = AtomicUsize::new(0);
        fn refuse_save(
            _payload: &Arc<dyn std::any::Any + Send + Sync>,
            _reference: &Ref,
        ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
            SAVES.fetch_add(1, Ordering::SeqCst);
            Err(dreamvm_term::MagicReferenceSaveError::IdentityCollision)
        }

        let domain = VmIdentityDomain::new();
        let caller = domain.mint_pid(62, 0).unwrap();
        let identity = domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(9_004))
            .unwrap();
        let payload = dreamvm_term::MagicPayload::with_save_hook(Arc::new(0_u8), refuse_save);
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let gen_call = builder.atom(Atom::known("$gen_call"))?;
            let caller = builder.pid(caller.clone())?;
            let magic = builder.magic_reference(identity.clone(), payload.clone())?;
            let from = builder.tuple(&[caller, magic])?;
            let request = builder.small(1)?;
            let call = builder.tuple(&[gen_call, from, request])?;
            builder.select_result(call)
        })
        .unwrap();
        let (source, _fixture) = materialize(domain, plan);
        assert_eq!(SAVES.load(Ordering::SeqCst), 0);
        let original = source.clone();

        let OpenGenServerDelivery::DecodeRejected {
            source: rejected,
            rejection: OwnedDecodeRejection::MagicReference,
        } = drive_open(classify_open_gen_server(source.clone()))
        else {
            panic!("open envelope must preserve magic-reference refusal")
        };
        assert!(rejected.has_same_retained_root(&original));
        drop(rejected);
        assert_eq!(SAVES.load(Ordering::SeqCst), 1);

        let Delivery::DecodeRejected {
            source: rejected,
            rejection: OwnedDecodeRejection::MagicReference,
        } = drive::<i64>(classify(source, KernelMask::EMPTY))
        else {
            panic!("selected envelope must preserve magic-reference refusal")
        };
        assert!(rejected.has_same_retained_root(&original));
        drop((rejected, original));
        assert_eq!(SAVES.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn down_reason_is_one_exact_same_backing_child_owner() {
        let domain = VmIdentityDomain::new();
        let pid = domain.mint_pid(17, 0).unwrap();
        let mref = domain.mint_ref_words(&[3, 5, 7, 11, 13]).unwrap();
        let plan = PreparedTermBuildPlan::build(0, {
            let pid = pid.clone();
            let mref = mref.clone();
            move |builder, roots| {
                assert!(roots.is_empty());
                let down = builder.atom(Atom::known("DOWN"))?;
                let process = builder.atom(Atom::known("process"))?;
                let mref = builder.reference(mref)?;
                let pid = builder.pid(pid)?;
                let reason_tag = builder.atom(Atom::known("shutdown"))?;
                let code = builder.small(73)?;
                let reason = builder.tuple(&[reason_tag, code])?;
                let tuple = builder.tuple(&[down, mref, process, pid, reason])?;
                builder.select_result(tuple)
            }
        })
        .unwrap();
        let (source, _fixture) = materialize(domain, plan);
        let Delivery::Down { reason, .. } = drive::<i64>(classify(source, KernelMask::EMPTY))
        else {
            panic!("expected DOWN")
        };
        let (tag, code) = decode_owned::<(Atom, i64)>(OwnedDecodeSession::new(reason));
        assert_eq!(tag.as_str(), "shutdown");
        assert_eq!(code, 73);

        let resource = dreamvm_nif::Resource::new_unregistered(79_u64);
        let expected = resource.as_resource_ref();
        let plan = PreparedTermBuildPlan::build(0, {
            let resource = expected.clone();
            move |builder, _| {
                let resource = builder.resource(resource)?;
                builder.select_result(resource)
            }
        })
        .unwrap();
        let (source, _resource_fixture) = materialize(VmIdentityDomain::new(), plan);
        let Delivery::Foreign(foreign) = drive::<()>(classify(source.clone(), KernelMask::EMPTY))
        else {
            panic!("an unmatched native resource must retain its exact foreign owner")
        };
        assert!(
            foreign
                .as_resource_ref()
                .unwrap()
                .unwrap()
                .ptr_eq(&expected)
        );
        let Delivery::Info(decoded) =
            drive::<dreamvm_nif::Resource<u64>>(classify(source, KernelMask::EMPTY))
        else {
            panic!("a typed root resource must use its exact owned decoder")
        };
        assert!(decoded.as_resource_ref().ptr_eq(&expected));
        drop(foreign);
        drop(decoded);

        let reason_domain = VmIdentityDomain::new();
        let pid = reason_domain.mint_pid(19, 0).unwrap();
        let mref = reason_domain.mint_ref_words(&[17, 19, 23]).unwrap();
        let reason_plan = PreparedTermBuildPlan::build(0, {
            let resource = expected.clone();
            move |builder, _| {
                let down = builder.atom(Atom::known("DOWN"))?;
                let process = builder.atom(Atom::known("process"))?;
                let mref = builder.reference(mref)?;
                let pid = builder.pid(pid)?;
                let reason = builder.resource(resource)?;
                let tuple = builder.tuple(&[down, mref, process, pid, reason])?;
                builder.select_result(tuple)
            }
        })
        .unwrap();
        let (source, _reason_fixture) = materialize(reason_domain, reason_plan);
        let Delivery::Down { reason, .. } = drive::<()>(classify(source, KernelMask::EMPTY)) else {
            panic!("an opaque native reason must remain a DOWN delivery")
        };
        assert!(reason.as_resource_ref().unwrap().unwrap().ptr_eq(&expected));
    }

    #[test]
    fn pg_mask_selects_group_without_rebuilding_the_message() {
        let domain = VmIdentityDomain::new();
        let subscription = domain.mint_ref_words(&[19, 23, 29, 31, 37]).unwrap();
        let member = domain.mint_pid(41, 0).unwrap();
        let plan = PreparedTermBuildPlan::build(0, {
            let subscription = subscription.clone();
            let member = member.clone();
            move |builder, roots| {
                assert!(roots.is_empty());
                let subscription = builder.reference(subscription)?;
                let join = builder.atom(Atom::known("join"))?;
                let group_tag = builder.atom(Atom::known("group"))?;
                let group_id = builder.small(47)?;
                let group = builder.tuple(&[group_tag, group_id])?;
                let member = builder.pid(member)?;
                let mut members = builder.nil()?;
                for _ in 0..64 {
                    members = builder.cons(member, members)?;
                }
                let tuple = builder.tuple(&[subscription, join, group, members])?;
                builder.select_result(tuple)
            }
        })
        .unwrap();
        let (source, _fixture) = materialize(domain, plan);
        let decoded = decode_owned::<(Ref, Atom, (Atom, i64), Vec<Pid>)>(OwnedDecodeSession::new(
            source.clone(),
        ));
        assert_eq!(decoded.1.as_str(), "join");
        assert_eq!((decoded.2.0.as_str(), decoded.2.1), ("group", 47));
        assert_eq!(decoded.3, vec![member.clone(); 64]);
        let Delivery::Info((_, _, _, pids)) = drive::<(Ref, Atom, (Atom, i64), Vec<Pid>)>(
            classify(source.clone(), KernelMask::EMPTY),
        ) else {
            panic!("a disabled pg mask must preserve typed root decoding");
        };
        assert_eq!(pids, vec![member.clone(); 64]);
        let mut session = classify::<i64>(source, KernelMask::PG);
        let mut parsed_members = 0;
        let delivered = loop {
            match session.resume(1) {
                SelectedDeliveryProgress::Pending {
                    session: next,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    if let SelectedDeliveryPhase::Metadata {
                        state:
                            SelectedMetadata {
                                kind: MetadataKind::Pg { pids, .. },
                                ..
                            },
                        ..
                    } = &next.phase
                    {
                        assert!(
                            pids.len() <= parsed_members + 1,
                            "one slice may parse at most one member"
                        );
                        parsed_members = pids.len();
                    }
                    session = next;
                }
                SelectedDeliveryProgress::Ready {
                    delivery,
                    retired_source,
                    work_charged,
                } => {
                    assert!(work_charged <= 1);
                    assert_eq!(parsed_members, 64);
                    drop(retired_source);
                    break delivery;
                }
                _ => panic!("bounded pg metadata classification must preserve its source"),
            }
        };
        let Delivery::PgJoin { group, pids, .. } = delivered else {
            panic!("expected pg join, got {delivered:?}")
        };
        assert_eq!(pids, vec![member; 64]);
        let (tag, id) = decode_owned::<(Atom, i64)>(OwnedDecodeSession::new(group));
        assert_eq!(tag.as_str(), "group");
        assert_eq!(id, 47);
    }

    #[test]
    fn pg_improper_member_tail_after_valid_prefix_falls_back_to_exact_source() {
        let domain = VmIdentityDomain::new();
        let subscription = domain.mint_ref_words(&[41, 43, 47]).unwrap();
        let member = domain.mint_pid(53, 0).unwrap();
        let plan = PreparedTermBuildPlan::build(0, {
            let subscription = subscription.clone();
            let member = member.clone();
            move |builder, roots| {
                assert!(roots.is_empty());
                let subscription = builder.reference(subscription)?;
                let join = builder.atom(Atom::known("join"))?;
                let group_tag = builder.atom(Atom::known("group"))?;
                let group_id = builder.small(59)?;
                let group = builder.tuple(&[group_tag, group_id])?;
                let member = builder.pid(member)?;
                let invalid_tail = builder.atom(Atom::known("not_a_list_tail"))?;
                let members = builder.cons(member, invalid_tail)?;
                let event = builder.tuple(&[subscription, join, group, members])?;
                builder.select_result(event)
            }
        })
        .unwrap();
        let (source, _fixture) = materialize(domain, plan);
        let original = source.clone();
        let mut saw_valid_member_prefix = false;
        let delivery = drive_one_unit::<()>(source, KernelMask::PG, |session| {
            if let SelectedDeliveryPhase::Metadata {
                state:
                    SelectedMetadata {
                        kind: MetadataKind::Pg { pids, .. },
                        ..
                    },
                ..
            } = &session.phase
                && !pids.is_empty()
            {
                assert_eq!(pids.as_slice(), std::slice::from_ref(&member));
                saw_valid_member_prefix = true;
            }
        });
        assert!(saw_valid_member_prefix);
        let Delivery::Foreign(foreign) = delivery else {
            panic!("an improper member tail must fall back to the original message")
        };
        assert!(foreign.has_same_retained_root(&original));
    }

    #[test]
    fn node_list_preserves_pair_order_and_retains_unknown_reason_child() {
        let domain = VmIdentityDomain::new();
        let ignored_resource = dreamvm_nif::Resource::new_unregistered(67_u64);
        let reason_resource = dreamvm_nif::Resource::new_unregistered(71_u64);
        let expected_ignored = ignored_resource.as_resource_ref();
        let expected_reason = reason_resource.as_resource_ref();
        let plan = PreparedTermBuildPlan::build(0, {
            let ignored_resource = expected_ignored.clone();
            let reason_resource = expected_reason.clone();
            move |builder, roots| {
                assert!(roots.is_empty());
                let connection_id = builder.atom(Atom::known("connection_id"))?;
                let first_id = builder.small(73)?;
                let first_pair = builder.tuple(&[connection_id, first_id])?;

                let ignored_key = builder.atom(Atom::known("extension"))?;
                let ignored_value = builder.resource(ignored_resource)?;
                let ignored_pair = builder.tuple(&[ignored_key, ignored_value])?;

                let connection_id = builder.atom(Atom::known("connection_id"))?;
                let final_id = builder.small(79)?;
                let final_pair = builder.tuple(&[connection_id, final_id])?;

                let node_type = builder.atom(Atom::known("node_type"))?;
                let visible = builder.atom(Atom::known("visible"))?;
                let node_type_pair = builder.tuple(&[node_type, visible])?;

                let reason_key = builder.atom(Atom::known("nodedown_reason"))?;
                let reason_value = builder.resource(reason_resource)?;
                let reason_pair = builder.tuple(&[reason_key, reason_value])?;

                let nil = builder.nil()?;
                let pairs = [
                    reason_pair,
                    node_type_pair,
                    final_pair,
                    ignored_pair,
                    first_pair,
                ];
                let info = pairs
                    .into_iter()
                    .try_fold(nil, |tail, pair| builder.cons(pair, tail))?;
                let nodedown = builder.atom(Atom::known("nodedown"))?;
                let node = builder.atom(Atom::known("node@messaging.test"))?;
                let event = builder.tuple(&[nodedown, node, info])?;
                builder.select_result(event)
            }
        })
        .unwrap();
        let (source, fixture) = materialize(domain, plan);
        let mut reason_path = OwnedTermRolePath::root().tuple_field(2).unwrap();
        for _ in 0..4 {
            reason_path = reason_path.cons_tail().unwrap();
        }
        reason_path = reason_path.cons_head().unwrap().tuple_field(1).unwrap();
        let expected_reason_owner = source
            .clone()
            .select_same_backing_roles(vec![reason_path].into_boxed_slice())
            .unwrap()
            .into_roles()
            .pop()
            .unwrap();

        let mut observed_connection_ids = Vec::new();
        let Delivery::NodeDown {
            node: actual_node,
            info,
        } = drive_one_unit::<()>(source.clone(), KernelMask::NODES, |session| {
            if let SelectedDeliveryPhase::Metadata {
                source: active_source,
                state:
                    SelectedMetadata {
                        kind: MetadataKind::Node { info, .. },
                        ..
                    },
                ..
            } = &session.phase
                && let Some(connection_id) = info.connection_id
            {
                assert!(active_source.has_same_retained_root(&source));
                if observed_connection_ids.last() != Some(&connection_id) {
                    observed_connection_ids.push(connection_id);
                }
            }
        })
        else {
            panic!("expected a classified node-down event")
        };
        assert_eq!(observed_connection_ids, [73, 79]);
        assert_eq!(actual_node, NodeName::parse("node@messaging.test").unwrap());
        assert_eq!(info.connection_id, Some(79));
        assert_eq!(info.node_type, Some(NodeType::Visible));
        let Some(NodeDownReason::Foreign(reason)) = info.reason else {
            panic!("an unknown node-down reason remains an owned foreign value")
        };
        assert!(reason.has_same_retained_root(&expected_reason_owner));

        drop(expected_reason_owner);
        drop(source);
        drop(fixture);
        assert!(
            reason
                .as_resource_ref()
                .unwrap()
                .unwrap()
                .ptr_eq(&expected_reason)
        );
    }

    #[test]
    fn malformed_node_list_falls_back_after_a_bounded_valid_prefix() {
        let domain = VmIdentityDomain::new();
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let key = builder.atom(Atom::known("connection_id"))?;
            let connection_id = builder.small(83)?;
            let pair = builder.tuple(&[key, connection_id])?;
            let improper_tail = builder.small(89)?;
            let info = builder.cons(pair, improper_tail)?;
            let nodedown = builder.atom(Atom::known("nodedown"))?;
            let node = builder.atom(Atom::known("node@messaging.test"))?;
            let event = builder.tuple(&[nodedown, node, info])?;
            builder.select_result(event)
        })
        .unwrap();
        let (source, _fixture) = materialize(domain, plan);
        let original = source.clone();
        let mut saw_valid_metadata_prefix = false;
        let delivery = drive_one_unit::<()>(source, KernelMask::NODES, |session| {
            if let SelectedDeliveryPhase::Metadata {
                source,
                state:
                    SelectedMetadata {
                        kind: MetadataKind::Node { info, .. },
                        ..
                    },
            } = &session.phase
                && info.connection_id.is_some()
            {
                assert!(source.has_same_retained_root(&original));
                assert_eq!(info.connection_id, Some(83));
                saw_valid_metadata_prefix = true;
            }
        });
        assert!(saw_valid_metadata_prefix);
        let Delivery::Foreign(foreign) = delivery else {
            panic!("an improper node-info tail must fall back to the original message")
        };
        assert!(foreign.has_same_retained_root(&original));
    }
}
