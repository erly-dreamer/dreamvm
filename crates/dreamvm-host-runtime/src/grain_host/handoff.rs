//! Live handoff: moving a running grain to another cluster node.
//!
//! The source freezes the grain and streams its state. Once the target has it all, the source
//! moves a durable grain's fence, sends the mail that was waiting, and asks the target to
//! install the grain. The target starts it and answers once it is ready. Mail that reaches
//! the source meanwhile follows as the tail.
//!
//! Until the tail is complete, the target's slot is `MigratingIn` and holds the mail of its
//! own callers, so the grain runs the source's mail first. Each state change on the target is
//! keyed by [`HandoffId`], so a source that lost an answer asks for it again with
//! [`HandoffFrame::AbortHandoff`] instead of guessing whether the grain moved.

use dreamvm_cluster::grain_dist::{
    HandoffId, MAX_TELEPORT_CHUNK_BYTES, ReassembledTeleportState, TargetHandoffSession,
};
use tokio::sync::oneshot;

use super::slot_table::{MoveIn, MoveInClaim, MoveQueue};
use super::*;

/// How long a handoff sender waits for the answer to each frame.
pub(super) const HANDOFF_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the target waits for a source's next frame before it goes on without it.
const HANDOFF_QUIET: Duration = HANDOFF_FRAME_TIMEOUT.saturating_mul(2);

/// How long a finished handoff still answers a source that lost the answer.
const HANDOFF_RETENTION: Duration = Duration::from_secs(60);

/// How often a source sends a frame whose answer it did not get.
const FRAME_ATTEMPTS: u32 = 3;

/// How long a running grain may take to freeze for a move.
const FREEZE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait before the next look at something another node or activation must do:
/// answer again, leave the ring, or make room in a full queue.
const SETTLE_PAUSE: Duration = Duration::from_secs(1);
const QUEUE_FULL_PAUSE: Duration = Duration::from_millis(10);

/// How long a forwarded call waits for its reply, and forwarded mail for room in a queue.
const FORWARDED_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Layout version of a teleported grain's state bundle. It changes whenever the bundle's
/// contents do, so a node never reads a bundle laid out by a different version.
pub(super) const TELEPORT_BUNDLE_VERSION: u32 = 5;

/// What becomes of a frame a source sends in a test.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fate {
    Arrives,
    Lost,
    AnswerLost,
}

/// Called with each frame before it is sent.
#[cfg(test)]
pub(super) type FrameHook = Arc<dyn Fn(&HandoffFrame) -> Fate + Send + Sync>;

/// Mail of a moving grain as it travels to the target.
#[derive(Clone, Debug)]
enum ForwardedGrainEnv {
    Call {
        origin_node: String,
        forward_id: u64,
        chain_id: u128,
        request_id: Option<u128>,
        payload: Bytes,
    },
    Cast {
        chain_id: Option<u128>,
        payload: Bytes,
    },
    /// A merge request, answered to `origin_node` like a call. `activate` is the routed
    /// merge's flag.
    Merge {
        origin_node: String,
        forward_id: u64,
        activate: bool,
    },
}

type ForwardedEnvWireTuple = (u8, String, u64, u128, Option<u128>, Bytes);

impl ForwardedGrainEnv {
    fn encode_bytes(&self) -> Result<Vec<u8>, GrainError> {
        let tup: ForwardedEnvWireTuple = match self {
            Self::Call {
                origin_node,
                forward_id,
                chain_id,
                request_id,
                payload,
            } => (
                0,
                origin_node.clone(),
                *forward_id,
                *chain_id,
                *request_id,
                payload.clone(),
            ),
            Self::Cast { chain_id, payload } => {
                (1, String::new(), 0, 0, *chain_id, payload.clone())
            }
            Self::Merge {
                origin_node,
                forward_id,
                activate,
            } => (
                2,
                origin_node.clone(),
                *forward_id,
                u128::from(*activate),
                None,
                Bytes::default(),
            ),
        };
        encode_grain_bytes(&tup)
    }

    fn decode_bytes(raw: &[u8]) -> Result<Self, GrainError> {
        let (tag, origin_node, forward_id, chain_id, opt_id, payload): ForwardedEnvWireTuple =
            decode_grain_bytes(raw)?;
        match tag {
            0 => Ok(Self::Call {
                origin_node,
                forward_id,
                chain_id,
                request_id: opt_id,
                payload,
            }),
            1 => Ok(Self::Cast {
                chain_id: opt_id,
                payload,
            }),
            2 => Ok(Self::Merge {
                origin_node,
                forward_id,
                activate: chain_id != 0,
            }),
            other => Err(GrainError::HandoffFailed(format!(
                "unknown ForwardedGrainEnv tag {other}"
            ))),
        }
    }

    /// Whether this mail counts toward [`GrainOptions::max_queued_requests`].
    const fn is_request(&self) -> bool {
        matches!(self, Self::Call { .. } | Self::Cast { .. })
    }

    /// The mail again. `reply` gives the responder for `(origin node, forward ID)`; without
    /// one, the mail has already been answered.
    fn into_envelope(
        self,
        reply: impl FnOnce(String, u64) -> Option<ReplyResponder>,
    ) -> Option<GrainEnvelope> {
        Some(match self {
            Self::Call {
                origin_node,
                forward_id,
                chain_id,
                request_id,
                payload,
            } => GrainEnvelope::Call {
                chain_id: ChainId(chain_id),
                request_id: request_id.map(RequestId),
                payload: payload.into_vec(),
                reply: reply(origin_node, forward_id)?,
            },
            Self::Cast { chain_id, payload } => GrainEnvelope::Cast {
                chain_id: chain_id.map(ChainId),
                payload: payload.into_vec(),
            },
            Self::Merge {
                origin_node,
                forward_id,
                activate,
            } => GrainEnvelope::MergeBranches {
                branches: Vec::new(),
                done: reply(origin_node, forward_id)?,
                activate,
            },
        })
    }
}

/// What a teleport bundle holds: the last turn, the deduplication entries as
/// `(turn kind, ID, reply)`, the reminders as
/// `(ID, name, schedule kind, due, interval, payload)`, and the state's kind and bytes.
type TeleportBundle = (
    u64,
    Vec<(u8, u128, Bytes)>,
    Vec<(u128, String, u8, u64, u64, Bytes)>,
    u8,
    Bytes,
);

/// A state bundle: `{Version, Store, Body}`, with `Store` the [`cluster_store_key`] of a
/// durable grain's store and `Body` the encoded [`TeleportBundle`].
fn encode_teleport_bundle(
    store: Option<u128>,
    snapshot: &SnapshotRecord,
    reminders: Vec<ReminderRecord>,
) -> Result<Vec<u8>, GrainError> {
    let dedup = snapshot
        .dedup_entries
        .iter()
        .map(|d| {
            (
                d.key.kind() as u8,
                d.key.request_id().as_u128(),
                Bytes::from(d.reply_bytes.to_vec()),
            )
        })
        .collect();
    let reminders = reminders
        .into_iter()
        .map(|r| {
            let (kind, due_ms, interval_ms) = match r.schedule {
                ReminderSchedule::OneShot { due_epoch_ms } => (0_u8, due_epoch_ms, 0_u64),
                ReminderSchedule::Repeating {
                    next_due_epoch_ms,
                    interval_ms,
                } => (1_u8, next_due_epoch_ms, interval_ms),
            };
            let payload = Bytes::from(r.payload);
            (
                r.reminder_id.as_u128(),
                r.name,
                kind,
                due_ms,
                interval_ms,
                payload,
            )
        })
        .collect();
    let bundle: TeleportBundle = (
        snapshot.last_turn_seq,
        dedup,
        reminders,
        snapshot.payload_kind as u8,
        Bytes::from(snapshot.bytes.clone()),
    );
    encode_grain_bytes(&(
        TELEPORT_BUNDLE_VERSION,
        store,
        Bytes::from(encode_grain_bytes(&bundle)?),
    ))
}

/// The store and body of a state bundle.
fn open_teleport_bundle(bytes: &[u8]) -> Result<(Option<u128>, Bytes), GrainError> {
    let (version, store, body): (u32, Option<u128>, Bytes) = decode_grain_bytes(bytes)?;
    if version != TELEPORT_BUNDLE_VERSION {
        return Err(GrainError::HandoffFailed(format!(
            "teleport bundle version {version} is not the supported version \
             {TELEPORT_BUNDLE_VERSION}"
        )));
    }
    Ok((store, body))
}

