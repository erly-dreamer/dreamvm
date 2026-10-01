//! Bounded selected mailbox classification over one canonical owned source.

use dreamvm_bif_traits::{KernelMask, Sig};
use dreamvm_nif::{
    ConvError, Decode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession,
    OwnedTerm, SelectedDecodeProgress, SelectedNodeId, SelectedNodeKind, SelectedTermDocument,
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
    /// Source-free host capacity must grow before retry.
    NeedCapacity {
        /// Exact retained classification session.
        session: OpenGenServerDeliverySession,
        /// Required capacity class.
        request: OwnedDecodeCapacityRequest,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// Exact child-root selection failed after the one source walk.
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

impl OpenGenServerDeliveryProgress {
    /// Retry exact same-backing role selection after host storage refusal.
    ///
    /// # Panics
    ///
    /// Panics if the retained envelope draft and its selected roles disagree,
    /// which violates the classifier's internal schema invariant.
    pub fn retry_role_selection(self) -> Self {
        let Self::RoleSelectionFailed {
            failure,
            draft,
            work_charged,
        } = self
        else {
            return self;
        };
        match failure.source.select_same_backing_roles(failure.paths) {
            Ok(selection) => Self::Ready {
                delivery: draft
                    .finish(selection.into_roles())
                    .expect("role selection matches open gen-server draft"),
                retired_source: None,
                work_charged,
            },
            Err(failure) => Self::RoleSelectionFailed {
                failure,
                draft,
                work_charged,
            },
        }
    }
}

#[derive(Clone)]
enum EnvelopeHeader {
    Tuple(usize),
    Cons,
    Atom(Atom),
    Pid(Pid),
    Ref(Ref),
    Other,
}

struct EnvelopeProbe {
    headers: Vec<(OwnedTermRolePath, EnvelopeHeader)>,
}

enum EnvelopeProbeNext {
    Header(OwnedTermRolePath),
    Storage,
}

impl EnvelopeProbe {
    fn get(&self, path: OwnedTermRolePath) -> Result<EnvelopeHeader, EnvelopeProbeNext> {
        self.headers
            .iter()
            .find(|(known, _)| *known == path)
            .map(|(_, header)| header.clone())
            .ok_or(EnvelopeProbeNext::Header(path))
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
        roles
            .try_reserve_exact(3)
            .map_err(|_| EnvelopeProbeNext::Storage)?;
        let kind = match (arity, tag.as_str()) {
            (3, "$gen_call" | "system") => {
                let from_path = root.tuple_field(1).map_err(storage)?;
                if !matches!(self.get(from_path.clone())?, EnvelopeHeader::Tuple(2)) {
                    return Ok(OpenGenServerDeliveryDraft::info());
                }
                let from_pid = match self.get(from_path.tuple_field(0).map_err(storage)?)? {
                    EnvelopeHeader::Pid(pid) => pid,
                    _ => return Ok(OpenGenServerDeliveryDraft::info()),
                };
                let tag_path = from_path.tuple_field(1).map_err(storage)?;
                let (reply_ref, alias) = match self.get(tag_path.clone())? {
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
                                    _ => return Ok(OpenGenServerDeliveryDraft::info()),
                                }
                                head_path.cons_tail().map_err(storage)?
                            }
                            _ => return Ok(OpenGenServerDeliveryDraft::info()),
                        };
                        match self.get(reference_path)? {
                            EnvelopeHeader::Ref(reference) => (reference, true),
                            _ => return Ok(OpenGenServerDeliveryDraft::info()),
                        }
                    }
                    _ => return Ok(OpenGenServerDeliveryDraft::info()),
                };
                let reply = ReplyDraft {
                    from_pid,
                    reply_ref,
                    tag_role: 0,
                    alias,
                };
                roles.push(tag_path);
                roles.push(root.tuple_field(2).map_err(storage)?);
                if tag.as_str() == "system" {
                    roles.push(root);
                    OpenGenServerDraftKind::System {
                        reply,
                        payload_role: 1,
                        source_role: 2,
                    }
                } else {
                    OpenGenServerDraftKind::Call {
                        reply,
                        payload_role: 1,
                    }
                }
            }
            (2, "$gen_cast") => {
                roles.push(root.tuple_field(1).map_err(storage)?);
                OpenGenServerDraftKind::Cast { payload_role: 0 }
            }
            (3, "timeout") => {
                match self.get(root.tuple_field(2).map_err(storage)?)? {
                    EnvelopeHeader::Atom(atom) if atom.as_str() == "$gen_timeout" => {}
                    _ => return Ok(OpenGenServerDeliveryDraft::info()),
                }
                let reference = match self.get(root.tuple_field(1).map_err(storage)?)? {
                    EnvelopeHeader::Ref(reference) => reference,
                    _ => return Ok(OpenGenServerDeliveryDraft::info()),
                };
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
            _ => EnvelopeHeader::Other,
        });
        // Only the selected root announcement belongs to envelope parsing.
        // Payloads and arbitrary reply-tag suffixes remain canonical owners.
        Err(())
    }
}