/// The record a grain moved here at `epoch` starts from, out of its bundle's `body`.
fn decode_teleport_body(
    body: &Bytes,
    epoch: u64,
    schema: u32,
) -> Result<LoadedGrainRecord, GrainError> {
    let (last_turn_seq, dedup, reminders, kind, state): TeleportBundle =
        decode_grain_bytes(body.as_slice())?;
    let dedup_entries = dedup
        .into_iter()
        .map(|(kind, id, reply)| {
            let key = DedupKey::for_turn(JournalTurnKind::from_u8(kind)?, RequestId(id))
                .ok_or_else(|| {
                    GrainError::HandoffFailed("teleported dedup entry for a cast".into())
                })?;
            Ok(DedupEntry {
                key,
                reply_bytes: Arc::from(reply.as_slice()),
            })
        })
        .collect::<Result<_, GrainError>>()?;
    let reminders = reminders
        .into_iter()
        .map(|(id, name, kind, due_ms, interval_ms, payload)| {
            let schedule = match kind {
                0 => ReminderSchedule::OneShot {
                    due_epoch_ms: due_ms,
                },
                1 => ReminderSchedule::Repeating {
                    next_due_epoch_ms: due_ms,
                    interval_ms: interval_ms.max(1),
                },
                other => {
                    return Err(GrainError::HandoffFailed(format!(
                        "unknown teleported reminder schedule tag {other}"
                    )));
                }
            };
            Ok(ReminderRecord {
                reminder_id: ReminderId(id),
                name,
                schedule,
                payload: payload.into_vec(),
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(LoadedGrainRecord {
        epoch,
        snapshot: Some(SnapshotRecord {
            epoch,
            last_turn_seq,
            schema,
            payload_kind: SnapshotPayloadKind::from_u8(kind)?,
            bytes: state.into_vec(),
            dedup_entries,
        }),
        journal: Vec::new(),
        reminders,
    })
}

/// A call or merge forwarded to the node its grain moved to.
pub(super) struct ForwardedCall {
    reply: ReplyResponder,
    target: NodeName,
    /// When its wait for the reply started: unset while the grain may still stay here.
    since: Option<Instant>,
}

// ============================================================================
// Target
// ============================================================================

/// A handoff into this node and when its last frame arrived.
pub(super) struct IncomingHandoff {
    stage: IncomingStage,
    last_frame: Instant,
}

enum IncomingStage {
    /// The state and mail so far, and how many more requests that mail may hold.
    Receiving(Box<TargetHandoffSession>, usize),
    /// The grain is starting. Dropping the sender cancels it.
    Installing(oneshot::Sender<()>),
    /// The grain runs here and takes the source's tail.
    Installed(Arc<Arrival>),
    /// `Ok` if the grain opened here, whatever became of it since.
    Done(Result<ClusterGrainResidence, NotOpened>),
}

/// Why a handoff ended without opening its grain here.
enum NotOpened {
    /// The grain was never installed, so the source may run it and its mail again.
    NotInstalled,
    /// The installed grain, which may have run mail, was stopped for this reason.
    Evicted(GrainError),
}

impl IncomingHandoff {
    fn finish(&mut self, outcome: Result<ClusterGrainResidence, NotOpened>) -> IncomingStage {
        self.last_frame = Instant::now();
        core::mem::replace(&mut self.stage, IncomingStage::Done(outcome))
    }
}

/// A grain installed here whose slot is still closed to this node's callers.
struct Arrival {
    claim: Arc<MoveInClaim>,
    key: GrainKey,
    resident: ResidentHandle,
    residence: ClusterGrainResidence,
    /// The store of a durable grain.
    store: Option<Arc<dyn GrainStorageAdapter>>,
    max_queued: usize,
    /// Set while the sweep settles this arrival in place of its source.
    settling: AtomicBool,
    /// Locked before every registry, directory and slot lock.
    mail: Mutex<ArrivalMail>,
}

#[derive(Default)]
struct ArrivalMail {
    /// Sequence number of the next forwarded envelope.
    next_seq: u64,
    /// Mail for the grain's next activation: the first one refused, and all after it.
    refused: Vec<GrainEnvelope>,
    /// Merges for a Rust grain, which folds its branches before a merge reaches its mailbox,
    /// so they are routed again.
    merges: Vec<GrainEnvelope>,
    /// The slot is open, or was given up.
    closed: bool,
    /// Why the grain was stopped instead of opened, after its source went away.
    evicted: Option<GrainError>,
}

impl Arrival {
    /// Whether the activation takes no more mail.
    fn has_stopped(&self, host: &GrainHost) -> bool {
        #[cfg(feature = "beam-core")]
        if let ResidentHandle::Beam(actor) = &self.resident {
            return !actor.owns_grain() || !host.beam_actor_runs(actor);
        }
        #[cfg(not(feature = "beam-core"))]
        let _ = host;
        !self.resident.is_live()
    }

    /// Whether the stopped activation has also given back the mail it did not run.
    fn has_ended(&self, host: &GrainHost) -> bool {
        match &self.resident {
            ResidentHandle::Async(handle) => *lock(&handle.finished.0),
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => !host.beam_actor_runs(actor),
            ResidentHandle::Sync { .. } => {
                let _ = host;
                true
            }
        }
    }

    /// Whether the grain may queue another request: in its activation or, once that stopped,
    /// for the next one.
    fn has_room(&self, host: &GrainHost, mail: &ArrivalMail) -> bool {
        if !mail.refused.is_empty() || self.has_stopped(host) {
            return mail.refused.len() < self.max_queued;
        }
        match &self.resident {
            ResidentHandle::Async(handle) => handle.mail.has_room(),
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => GrainHost::beam_actor_has_room(actor),
            ResidentHandle::Sync { .. } => false,
        }
    }

    /// Queue `env`, which this node or the source has accepted, on the grain.
    fn deliver(&self, host: &GrainHost, mail: &mut ArrivalMail, env: GrainEnvelope) {
        let is_rust = matches!(self.resident, ResidentHandle::Async(_));
        if is_rust && matches!(env, GrainEnvelope::MergeBranches { .. }) {
            mail.merges.push(env);
            return;
        }
        let queued = match &self.resident {
            _ if !mail.refused.is_empty() => Err(env),
            ResidentHandle::Async(handle) => handle.mail.send_accepted(env),
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => host.admit_to_beam_actor(actor, env),
            ResidentHandle::Sync { .. } => Err(env),
        };
        #[cfg(not(feature = "beam-core"))]
        let _ = host;
        if let Err(env) = queued {
            mail.refused.push(env);
        }
    }
}

/// The one registration a grain that moves here is fenced, started and published under.
enum MovedType {
    Rust(Arc<dyn AsyncTypeFactory>),
    #[cfg(feature = "beam-core")]
    Beam(crate::grain_beam::BeamGrainType),
}

/// A grain being installed. Dropped before it is `committed`, it stops the activation, frees
/// the slot and routes the mail held there again. Whatever still works for the installation
/// keeps it, so the slot is free only once nothing can touch the grain's fence.
struct Installing {
    host: Arc<GrainHost>,
    key: GrainKey,
    claim: Arc<MoveInClaim>,
    resident: Option<ResidentHandle>,
    committed: bool,
}

impl Drop for Installing {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if let Some(resident) = &self.resident {
            self.host.evict_moved(resident, &GrainError::GrainNotFound);
            // It may have armed reminders, which are its other copy's.
            lock(&self.host.reminders).clear_for_key(&self.key);
        }
        let (held, waiters) = self.claim.abandon();
        drop(waiters);
        self.host.dispatch_mail_again(&self.key, held);
    }
}

impl ClusterHostState {
    /// The arrival `id` installed here, if its tail is open.
    fn arrival(&self, id: &HandoffId) -> Option<Arc<Arrival>> {
        let mut handoffs = lock(&self.incoming_handoffs);
        let handoff = handoffs.get_mut(id)?;
        let IncomingStage::Installed(arrival) = &handoff.stage else {
            return None;
        };
        handoff.last_frame = Instant::now();
        Some(Arc::clone(arrival))
    }

    /// Record the outcome of `id`.
    fn finish_handoff(&self, id: &HandoffId, outcome: Result<ClusterGrainResidence, NotOpened>) {
        let replaced = lock(&self.incoming_handoffs)
            .get_mut(id)
            .map(|handoff| handoff.finish(outcome));
        drop(replaced);
    }

    /// Take back the responder of a forwarded call or merge that was not answered.
    pub(super) fn take_forwarded(&self, forward_id: u64) -> Option<ReplyResponder> {
        lock(&self.forwarded_calls)
            .remove(&forward_id)
            .map(|call| call.reply)
    }

    /// Fail the forwarded calls whose reply cannot come any more.
    fn expire_forwarded_calls(&self, connected: &HashSet<NodeName>) {
        let expired: Vec<_> = lock(&self.forwarded_calls)
            .extract_if(|_, call| {
                call.since.is_some_and(|since| {
                    since.elapsed() >= FORWARDED_CALL_TIMEOUT || !connected.contains(&call.target)
                })
            })
            .collect();
        for (_, call) in expired {
            let err = if connected.contains(&call.target) {
                GrainError::CallTimedOut
            } else {
                GrainError::HandoffFailed(format!(
                    "node {} disconnected before it answered",
                    call.target
                ))
            };
            call.reply.resolve(Err(err));
        }
    }
}

impl GrainHost {
    /// Accept one frame of a handoff into this node.
    pub(super) fn accept_handoff_frame(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        frame: HandoffFrame,
    ) -> Result<WireReply, GrainError> {
        let accepted = WireReply::Now(ClusterGrainRpcResp::Wire(None));
        let id = match &frame {
            HandoffFrame::BeginHandoff {
                handoff_id, key, ..
            } => {
                // Refuse before taking any state: the source keeps the grain.
                self.check_shared_store_for_move(key)?;
                let session = Box::new(TargetHandoffSession::begin(&frame)?);
                let room = self
                    .hosted_options(&key.grain_type)
                    .ok_or(GrainError::GrainNotFound)?
                    .max_queued_requests
                    .max(1);
                let mut handoffs = lock(&cs.incoming_handoffs);
                if self.is_stopped() || handoffs.contains_key(handoff_id) {
                    return Err(GrainError::HandoffFailed(format!(
                        "handoff {handoff_id} cannot start"
                    )));
                }
                handoffs.insert(
                    handoff_id.clone(),
                    IncomingHandoff {
                        stage: IncomingStage::Receiving(session, room),
                        last_frame: Instant::now(),
                    },
                );
                return Ok(accepted);
            }
            HandoffFrame::TailComplete {
                handoff_id,
                forwarded_count,
            } => {
                self.complete_tail(cs, handoff_id, *forwarded_count)?;
                return Ok(accepted);
            }
            HandoffFrame::AbortHandoff { handoff_id } => {
                return Ok(WireReply::Now(Self::abort_handoff(cs, handoff_id)));
            }
            HandoffFrame::ForwardedEnvelope {
                handoff_id,
                seq,
                envelope_bytes,
            } => {
                if let Some(arrival) = cs.arrival(handoff_id) {
                    self.accept_tail(cs, &arrival, *seq, envelope_bytes)?;
                    return Ok(accepted);
                }
                handoff_id.clone()
            }
            HandoffFrame::StateChunk { handoff_id, .. }
            | HandoffFrame::HandoffFlushed { handoff_id, .. } => handoff_id.clone(),
        };

        let mut handoffs = lock(&cs.incoming_handoffs);
        // A sender waits until `BeginHandoff` is accepted before it sends the other frames.
        let Some(handoff) = handoffs.get_mut(&id) else {
            return Err(GrainError::HandoffFailed(format!(
                "no handoff {id} in progress"
            )));
        };
        let IncomingStage::Receiving(session, room) = &mut handoff.stage else {
            return Err(GrainError::HandoffFailed(format!(
                "handoff {id} takes no such frame now"
            )));
        };
        handoff.last_frame = Instant::now();
        let admitted = match &frame {
            HandoffFrame::ForwardedEnvelope { envelope_bytes, .. } => {
                admit_prefix(envelope_bytes, room)
            }
            _ => Ok(()),
        };
        match admitted.and_then(|()| session.accept_frame(frame)) {
            Ok(None) => Ok(accepted),
            Ok(Some((state, prefix))) => {
                let (cancel, cancelled) = oneshot::channel();
                handoff.stage = IncomingStage::Installing(cancel);
                drop(handoffs);
                let host = Arc::clone(self);
                let cs = Arc::clone(cs);
                Ok(WireReply::AfterActivation(Box::pin(async move {
                    // The commit and what follows it run in one poll, so a cancellation is
                    // only seen before it.
                    let installed = tokio::select! {
                        biased;
                        installed = host.install_handoff(&cs, state, prefix) => installed,
                        _ = cancelled => Err(GrainError::HandoffFailed(
                            "the handoff was cancelled".into(),
                        )),
                    };
                    match installed {
                        Ok(residence) => ClusterGrainRpcResp::HandoffInstalled(residence),
                        Err(err) => {
                            cs.finish_handoff(&id, Err(NotOpened::NotInstalled));
                            ClusterGrainRpcResp::Err(err)
                        }
                    }
                })))
            }
            Err(err) => {
                drop(handoff.finish(Err(NotOpened::NotInstalled)));
                Err(err)
            }
        }
    }

    /// Cancel a handoff that has not installed its grain, and say whether it has. An error
    /// means that the grain may have run here, but no longer does.
    fn abort_handoff(cs: &ClusterHostState, id: &HandoffId) -> ClusterGrainRpcResp {
        let mut handoffs = lock(&cs.incoming_handoffs);
        let Some(handoff) = handoffs.get_mut(id) else {
            return ClusterGrainRpcResp::Err(GrainError::HandoffFailed(format!(
                "the outcome of handoff {id} is not known here"
            )));
        };
        let cancelled = match &handoff.stage {
            IncomingStage::Installed(arrival) => {
                return ClusterGrainRpcResp::HandoffInstalled(arrival.residence.clone());
            }
            IncomingStage::Done(Ok(residence)) => {
                return ClusterGrainRpcResp::HandoffInstalled(residence.clone());
            }
            IncomingStage::Done(Err(NotOpened::Evicted(err))) => {
                return ClusterGrainRpcResp::Err(err.clone());
            }
            IncomingStage::Done(Err(NotOpened::NotInstalled)) => None,
            IncomingStage::Receiving(..) | IncomingStage::Installing(_) => {
                Some(handoff.finish(Err(NotOpened::NotInstalled)))
            }
        };
        drop(handoffs);
        drop(cancelled);
        ClusterGrainRpcResp::Wire(None)
    }

    fn moved_type(&self, grain_type: &Atom) -> Option<MovedType> {
        #[cfg(feature = "beam-core")]
        if let Some(beam_type) = self.beam.get_type(grain_type) {
            return Some(MovedType::Beam(beam_type));
        }
        read_lock(&self.async_types)
            .get(grain_type)
            .cloned()
            .map(MovedType::Rust)
    }

    /// Start the grain `state` describes and publish it, its slot still closed to this node's
    /// callers, with the mail in `prefix` first in its queue.
    async fn install_handoff(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        state: ReassembledTeleportState,
        prefix: Vec<Vec<u8>>,
    ) -> Result<ClusterGrainResidence, GrainError> {
        let key = &state.key;
        let prefix = prefix
            .iter()
            .map(|env| ForwardedGrainEnv::decode_bytes(env))
            .collect::<Result<Vec<_>, _>>()?;
        let moved_type = self
            .moved_type(&key.grain_type)
            .ok_or(GrainError::GrainNotFound)?;
        let (options, store) = match &moved_type {
            MovedType::Rust(factory) => (factory.options(), Arc::clone(factory.store())),
            #[cfg(feature = "beam-core")]
            MovedType::Beam(beam_type) => (beam_type.options, Arc::clone(&beam_type.store)),
        };
        self.check_shared_store(key, options)?;
        let is_durable = options.durability != DurabilityMode::None;
        let (source_store, body) = open_teleport_bundle(&state.state_bytes)?;
        if source_store != is_durable.then(|| cluster_store_key(store.store_id())) {
            return Err(GrainError::StoreMismatch {
                grain_type: key.grain_type.clone(),
                node: state.handoff_id.source.clone(),
            });
        }
        // The type may have been registered again since the mail was admitted.
        let requests = prefix.iter().filter(|env| env.is_request()).count();
        if requests > options.max_queued_requests.max(1) {
            return Err(GrainError::ActivationQueueFull);
        }

        let queue = MoveQueue::new(options.max_queued_requests);
        let (claim, replaced) = self
            .slots
            .claim_for_move_in(key, state.new_epoch, queue)
            .ok_or_else(later_activation_known)?;
        drop(replaced);
        let installing = Installing {
            host: Arc::clone(self),
            key: key.clone(),
            claim: Arc::new(claim),
            resident: None,
            committed: false,
        };

        // Cancelling this installation does not stop a store that is already fencing.
        let offered = state.new_epoch;
        let (mut installing, epoch) = self
            .storage_exec
            .run_async(&store, move |store| {
                let epoch = Self::fence_moved(store.as_ref(), &installing.key, options, offered)?;
                Ok((installing, epoch))
            })
            .await?;
        let loaded = decode_teleport_body(&body, epoch.as_u64(), state.schema)?;

        let (activated, ready) = oneshot::channel();
        let (resident, pid) = match &moved_type {
            MovedType::Rust(factory) => {
                let owned_pid = self.reserve_grain_pid(&key.grain_type)?;
                let pid = owned_pid.pid();
                let actor = factory.spawn_async_actor(
                    Arc::clone(self),
                    key.clone(),
                    AsyncBoot {
                        loaded: Some(loaded),
                        activated: Some(activated),
                        pid: Some(owned_pid),
                        ..AsyncBoot::at(epoch)
                    },
                )?;
                (ResidentHandle::Async(actor.start()), pid)
            }
            #[cfg(feature = "beam-core")]
            MovedType::Beam(beam_type) => {
                let actor =
                    self.start_moved_beam_grain(key.clone(), beam_type, epoch, loaded, activated)?;
                let pid = actor.pid;
                (ResidentHandle::Beam(actor), pid)
            }
        };
        installing.resident = Some(resident.clone());
        // The source retires its copy on success, so confirm only a grain that restored its
        // state and finished starting.
        ready.await.unwrap_or_else(|_| {
            Err(GrainError::HandoffFailed(
                "the grain stopped on the target node before it was ready".into(),
            ))
        })?;

        let member = cs.coord.local_member();
        let local = GrainResidence {
            pid,
            node_slot: member.node_slot,
            creation: member.creation,
            epoch,
            schema: options.schema,
        };
        let residence = ClusterGrainResidence::from_local_residence(member.node.clone(), local);
        let arrival = Arc::new(Arrival {
            claim: Arc::clone(&installing.claim),
            key: key.clone(),
            resident,
            residence: residence.clone(),
            store: is_durable.then_some(store),
            max_queued: options.max_queued_requests.max(1),
            settling: AtomicBool::new(false),
            mail: Mutex::default(),
        });
        // Another activation may have taken the fence while the grain started.
        self.check_arrival_fence(&arrival).await?;
        // Held across the commit: a tail frame that follows it at once waits for the prefix.
        let mut mail = lock(&arrival.mail);
        // Drops after everything unlocks.
        let mut replaced = None;
        let commit = || {
            let mut handoffs = lock(&cs.incoming_handoffs);
            let Some(handoff) = handoffs.get_mut(&state.handoff_id) else {
                return false;
            };
            if !matches!(handoff.stage, IncomingStage::Installing(_)) {
                return false;
            }
            handoff.last_frame = Instant::now();
            replaced = Some(core::mem::replace(
                &mut handoff.stage,
                IncomingStage::Installed(Arc::clone(&arrival)),
            ));
            true
        };
        let published = match &moved_type {
            MovedType::Rust(factory) => {
                let number = factory.registration().number;
                let is_current =
                    |now: &Arc<dyn AsyncTypeFactory>| now.registration().number == number;
                self.publish_if_current(&self.async_types, is_current, key, Some(local), commit)
            }
            #[cfg(feature = "beam-core")]
            MovedType::Beam(beam_type) => {
                let is_current =
                    |now: &crate::grain_beam::BeamGrainType| now.runs_as == beam_type.runs_as;
                self.publish_if_current(&self.beam.types, is_current, key, Some(local), commit)
            }
        }?;
        if !published {
            return Err(later_activation_known());
        }
        installing.committed = true;
        mail.next_seq = prefix.len() as u64;
        for forwarded in prefix {
            if let Some(env) = self.arrived_envelope(cs, forwarded) {
                arrival.deliver(self, &mut mail, env);
            }
        }
        drop(mail);
        drop(replaced);
        lock(&cs.handoff_hints).remove(key);
        Ok(residence)
    }

    /// Stop `resident`, an activation that moved here, with `reason`.
    fn evict_moved(&self, resident: &ResidentHandle, reason: &GrainError) {
        match resident {
            ResidentHandle::Async(handle) => {
                let _ = handle.mail.send(GrainEnvelope::EvictWithoutPassivate {
                    reason: reason.clone(),
                    done: None,
                });
            }
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => self.abandon_beam_handoff(actor, reason),
            ResidentHandle::Sync { .. } => {}
        }
    }

    /// The mail `forwarded` describes. Its reply goes back to the node it came from.
    fn arrived_envelope(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        forwarded: ForwardedGrainEnv,
    ) -> Option<GrainEnvelope> {
        let runtime = self.tokio_handle_opt();
        forwarded.into_envelope(|origin_node, forward_id| {
            let (reply, answer, ran_in) = ReplyResponder::new_routed(None);
            let cs = Arc::clone(cs);
            runtime?.spawn(async move {
                let resp = match answer.await.unwrap_or(Err(GrainError::GrainNotFound)) {
                    Ok(reply) => ClusterGrainRpcResp::CallOk {
                        reply: Bytes::from(reply),
                        residence: cs.routed_residence(lock(&ran_in).take()),
                    },
                    Err(err) => ClusterGrainRpcResp::Err(err),
                };
                cs.send_response(3, &origin_node, forward_id, &resp).await;
            });
            Some(reply)
        })
    }

    /// Queue envelope `seq` of the source's tail. One sent again after a lost answer is
    /// already queued. A grain with no room for it refuses it, and the source sends it again.
    fn accept_tail(
        self: &Arc<Self>,
        cs: &Arc<ClusterHostState>,
        arrival: &Arrival,
        seq: u64,
        envelope: &[u8],
    ) -> Result<(), GrainError> {
        let forwarded = ForwardedGrainEnv::decode_bytes(envelope)?;
        let mut mail = lock(&arrival.mail);
        if seq < mail.next_seq {
            return Ok(());
        }
        if mail.closed || seq != mail.next_seq {
            return Err(GrainError::HandoffFailed(format!(
                "forwarded envelope {seq} does not follow the tail"
            )));
        }
        if forwarded.is_request() && !arrival.has_room(self, &mail) {
            return Err(GrainError::ActivationQueueFull);
        }
        mail.next_seq += 1;
        if let Some(env) = self.arrived_envelope(cs, forwarded) {
            arrival.deliver(self, &mut mail, env);
        }
        Ok(())
    }

    /// The source has no more mail: open the grain to this node's callers. Mail may have
    /// arrived that the source does not count, because it did not get the answer.
    fn complete_tail(
        self: &Arc<Self>,
        cs: &ClusterHostState,
        id: &HandoffId,
        forwarded_count: u64,
    ) -> Result<(), GrainError> {
        let Some(arrival) = cs.arrival(id) else {
            return match lock(&cs.incoming_handoffs).get(id).map(|h| &h.stage) {
                Some(IncomingStage::Done(Ok(_))) => Ok(()),
                Some(IncomingStage::Done(Err(NotOpened::Evicted(err)))) => Err(err.clone()),
                _ => Err(GrainError::HandoffFailed(format!(
                    "handoff {id} has no tail to complete"
                ))),
            };
        };
        let received = lock(&arrival.mail).next_seq;
        if received < forwarded_count {
            return Err(GrainError::HandoffFailed(format!(
                "the tail of handoff {id} has {forwarded_count} envelopes, received {received}"
            )));
        }
        self.open_arrival(&arrival);
        // The sweep may have evicted it since it was looked up.
        if let Some(err) = lock(&arrival.mail).evicted.clone() {
            return Err(err);
        }
        cs.finish_handoff(id, Ok(arrival.residence.clone()));
        Ok(())
    }

    /// Make the arrived grain its slot's resident, behind the mail held there. If it has
    /// stopped, its successor gets the mail instead.
    fn open_arrival(self: &Arc<Self>, arrival: &Arc<Arrival>) {
        let Arrival {
            key,
            resident,
            residence,
            ..
        } = &**arrival;
        let (opened, merges) = {
            let mut mail = lock(&arrival.mail);
            if mail.closed {
                return;
            }
            mail.closed = true;
            // Callers cannot refill the slot's queue between its last drain and the opening,
            // so the grain takes at most one such queue beyond its own limit.
            let _opening = self
                .opening_moves
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            let opened = loop {
                let stopped = !mail.refused.is_empty() || arrival.has_stopped(self);
                match arrival
                    .claim
                    .publish_or_take(residence.epoch, resident, stopped)
                {
                    MoveIn::Opened(waiters) => break Some(waiters),
                    MoveIn::Stopped => break None,
                    MoveIn::Held(held) => {
                        for env in held {
                            arrival.deliver(self, &mut mail, env);
                        }
                    }
                }
            };
            (opened, core::mem::take(&mut mail.merges))
        };
        if opened.is_some() {
            drop(opened);
            // Retires the grain if its type was registered again since it was installed.
            let opened = vec![(key.clone(), residence.epoch, resident.clone())];
            self.request_passivations(opened, 0, false);
        } else if let Some(runtime) = self.tokio_handle_opt() {
            let host = Arc::clone(self);
            let arrival = Arc::clone(arrival);
            runtime.spawn(async move { host.succeed_arrival(&arrival).await });
        }
        for merge in merges {
            if let GrainEnvelope::MergeBranches { done, activate, .. } = merge {
                self.reroute_merge(key, done, activate);
            }
        }
    }

    /// Start the successor of an arrived grain that stopped before its slot opened. The slot
    /// stays closed until the successor has, in order, the mail the grain left, the mail that
    /// came too late for it, and the mail held there.
    async fn succeed_arrival(self: &Arc<Self>, arrival: &Arrival) {
        while !arrival.has_ended(self) && !self.is_stopped() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        if let Err(GrainError::StaleEpoch(_)) = self.check_arrival_fence(arrival).await {
            // It runs elsewhere.
            self.give_up_arrival(arrival);
            return;
        }
        let refused = core::mem::take(&mut lock(&arrival.mail).refused);
        let Some((claim, mut left, held)) = arrival.claim.succeed() else {
            return;
        };
        left.extend(refused);
        left.extend(held);
        match &arrival.resident {
            ResidentHandle::Async(handle) => {
                let from = handle.id(&arrival.key);
                self.hand_on_async(&from, Some(claim), left).await;
            }
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(_) => {
                let host = Arc::clone(self);
                let key = arrival.key.clone();
                self.spawn_blocking_io(move || host.hand_on_beam(&key, Some(claim), left));
            }
            ResidentHandle::Sync { .. } => {}
        }
    }

    /// Free the slot of an arrived grain, and route the mail that waits for it again.
    fn give_up_arrival(self: &Arc<Self>, arrival: &Arrival) {
        let (freed, mut left, held) = match arrival.claim.succeed() {
            Some((claim, left, held)) => (Some(claim), left, held),
            None => (None, Vec::new(), Vec::new()),
        };
        {
            let mut mail = lock(&arrival.mail);
            mail.closed = true;
            left.append(&mut mail.refused);
            left.append(&mut mail.merges);
        }
        left.extend(held);
        drop(freed);
        self.dispatch_mail_again(&arrival.key, left);
    }

    /// Whether a durable arrival still holds its fence.
    async fn check_arrival_fence(&self, arrival: &Arrival) -> Result<(), GrainError> {
        let Some(store) = &arrival.store else {
            return Ok(());
        };
        let key = arrival.key.clone();
        let epoch = arrival.residence.epoch.as_u64();
        let probe = move |store: Arc<dyn GrainStorageAdapter>| {
            Ok(store.append_journal(&key, epoch, &[])?)
        };
        self.storage_exec.run_async(store, probe).await
    }

    /// Finish the arrival of a grain whose source went away before its tail was complete. A
    /// durable grain opens if it still holds its fence. Nothing fences one without
    /// durability, so it opens only once the source's incarnation has left the ring.
    async fn settle_arrival(
        self: &Arc<Self>,
        cs: &ClusterHostState,
        id: &HandoffId,
        arrival: &Arc<Arrival>,
    ) {
        if arrival.settling.swap(true, Ordering::AcqRel) {
            return;
        }
        let source_lives = if arrival.store.is_none() {
            self.refresh_connected_ring_members().await;
            cs.coord
                .current_ring()
                .contains_incarnation(&id.source, id.creation)
        } else {
            false
        };
        let mut outcome = Ok(arrival.residence.clone());
        match self.check_arrival_fence(arrival).await {
            Ok(()) if !source_lives => self.open_arrival(arrival),
            Err(err @ GrainError::StaleEpoch(_)) => {
                let evicts = {
                    let mut mail = lock(&arrival.mail);
                    let evicts = !core::mem::replace(&mut mail.closed, true);
                    if evicts {
                        mail.evicted = Some(err.clone());
                    }
                    evicts
                };
                if evicts {
                    self.evict_moved(&arrival.resident, &err);
                    let epoch = arrival.residence.epoch;
                    self.directory
                        .invalidate_if_epoch_at_most(&arrival.key, epoch);
                    lock(&self.reminders).clear_for_key(&arrival.key);
                    self.give_up_arrival(arrival);
                    outcome = Err(NotOpened::Evicted(err));
                }
            }
            // The source still has the tail, or the store could not answer: ask again later.
            _ => {
                tokio::time::sleep(SETTLE_PAUSE).await;
                arrival.settling.store(false, Ordering::Release);
                return;
            }
        }
        cs.finish_handoff(id, outcome);
    }

    /// Settle what other nodes left unfinished: transfers and arrivals whose source went
    /// away, and forwarded calls that get no reply any more.
    pub(super) fn sweep_handoffs(self: &Arc<Self>, cs: &Arc<ClusterHostState>) {
        let connected: HashSet<NodeName> = cs.core_node.cluster_members().into_iter().collect();
        cs.expire_forwarded_calls(&connected);
        let mut abandoned = Vec::new();
        let mut dropped = Vec::new();
        lock(&cs.incoming_handoffs).retain(|id, handoff| {
            let idle = handoff.last_frame.elapsed();
            let source_gone = idle >= HANDOFF_QUIET || !connected.contains(&id.source);
            let lost = match &handoff.stage {
                IncomingStage::Receiving(..) => idle >= HANDOFF_QUIET,
                // Nobody waits for the grain to start any more.
                IncomingStage::Installing(cancel) => cancel.is_closed() || source_gone,
                IncomingStage::Installed(arrival) => {
                    if source_gone {
                        abandoned.push((id.clone(), Arc::clone(arrival)));
                    }
                    false
                }
                IncomingStage::Done(_) => return idle < HANDOFF_RETENTION,
            };
            if lost {
                dropped.push(handoff.finish(Err(NotOpened::NotInstalled)));
            }
            true
        });
        drop(dropped);
        let Some(runtime) = self.tokio_handle_opt() else {
            return;
        };
        for (id, arrival) in abandoned {
            let host = Arc::clone(self);
            let cs = Arc::clone(cs);
            runtime.spawn(async move { host.settle_arrival(&cs, &id, &arrival).await });
        }
    }

    /// Cancel the handoffs into this node as it stops. A grain already installed becomes an
    /// ordinary resident, and stops like one.
    pub(super) fn close_incoming_handoffs(self: &Arc<Self>) {
        let Some(cs) = self.cluster_host_state() else {
            return;
        };
        let handoffs = core::mem::take(&mut *lock(&cs.incoming_handoffs));
        for handoff in handoffs.into_values() {
            if let IncomingStage::Installed(arrival) = handoff.stage {
                self.open_arrival(&arrival);
            }
        }
    }

    /// Dispatch `mail`, which reached an activation of `key` that no longer serves it, as new
    /// calls, casts and merges of `key`. One task dispatches it in order, each answered
    /// before the next goes. A cast waits for room in a full queue.
    pub(crate) fn dispatch_mail_again(self: &Arc<Self>, key: &GrainKey, mail: Vec<GrainEnvelope>) {
        if mail.is_empty() {
            return;
        }
        let Some(rt) = self.tokio_handle_opt().filter(|_| !self.is_stopped()) else {
            for env in mail {
                abort_envelope(env, &GrainError::GrainNotFound);
            }
            return;
        };
        let host = Arc::clone(self);
        let key = key.clone();
        rt.spawn(async move {
            for env in mail {
                match env {
                    GrainEnvelope::Call {
                        chain_id,
                        request_id,
                        payload,
                        reply,
                    } => {
                        let ran = match host.cluster_host_state() {
                            Some(cs) => {
                                let op = RoutedOp::Call {
                                    chain_id,
                                    request_id,
                                    deadline: reply.deadline(),
                                    payload,
                                };
                                let ran = host.route_clustered_call(&cs, &key, op).await;
                                ran.map(|(answer, residence)| {
                                    cs.note_remote_run(&reply, residence);
                                    answer
                                })
                            }
                            None => {
                                host.dispatch_async_call(
                                    &key,
                                    Some(chain_id),
                                    request_id,
                                    payload,
                                    reply.deadline(),
                                )
                                .await
                            }
                        };
                        reply.resolve(ran);
                    }
                    GrainEnvelope::Cast { chain_id, payload } => {
                        host.dispatch_cast_again(&key, chain_id, payload).await;
                    }
                    GrainEnvelope::MergeBranches { done, activate, .. } => {
                        done.resolve(host.route_merge_again(&key, activate).await);
                    }
                    other => abort_envelope(other, &GrainError::GrainNotFound),
                }
            }
        });
    }

    /// Send a cast that this node had accepted, waiting for room in a full queue.
    async fn dispatch_cast_again(
        self: &Arc<Self>,
        key: &GrainKey,
        chain_id: Option<ChainId>,
        payload: Vec<u8>,
    ) {
        let give_up = Instant::now() + FORWARDED_CALL_TIMEOUT;
        loop {
            match self
                .dispatch_polyglot_cast_await(key, chain_id, payload.clone())
                .await
            {
                Ok(()) => return,
                Err(GrainError::ActivationQueueFull)
                    if Instant::now() < give_up && !self.is_stopped() =>
                {
                    tokio::time::sleep(QUEUE_FULL_PAUSE).await;
                }
                Err(err) => return warn_lost_cast(key, &err),
            }
        }
    }
}

/// Count mail sent ahead of its grain against the `room` left for it.
fn admit_prefix(envelope: &[u8], room: &mut usize) -> Result<(), GrainError> {
    if ForwardedGrainEnv::decode_bytes(envelope)?.is_request() {
        *room = room.checked_sub(1).ok_or(GrainError::ActivationQueueFull)?;
    }
    Ok(())
}

/// Report a cast that its grain's node accepted and then could not deliver.
fn warn_lost_cast(key: &GrainKey, err: &GrainError) {
    #[cfg(feature = "logging")]
    tracing::warn!(
        grain_type = key.grain_type.as_str(),
        error = %err,
        "a cast accepted while its grain moved could not be delivered"
    );
    #[cfg(not(feature = "logging"))]
    let _ = (key, err);
}

fn later_activation_known() -> GrainError {
    GrainError::HandoffFailed("the target node knows a later activation of the grain".into())
}

// ============================================================================
// Source
// ============================================================================

/// A frozen grain's state, and what it ran under.
struct FrozenState {
    from_epoch: GrainEpoch,
    /// The state as the target's activation starts from it, one epoch up.
    snapshot: SnapshotRecord,
    options: GrainOptions,
    store: Arc<dyn GrainStorageAdapter>,
    code_hash: Option<[u8; 32]>,
}

impl FrozenState {
    fn is_durable(&self) -> bool {
        self.options.durability != DurabilityMode::None
    }

    /// Store a durable grain's state and move its fence to the next epoch, in one step.
    async fn store(&self, host: &GrainHost, key: &GrainKey) -> Result<(), GrainError> {
        if !self.is_durable() {
            return Ok(());
        }
        let key = key.clone();
        let from = self.from_epoch.as_u64();
        let snapshot = self.snapshot.clone();
        let write = move |store: Arc<dyn GrainStorageAdapter>| {
            Ok(store.fence_bump_and_snapshot_if_epoch(
                &key,
                from,
                snapshot.epoch,
                snapshot.last_turn_seq,
                &snapshot,
            )?)
        };
        host.storage_exec.run_async(&self.store, write).await
    }

    /// Save a durable grain that could not resume, with its fence where it is.
    async fn save(&self, host: &GrainHost, key: &GrainKey) -> Result<(), GrainError> {
        if !self.is_durable() {
            return Ok(());
        }
        let key = key.clone();
        let snapshot = self.unmoved_snapshot();
        let write = move |store: Arc<dyn GrainStorageAdapter>| {
            Ok(store.put_snapshot(&key, snapshot.epoch, &snapshot, snapshot.last_turn_seq)?)
        };
        host.storage_exec.run_async(&self.store, write).await
    }

    /// The state at the epoch the grain was frozen at.
    fn unmoved_snapshot(&self) -> SnapshotRecord {
        SnapshotRecord {
            epoch: self.from_epoch.as_u64(),
            ..self.snapshot.clone()
        }
    }

    /// Whether the store's fence is still where this grain holds it.
    async fn holds_fence(&self, host: &GrainHost, key: &GrainKey) -> bool {
        let key = key.clone();
        let read = move |store: Arc<dyn GrainStorageAdapter>| Ok(store.current_epoch(&key)?);
        let current = host.storage_exec.run_async(&self.store, read).await;
        current == Ok(self.from_epoch.as_u64())
    }
}

/// Where a move that failed left the grain.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unmoved {
    /// The target does not have it, and this activation still holds its fence.
    Held,
    /// The target does not have it. Its state is stored, behind the fence meant for the
    /// target.
    Stored,
    /// Another activation has taken its fence.
    Fenced,
    /// The target may have it.
    Unknown,
}

/// The source's side of one handoff.
struct Outgoing<'a> {
    host: &'a Arc<GrainHost>,
    cs: &'a Arc<ClusterHostState>,
    key: &'a GrainKey,
    target: &'a NodeName,
    id: HandoffId,
    /// Envelopes forwarded so far.
    forwarded: u64,
    /// The mail sent before the target installed the grain. It keeps its places in the
    /// grain's mailbox until then.
    prefix: Vec<(ForwardedGrainEnv, Option<MailSlot>)>,
    /// Passivation requests that found the grain moving, answered with the outcome: whether
    /// each is forced, its time, and who waits for it.
    passivations: Vec<(bool, u64, ReplyResponder)>,
    /// Why the tail could not reach the target.
    tail_failed: Option<GrainError>,
}

impl<'a> Outgoing<'a> {
    fn new(
        host: &'a Arc<GrainHost>,
        cs: &'a Arc<ClusterHostState>,
        key: &'a GrainKey,
        target: &'a NodeName,
    ) -> Self {
        let source = cs.coord.local_member();
        Self {
            host,
            cs,
            key,
            target,
            id: HandoffId {
                source: source.node.clone(),
                creation: source.creation,
                seq: host.bump_seq(),
            },
            forwarded: 0,
            prefix: Vec::new(),
            passivations: Vec::new(),
            tail_failed: None,
        }
    }

    /// Send `frame`. `Err` means that no answer came.
    async fn send(&self, frame: HandoffFrame) -> Result<ClusterGrainRpcResp, GrainError> {
        self.host
            .send_handoff_frame(self.cs, self.target, frame)
            .await
    }

    /// Send `frame`, which the target only accepts or refuses.
    async fn send_accepted(&self, frame: HandoffFrame) -> Result<(), GrainError> {
        match self.send(frame).await? {
            ClusterGrainRpcResp::Err(err) => Err(err),
            _ => Ok(()),
        }
    }

    /// [`Self::send`] for a frame the target takes any number of times.
    async fn send_repeatable(
        &self,
        frame: HandoffFrame,
    ) -> Result<ClusterGrainRpcResp, GrainError> {
        let mut attempt = 1;
        loop {
            match self.send(frame.clone()).await {
                Err(_) if attempt < FRAME_ATTEMPTS => attempt += 1,
                answer => return answer,
            }
        }
    }

    /// Send `frame`, mail for the installed grain, until the grain has room for it.
    async fn send_mail(&self, frame: HandoffFrame) -> Result<(), GrainError> {
        let give_up = Instant::now() + FORWARDED_CALL_TIMEOUT;
        loop {
            match self.send_repeatable(frame.clone()).await? {
                ClusterGrainRpcResp::Err(GrainError::ActivationQueueFull)
                    if Instant::now() < give_up =>
                {
                    tokio::time::sleep(QUEUE_FULL_PAUSE).await;
                }
                ClusterGrainRpcResp::Err(err) => return Err(err),
                _ => return Ok(()),
            }
        }
    }

    fn forwarded_frame(&self, env: &ForwardedGrainEnv) -> Result<HandoffFrame, GrainError> {
        Ok(HandoffFrame::ForwardedEnvelope {
            handoff_id: self.id.clone(),
            seq: self.forwarded,
            envelope_bytes: env.encode_bytes()?,
        })
    }

    /// `env` as it travels to the target, its caller registered to get the target's answer.
    /// Control mail stays here.
    fn forward(&mut self, env: GrainEnvelope, installed: bool) -> Option<ForwardedGrainEnv> {
        let wait = |reply| {
            let forward_id = self.host.bump_seq();
            let call = ForwardedCall {
                reply,
                target: self.target.clone(),
                since: installed.then(Instant::now),
            };
            lock(&self.cs.forwarded_calls).insert(forward_id, call);
            (self.id.source.as_str().to_owned(), forward_id)
        };
        match env {
            GrainEnvelope::Call {
                chain_id,
                request_id,
                payload,
                reply,
            } => {
                let (origin_node, forward_id) = wait(reply);
                Some(ForwardedGrainEnv::Call {
                    origin_node,
                    forward_id,
                    chain_id: chain_id.as_u128(),
                    request_id: request_id.map(RequestId::as_u128),
                    payload: Bytes::from(payload),
                })
            }
            GrainEnvelope::Cast { chain_id, payload } => Some(ForwardedGrainEnv::Cast {
                chain_id: chain_id.map(ChainId::as_u128),
                payload: Bytes::from(payload),
            }),
            GrainEnvelope::MergeBranches { done, activate, .. } => {
                let (origin_node, forward_id) = wait(done);
                Some(ForwardedGrainEnv::Merge {
                    origin_node,
                    forward_id,
                    activate,
                })
            }
            GrainEnvelope::PassivateIfIdle {
                force,
                now_mono_ms,
                expected_epoch: _,
                done,
            } => {
                self.passivations
                    .extend(done.map(|done| (force, now_mono_ms, done)));
                None
            }
            // A reminder stays armed for whichever node has the grain. A local call cannot
            // leave its node.
            other => {
                let moving = GrainError::HandoffFailed("the grain was moving".into());
                abort_envelope(other, &moving);
                None
            }
        }
    }

    /// The mail `forwarded` was made from, unless it has been answered.
    fn reclaim(&self, forwarded: ForwardedGrainEnv) -> Option<GrainEnvelope> {
        forwarded.into_envelope(|_, forward_id| self.cs.take_forwarded(forward_id))
    }

    /// Stream `frozen` to the target, then the mail `waiting` returns, and have the target
    /// install the grain. A durable grain's fence moves once the target has all its state.
    /// `waiting` gets how many requests the target may take with the grain.
    async fn transfer(
        &mut self,
        frozen: &FrozenState,
        waiting: impl FnOnce(usize) -> Vec<QueuedMail>,
    ) -> Result<ClusterGrainResidence, (GrainError, Unmoved)> {
        if let Err(failed) = self.prepare(frozen, waiting).await {
            // The target need not wait for the rest. The grain resumes without its answer.
            self.settle_in_background(Unsettled::Failed);
            return Err(failed);
        }
        let refused = if frozen.is_durable() {
            Unmoved::Stored
        } else {
            Unmoved::Held
        };
        let flushed = HandoffFrame::HandoffFlushed {
            handoff_id: self.id.clone(),
            key: self.key.clone(),
            new_epoch: GrainEpoch(frozen.snapshot.epoch),
            forwarded_count: self.forwarded,
        };
        let residence = match self.send(flushed).await {
            Ok(ClusterGrainRpcResp::HandoffInstalled(residence)) => residence,
            Ok(ClusterGrainRpcResp::Err(err)) => return Err((err, refused)),
            Ok(other) => {
                let err = format!("target did not confirm the handoff, got {other:?}");
                self.settle_in_background(Unsettled::Unknown);
                return Err((GrainError::HandoffFailed(err), Unmoved::Unknown));
            }
            // The answer was lost: cancel the handoff, and learn whether that came too late.
            Err(lost) => {
                let abort = HandoffFrame::AbortHandoff {
                    handoff_id: self.id.clone(),
                };
                match self.send_repeatable(abort).await {
                    Ok(ClusterGrainRpcResp::HandoffInstalled(residence)) => residence,
                    Ok(ClusterGrainRpcResp::Wire(None)) => return Err((lost, refused)),
                    _ => {
                        self.settle_in_background(Unsettled::Unknown);
                        return Err((lost, Unmoved::Unknown));
                    }
                }
            }
        };
        let mut calls = lock(&self.cs.forwarded_calls);
        for (env, _) in self.prefix.drain(..) {
            if let ForwardedGrainEnv::Call { forward_id, .. }
            | ForwardedGrainEnv::Merge { forward_id, .. } = env
                && let Some(call) = calls.get_mut(&forward_id)
            {
                call.since = Some(Instant::now());
            }
        }
        drop(calls);
        Ok(self.cs.coord.localize(residence))
    }

    /// Get the target ready to install the grain.
    async fn prepare(
        &mut self,
        frozen: &FrozenState,
        waiting: impl FnOnce(usize) -> Vec<QueuedMail>,
    ) -> Result<(), (GrainError, Unmoved)> {
        self.send_state(frozen)
            .await
            .map_err(|err| (err, Unmoved::Held))?;
        if let Err(err) = frozen.store(self.host, self.key).await {
            let stale = matches!(err, GrainError::StaleEpoch(_));
            let held = !stale && frozen.holds_fence(self.host, self.key).await;
            let left = if held { Unmoved::Held } else { Unmoved::Fenced };
            return Err((err, left));
        }
        let unmoved = if frozen.is_durable() {
            Unmoved::Stored
        } else {
            Unmoved::Held
        };
        for QueuedMail { env, slot } in waiting(frozen.options.max_queued_requests.max(1)) {
            if let Some(forwarded) = self.forward(env, false) {
                self.prefix.push((forwarded, slot));
            }
        }
        for (env, _) in &self.prefix {
            let sent = match self.forwarded_frame(env) {
                Ok(frame) => self.send_accepted(frame).await,
                Err(err) => Err(err),
            };
            sent.map_err(|err| (err, unmoved))?;
            self.forwarded += 1;
        }
        Ok(())
    }

    async fn send_state(&self, frozen: &FrozenState) -> Result<(), GrainError> {
        // Activations arm their stored reminders here, so the scheduler knows them all.
        let reminders = lock(&self.host.reminders).reminders_for_key(self.key);
        let store = frozen
            .is_durable()
            .then(|| cluster_store_key(frozen.store.store_id()));
        let bundle = encode_teleport_bundle(store, &frozen.snapshot, reminders)?;
        let too_large = |_| GrainError::HandoffFailed("the grain's state is too large".into());
        let total_state_bytes = u32::try_from(bundle.len()).map_err(too_large)?;
        let total_chunks =
            u32::try_from(bundle.len().div_ceil(MAX_TELEPORT_CHUNK_BYTES)).map_err(too_large)?;
        self.send_accepted(HandoffFrame::BeginHandoff {
            handoff_id: self.id.clone(),
            key: self.key.clone(),
            from_epoch: frozen.from_epoch,
            new_epoch: GrainEpoch(frozen.snapshot.epoch),
            schema: frozen.snapshot.schema,
            payload_kind: SnapshotPayloadKind::OpaqueBytes,
            total_state_bytes,
            total_chunks,
            code_blake3_hash: frozen.code_hash,
        })
        .await?;
        for (chunk_idx, chunk) in (0..).zip(bundle.chunks(MAX_TELEPORT_CHUNK_BYTES)) {
            self.send_accepted(HandoffFrame::StateChunk {
                handoff_id: self.id.clone(),
                chunk_idx,
                data: chunk.to_vec(),
            })
            .await?;
        }
        Ok(())
    }

    /// Stream `mail` to the installed grain. Once one could not be delivered, so that the move
    /// fails, it and all later calls fail, casts are lost, and merges are routed again.
    async fn send_tail(&mut self, mail: Vec<GrainEnvelope>) {
        for env in mail {
            let Some(forwarded) = self.forward(env, true) else {
                continue;
            };
            if self.tail_failed.is_none() {
                let sent = match self.forwarded_frame(&forwarded) {
                    Ok(frame) => self.send_mail(frame).await,
                    Err(err) => Err(err),
                };
                match sent {
                    Ok(()) => self.forwarded += 1,
                    Err(err) => self.tail_failed = Some(err),
                }
            }
            if let Some(err) = &self.tail_failed {
                match self.reclaim(forwarded) {
                    Some(GrainEnvelope::MergeBranches { done, activate, .. }) => {
                        self.host.reroute_merge(self.key, done, activate);
                    }
                    Some(env) => abort_envelope(env, err),
                    None => {}
                }
            }
        }
    }

    /// After the target installed the grain and this node's slot started to hold its mail:
    /// send the rest of the mail, `tail` first, and point this node's callers at the target.
    ///
    /// # Errors
    ///
    /// Returns why mail could not be delivered, or why the target did not confirm that it
    /// has all of it. The grain runs there either way.
    async fn finish(
        mut self,
        tail: Vec<GrainEnvelope>,
        residence: &ClusterGrainResidence,
    ) -> Result<(), GrainError> {
        self.send_tail(tail).await;
        let late = self.host.slots.take_held_mail(self.key);
        self.send_tail(late).await;

        self.host.point_callers_at(self.cs, self.key, residence);
        // From here on this node's callers go to the target, which holds their mail until
        // the tail is complete.
        let last = self.host.slots.finish_moving_out(self.key);
        self.send_tail(last).await;

        // Also after mail was lost: the target waits for this to open the grain.
        let complete = HandoffFrame::TailComplete {
            handoff_id: self.id.clone(),
            forwarded_count: self.forwarded,
        };
        let confirmed = match self.send_repeatable(complete).await {
            Ok(ClusterGrainRpcResp::Err(err)) => Err(err),
            Ok(_) => Ok(()),
            Err(lost) => {
                self.settle_in_background(Unsettled::Installed);
                Err(lost)
            }
        };
        let outcome = self
            .tail_failed
            .take()
            .map_or(confirmed, Err)
            .map_err(|err| {
                GrainError::HandoffFailed(format!(
                    "the grain moved to {}, but handing over its mail failed: {err}",
                    self.target
                ))
            });
        self.answer_passivations(&outcome);
        outcome
    }

    /// Answer `waiting`, who asked the moving grain to passivate, with the move's outcome.
    #[cfg(feature = "beam-core")]
    fn hold_passivations(&mut self, waiting: Vec<ReplyResponder>) {
        self.passivations
            .extend(waiting.into_iter().map(|done| (true, 0, done)));
    }

    /// Answer the passivation requests that found the grain moving.
    fn answer_passivations(&mut self, outcome: &Result<(), GrainError>) {
        for (_, _, done) in self.passivations.drain(..) {
            done.resolve(outcome.clone().map(|()| Vec::new()));
        }
    }

    /// Keep asking the target until it answers, so that it does not wait for this handoff
    /// for good. It stops once the target has left the cluster or this host stops.
    fn settle_in_background(&self, unsettled: Unsettled) {
        let Some(runtime) = self.host.tokio_handle_opt() else {
            return;
        };
        let host = Arc::downgrade(self.host);
        let cs = Arc::downgrade(self.cs);
        let key = self.key.clone();
        let target = self.target.clone();
        let id = self.id.clone();
        let forwarded_count = self.forwarded;
        runtime.spawn(async move {
            let mut installed = unsettled == Unsettled::Installed;
            let mut attempts = 0;
            while let (Some(host), Some(cs)) = (host.upgrade(), cs.upgrade())
                && !host.is_stopped()
            {
                let handoff_id = id.clone();
                let frame = if installed {
                    HandoffFrame::TailComplete {
                        handoff_id,
                        forwarded_count,
                    }
                } else {
                    HandoffFrame::AbortHandoff { handoff_id }
                };
                match host.send_handoff_frame(&cs, &target, frame).await {
                    Ok(ClusterGrainRpcResp::HandoffInstalled(residence)) if !installed => {
                        let residence = cs.coord.localize(residence);
                        host.point_callers_at(&cs, &key, &residence);
                        installed = true;
                        continue;
                    }
                    Ok(_) => return,
                    Err(_) => {}
                }
                attempts += 1;
                // A target that has not installed the grain drops the handoff by itself.
                let gives_up = unsettled == Unsettled::Failed && attempts >= FRAME_ATTEMPTS;
                let ring = cs.coord.current_ring();
                let in_ring = ring.members().iter().any(|m| m.node == target);
                if gives_up || !(in_ring || cs.core_node.cluster_members().contains(&target)) {
                    return;
                }
                drop((host, cs));
                tokio::time::sleep(SETTLE_PAUSE).await;
            }
        });
    }

    /// Answer `mail` after a failed move that `left` the grain without its activation here.
    /// Returns the casts to dispatch again: none if the target may have run them.
    fn settle_unmoved(
        &mut self,
        mail: Vec<GrainEnvelope>,
        err: &GrainError,
        left: Unmoved,
    ) -> Vec<GrainEnvelope> {
        let mut again = Vec::new();
        for env in mail {
            match env {
                GrainEnvelope::MergeBranches { done, activate, .. } => {
                    self.host.reroute_merge(self.key, done, activate);
                }
                cast @ GrainEnvelope::Cast { .. } if left != Unmoved::Unknown => again.push(cast),
                GrainEnvelope::PassivateIfIdle {
                    force,
                    now_mono_ms,
                    expected_epoch: _,
                    done: Some(done),
                } => self.passivations.push((force, now_mono_ms, done)),
                env => abort_envelope(env, err),
            }
        }
        self.answer_passivations(&Err(err.clone()));
        again
    }

    /// The mail sent before the failed move, taken back.
    fn take_prefix(&mut self) -> Vec<QueuedMail> {
        let prefix = core::mem::take(&mut self.prefix);
        prefix
            .into_iter()
            .filter_map(|(env, slot)| {
                let env = self.reclaim(env)?;
                Some(QueuedMail { env, slot })
            })
            .collect()
    }
}

/// How far a handoff got that its target may still wait for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsettled {
    /// It failed before the target could install the grain.
    Failed,
    /// The target may have installed the grain.
    Unknown,
    /// The target installed the grain and may wait for the end of its mail.
    Installed,
}