impl OpenGenServerDeliverySession {
    /// Envelope parsing retains only schema paths, so no document cursor grows.
    pub fn reserve_cursor_capacity(self, _required: usize) -> Self {
        self
    }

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
                    return match self.source.select_same_backing_roles(paths) {
                        Ok(selection) => OpenGenServerDeliveryProgress::Ready {
                            delivery: draft
                                .finish(selection.into_roles())
                                .expect("envelope schema roles"),
                            retired_source: None,
                            work_charged: charged,
                        },
                        Err(failure) => OpenGenServerDeliveryProgress::RoleSelectionFailed {
                            failure,
                            draft,
                            work_charged: charged,
                        },
                    };
                }
                Err(EnvelopeProbeNext::Storage) => break,
                Err(EnvelopeProbeNext::Header(path)) => {
                    if self.probe.headers.try_reserve(1).is_err() {
                        break;
                    }
                    let mut paths = Vec::new();
                    if paths.try_reserve_exact(1).is_err() {
                        break;
                    }
                    paths.push(path.clone());
                    let selection = match self
                        .source
                        .clone()
                        .select_same_backing_roles(paths.into_boxed_slice())
                    {
                        Ok(selection) => selection,
                        Err(failure)
                            if failure.rejection
                                == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
                        {
                            break;
                        }
                        Err(_) => {
                            return OpenGenServerDeliveryProgress::Failed {
                                source: self.source,
                                work_charged: charged,
                            };
                        }
                    };
                    let header_source = selection
                        .into_roles()
                        .pop()
                        .expect("one envelope header role");
                    let mut cursor = dreamvm_term::OwnedTermVisitCursor::new(header_source);
                    let mut visitor = EnvelopeHeaderVisitor(None);
                    loop {
                        match cursor.resume(&mut visitor, 1) {
                            Ok(dreamvm_term::OwnedTermVisitCursorProgress::NeedCapacity {
                                required,
                                ..
                            }) => {
                                if cursor.reserve_work_capacity(required).is_err() {
                                    return OpenGenServerDeliveryProgress::Pending {
                                        session: self,
                                        work_charged: charged,
                                    };
                                }
                            }
                            Err(failure) => {
                                if matches!(
                                    failure.rejection,
                                    dreamvm_term::OwnedTermVisitCursorRejection::Storage
                                ) {
                                    return OpenGenServerDeliveryProgress::Pending {
                                        session: self,
                                        work_charged: charged,
                                    };
                                }
                                if matches!(
                                    failure.rejection,
                                    dreamvm_term::OwnedTermVisitCursorRejection::Resource
                                ) {
                                    visitor.0 = Some(EnvelopeHeader::Other);
                                }
                                break;
                            }
                            _ => break,
                        }
                    }
                    let Some(header) = visitor.0 else {
                        return OpenGenServerDeliveryProgress::Failed {
                            source: self.source,
                            work_charged: charged,
                        };
                    };
                    self.probe.headers.push((path, header));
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

#[derive(Debug)]
enum NodeReasonDraft {
    Disconnect,
    NetTickTimeout,
    SendNetTickFailed,
    ConnectionClosed,
    Foreign(usize),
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
    required_mask: Option<KernelMask>,
    fallback: Option<T>,
}

impl<T> SelectedDeliveryDraft<T> {
    fn foreign() -> Self {
        Self {
            roles: vec![OwnedTermRolePath::root()],
            kind: DraftKind::Foreign { source_role: 0 },
            required_mask: None,
            fallback: None,
        }
    }

    fn kernel(
        required_mask: KernelMask,
        roles: Vec<OwnedTermRolePath>,
        kind: DraftKind<T>,
    ) -> Self {
        Self {
            roles,
            kind,
            required_mask: Some(required_mask),
            fallback: None,
        }
    }

    fn with_kernel_fallback(mut self, value: T) -> Self {
        self.fallback = Some(value);
        self
    }

    fn select_mask(self, mask: KernelMask) -> Self {
        let Self {
            roles,
            kind,
            required_mask,
            fallback,
        } = self;
        match required_mask {
            Some(required) if !mask.contains(required) => match fallback {
                Some(value) => Self {
                    roles: Vec::new(),
                    kind: DraftKind::Info(value),
                    required_mask: None,
                    fallback: None,
                },
                None => Self::foreign(),
            },
            _ => Self {
                roles,
                kind,
                required_mask: None,
                fallback: None,
            },
        }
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
pub enum DecodeFinish<T> {
    Call(ReplyDraft),
    Cast,
    Info,
    Kernel(SelectedDeliveryDraft<T>),
}

/// Bounded classifier/typed-decoder state.
#[doc(hidden)]
pub enum SelectedDeliveryDecodeState<T: Decode> {
    Ready(Option<SelectedDeliveryDraft<T>>),
    Typed {
        state: T::State,
        finish: DecodeFinish<T>,
        roles: Vec<OwnedTermRolePath>,
    },
    Terminal,
}

fn atom_name(document: &SelectedTermDocument, node: SelectedNodeId) -> Option<&str> {
    document.atom_name(node)
}

fn tuple_arity(document: &SelectedTermDocument, node: SelectedNodeId) -> Option<usize> {
    match document.kind(node)? {
        SelectedNodeKind::Tuple { arity } => Some(*arity),
        _ => None,
    }
}

fn pid(document: &SelectedTermDocument, node: SelectedNodeId) -> Option<Pid> {
    match document.kind(node)? {
        SelectedNodeKind::Pid(pid) => Some(pid.clone()),
        _ => None,
    }
}

fn reference(document: &SelectedTermDocument, node: SelectedNodeId) -> Option<Ref> {
    match document.kind(node)? {
        SelectedNodeKind::Reference(reference) => Some(reference.clone()),
        _ => None,
    }
}

fn reply_draft(
    document: &SelectedTermDocument,
    from: SelectedNodeId,
) -> Option<(ReplyDraft, OwnedTermRolePath)> {
    if tuple_arity(document, from)? != 2 {
        return None;
    }
    let from_pid = pid(document, document.child_at(from, 0)?)?;
    let tag = document.child_at(from, 1)?;
    if let Some(reply_ref) = reference(document, tag) {
        return Some((
            ReplyDraft {
                from_pid,
                reply_ref,
                tag_role: 0,
                alias: false,
            },
            OwnedTermRolePath::root()
                .tuple_field(1)
                .ok()?
                .tuple_field(1)
                .ok()?,
        ));
    }
    let SelectedNodeKind::Cons = document.kind(tag)? else {
        return None;
    };
    let head = document.child_at(tag, 0)?;
    let tail = document.child_at(tag, 1)?;
    let reply_ref = if atom_name(document, head) == Some("alias") {
        reference(document, tail)?
    } else if matches!(document.kind(head), Some(SelectedNodeKind::Cons))
        && atom_name(document, document.child_at(head, 0)?) == Some("alias")
    {
        reference(document, document.child_at(head, 1)?)?
    } else {
        return None;
    };
    Some((
        ReplyDraft {
            from_pid,
            reply_ref,
            tag_role: 0,
            alias: true,
        },
        OwnedTermRolePath::root()
            .tuple_field(1)
            .ok()?
            .tuple_field(1)
            .ok()?,
    ))
}

fn down_object(document: &SelectedTermDocument, node: SelectedNodeId) -> Option<DownObject> {
    if let Some(pid) = pid(document, node) {
        return Some(DownObject::Pid(pid));
    }
    if tuple_arity(document, node)? != 2 {
        return None;
    }
    let name = match document.kind(document.child_at(node, 0)?)? {
        SelectedNodeKind::Atom(name) => name.clone(),
        _ => return None,
    };
    let node = NodeName::parse(atom_name(document, document.child_at(node, 1)?)?).ok()?;
    Some(DownObject::NameOnNode { name, node })
}

fn pid_list(document: &SelectedTermDocument, mut node: SelectedNodeId) -> Option<Vec<Pid>> {
    let mut out = Vec::new();
    loop {
        match document.kind(node)? {
            SelectedNodeKind::Nil => return Some(out),
            SelectedNodeKind::Cons => {
                out.push(pid(document, document.child_at(node, 0)?)?);
                node = document.child_at(node, 1)?;
            }
            _ => return None,
        }
    }
}

fn begin_typed<T: Decode>(
    document: &SelectedTermDocument,
    node: SelectedNodeId,
    finish: DecodeFinish<T>,
) -> Result<SelectedDeliveryDecodeState<T>, ConvError> {
    match T::begin_decode(document, node) {
        Ok(state) => Ok(SelectedDeliveryDecodeState::Typed {
            state,
            finish,
            roles: Vec::new(),
        }),
        Err(_) => Ok(SelectedDeliveryDecodeState::Ready(Some(
            SelectedDeliveryDraft::foreign(),
        ))),
    }
}

fn role_path_error() -> ConvError {
    ConvError::wrong_type("semantic role path", "allocation refused")
}

fn small_u64(document: &SelectedTermDocument, node: SelectedNodeId) -> Option<u64> {
    match document.kind(node)? {
        SelectedNodeKind::Small(value) => u64::try_from(*value).ok(),
        _ => None,
    }
}

fn apply_node_info_pair(
    document: &SelectedTermDocument,
    key: SelectedNodeId,
    value: SelectedNodeId,
    value_path: OwnedTermRolePath,
    info: &mut NodeInfoDraft,
    roles: &mut Vec<OwnedTermRolePath>,
) {
    match atom_name(document, key) {
        Some("connection_id") => info.connection_id = small_u64(document, value),
        Some("node_type") => {
            info.node_type = match atom_name(document, value) {
                Some("visible") => Some(NodeType::Visible),
                Some("hidden") => Some(NodeType::Hidden),
                _ => None,
            }
        }
        Some("nodedown_reason") => {
            info.reason = Some(match atom_name(document, value) {
                Some("disconnect") => NodeReasonDraft::Disconnect,
                Some("net_tick_timeout") => NodeReasonDraft::NetTickTimeout,
                Some("send_net_tick_failed") => NodeReasonDraft::SendNetTickFailed,
                Some("connection_closed") => NodeReasonDraft::ConnectionClosed,
                _ => {
                    let role = roles.len();
                    roles.push(value_path);
                    NodeReasonDraft::Foreign(role)
                }
            });
        }
        _ => {}
    }
}

fn node_info_draft(
    document: &SelectedTermDocument,
    node: SelectedNodeId,
    root_path: OwnedTermRolePath,
) -> Result<Option<(NodeInfoDraft, Vec<OwnedTermRolePath>)>, ConvError> {
    let mut info = NodeInfoDraft::default();
    let mut roles = Vec::new();
    if let Some(pair_count) = document.map_pair_count(node) {
        roles.try_reserve_exact(1).map_err(|_| role_path_error())?;
        for index in 0..pair_count {
            let Some(key) = document.child_at(node, index * 2) else {
                return Ok(None);
            };
            let Some(value) = document.child_at(node, index * 2 + 1) else {
                return Ok(None);
            };
            apply_node_info_pair(
                document,
                key,
                value,
                root_path.map_value(index).map_err(|_| role_path_error())?,
                &mut info,
                &mut roles,
            );
        }
        return Ok(Some((info, roles)));
    }

    let mut cursor = node;
    let mut cursor_path = root_path;
    loop {
        match document.kind(cursor) {
            Some(SelectedNodeKind::Nil) => return Ok(Some((info, roles))),
            Some(SelectedNodeKind::Cons) => {
                let Some(entry) = document.child_at(cursor, 0) else {
                    return Ok(None);
                };
                if tuple_arity(document, entry) != Some(2) {
                    return Ok(None);
                }
                let key = document.child_at(entry, 0).expect("validated tuple");
                let value = document.child_at(entry, 1).expect("validated tuple");
                let value_path = cursor_path
                    .cons_head()
                    .and_then(|path| path.tuple_field(1))
                    .map_err(|_| role_path_error())?;
                apply_node_info_pair(document, key, value, value_path, &mut info, &mut roles);
                cursor = document.child_at(cursor, 1).expect("cons tail");
                cursor_path = cursor_path.cons_tail().map_err(|_| role_path_error())?;
            }
            _ => return Ok(None),
        }
    }
}

fn kernel_draft<T>(
    document: &SelectedTermDocument,
    root: SelectedNodeId,
) -> Result<Option<SelectedDeliveryDraft<T>>, ConvError> {
    let Some(arity) = tuple_arity(document, root) else {
        return Ok(None);
    };
    if arity == 2 && atom_name(document, document.child_at(root, 0).unwrap()) == Some("notify") {
        let signal = document
            .child_at(root, 1)
            .and_then(|node| atom_name(document, node))
            .and_then(Sig::from_atom_name);
        return Ok(signal.map(|signal| {
            SelectedDeliveryDraft::kernel(
                KernelMask::SIGNALS,
                Vec::new(),
                DraftKind::Signal(signal),
            )
        }));
    }

    if arity == 2 || arity == 3 {
        let down = match atom_name(document, document.child_at(root, 0).unwrap()) {
            Some("nodeup") => Some(false),
            Some("nodedown") => Some(true),
            _ => None,
        };
        if let Some(down) = down {
            let Some(node) = document
                .child_at(root, 1)
                .and_then(|node| atom_name(document, node))
                .and_then(|name| NodeName::parse(name).ok())
            else {
                return Ok(None);
            };
            let (info, roles) = if arity == 2 {
                (NodeInfoDraft::default(), Vec::new())
            } else {
                let info_node = document.child_at(root, 2).expect("validated tuple");
                let info_path = OwnedTermRolePath::root()
                    .tuple_field(2)
                    .map_err(|_| role_path_error())?;
                let Some(info) = node_info_draft(document, info_node, info_path)? else {
                    return Ok(None);
                };
                info
            };
            let kind = if down {
                DraftKind::NodeDown { node, info }
            } else {
                DraftKind::NodeUp { node, info }
            };
            return Ok(Some(SelectedDeliveryDraft::kernel(
                KernelMask::NODES,
                roles,
                kind,
            )));
        }
    }

    if arity == 4 {
        let Some(subscription) = reference(document, document.child_at(root, 0).unwrap()) else {
            return Ok(None);
        };
        let join = match atom_name(document, document.child_at(root, 1).unwrap()) {
            Some("join") => Some(true),
            Some("leave") => Some(false),
            _ => None,
        };
        if let Some(join) = join {
            let Some(pids) = document
                .child_at(root, 3)
                .and_then(|node| pid_list(document, node))
            else {
                return Ok(None);
            };
            let path = OwnedTermRolePath::root()
                .tuple_field(2)
                .map_err(|_| role_path_error())?;
            let kind = if join {
                DraftKind::PgJoin {
                    subscription,
                    group_role: 0,
                    pids,
                }
            } else {
                DraftKind::PgLeave {
                    subscription,
                    group_role: 0,
                    pids,
                }
            };
            return Ok(Some(SelectedDeliveryDraft::kernel(
                KernelMask::PG,
                vec![path],
                kind,
            )));
        }
    }
    Ok(None)
}

impl<T: Decode> Decode for SelectedDeliveryDraft<T> {
    type State = SelectedDeliveryDecodeState<T>;

    fn begin_decode(
        document: &SelectedTermDocument,
        root: SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        if let Some(kernel) = kernel_draft(document, root)? {
            return match T::begin_decode(document, root) {
                Ok(state) => Ok(SelectedDeliveryDecodeState::Typed {
                    state,
                    finish: DecodeFinish::Kernel(kernel),
                    roles: Vec::new(),
                }),
                Err(_) => Ok(SelectedDeliveryDecodeState::Ready(Some(kernel))),
            };
        }
        let Some(SelectedNodeKind::Tuple { arity }) = document.kind(root) else {
            return begin_typed(document, root, DecodeFinish::Info);
        };
        let tag = document
            .child_at(root, 0)
            .and_then(|node| atom_name(document, node));
        match (*arity, tag) {
            (3, Some("$gen_call")) => {
                let Some(from) = document.child_at(root, 1) else {
                    return Ok(Self::State::Ready(Some(Self::foreign())));
                };
                let Some((reply, path)) = reply_draft(document, from) else {
                    return Ok(Self::State::Ready(Some(Self::foreign())));
                };
                let payload = document.child_at(root, 2).expect("validated tuple arity");
                match T::begin_decode(document, payload) {
                    Ok(state) => Ok(SelectedDeliveryDecodeState::Typed {
                        state,
                        finish: DecodeFinish::Call(reply),
                        roles: vec![path],
                    }),
                    Err(_) => Ok(SelectedDeliveryDecodeState::Ready(Some(Self::foreign()))),
                }
            }
            (2, Some("$gen_cast")) => begin_typed(
                document,
                document.child_at(root, 1).expect("validated tuple arity"),
                DecodeFinish::Cast,
            ),
            (5, Some("DOWN"))
                if atom_name(document, document.child_at(root, 2).expect("tuple field"))
                    == Some("process") =>
            {
                let Some(mref) = reference(document, document.child_at(root, 1).unwrap()) else {
                    return Ok(Self::State::Ready(Some(Self::foreign())));
                };
                let Some(object) = down_object(document, document.child_at(root, 3).unwrap())
                else {
                    return Ok(Self::State::Ready(Some(Self::foreign())));
                };
                Ok(Self::State::Ready(Some(Self {
                    roles: vec![OwnedTermRolePath::root().tuple_field(4).map_err(|_| {
                        ConvError::wrong_type("role path storage", "allocation refused")
                    })?],
                    kind: DraftKind::Down {
                        mref,
                        object,
                        reason_role: 0,
                    },
                    required_mask: None,
                    fallback: None,
                })))
            }
            (3, Some("EXIT")) => {
                let Some(pid) = pid(document, document.child_at(root, 1).unwrap()) else {
                    return Ok(Self::State::Ready(Some(Self::foreign())));
                };
                Ok(Self::State::Ready(Some(Self {
                    roles: vec![OwnedTermRolePath::root().tuple_field(2).map_err(|_| {
                        ConvError::wrong_type("role path storage", "allocation refused")
                    })?],
                    kind: DraftKind::Exit {
                        pid,
                        reason_role: 0,
                    },
                    required_mask: None,
                    fallback: None,
                })))
            }
            _ => begin_typed(document, root, DecodeFinish::Info),
        }
    }

    fn resume_decode(
        state: &mut Self::State,
        document: &SelectedTermDocument,
        work_budget: usize,
    ) -> SelectedDecodeProgress<Self> {
        match state {
            SelectedDeliveryDecodeState::Ready(value) => match value.take() {
                Some(value) if work_budget > 0 => SelectedDecodeProgress::Ready {
                    value,
                    work_charged: 1,
                },
                _ => SelectedDecodeProgress::Pending { work_charged: 0 },
            },
            SelectedDeliveryDecodeState::Typed {
                state: child,
                finish: _,
                roles: _,
            } => match T::resume_decode(child, document, work_budget) {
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
                SelectedDecodeProgress::Failed { work_charged, .. } => {
                    let finish =
                        match std::mem::replace(state, SelectedDeliveryDecodeState::Terminal) {
                            SelectedDeliveryDecodeState::Typed { finish, .. } => finish,
                            _ => unreachable!("selected typed delivery state"),
                        };
                    let value = match finish {
                        DecodeFinish::Kernel(kernel) => kernel,
                        DecodeFinish::Call(_) | DecodeFinish::Cast | DecodeFinish::Info => {
                            Self::foreign()
                        }
                    };
                    SelectedDecodeProgress::Ready {
                        value,
                        work_charged,
                    }
                }
                SelectedDecodeProgress::Ready {
                    value,
                    work_charged,
                } => {
                    let (finish, roles) =
                        match std::mem::replace(state, SelectedDeliveryDecodeState::Terminal) {
                            SelectedDeliveryDecodeState::Typed { finish, roles, .. } => {
                                (finish, roles)
                            }
                            _ => unreachable!("selected typed delivery state"),
                        };
                    let kind = match finish {
                        DecodeFinish::Call(reply) => DraftKind::Call { msg: value, reply },
                        DecodeFinish::Cast => DraftKind::Cast(value),
                        DecodeFinish::Info => DraftKind::Info(value),
                        DecodeFinish::Kernel(kernel) => {
                            return SelectedDecodeProgress::Ready {
                                value: kernel.with_kernel_fallback(value),
                                work_charged,
                            };
                        }
                    };
                    SelectedDecodeProgress::Ready {
                        value: Self {
                            roles,
                            kind,
                            required_mask: None,
                            fallback: None,
                        },
                        work_charged,
                    }
                }
            },
            SelectedDeliveryDecodeState::Terminal => {
                SelectedDecodeProgress::Pending { work_charged: 0 }
            }
        }
    }
}

/// One bounded selected mailbox-classification workspace.
#[must_use = "selected mailbox classification must resume or recover its source"]
pub struct SelectedDeliverySession<T: Decode> {
    decode: OwnedDecodeSession<SelectedDeliveryDraft<T>>,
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
        /// Required capacity class.
        request: OwnedDecodeCapacityRequest,
        /// Work charged before the request.
        work_charged: usize,
    },
    /// Exact child-root selection failed after the one source walk.
    RoleSelectionFailed {
        /// Original source, paths, and typed rejection.
        failure: OwnedTermRoleSelectionFailure,
        /// Source-free decoded delivery draft.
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
        /// Unselected original source to retire, when the delivery needed no
        /// owned child role.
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

impl<T: Decode> SelectedDeliveryProgress<T> {
    /// Retry an exact same-backing role selection after host storage refusal.
    ///
    /// Other progress variants pass through unchanged. Invalid paths,
    /// cross-backing paths, and projection failures remain explicit so the
    /// caller can treat them as authority invariants rather than replaying the
    /// source walk.
    ///
    /// # Panics
    ///
    /// Panics if the retained delivery draft and its selected roles disagree,
    /// which violates the classifier's internal schema invariant.
    pub fn retry_role_selection(self) -> Self {
        let Self::RoleSelectionFailed {
            failure,
            draft,
            scope,
            work_charged,
        } = self
        else {
            return self;
        };
        match failure.source.select_same_backing_roles(failure.paths) {
            Ok(selection) => {
                let delivery = draft
                    .finish(selection.into_roles())
                    .expect("role selection matches selected delivery draft");
                Self::Ready {
                    delivery: bind_scope(delivery, scope.as_ref()),
                    retired_source: None,
                    work_charged,
                }
            }
            Err(failure) => Self::RoleSelectionFailed {
                failure,
                draft,
                scope,
                work_charged,
            },
        }
    }
}

impl<T: Decode> SelectedDeliverySession<T> {
    /// Grow only the opaque owned-term cursor between bounded slices.
    pub fn reserve_cursor_capacity(self, required: usize) -> Self {
        let Self {
            decode,
            mask,
            scope,
        } = self;
        let decode = match decode.reserve_cursor_capacity(required) {
            Ok(session) => session,
            Err(failure) => failure.session,
        };
        Self {
            decode,
            mask,
            scope,
        }
    }

    /// Advance classification under one positive work budget.
    ///
    /// # Panics
    ///
    /// Panics if an internally constructed delivery draft disagrees with its
    /// selected role count or schema.
    pub fn resume(self, work_budget: usize) -> SelectedDeliveryProgress<T> {
        let Self {
            decode,
            mask,
            scope,
        } = self;
        match decode.resume(work_budget) {
            OwnedDecodeProgress::Pending {
                session,
                work_charged,
            } => SelectedDeliveryProgress::Pending {
                session: Self {
                    decode: session,
                    mask,
                    scope,
                },
                work_charged,
            },
            OwnedDecodeProgress::NeedCapacity {
                session,
                request,
                work_charged,
            } => SelectedDeliveryProgress::NeedCapacity {
                session: Self {
                    decode: session,
                    mask,
                    scope,
                },
                request,
                work_charged,
            },
            OwnedDecodeProgress::Ready {
                source,
                value: draft,
                work_charged,
            } => {
                let draft = draft.select_mask(mask);
                if draft.roles.is_empty() {
                    let delivery = draft.finish(Vec::new()).expect("zero-role delivery");
                    SelectedDeliveryProgress::Ready {
                        delivery: bind_scope(delivery, scope.as_ref()),
                        retired_source: Some(source),
                        work_charged,
                    }
                } else {
                    let mut draft = draft;
                    let paths = std::mem::take(&mut draft.roles).into_boxed_slice();
                    match source.select_same_backing_roles(paths) {
                        Ok(selection) => {
                            let delivery = draft
                                .finish(selection.into_roles())
                                .expect("role selection matches selected delivery draft");
                            SelectedDeliveryProgress::Ready {
                                delivery: bind_scope(delivery, scope.as_ref()),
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
            }
            OwnedDecodeProgress::Failed {
                source,
                work_charged,
                ..
            } => SelectedDeliveryProgress::Failed {
                source,
                work_charged,
            },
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
        decode: OwnedDecodeSession::new(msg),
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
        decode: OwnedDecodeSession::new(msg),
        mask,
        scope: Some(scope.clone()),
    }
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_nif::OwnedDecodeRejection;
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

    fn drive<T: Decode>(mut session: SelectedDeliverySession<T>) -> Delivery<T> {
        loop {
            match session.resume(2) {
                SelectedDeliveryProgress::Pending {
                    session: pending, ..
                } => session = pending,
                SelectedDeliveryProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => session = pending.reserve_cursor_capacity(required),
                SelectedDeliveryProgress::NeedCapacity {
                    session: pending, ..
                } => session = pending,
                SelectedDeliveryProgress::Ready {
                    delivery,
                    retired_source,
                    ..
                } => {
                    drop(retired_source);
                    return delivery;
                }
                progress @ SelectedDeliveryProgress::RoleSelectionFailed { .. } => {
                    match progress.retry_role_selection() {
                        SelectedDeliveryProgress::Ready { delivery, .. } => return delivery,
                        SelectedDeliveryProgress::RoleSelectionFailed { failure, .. } => {
                            panic!("role selection rejected: {:?}", failure.rejection)
                        }
                        _ => unreachable!("role retry terminal"),
                    }
                }
                SelectedDeliveryProgress::Failed { .. } => panic!("delivery decode failed"),
            }
        }
    }

    fn drive_open(mut session: OpenGenServerDeliverySession) -> OpenGenServerDelivery {
        loop {
            match session.resume(2) {
                OpenGenServerDeliveryProgress::Pending {
                    session: pending, ..
                } => session = pending,
                OpenGenServerDeliveryProgress::NeedCapacity {
                    session: pending,
                    request: OwnedDecodeCapacityRequest::CursorWork(required),
                    ..
                } => session = pending.reserve_cursor_capacity(required),
                OpenGenServerDeliveryProgress::NeedCapacity {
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
                progress @ OpenGenServerDeliveryProgress::RoleSelectionFailed { .. } => {
                    match progress.retry_role_selection() {
                        OpenGenServerDeliveryProgress::Ready { delivery, .. } => return delivery,
                        OpenGenServerDeliveryProgress::RoleSelectionFailed { failure, .. } => {
                            panic!("open role selection rejected: {:?}", failure.rejection)
                        }
                        _ => unreachable!("open role retry terminal"),
                    }
                }
                OpenGenServerDeliveryProgress::Failed { .. } => {
                    panic!("open gen-server classification failed")
                }
            }
        }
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
                let nil = builder.nil()?;
                let members = builder.cons(member, nil)?;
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
        assert_eq!(decoded.3, vec![member.clone()]);
        let delivered = drive::<i64>(classify(source, KernelMask::PG));
        let Delivery::PgJoin { group, pids, .. } = delivered else {
            panic!("expected pg join, got {delivered:?}")
        };
        assert_eq!(pids, vec![member]);
        let (tag, id) = decode_owned::<(Atom, i64)>(OwnedDecodeSession::new(group));
        assert_eq!(tag.as_str(), "group");
        assert_eq!(id, 47);
    }
}