/// The epoch after `epoch`, which a moved grain runs at.
fn next_epoch(epoch: GrainEpoch) -> Result<u64, GrainError> {
    epoch
        .as_u64()
        .checked_add(1)
        .ok_or_else(|| GrainError::HandoffFailed("the grain's epochs are exhausted".into()))
}

impl GrainHost {
    /// Send `frame` to `target`. `Err` means that no answer came.
    async fn send_handoff_frame(
        &self,
        cs: &Arc<ClusterHostState>,
        target: &NodeName,
        frame: HandoffFrame,
    ) -> Result<ClusterGrainRpcResp, GrainError> {
        #[cfg(test)]
        let fate = {
            let hook = lock(&cs.frame_hook).clone();
            hook.map_or(Fate::Arrives, |hook| hook(&frame))
        };
        #[cfg(test)]
        if fate == Fate::Lost {
            return Err(GrainError::HandoffFailed("the frame was lost".into()));
        }
        let wire = Bytes::from(GrainWireMessage::Handoff(frame).encode_etf()?);
        let req = ClusterGrainRpcReq::Wire(wire);
        let answer = self
            .send_cluster_rpc(cs, target, &req, HANDOFF_FRAME_TIMEOUT)
            .await;
        #[cfg(test)]
        if fate == Fate::AnswerLost {
            return Err(GrainError::HandoffFailed("the answer was lost".into()));
        }
        answer.map_err(|err| match err {
            GrainError::CallTimedOut => {
                GrainError::HandoffFailed(format!("node {target} did not answer in time"))
            }
            err => err,
        })
    }

    /// Send this node's callers of `key` to `residence`, where it moved.
    fn point_callers_at(
        &self,
        cs: &Arc<ClusterHostState>,
        key: &GrainKey,
        residence: &ClusterGrainResidence,
    ) {
        self.directory
            .insert_or_adopt(key.clone(), residence.to_local_residence());
        let moved = GrainCacheHint::GrainMoved {
            key: key.clone(),
            new_node: residence.node.clone(),
            new_node_slot: residence.node_slot,
            new_creation: residence.creation,
            new_pid: residence.pid,
            new_epoch: residence.epoch,
            schema: residence.schema,
        };
        self.publish_handoff_hint(cs, key, moved);
    }

    /// Drain every locally hosted live main copy (async or BEAM, single-activation, not a
    /// minority branch) onto `target_node` via live chunked teleportation
    /// (`features = ["grains", "cluster", "tokio"]`). Sync grains are not drained. Returns
    /// how many grains moved; one that stops before its turn comes is skipped.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if cluster routing is inactive or a grain fails to move, which
    /// ends the drain. If grains moved before it, the error is a
    /// [`GrainError::HandoffFailed`] that says how many: they stay on `target_node`.
    pub async fn drain_local_grains_to(
        self: &Arc<Self>,
        target_node: &NodeName,
    ) -> Result<usize, GrainError> {
        let is_main_copy = |handle: &ResidentHandle| match handle {
            ResidentHandle::Async(h) => h.branch.is_none() && !h.mail.is_closed(),
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(a) => a.branch.is_none(),
            ResidentHandle::Sync { .. } => false,
        };
        // Branch activations are not main copies: their state stays in the stored branch.
        let mut residents = self.slots.snapshot_residents();
        residents.retain(|(_, _, handle)| is_main_copy(handle));
        let total = residents.len();
        let mut count = 0usize;
        for (key, ..) in residents {
            let runs_here = || {
                self.slots
                    .lookup_resident(&key)
                    .is_some_and(|(_, handle)| is_main_copy(&handle))
            };
            if !runs_here() {
                continue;
            }
            match self.migrate_grain_to(&key, target_node).await {
                Ok(_) => count += 1,
                Err(GrainError::HandoffFailed(why)) if why == NOT_HOSTED_HERE => {}
                Err(err) if count == 0 => return Err(err),
                Err(err) => {
                    return Err(GrainError::HandoffFailed(format!(
                        "moved {count} of {total} grains, then {key:?} failed: {err}"
                    )));
                }
            }
        }
        Ok(count)
    }

    /// Live-teleport a resident grain to `target_node` in `<= 64 KiB` [`HandoffFrame`] chunks.
    /// The grain runs the mail that reached it here, in order, before the mail of callers that
    /// already know its new home, and this node keeps a hint that sends its callers there.
    ///
    /// `target_node` confirms the move only after the grain has restored its state and finished
    /// starting, for a Rust grain its `on_activate`. A start slower than five seconds is
    /// cancelled and fails the move, as does a grain that does not pause for the move within
    /// five seconds. A Rust grain then keeps running, and a BEAM grain stops and starts again
    /// from storage on its next call.
    ///
    /// A move that fails before `target_node` has the grain leaves it here. It resumes with its
    /// state and its mail, a BEAM grain in a new process. If it is durable and its stored fence
    /// has already moved, it starts again from its stored state instead: the casts that were
    /// waiting run first, and the calls get the error.
    ///
    /// The target fences a grain without durability before it starts there, so when both nodes
    /// share a store and the grain then fails to start, the copy resumed here stops, losing its
    /// state, at its next reminder change. If `target_node` stops answering before it says
    /// whether it has the grain, the grain is not resumed here, the waiting calls get the
    /// error, and no waiting cast is sent again, since the target may have run it.
    ///
    /// Each frame waits up to five seconds for the target's reply; the move as a whole has no
    /// deadline, so a large state takes as long as its frames do.
    ///
    /// The move runs on the VM's runtime to its outcome even if this future is dropped or the
    /// runtime polling it shuts down, so a grain is never left frozen with no one to finish
    /// its handoff.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if cluster routing is inactive, `target_node` is not in the live
    /// ring, the grain fails to activate on `target_node`, or state freeze/handoff fails. Also
    /// returns [`GrainError::HandoffFailed`] if the grain runs on `target_node` but mail for it
    /// was lost, or `target_node` did not confirm that it has all of it.
    pub async fn migrate_grain_to(
        self: &Arc<Self>,
        key: &GrainKey,
        target_node: &NodeName,
    ) -> Result<ClusterGrainResidence, GrainError> {
        let host = Arc::clone(self);
        let key = key.clone();
        let target_node = target_node.clone();
        // On the VM's own runtime, so a caller on a shorter-lived runtime cannot end it.
        let runtime = self
            .tokio_handle_opt()
            .ok_or_else(|| GrainError::HandoffFailed("no Tokio runtime for the move".into()))?;
        let moved = runtime
            .spawn(async move { host.migrate_grain_now(&key, &target_node).await })
            .await;
        match moved {
            Ok(moved) => moved,
            Err(join) if join.is_panic() => std::panic::resume_unwind(join.into_panic()),
            Err(_) => Err(GrainError::HandoffFailed(
                "the runtime shut down during the move".into(),
            )),
        }
    }

    /// The move [`Self::migrate_grain_to`] runs to its outcome.
    async fn migrate_grain_now(
        self: &Arc<Self>,
        key: &GrainKey,
        target_node: &NodeName,
    ) -> Result<ClusterGrainResidence, GrainError> {
        let cs = self.cluster_host_state().ok_or_else(|| {
            GrainError::HandoffFailed("cluster routing is not enabled on GrainHost".into())
        })?;
        let ring = cs.coord.current_ring();
        if !ring.members().iter().any(|m| &m.node == target_node) {
            return Err(GrainError::HandoffFailed(format!(
                "target node {target_node} is not in live ring"
            )));
        }
        // Before the source freezes: a refused move leaves the grain running here.
        self.check_shared_store_for_move(key)?;

        let not_hosted = || GrainError::HandoffFailed(NOT_HOSTED_HERE.into());
        let (epoch, resident) = self.slots.lookup_resident(key).ok_or_else(not_hosted)?;
        if resident.branch().is_some() {
            return Err(branch_handoff_refused());
        }
        if target_node == &cs.coord.local_member().node {
            let here = match &resident {
                ResidentHandle::Async(handle) => self.async_residence(handle),
                #[cfg(feature = "beam-core")]
                ResidentHandle::Beam(actor) => self.beam_residence(actor),
                ResidentHandle::Sync { .. } => None,
            };
            return here
                .map(|here| ClusterGrainResidence::from_local_residence(target_node.clone(), here))
                .ok_or_else(not_hosted);
        }
        // Preflight the target before the grain freezes: if the target lacks the type, stores
        // it elsewhere, or is unreachable, the grain keeps running here.
        let outgoing = Outgoing::new(self, &cs, key, target_node);
        match resident {
            ResidentHandle::Async(handle) => {
                self.preflight_handoff(&cs, target_node, key, epoch).await?;
                self.migrate_async_grain(outgoing, handle).await
            }
            #[cfg(feature = "beam-core")]
            ResidentHandle::Beam(actor) => {
                self.preflight_handoff(&cs, target_node, key, epoch).await?;
                self.migrate_beam_grain(outgoing, &actor).await
            }
            ResidentHandle::Sync { .. } => Err(not_hosted()),
        }
    }

    async fn migrate_async_grain(
        self: &Arc<Self>,
        mut outgoing: Outgoing<'_>,
        handle: AsyncGrainHandle,
    ) -> Result<ClusterGrainResidence, GrainError> {
        let key = outgoing.key;
        next_epoch(handle.epoch)?;
        let (freeze_tx, freeze_rx) = oneshot::channel();
        handle
            .mail
            .deliver(GrainEnvelope::FreezeForHandoff { reply: freeze_tx })
            .map_err(|_| GrainError::HandoffFailed(NOT_HOSTED_HERE.into()))?;
        // The activation serves on once nobody waits for its freeze.
        let (frozen, mut rx, thaw) = tokio::time::timeout(FREEZE_TIMEOUT, freeze_rx)
            .await
            .map_err(|_| GrainError::HandoffFailed("grain handoff freeze timed out".into()))?
            .map_err(|_| GrainError::HandoffFailed("handoff freeze cancelled".into()))??;
        let frozen = FrozenState {
            from_epoch: frozen.from_epoch,
            snapshot: SnapshotRecord {
                epoch: next_epoch(frozen.from_epoch)?,
                last_turn_seq: frozen.last_turn_seq,
                schema: frozen.schema,
                payload_kind: SnapshotPayloadKind::PortableEtf,
                bytes: frozen.state_bytes,
                dedup_entries: frozen.dedup_entries,
            },
            options: *handle.options,
            store: frozen.store,
            code_hash: None,
        };

        // Only what is queued by then: mail that arrives while it is sent follows in the
        // tail, so a steady sender cannot hold off the end of the transfer.
        let waiting = |max_requests: usize| {
            let mut room = max_requests;
            let mut waiting = Vec::new();
            for _ in 0..rx.len() {
                if room == 0 {
                    break;
                }
                let Some(mail) = rx.try_next() else { break };
                room -= usize::from(mail.env.is_request());
                waiting.push(mail);
            }
            waiting
        };
        match outgoing.transfer(&frozen, waiting).await {
            Ok(residence) => {
                lock(&self.reminders).clear_for_key(key);
                let queue = MoveQueue::new(frozen.options.max_queued_requests);
                let replaced = self.slots.start_moving_out(key, queue, Some(outgoing.target.clone()), |resident| {
                    matches!(resident, ResidentHandle::Async(h) if h.activation == handle.activation)
                });
                drop(replaced);
                rx.close();
                let mut tail = Vec::with_capacity(rx.len());
                while let Some(late) = rx.next().await {
                    tail.push(late.env);
                }
                outgoing.finish(tail, &residence).await?;
                Ok(residence)
            }
            Err((mut err, left)) => {
                let mut mail = outgoing.take_prefix();
                if left == Unmoved::Held {
                    mail.extend(outgoing.passivations.drain(..).map(
                        |(force, now_mono_ms, done)| QueuedMail {
                            env: GrainEnvelope::PassivateIfIdle {
                                force,
                                now_mono_ms,
                                expected_epoch: None,
                                done: Some(done),
                            },
                            slot: None,
                        },
                    ));
                    match self.thaw_grain(key, &handle, mail, &mut rx, thaw) {
                        Ok(()) => return Err(err),
                        Err(unsent) => mail = unsent,
                    }
                    if let Err(unsaved) = frozen.save(self, key).await {
                        err = not_resumed(&err, &unsaved);
                    }
                }
                // The next activation gets the casts before any other mail.
                let successor = (left == Unmoved::Stored)
                    .then(|| {
                        self.succeed_async_resident(key, handle.activation, |epoch| {
                            super::eviction_outcome(epoch, &err)
                        })
                    })
                    .flatten()
                    .inspect(SlotActivationClaim::keep_callers);
                self.remove_async_resident(key, frozen.from_epoch, handle.activation, |epoch| {
                    super::eviction_outcome(epoch, &err)
                });
                rx.close();
                while let Some(late) = rx.next().await {
                    mail.push(late);
                }
                let mail = mail.into_iter().map(|queued| queued.env).collect();
                let casts = outgoing.settle_unmoved(mail, &err, left);
                if let Some(successor) = successor {
                    let host = Arc::clone(self);
                    let from = handle.id(key);
                    tokio::spawn(async move {
                        host.hand_on_async(&from, Some(successor), casts).await;
                    });
                } else {
                    self.dispatch_mail_again(key, casts);
                }
                Err(err)
            }
        }
    }

    /// Resume the frozen activation of `key` on a new mailbox that holds `mail`, then the mail
    /// queued in `rx`, and make that mailbox's handle the resident. Returns `mail` if the
    /// activation is no longer the resident.
    fn thaw_grain(
        self: &Arc<Self>,
        key: &GrainKey,
        frozen: &AsyncGrainHandle,
        mail: Vec<QueuedMail>,
        rx: &mut MailQueue,
        thaw: oneshot::Sender<MailQueue>,
    ) -> Result<(), Vec<QueuedMail>> {
        let is_current = matches!(
            self.slots.lookup_resident(key),
            Some((_, ResidentHandle::Async(h))) if h.activation == frozen.activation
        );
        if !is_current || thaw.is_closed() {
            return Err(mail);
        }
        let (reopened, queue) = frozen.mail.reopened();
        for queued in mail {
            match queued.env {
                // Its branches stayed behind when it was sent, so it folds them again.
                GrainEnvelope::MergeBranches { done, activate, .. } => {
                    self.reroute_merge(key, done, activate);
                }
                env => {
                    let slot = queued.slot;
                    let _ = reopened.requeue(QueuedMail { env, slot });
                }
            }
        }
        while let Some(waiting) = rx.try_next() {
            let _ = reopened.requeue(waiting);
        }
        // The move took a passivation request of the idle sweep.
        frozen.sweeping.store(false, Ordering::Release);
        let _ = thaw.send(queue);
        let thawed = AsyncGrainHandle {
            mail: reopened.clone(),
            ..frozen.clone()
        };
        let resident = ResidentHandle::Async(thawed);
        drop(self.slots.install_resident(key, frozen.epoch, resident));
        rx.close();
        while let Some(waiting) = rx.try_next() {
            let _ = reopened.requeue(waiting);
        }
        Ok(())
    }

    #[cfg(feature = "beam-core")]
    async fn migrate_beam_grain(
        self: &Arc<Self>,
        mut outgoing: Outgoing<'_>,
        actor: &Arc<crate::grain_beam::BeamGrainActor>,
    ) -> Result<ClusterGrainResidence, GrainError> {
        let key = outgoing.key;
        let new_epoch = next_epoch(actor.epoch)?;
        let freeze_rx = self.start_beam_handoff_freeze(actor)?;
        let frozen = match tokio::time::timeout(FREEZE_TIMEOUT, freeze_rx).await {
            Ok(Ok(frozen)) => frozen?,
            waited => {
                let err = GrainError::HandoffFailed(
                    if waited.is_err() {
                        "BEAM grain handoff freeze timed out"
                    } else {
                        "BEAM grain handoff freeze cancelled"
                    }
                    .into(),
                );
                // The actor may still freeze later with no one to take its state, so it
                // stops now: its pending work fails with `err` and the next call
                // reactivates the grain from storage.
                self.abandon_beam_handoff(actor, &err);
                return Err(err);
            }
        };
        // Held here until it is sent, so an early failure still answers it.
        let mut drained = frozen.drained_envelopes;
        let frozen = FrozenState {
            from_epoch: frozen.from_epoch,
            snapshot: SnapshotRecord {
                epoch: new_epoch,
                last_turn_seq: frozen.last_turn_seq,
                schema: frozen.schema,
                payload_kind: frozen.payload_kind,
                bytes: frozen.state_bytes,
                dedup_entries: frozen.dedup_entries,
            },
            options: actor.options,
            store: Arc::clone(&actor.store),
            code_hash: Some(frozen.code_blake3_hash),
        };
        let waiting = |max_requests: usize| {
            let mut room = max_requests;
            let fits = drained.iter().take_while(|env| {
                let fits = room > 0;
                room = room.saturating_sub(usize::from(env.is_request()));
                fits
            });
            let fitting = fits.count();
            let sent = drained.drain(..fitting);
            sent.map(|env| QueuedMail { env, slot: None }).collect()
        };
        match outgoing.transfer(&frozen, waiting).await {
            Ok(residence) => {
                lock(&self.reminders).clear_for_key(key);
                let queue = MoveQueue::new(frozen.options.max_queued_requests);
                let (held, passivations) =
                    self.finish_beam_handoff(actor, Some((queue, Some(outgoing.target.clone()))));
                drained.extend(held);
                outgoing.hold_passivations(passivations);
                outgoing.finish(drained, &residence).await?;
                Ok(residence)
            }
            Err((mut err, left)) => {
                let mut mail: Vec<_> = outgoing
                    .take_prefix()
                    .into_iter()
                    .map(|queued| queued.env)
                    .collect();
                mail.append(&mut drained);
                // The grain's slot stays closed until its next activation has its mail.
                let mut successor = if matches!(left, Unmoved::Held | Unmoved::Stored) {
                    self.slots.succeed_resident(
                        key,
                        |_, resident| {
                            matches!(resident, ResidentHandle::Beam(cur)
                            if cur.init_token == actor.init_token)
                        },
                        |epoch| super::eviction_outcome(epoch, &err),
                    )
                } else {
                    None
                };
                if let Some(successor) = &successor {
                    successor.keep_callers();
                }
                let (mut held, passivations) = self.finish_beam_handoff(actor, None);
                outgoing.hold_passivations(passivations);
                // Retire only this activation's residence: a newer one may have been
                // published while the move awaited the target.
                self.directory
                    .invalidate_if_epoch_at_most(key, frozen.from_epoch);
                if left == Unmoved::Held {
                    mail.append(&mut held);
                    match self
                        .resume_beam_grain(key, actor, &frozen, &mut successor, &mut mail)
                        .await
                    {
                        Ok(()) => {
                            outgoing.answer_passivations(&Err(err.clone()));
                            // What it was too late for, if it has stopped again.
                            self.dispatch_mail_again(key, mail);
                            return Err(err);
                        }
                        Err(stopped) => {
                            let saved = frozen.save(self, key).await;
                            err = not_resumed(&err, &saved.err().unwrap_or(stopped));
                        }
                    }
                }
                let mut again = outgoing.settle_unmoved(mail, &err, left);
                // The target never saw the mail held meanwhile.
                if left == Unmoved::Unknown {
                    again = outgoing.settle_unmoved(held, &err, left);
                } else {
                    again.extend(held);
                }
                if let Some(successor) = successor {
                    let host = Arc::clone(self);
                    let key = key.clone();
                    self.spawn_blocking_io(move || {
                        host.hand_on_beam(&key, Some(successor), again);
                    });
                } else {
                    self.dispatch_mail_again(key, again);
                }
                Err(err)
            }
        }
    }

    /// Start the grain of `stopped`, whose move failed before anything was stored, again from
    /// its `frozen` state, at the same epoch and under the same fence. It takes `successor`
    /// and, ahead of any other mail, `mail`; a start that fails leaves both.
    #[cfg(feature = "beam-core")]
    async fn resume_beam_grain(
        self: &Arc<Self>,
        key: &GrainKey,
        stopped: &crate::grain_beam::BeamGrainActor,
        frozen: &FrozenState,
        successor: &mut Option<SlotActivationClaim>,
        mail: &mut Vec<GrainEnvelope>,
    ) -> Result<(), GrainError> {
        let beam_type = self
            .beam
            .get_type(&key.grain_type)
            .filter(|current| current.runs_as == stopped.runs_as && successor.is_some())
            .ok_or(GrainError::GrainNotFound)?;
        let loaded = LoadedGrainRecord {
            epoch: frozen.from_epoch.as_u64(),
            snapshot: Some(frozen.unmoved_snapshot()),
            journal: Vec::new(),
            reminders: lock(&self.reminders).reminders_for_key(key),
        };
        let (activated, ready) = oneshot::channel();
        let actor = self.start_moved_beam_grain(
            key.clone(),
            &beam_type,
            frozen.from_epoch,
            loaded,
            activated,
        )?;
        let started = tokio::time::timeout(HANDOFF_QUIET, ready)
            .await
            .unwrap_or(Ok(Err(GrainError::CallTimedOut)))
            .unwrap_or(Err(GrainError::GrainNotFound));
        let published = started.and_then(|()| {
            let claim = successor.take().ok_or(GrainError::GrainNotFound)?;
            self.try_publish_activation(
                &self.beam.types,
                |current| current.runs_as == beam_type.runs_as,
                key,
                claim,
                (
                    frozen.from_epoch,
                    self.beam_residence(&actor),
                    ResidentHandle::Beam(Arc::clone(&actor)),
                ),
                || {
                    let unsent: Vec<_> = mail
                        .drain(..)
                        .filter_map(|env| self.admit_to_beam_actor(&actor, env).err())
                        .collect();
                    *mail = unsent;
                },
            )
        });
        if let Err(err) = &published {
            self.abandon_beam_handoff(&actor, err);
        }
        published
    }
}

/// `err`, after which the grain could not resume here because of `why`.
fn not_resumed(err: &GrainError, why: &GrainError) -> GrainError {
    GrainError::HandoffFailed(format!("{err}; the grain did not resume here: {why}"))
}

/// Why a grain that does not run here cannot move.
const NOT_HOSTED_HERE: &str = "grain not hosted locally";

#[cfg(test)]
mod tests;
