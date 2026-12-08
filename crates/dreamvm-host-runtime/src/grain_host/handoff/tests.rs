//! Moves between two connected VMs. A hook on the source's frames sends mail at a chosen
//! point of the move and loses chosen frames or their answers; other tests play the source
//! themselves and hand the target its frames.

use dreamvm_cluster::epmd::{EpmdLease, EpmdStrategy};
use dreamvm_core_actor::grain::{
    CancelReceipt, InMemoryGrainStore, ListKeysPage, RewriteLoadOutcome,
};
use tokio::sync::Semaphore;

use super::*;
use crate::VmConfig;
use crate::embedded_node::{NamedNodeConfig, NamedVm};

const HANG: Duration = Duration::from_secs(20);

/// A grain that notes each number it is sent. It waits in a call of [`WAIT`], and
/// `Notes<GATED>` also before it has started.
struct Notes<const KIND: u8>;

const DURABLE: u8 = 0;
const VOLATILE: u8 = 1;
const GATED: u8 = 2;

/// Reads the notes.
const READ: i64 = 0;
const WAIT: i64 = -1;

static STARTED: [Semaphore; 3] = [const { Semaphore::const_new(0) }; 3];
static RELEASED: [Semaphore; 3] = [const { Semaphore::const_new(0) }; 3];

async fn wait_for_release(kind: u8) {
    STARTED[usize::from(kind)].add_permits(1);
    let released = RELEASED[usize::from(kind)].acquire().await;
    released.expect("open").forget();
}

impl<const KIND: u8> GrainSpec for Notes<KIND> {
    const GRAIN_TYPE: &'static str =
        ["notes_durable", "notes_volatile", "notes_gated"][KIND as usize];
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(if KIND == VOLATILE {
            DurabilityMode::None
        } else {
            DurabilityMode::Snapshot
        })
        .idle_timeout(None)
        .max_queued_requests(2);

    type Key = String;
    type State = Vec<i64>;
    type Call = i64;
    type Reply = Vec<i64>;
    type Cast = i64;

    fn initial_state(_key: &String) -> Vec<i64> {
        Vec::new()
    }

    async fn on_activate(_ctx: &GrainCtx<Self>, _restored: bool) -> Result<(), GrainError> {
        if KIND == GATED {
            wait_for_release(KIND).await;
        }
        Ok(())
    }

    async fn handle_call(note: i64, ctx: &GrainCtx<Self>) -> Result<Vec<i64>, GrainError> {
        if note == WAIT {
            wait_for_release(KIND).await;
        } else if note != READ {
            ctx.update(|notes| notes.push(note));
        }
        Ok(ctx.state(Clone::clone))
    }

    async fn handle_cast(note: i64, ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
        ctx.update(|notes| notes.push(note));
        Ok(())
    }
}

/// Two connected VMs that host the test grains on one store.
struct Pair {
    vms: Vec<NamedVm>,
    names: [NodeName; 2],
    hosts: [Arc<GrainHost>; 2],
    store: Arc<InMemoryGrainStore>,
    _epmd: EpmdLease,
}

impl Pair {
    async fn start() -> Self {
        Self::start_with(None, 2).await
    }

    /// Both VMs load the BEAM module `probe`, and the first `voters` of them vote.
    async fn start_with(probe: Option<Vec<u8>>, voters: usize) -> Self {
        #[cfg(not(feature = "beam-core"))]
        assert!(probe.is_none());
        let epmd = EpmdLease::start(EpmdStrategy::Private, ([127, 0, 0, 1], 0).into())
            .await
            .expect("EPMD");
        let names = ["move_a@127.0.0.1", "move_b@127.0.0.1"]
            .map(|name| NodeName::parse(name).expect("name"));
        let mut vms = Vec::new();
        for name in &names {
            let node = NamedNodeConfig::new(name.clone(), "move-cookie")
                .epmd(EpmdStrategy::External, epmd.address());
            let config = VmConfig::new();
            #[cfg(feature = "beam-core")]
            let config = probe.iter().fold(config, |config, probe| {
                config.with_beam_bytes(probe.clone())
            });
            vms.push(NamedVm::start(config, node).await.expect("start vm"));
        }
        assert!(vms[0].connect(&names[1]).await.expect("connect"));
        let store = Arc::new(InMemoryGrainStore::new());
        let hosts = [0, 1].map(|at: usize| vms[at].node().grain_host());
        for (vm, host) in vms.iter().zip(&hosts) {
            host.register_grain::<Notes<DURABLE>>(store.clone())
                .expect("register");
            host.register_grain::<Notes<VOLATILE>>(store.clone())
                .expect("register");
            host.register_grain::<Notes<GATED>>(store.clone())
                .expect("register");
            vm.node()
                .enable_grain_cluster(
                    Arc::clone(vm.core_node()),
                    names.iter().take(voters).cloned(),
                )
                .await
                .expect("cluster");
        }
        for host in &hosts {
            host.refresh_connected_ring_members().await;
        }
        Self {
            vms,
            names,
            hosts,
            store,
            _epmd: epmd,
        }
    }

    fn cluster(&self, at: usize) -> Arc<ClusterHostState> {
        self.hosts[at].cluster_host_state().expect("cluster")
    }

    /// Start grain `id` on the first node with the note 1.
    async fn started<const KIND: u8>(&self, id: &str) -> (GrainKey, AsyncGrainHandle) {
        let host = &self.hosts[0];
        let key = key::<KIND>(host, id);
        let handle = host.resolve_or_activate_async(&key).await.expect("start");
        assert_eq!(self.call(0, &key, 1).await, Ok(vec![1]));
        assert!(host.slots.is_live_resident(&key));
        (key, handle)
    }

    /// Call `key` from node `at`, again while mail it took earlier fills its queue.
    async fn call(&self, at: usize, key: &GrainKey, note: i64) -> Result<Vec<i64>, GrainError> {
        let host = &self.hosts[at];
        loop {
            let reply = host.dispatch_polyglot_async_call(key, None, None, encoded(note));
            match tokio::time::timeout(HANG, reply).await.expect("answered") {
                Err(GrainError::ActivationQueueFull) => tokio::task::yield_now().await,
                reply => return decode_grain_bytes(&reply?),
            }
        }
    }

    async fn move_over(&self, key: &GrainKey) -> Result<ClusterGrainResidence, GrainError> {
        let moving = self.hosts[0].migrate_grain_to(key, &self.names[1]);
        tokio::time::timeout(HANG, moving).await.expect("moved")
    }

    /// A key of `grain_type` that the ring gives to the second node.
    fn owned_by_second(&self, grain_type: &'static str) -> GrainKey {
        let ring = self.cluster(0).coord.current_ring();
        (0..100)
            .map(|id| GrainKey::from_static(grain_type, id.to_string()))
            .find(|key| ring.owner_for(key).expect("member").node == self.names[1])
            .expect("the second node owns some of them")
    }

    /// Have `hook` decide what becomes of each frame the first node sends.
    fn on_frame(&self, hook: impl Fn(&HandoffFrame) -> Fate + Send + Sync + 'static) {
        *lock(&self.cluster(0).frame_hook) = Some(Arc::new(hook));
    }

    async fn stop(self) {
        for host in &self.hosts {
            if let Some(cs) = host.cluster_host_state() {
                *lock(&cs.frame_hook) = None;
            }
        }
        for vm in self.vms {
            let _ = vm.stop().await.expect("stop");
        }
    }
}

fn key<const KIND: u8>(host: &Arc<GrainHost>, id: &str) -> GrainKey {
    host.grain::<Notes<KIND>>(id).expect("ref").key().clone()
}

fn encoded(note: i64) -> Vec<u8> {
    encode_grain_bytes(&note).expect("encode")
}

fn cast(note: i64) -> GrainEnvelope {
    GrainEnvelope::Cast {
        chain_id: None,
        payload: encoded(note),
    }
}

fn call(
    note: i64,
) -> (
    GrainEnvelope,
    oneshot::Receiver<Result<Vec<u8>, GrainError>>,
) {
    let (reply, answer) = ReplyResponder::new_async();
    let call = GrainEnvelope::Call {
        chain_id: ChainId(1),
        request_id: None,
        payload: encoded(note),
        reply,
    };
    (call, answer)
}

fn read() -> RoutedOp {
    RoutedOp::Call {
        chain_id: ChainId(1),
        deadline: None,
        request_id: None,
        payload: encoded(READ),
    }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let reached = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::time::timeout(HANG, reached).await.expect(what);
}

/// Wait until a grain of `kind` waits for its release.
async fn waits(kind: u8) {
    let started = STARTED[usize::from(kind)].acquire();
    let started = tokio::time::timeout(HANG, started).await.expect("started");
    started.expect("open").forget();
}

fn release(kind: u8) {
    RELEASED[usize::from(kind)].add_permits(1);
}

fn fence(store: &InMemoryGrainStore, key: &GrainKey) -> u64 {
    store.current_epoch(key)
}

/// A handoff into the second node whose source is the test.
struct Source<'a> {
    pair: &'a Pair,
    cs: Arc<ClusterHostState>,
    id: HandoffId,
    key: GrainKey,
    epoch: GrainEpoch,
}

impl<'a> Source<'a> {
    /// Moves grain `id` at the fence its store has just moved to.
    fn new<const KIND: u8>(pair: &'a Pair, from: &NodeName, id: &str) -> Self {
        Self::of(pair, from, key::<KIND>(&pair.hosts[1], id))
    }

    fn of(pair: &'a Pair, from: &NodeName, key: GrainKey) -> Self {
        let fenced = pair.store.fence_bump_and_load(&key, 5).expect("fence");
        Self {
            pair,
            cs: pair.cluster(1),
            id: HandoffId {
                source: from.clone(),
                creation: pair.cluster(0).coord.local_member().creation,
                seq: 900,
            },
            key,
            epoch: GrainEpoch(fenced.epoch),
        }
    }

    fn send(&self, frame: HandoffFrame) -> Result<WireReply, GrainError> {
        self.pair.hosts[1].accept_handoff_frame(&self.cs, frame)
    }

    fn bundle(&self) -> Vec<u8> {
        let state = SnapshotRecord {
            epoch: self.epoch.as_u64(),
            last_turn_seq: 0,
            schema: Notes::<DURABLE>::OPTIONS.schema,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes: encode_grain_bytes(&vec![1_i64]).expect("state"),
            dedup_entries: Vec::new(),
        };
        let is_volatile = self.key.grain_type.as_str() == Notes::<VOLATILE>::GRAIN_TYPE;
        let store = (!is_volatile).then(|| cluster_store_key(self.pair.store.store_id()));
        encode_teleport_bundle(store, &state, Vec::new()).expect("bundle")
    }

    fn begin(&self) -> Result<(), GrainError> {
        self.send(HandoffFrame::BeginHandoff {
            handoff_id: self.id.clone(),
            key: self.key.clone(),
            from_epoch: GrainEpoch(self.epoch.as_u64() - 1),
            new_epoch: self.epoch,
            schema: Notes::<DURABLE>::OPTIONS.schema,
            payload_kind: SnapshotPayloadKind::OpaqueBytes,
            total_state_bytes: u32::try_from(self.bundle().len()).expect("small"),
            total_chunks: 1,
            code_blake3_hash: None,
        })
        .map(drop)
    }

    fn state(&self) -> Result<(), GrainError> {
        self.send(HandoffFrame::StateChunk {
            handoff_id: self.id.clone(),
            chunk_idx: 0,
            data: self.bundle(),
        })
        .map(drop)
    }

    fn mail(&self, seq: u64, envelope_bytes: Vec<u8>) -> Result<(), GrainError> {
        self.send(HandoffFrame::ForwardedEnvelope {
            handoff_id: self.id.clone(),
            seq,
            envelope_bytes,
        })
        .map(drop)
    }

    fn cast(&self, seq: u64, note: i64) -> Result<(), GrainError> {
        let cast = ForwardedGrainEnv::Cast {
            chain_id: None,
            payload: Bytes::from(encoded(note)),
        };
        self.mail(seq, cast.encode_bytes().expect("encode"))
    }

    fn flush(&self, forwarded_count: u64) -> impl Future<Output = ClusterGrainRpcResp> + 'static {
        let sent = self.send(HandoffFrame::HandoffFlushed {
            handoff_id: self.id.clone(),
            key: self.key.clone(),
            new_epoch: self.epoch,
            forwarded_count,
        });
        async move {
            match sent {
                Ok(WireReply::AfterActivation(installed)) => installed.await,
                Ok(WireReply::Now(resp)) => resp,
                Err(err) => ClusterGrainRpcResp::Err(err),
            }
        }
    }

    async fn install(&self) {
        self.begin().expect("begin");
        self.state().expect("state");
        let installed = self.flush(0).await;
        assert!(
            matches!(installed, ClusterGrainRpcResp::HandoffInstalled(_)),
            "{installed:?}"
        );
    }

    fn complete(&self, forwarded_count: u64) -> Result<(), GrainError> {
        self.send(HandoffFrame::TailComplete {
            handoff_id: self.id.clone(),
            forwarded_count,
        })
        .map(drop)
    }

    /// Another store, whose fence for the grain is at the offered epoch if `fenced`.
    fn other_store(&self, fenced: bool) -> Arc<InMemoryGrainStore> {
        let other = Arc::new(InMemoryGrainStore::new());
        if fenced {
            let epoch = self.epoch.as_u64();
            other.claim_fence(&self.key, epoch).expect("fence");
        }
        other
    }

    /// Let the target find that no frame came for `by`.
    fn quiet_for(&self, by: Duration) {
        if let Some(handoff) = lock(&self.cs.incoming_handoffs).get_mut(&self.id) {
            handoff.last_frame = Instant::now().checked_sub(by).expect("uptime");
        }
        self.pair.hosts[1].sweep_handoffs(&self.cs);
    }

    /// Have the handoff come from a node that is not connected, and let the target find out.
    fn departs(&mut self) {
        let mut handoffs = lock(&self.cs.incoming_handoffs);
        let handoff = handoffs.remove(&self.id).expect("in progress");
        self.id.source = NodeName::parse("gone@127.0.0.1").expect("name");
        handoffs.insert(self.id.clone(), handoff);
        drop(handoffs);
        self.pair.hosts[1].sweep_handoffs(&self.cs);
    }

    /// The target refused the grain and keeps nothing of it.
    fn assert_refused(&self) {
        let host = &self.pair.hosts[1];
        assert!(!self.runs() && !host.slots.is_moving_in(&self.key));
        assert!(host.directory.lookup(&self.key).is_none());
    }

    fn runs(&self) -> bool {
        self.pair.hosts[1].slots.is_live_resident(&self.key)
    }
}

fn snapshot() -> SnapshotRecord {
    SnapshotRecord {
        epoch: 4,
        last_turn_seq: 7,
        schema: 2,
        payload_kind: SnapshotPayloadKind::PortableEtf,
        bytes: vec![1, 2, 3],
        dedup_entries: Vec::new(),
    }
}

#[test]
fn a_bundle_of_another_version_is_refused() {
    let bytes = encode_teleport_bundle(Some(9), &snapshot(), Vec::new()).expect("encode");
    let (store, body) = open_teleport_bundle(&bytes).expect("open");
    assert_eq!(store, Some(9));
    let loaded = decode_teleport_body(&body, 4, 2).expect("decode");
    assert_eq!(loaded.snapshot, Some(snapshot()));

    let other = encode_grain_bytes(&(TELEPORT_BUNDLE_VERSION + 1, store, body)).expect("encode");
    assert!(matches!(
        open_teleport_bundle(&other),
        Err(GrainError::HandoffFailed(msg)) if msg.contains("version")
    ));
}

#[test]
fn a_bundle_with_an_unknown_state_kind_is_refused() {
    let no_dedup: Vec<(u8, u128, Bytes)> = Vec::new();
    let no_reminders: Vec<(u128, String, u8, u64, u64, Bytes)> = Vec::new();
    let bundle: TeleportBundle = (0, no_dedup, no_reminders, 9, Bytes::default());
    let body = Bytes::from(encode_grain_bytes(&bundle).expect("body"));
    assert!(matches!(
        decode_teleport_body(&body, 4, 2),
        Err(GrainError::Storage(StorageError::CorruptData(_)))
    ));
}

/// The fence of a durable grain moves only once the target has all its state: until then a
/// failed move leaves the same activation running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_state_transfer_leaves_the_fence() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<DURABLE>("k").await;
    let held = fence(&pair.store, &key);
    let host = Arc::clone(&pair.hosts[0]);
    let waiter = host.await_passivation(&key, HANG);
    tokio::pin!(waiter);
    assert!(futures_util::poll!(&mut waiter).is_pending());
    for lose_begin in [true, false] {
        pair.on_frame(move |frame| match frame {
            HandoffFrame::BeginHandoff { .. } if lose_begin => Fate::Lost,
            HandoffFrame::StateChunk { .. } => Fate::Lost,
            _ => Fate::Arrives,
        });
        pair.move_over(&key).await.expect_err("the frame was lost");
        assert_eq!(fence(&pair.store, &key), held);
        assert!(
            futures_util::poll!(&mut waiter).is_pending(),
            "rollback preserves the waiter"
        );
    }
    let Some((_, ResidentHandle::Async(now))) = pair.hosts[0].slots.lookup_resident(&key) else {
        panic!("the grain still runs");
    };
    assert_eq!(now.activation, handle.activation);
    assert_eq!(pair.call(0, &key, 2).await, Ok(vec![1, 2]));
    let (epoch, resident) = host.slots.lookup_resident(&key).expect("resident");
    drop(
        host.slots
            .start_moving_out(&key, MoveQueue::new(1), Some(pair.names[1].clone()), |_| {
                true
            })
            .expect("hold the outgoing slot"),
    );
    drop(host.slots.install_resident(&key, epoch, resident));
    assert!(
        futures_util::poll!(&mut waiter).is_pending(),
        "reinstalling the same epoch preserves the waiter"
    );

    pair.on_frame(|_| Fate::Arrives);
    pair.move_over(&key).await.expect("commit the move");
    assert_eq!(
        waiter.await,
        Ok(crate::grain_host::PassivationOutcome::Migrated {
            epoch: GrainEpoch(held),
            destination: Some(pair.names[1].clone()),
        })
    );
    pair.stop().await;
}

/// The source asks again when the answer to its last frame is lost, and learns that the
/// grain moved. The cast that went with it runs once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_install_answer_still_moves_the_grain() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<VOLATILE>("k").await;
    pair.on_frame(move |frame| match frame {
        HandoffFrame::BeginHandoff { .. } => {
            let _ = handle.mail.send(cast(2)).expect("frozen");
            Fate::Arrives
        }
        HandoffFrame::HandoffFlushed { .. } => Fate::AnswerLost,
        _ => Fate::Arrives,
    });
    let moved = pair.move_over(&key).await.expect("moved");
    assert_eq!(moved.node, pair.names[1]);
    for at in [0, 1] {
        assert_eq!(pair.call(at, &key, READ).await, Ok(vec![1, 2]));
    }
    assert!(!pair.hosts[0].slots.is_live_resident(&key));
    pair.stop().await;
}

/// With no answer at all the grain may run on the target, so the source neither resumes it
/// nor sends the waiting cast again, and a waiting passivation hears the error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_outcome_never_runs_a_grain_or_cast_twice() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<VOLATILE>("k").await;
    let (done, passivated) = ReplyResponder::new_async();
    let done = Mutex::new(Some(done));
    let handoff = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&handoff);
    pair.on_frame(move |frame| match frame {
        HandoffFrame::BeginHandoff { handoff_id, .. } => {
            *lock(&seen) = Some(handoff_id.clone());
            let _ = handle.mail.send(cast(2)).expect("frozen");
            let passivate = GrainEnvelope::PassivateIfIdle {
                force: true,
                now_mono_ms: 0,
                done: lock(&done).take(),
                expected_epoch: None,
            };
            handle.mail.deliver(passivate).expect("frozen");
            Fate::Arrives
        }
        HandoffFrame::HandoffFlushed { .. } => Fate::AnswerLost,
        HandoffFrame::AbortHandoff { .. } => Fate::Lost,
        _ => Fate::Arrives,
    });
    let err = pair.move_over(&key).await.expect_err("no answer");
    assert_eq!(passivated.await.expect("answered"), Err(err));
    assert!(!pair.hosts[0].slots.is_live_resident(&key));

    let handoff_id = lock(&handoff).take().expect("begun");
    pair.hosts[1]
        .accept_handoff_frame(
            &pair.cluster(1),
            HandoffFrame::TailComplete {
                handoff_id,
                forwarded_count: 1,
            },
        )
        .map(drop)
        .expect("installed");
    assert_eq!(pair.call(1, &key, READ).await, Ok(vec![1, 2]));
    pair.stop().await;
}

/// After a failed move a waiting cast is sent again, unless the target may have run it, and
/// a waiting passivation gets the error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cast_the_target_may_have_run_is_not_sent_again() {
    let pair = Pair::start().await;
    let key = key::<DURABLE>(&pair.hosts[0], "k");
    let cs = pair.cluster(0);
    let mut outgoing = Outgoing::new(&pair.hosts[0], &cs, &key, &pair.names[1]);
    let err = GrainError::CallTimedOut;
    for (left, again) in [
        (Unmoved::Held, 1),
        (Unmoved::Stored, 1),
        (Unmoved::Fenced, 1),
        (Unmoved::Unknown, 0),
    ] {
        let (done, passivated) = ReplyResponder::new_async();
        let passivate = GrainEnvelope::PassivateIfIdle {
            force: true,
            now_mono_ms: 0,
            done: Some(done),
            expected_epoch: None,
        };
        let casts = outgoing.settle_unmoved(vec![cast(2), passivate], &err, left);
        assert_eq!(casts.len(), again);
        assert_eq!(passivated.await, Ok(Err(err.clone())));
    }
    pair.stop().await;
}

/// The grain runs the mail sent before it froze, then what reached its old node during the
/// move, then that of the new node's own callers. Both nodes hold no more than the grain's
/// queue does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moving_grain_keeps_its_mail_in_order_and_bounded() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<DURABLE>("k").await;
    let refused = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&refused);
    let hosts = pair.hosts.clone();
    let moving = key.clone();
    let sent = AtomicBool::new(false);
    pair.on_frame(move |frame| {
        let send = |at: usize, notes: [i64; 3]| {
            for note in notes {
                if let Err(err) = hosts[at].dispatch_async_cast(&moving, None, encoded(note)) {
                    lock(&seen).push((note, err));
                }
            }
        };
        match frame {
            HandoffFrame::BeginHandoff { .. } => {
                let _ = handle.mail.send(cast(2)).expect("frozen");
            }
            HandoffFrame::HandoffFlushed { .. } => {
                let _ = handle.mail.send(cast(3)).expect("frozen");
            }
            // Once: the target refuses the frame while the grain has no room for it.
            HandoffFrame::ForwardedEnvelope { seq: 1, .. }
                if !sent.swap(true, Ordering::SeqCst) =>
            {
                send(1, [20, 21, 22]);
                send(0, [10, 11, 12]);
            }
            _ => {}
        }
        Fate::Arrives
    });
    pair.move_over(&key).await.expect("moved");
    let ran = pair.call(1, &key, READ).await;
    assert_eq!(ran, Ok(vec![1, 2, 3, 10, 11, 20, 21]));
    let full = GrainError::ActivationQueueFull;
    assert_eq!(*lock(&refused), [(22, full.clone()), (12, full)]);
    pair.stop().await;
}

/// A move stores the state where the frozen activation ran, though its type has a new store
/// by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_fences_the_store_the_grain_ran_on() {
    let pair = Pair::start().await;
    let (key, _) = pair.started::<DURABLE>("k").await;
    let held = fence(&pair.store, &key);
    let other = Arc::new(InMemoryGrainStore::new());
    let host = Arc::clone(&pair.hosts[0]);
    let new_store = Arc::clone(&other);
    pair.on_frame(move |frame| {
        if matches!(frame, HandoffFrame::StateChunk { .. }) {
            host.register_grain::<Notes<DURABLE>>(new_store.clone())
                .expect("register again");
        }
        Fate::Arrives
    });
    // The target may already refuse a type whose stores differ.
    let _ = pair.move_over(&key).await;
    assert!(fence(&pair.store, &key) > held);
    assert_eq!(fence(&other, &key), 0);
    pair.stop().await;
}

/// A drain that fails says how many grains it had moved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_drain_reports_its_progress() {
    let pair = Pair::start().await;
    for id in ["a", "b", "c"] {
        pair.started::<VOLATILE>(id).await;
    }
    let begun = std::sync::atomic::AtomicUsize::new(0);
    pair.on_frame(move |frame| match frame {
        HandoffFrame::BeginHandoff { .. } if begun.fetch_add(1, Ordering::SeqCst) == 1 => {
            Fate::Lost
        }
        _ => Fate::Arrives,
    });
    let drained = pair.hosts[0].drain_local_grains_to(&pair.names[1]).await;
    assert!(
        matches!(&drained, Err(GrainError::HandoffFailed(why)) if why.contains("moved 1 of 3")),
        "{drained:?}"
    );
    assert_eq!(pair.hosts[0].slots.active_total(), 2);
    assert_eq!(pair.hosts[1].slots.active_total(), 1);
    pair.stop().await;
}

/// A type registered again while a grain of it moves in publishes neither the old store's
/// activation nor anything in the new store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_registration_refuses_a_grain_moving_in_under_the_old() {
    let pair = Pair::start().await;
    let source = Source::new::<GATED>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.state().expect("state");
    let installing = tokio::spawn(source.flush(0));
    STARTED[usize::from(GATED)]
        .acquire()
        .await
        .expect("open")
        .forget();
    let other = Arc::new(InMemoryGrainStore::new());
    pair.hosts[1]
        .register_grain::<Notes<GATED>>(other.clone())
        .expect("register again");
    RELEASED[usize::from(GATED)].add_permits(1);
    let refused = installing.await.expect("join");
    assert!(
        matches!(refused, ClusterGrainRpcResp::Err(_)),
        "{refused:?}"
    );
    source.assert_refused();
    assert_eq!(fence(&other, &source.key), 0);
    pair.stop().await;
}

/// A second `BeginHandoff` of one handoff is refused and leaves the first one going.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_begin_keeps_the_handoff_in_progress() {
    let pair = Pair::start().await;
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.state().expect("state");
    source.cast(0, 2).expect("prefix");
    source.begin().expect_err("already begun");
    let installed = source.flush(1).await;
    assert!(
        matches!(installed, ClusterGrainRpcResp::HandoffInstalled(_)),
        "{installed:?}"
    );
    source.begin().expect_err("already installed");
    source.complete(1).expect("complete");
    source.complete(1).expect("a repeated frame");
    assert_eq!(pair.call(1, &source.key, READ).await, Ok(vec![1, 2]));
    pair.stop().await;
}

/// Mail the target cannot read fails the move before the grain starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_mail_fails_the_move() {
    let pair = Pair::start().await;
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.state().expect("state");
    source.mail(0, vec![0xff]).expect_err("unreadable");
    let refused = source.flush(1).await;
    assert!(
        matches!(refused, ClusterGrainRpcResp::Err(_)),
        "{refused:?}"
    );
    source.assert_refused();
    pair.stop().await;
}

/// A tail frame sent again after a lost answer runs once, and the tail is complete only with
/// every envelope of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tail_takes_each_envelope_once_and_in_order() {
    let pair = Pair::start().await;
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.install().await;
    source.cast(0, 2).expect("tail");
    source.cast(0, 2).expect("a repeated frame");
    source.cast(2, 4).expect_err("3 is missing");
    source.mail(1, vec![0xff]).expect_err("unreadable");
    source.complete(2).expect_err("3 is missing");
    assert!(!source.runs(), "closed to the node's callers");
    source.cast(1, 3).expect("tail");
    source.complete(2).expect("complete");
    assert!(source.runs());
    assert_eq!(pair.call(1, &source.key, READ).await, Ok(vec![1, 2, 3]));
    pair.stop().await;
}

/// The target opens a grain by itself once its source is gone, for the callers it held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grain_whose_source_is_gone_opens() {
    let pair = Pair::start().await;
    let mut source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.install().await;
    source.departs();
    assert_eq!(pair.call(1, &source.key, 2).await, Ok(vec![1, 2]));
    assert!(source.runs());
    pair.stop().await;
}

/// Unless another activation has taken the grain's fence meanwhile: this one stops, and the
/// held call goes to the next. A source that comes back hears that the grain is gone, and not
/// that it was never installed, which would let it run the grain's mail again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fenced_grain_whose_source_is_gone_stops() {
    let pair = Pair::start().await;
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.install().await;
    let (held, answer) = call(2);
    let host = &pair.hosts[1];
    let queued = host.slots.queue_behind_move(&source.key, held);
    assert!(matches!(queued, Ok(Ok(_))));
    pair.store
        .fence_bump_and_load(&source.key, 0)
        .expect("fence");

    let arrival = source.cs.arrival(&source.id).expect("installed");
    host.settle_arrival(&source.cs, &source.id, &arrival).await;
    assert!(lock(&arrival.mail).closed);
    let late = source.complete(0);
    assert!(matches!(late, Err(GrainError::StaleEpoch(_))), "{late:?}");
    let abort = HandoffFrame::AbortHandoff {
        handoff_id: source.id.clone(),
    };
    let aborted = source.send(abort).expect("answered");
    assert!(matches!(
        aborted,
        WireReply::Now(ClusterGrainRpcResp::Err(GrainError::StaleEpoch(_)))
    ));
    // A tail completed while the sweep evicts the grain is not confirmed either.
    let evicting = IncomingHandoff {
        stage: IncomingStage::Installed(Arc::clone(&arrival)),
        last_frame: Instant::now(),
    };
    lock(&source.cs.incoming_handoffs).insert(source.id.clone(), evicting);
    let late = source.complete(0);
    assert!(matches!(late, Err(GrainError::StaleEpoch(_))), "{late:?}");
    let answer = tokio::time::timeout(HANG, answer).await.expect("answered");
    // The moved state was never stored.
    let notes = answer.expect("answered").map(|b| decode_grain_bytes(&b));
    assert_eq!(notes, Ok(Ok(vec![2_i64])));
    pair.stop().await;
}

/// A transfer whose source went quiet ends, and its outcome is forgotten later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quiet_transfer_ends() {
    let pair = Pair::start().await;
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.quiet_for(HANDOFF_QUIET / 2);
    source.state().expect("still open");
    source.quiet_for(HANDOFF_QUIET);
    let refused = source.flush(0).await;
    assert!(
        matches!(refused, ClusterGrainRpcResp::Err(_)),
        "{refused:?}"
    );
    assert!(lock(&source.cs.incoming_handoffs).contains_key(&source.id));
    source.quiet_for(HANDOFF_RETENTION);
    assert!(lock(&source.cs.incoming_handoffs).is_empty());
    pair.stop().await;
}

/// A call that moved with its grain fails once the reply is overdue or its node is gone, but
/// not while the grain may still stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forwarded_calls_expire() {
    let pair = Pair::start().await;
    let cs = pair.cluster(0);
    let overdue = Instant::now().checked_sub(FORWARDED_CALL_TIMEOUT);
    let gone = NodeName::parse("gone@127.0.0.1").expect("name");
    let waits = [
        (&pair.names[1], overdue),
        (&gone, Some(Instant::now())),
        (&pair.names[1], Some(Instant::now())),
        (&gone, None),
    ];
    let mut answers = Vec::new();
    for (forward_id, (target, since)) in (0..).zip(waits) {
        let (reply, answer) = ReplyResponder::new_async();
        answers.push(answer);
        let call = ForwardedCall {
            reply,
            target: target.clone(),
            since,
        };
        lock(&cs.forwarded_calls).insert(forward_id, call);
    }
    cs.expire_forwarded_calls(&HashSet::from([pair.names[1].clone()]));
    let mut answers = answers.into_iter();
    let mut next = || answers.next().expect("four");
    assert_eq!(next().await, Ok(Err(GrainError::CallTimedOut)));
    assert!(matches!(
        next().await,
        Ok(Err(GrainError::HandoffFailed(_)))
    ));
    for _ in 0..2 {
        next().try_recv().expect_err("still waiting");
    }
    pair.stop().await;
}

/// A blocking call reaches the grain where it runs, and starts no second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocking_call_finds_the_grain_on_another_node() {
    let pair = Pair::start().await;
    let (key, _) = pair.started::<VOLATILE>("k").await;
    let host = Arc::clone(&pair.hosts[1]);
    let notes = tokio::task::spawn_blocking(move || {
        let grain = host.grain::<Notes<VOLATILE>>("k").expect("ref");
        grain.call_blocking(2, HANG)
    });
    assert_eq!(notes.await.expect("join"), Ok(vec![1, 2]));
    assert!(pair.hosts[0].slots.is_live_resident(&key));
    assert_eq!(pair.hosts[1].slots.active_total(), 0);
    pair.stop().await;
}

/// An answer names the activation that ran the call, whatever the directory holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reply_names_the_activation_that_ran() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<DURABLE>("k").await;
    let host = &pair.hosts[0];
    host.directory
        .invalidate_if_epoch_at_most(&key, handle.epoch);
    let ran = host.run_if_here(&pair.cluster(0), &key, 0, &read()).await;
    let (_, residence) = ran.expect("ran").expect("here");
    let residence = residence.expect("known");
    assert_eq!(residence.epoch, handle.epoch);
    assert_eq!(residence.node, pair.names[0]);
    pair.stop().await;
}

/// So does one whose call moved with the grain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_calls_reply_names_the_activation_that_ran() {
    let pair = Pair::start().await;
    let (key, _) = pair.started::<DURABLE>("k").await;
    let (tx, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let (host, cs, moving) = (Arc::clone(&pair.hosts[0]), pair.cluster(0), key.clone());
    let runtime = tokio::runtime::Handle::current();
    pair.on_frame(move |frame| {
        if matches!(
            frame,
            HandoffFrame::BeginHandoff { .. } | HandoffFrame::HandoffFlushed { .. }
        ) {
            let (host, cs, key) = (Arc::clone(&host), Arc::clone(&cs), moving.clone());
            let call = runtime.spawn(async move { host.run_if_here(&cs, &key, 0, &read()).await });
            let _ = tx.send(call);
        }
        Fate::Arrives
    });
    let moved = pair.move_over(&key).await.expect("moved");
    for _ in 0..2 {
        let ran = calls.recv().await.expect("called").await.expect("join");
        // One that found the grain gone did not run.
        if let Some((_, residence)) = ran.expect("ran") {
            assert_eq!(residence, Some(moved.clone()));
        }
    }
    pair.stop().await;
}

/// Even if that activation stops before its node sends the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_calls_reply_names_an_activation_that_stopped() {
    let pair = Pair::start().await;
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.install().await;
    source.complete(0).expect("complete");
    let host = &pair.hosts[1];
    let Some((epoch, ResidentHandle::Async(handle))) = host.slots.lookup_resident(&source.key)
    else {
        panic!("a Rust grain");
    };

    let (waiter, answer, ran_in) = ReplyResponder::new_routed(None);
    let waiting = ForwardedCall {
        reply: waiter,
        target: pair.names[1].clone(),
        since: None,
    };
    let forward_id = u64::MAX;
    lock(&pair.cluster(0).forwarded_calls).insert(forward_id, waiting);
    let forwarded = ForwardedGrainEnv::Call {
        origin_node: pair.names[0].as_str().to_owned(),
        forward_id,
        chain_id: 1,
        request_id: None,
        payload: Bytes::from(encoded(READ)),
    };
    let env = host.arrived_envelope(&source.cs, forwarded);
    let Some(GrainEnvelope::Call { reply, .. }) = env else {
        panic!("a call");
    };
    // As the grain does when it takes the call.
    reply.note_ran_in(None, || host.async_residence(&handle));
    handle.mail.process_exit_eviction()();
    until("stopped", || !source.runs() && *lock(&handle.finished.0)).await;
    reply.resolve(Ok(encoded(1)));

    let answer = tokio::time::timeout(HANG, answer).await.expect("answered");
    assert_eq!(answer, Ok(Ok(encoded(1))));
    let (node, residence) = lock(&ran_in).take().expect("known");
    assert_eq!(node.as_ref(), Some(&pair.names[1]));
    assert_eq!(residence.epoch, epoch);
    pair.stop().await;
}

/// A node that cannot take a cast says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_remote_cast_is_an_error() {
    let pair = Pair::start().await;
    let not_an_atom = "x".repeat(256);
    let unknown = pair.owned_by_second("no_such_type");
    for grain_type in [not_an_atom.as_str(), "no_such_type"] {
        let cast = ClusterGrainRpcReq::Cast {
            via_arbiter: true,
            grain_type: grain_type.to_owned(),
            grain_id: Bytes::from(unknown.grain_id.to_vec()),
            expected_epoch: 0,
            chain_id: None,
            payload: Bytes::from(encoded(2)),
        };
        let cs = pair.cluster(0);
        let sent = pair.hosts[0].send_cluster_rpc(&cs, &pair.names[1], &cast, HANG);
        let sent = sent.await;
        assert!(
            matches!(sent, Ok(ClusterGrainRpcResp::Err(_))),
            "{grain_type}: {sent:?}"
        );
    }
    pair.stop().await;
}

/// A request whose reply channel closes did not time out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_reply_channel_is_not_a_timeout() {
    let pair = Pair::start().await;
    let (key, _) = pair.started::<VOLATILE>("k").await;
    let cs = pair.cluster(1);
    let call = ClusterGrainRpcReq::Call {
        via_arbiter: false,
        grain_type: key.grain_type.as_str().to_owned(),
        grain_id: Bytes::from(key.grain_id.to_vec()),
        expected_epoch: 0,
        op: RoutedOp::Call {
            chain_id: ChainId(1),
            deadline: None,
            request_id: None,
            payload: encoded(WAIT),
        },
    };
    let close = async {
        let started = STARTED[usize::from(VOLATILE)].acquire().await;
        started.expect("open").forget();
        lock(&cs.pending_rpcs).clear();
    };
    let sent = pair.hosts[1].send_cluster_rpc(&cs, &pair.names[0], &call, HANG);
    let (sent, ()) = tokio::join!(sent, close);
    assert!(
        matches!(&sent, Err(GrainError::HandoffFailed(why)) if why.contains("closed")),
        "{sent:?}"
    );
    RELEASED[usize::from(VOLATILE)].add_permits(1);
    pair.stop().await;
}

/// Without a runtime the lease ticker is left for a later call to start, and a cast that
/// cannot be sent is an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_without_a_runtime_claims_no_work() {
    let pair = Pair::start().await;
    let cs = pair.cluster(0);
    let remote = pair.owned_by_second(Notes::<VOLATILE>::GRAIN_TYPE);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let atoms = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
            let idle = GrainHost::get_or_init_for_atoms(&atoms);
            assert!(idle.tokio_handle_opt().is_none());
            cs.lease_ticker_started.store(false, Ordering::SeqCst);
            GrainHost::spawn_cluster_lease_ticker(&idle, &cs);
            assert!(!cs.lease_ticker_started.load(Ordering::SeqCst));
            let sent = idle.dispatch_clustered_async_cast(&cs, &remote, None, encoded(2));
            assert!(
                matches!(sent, Err(GrainError::HandoffFailed(_))),
                "{sent:?}"
            );
        });
    });
    pair.stop().await;
}

/// A durable grain starts only on the store its source fenced. A type registered on another
/// one after the move began refuses it, even if that store is at the same epoch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_swapped_after_begin_refuses_the_grain() {
    for fenced in [false, true] {
        let pair = Pair::start().await;
        let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
        source.begin().expect("begin");
        source.state().expect("state");
        let other = source.other_store(fenced);
        let held = fence(&other, &source.key);
        pair.hosts[1]
            .register_grain::<Notes<DURABLE>>(other.clone())
            .expect("register again");
        let refused = source.flush(0).await;
        assert!(
            matches!(
                refused,
                ClusterGrainRpcResp::Err(GrainError::StoreMismatch { .. })
            ),
            "{refused:?}"
        );
        source.assert_refused();
        assert_eq!(fence(&other, &source.key), held);
        pair.stop().await;
    }
}

/// The store must be exactly at the fence the source moved it to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_durable_grain_needs_the_offered_fence() {
    let pair = Pair::start().await;
    let mut source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    let held = source.epoch.as_u64();
    for offered in [held - 1, held + 1] {
        source.epoch = GrainEpoch(offered);
        source.id.seq += 1;
        source.begin().expect("begin");
        source.state().expect("state");
        let refused = source.flush(0).await;
        assert!(
            matches!(refused, ClusterGrainRpcResp::Err(GrainError::StaleEpoch(_))),
            "{refused:?}"
        );
        source.assert_refused();
        assert_eq!(fence(&pair.store, &source.key), held);
    }
    pair.stop().await;
}

/// A store whose fence claims wait for the test.
#[derive(Default)]
struct SlowFence {
    inner: InMemoryGrainStore,
    gate: (Mutex<(bool, bool)>, std::sync::Condvar),
}

impl SlowFence {
    fn is_fencing(&self) -> bool {
        lock(&self.gate.0).0
    }

    fn release(&self) {
        lock(&self.gate.0).1 = true;
        self.gate.1.notify_all();
    }
}

impl GrainStorageAdapter for SlowFence {
    fn store_id(&self) -> StoreId {
        self.inner.store_id()
    }
    fn current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError> {
        GrainStorageAdapter::current_epoch(&self.inner, key)
    }
    fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError> {
        let mut gate = lock(&self.gate.0);
        gate.0 = true;
        let wait = self.gate.1.wait_timeout_while(gate, HANG, |gate| !gate.1);
        drop(wait.expect("gate"));
        self.inner.claim_fence(key, epoch)
    }
    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError> {
        self.inner.fence_bump_and_load(key, min_next_epoch)
    }
    fn fence_bump_and_load_if_rewrite_needed(
        &self,
        key: &GrainKey,
        target_schema: u32,
        min_next_epoch: u64,
    ) -> Result<RewriteLoadOutcome, StorageError> {
        self.inner
            .fence_bump_and_load_if_rewrite_needed(key, target_schema, min_next_epoch)
    }
    fn fence_bump_and_snapshot_if_epoch(
        &self,
        key: &GrainKey,
        expected_from_epoch: u64,
        new_epoch: u64,
        prune_through: u64,
        snapshot: &SnapshotRecord,
    ) -> Result<(), StorageError> {
        self.inner.fence_bump_and_snapshot_if_epoch(
            key,
            expected_from_epoch,
            new_epoch,
            prune_through,
            snapshot,
        )
    }
    fn put_snapshot(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<(), StorageError> {
        self.inner
            .put_snapshot(key, epoch, snapshot, prune_journal_through)
    }
    fn replace_snapshot_and_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError> {
        self.inner
            .replace_snapshot_and_journal(key, epoch, snapshot, journal)
    }
    fn append_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        self.inner.append_journal(key, epoch, records)
    }
    fn put_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder: &ReminderRecord,
    ) -> Result<(), StorageError> {
        self.inner.put_reminder(key, epoch, reminder)
    }
    fn ack_or_advance_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        id: ReminderId,
        expected_due_epoch_ms: u64,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        self.inner
            .ack_or_advance_reminder(key, epoch, id, expected_due_epoch_ms, next_due_ms)
    }
    fn cancel_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        id: ReminderId,
        receipt: Option<&CancelReceipt<'_>>,
    ) -> Result<bool, StorageError> {
        self.inner.cancel_reminder(key, epoch, id, receipt)
    }
    fn list_shard_reminders(
        &self,
        shard_idx: usize,
        shard_count: usize,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
        self.inner.list_shard_reminders(shard_idx, shard_count)
    }
    fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError> {
        self.inner.put_branch(key, branch)
    }
    fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
        self.inner.list_branches(key)
    }
    fn merge_branches(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<(&SnapshotRecord, u64)>,
        merged: &[BranchRecord],
    ) -> Result<(), StorageError> {
        self.inner.merge_branches(key, epoch, snapshot, merged)
    }
    fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError> {
        self.inner.has_state(key)
    }
    fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
        self.inner.purge_grain(key)
    }
    fn list_keys_by_type(
        &self,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<ListKeysPage, StorageError> {
        self.inner.list_keys_by_type(grain_type, cursor, limit)
    }
}

/// A cancelled installation keeps its slot until the store has finished fencing for it, so
/// that fence cannot stop an activation that starts later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_installation_keeps_its_slot_while_the_store_fences() {
    let pair = Pair::start().await;
    let slow = Arc::new(SlowFence::default());
    let host = &pair.hosts[1];
    host.register_grain::<Notes<VOLATILE>>(slow.clone())
        .expect("register again");
    let source = Source::new::<VOLATILE>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.state().expect("state");
    let installing = tokio::spawn(source.flush(0));
    until("fencing", || slow.is_fencing()).await;
    let abort = HandoffFrame::AbortHandoff {
        handoff_id: source.id.clone(),
    };
    source.send(abort).map(drop).expect("abort");
    let refused = installing.await.expect("join");
    assert!(
        matches!(refused, ClusterGrainRpcResp::Err(_)),
        "{refused:?}"
    );
    assert!(
        host.slots.is_moving_in(&source.key),
        "the store still works"
    );
    assert_eq!(fence(&slow.inner, &source.key), 0);
    slow.release();
    until("freed", || !host.slots.is_moving_in(&source.key)).await;
    assert_eq!(fence(&slow.inner, &source.key), source.epoch.as_u64());
    pair.stop().await;
}

/// A move whose end the target did not confirm failed, and a drain does not count it. The
/// source keeps telling the target, which then opens the grain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unconfirmed_tail_fails_the_move() {
    let pair = Pair::start().await;
    let (key, _) = pair.started::<VOLATILE>("k").await;
    pair.on_frame(|frame| match frame {
        HandoffFrame::TailComplete { .. } => Fate::Lost,
        _ => Fate::Arrives,
    });
    let drained = pair.hosts[0].drain_local_grains_to(&pair.names[1]).await;
    assert!(
        matches!(&drained, Err(GrainError::HandoffFailed(why)) if why.contains("moved to move_b")),
        "{drained:?}"
    );
    assert!(pair.hosts[1].slots.is_moving_in(&key));
    pair.on_frame(|_| Fate::Arrives);
    for at in [0, 1] {
        assert_eq!(pair.call(at, &key, READ).await, Ok(vec![1]));
    }
    assert!(pair.hosts[1].slots.is_live_resident(&key));
    pair.stop().await;
}

/// So did one that lost mail on the way. The grain runs on the target without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_tail_frame_fails_the_move() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<VOLATILE>("k").await;
    let (done, passivated) = ReplyResponder::new_async();
    let done = Mutex::new(Some(done));
    pair.on_frame(move |frame| match frame {
        HandoffFrame::HandoffFlushed { .. } => {
            let _ = handle.mail.send(cast(2)).expect("frozen");
            let passivate = GrainEnvelope::PassivateIfIdle {
                force: true,
                now_mono_ms: 0,
                done: lock(&done).take(),
                expected_epoch: None,
            };
            handle.mail.deliver(passivate).expect("frozen");
            Fate::Arrives
        }
        HandoffFrame::ForwardedEnvelope { .. } => Fate::Lost,
        _ => Fate::Arrives,
    });
    let err = pair.move_over(&key).await.expect_err("the cast was lost");
    assert_eq!(passivated.await, Ok(Err(err)));
    assert!(pair.hosts[1].slots.is_live_resident(&key));
    assert_eq!(pair.call(0, &key, READ).await, Ok(vec![1]));
    pair.stop().await;
}

/// Nothing fences a grain without durability, so the target opens it without its source's
/// word only once that incarnation of the source has left the ring.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_volatile_grain_opens_only_once_its_source_has_left() {
    let mut pair = Pair::start().await;
    let source_vm = pair.vms.remove(0);
    let source = Source::new::<VOLATILE>(&pair, &pair.names[0], "k");
    source.install().await;
    let arrival = source.cs.arrival(&source.id).expect("installed");
    source.quiet_for(HANDOFF_QUIET * 2);
    until("asked", || arrival.settling.load(Ordering::Acquire)).await;
    until("asked in vain", || {
        !arrival.settling.load(Ordering::Acquire)
    })
    .await;
    assert!(!source.runs(), "its source still runs");

    let _ = source_vm.stop().await.expect("stop the source");
    until("opened", || source.runs()).await;
    drop(source);
    pair.stop().await;
}

/// The mail sent with a grain, and after it, fits the grain's queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forwarded_mail_respects_the_queue_limit() {
    let pair = Pair::start().await;
    let full = Err(GrainError::ActivationQueueFull);
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "prefix");
    source.begin().expect("begin");
    source.state().expect("state");
    source.cast(0, 2).expect("room");
    source.cast(1, 3).expect("room");
    assert_eq!(source.cast(2, 4), full);
    let refused = source.flush(2).await;
    assert!(
        matches!(refused, ClusterGrainRpcResp::Err(_)),
        "{refused:?}"
    );
    source.assert_refused();

    let mut source = Source::new::<DURABLE>(&pair, &pair.names[0], "tail");
    source.id.seq += 1;
    source.install().await;
    let wait = ForwardedGrainEnv::Call {
        origin_node: pair.names[0].as_str().to_owned(),
        forward_id: u64::MAX,
        chain_id: 1,
        request_id: None,
        payload: Bytes::from(encoded(WAIT)),
    };
    let wait = wait.encode_bytes().expect("encode");
    source.mail(0, wait).expect("room");
    waits(DURABLE).await;
    source.cast(1, 2).expect("room");
    assert_eq!(source.cast(2, 3), full);
    source.complete(3).expect_err("3 is missing");
    release(DURABLE);
    until("room", || source.cast(2, 3).is_ok()).await;
    source.complete(3).expect("complete");
    assert_eq!(pair.call(1, &source.key, READ).await, Ok(vec![1, 2, 3]));
    pair.stop().await;
}

/// Callers that keep sending while a grain opens fill the slot's queue once, not again each
/// time the grain takes the mail held there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_opening_grain_takes_one_queue_of_held_mail() {
    const CASTERS: usize = 4;
    let pair = Pair::start().await;
    let host = &pair.hosts[1];
    for round in 0..20 {
        let mut source = Source::new::<DURABLE>(&pair, &pair.names[0], &round.to_string());
        source.id.seq += round;
        source.install().await;
        let arrival = source.cs.arrival(&source.id).expect("installed");
        let ResidentHandle::Async(handle) = &arrival.resident else {
            panic!("a Rust grain");
        };
        let (wait, waited) = call(WAIT);
        handle.mail.deliver(wait).expect("runs");
        waits(DURABLE).await;
        source.cast(0, 2).expect("room");

        let done = AtomicBool::new(false);
        let sending = std::sync::Barrier::new(CASTERS + 1);
        let accepted: usize = std::thread::scope(|scope| {
            let casters: Vec<_> = (0..CASTERS)
                .map(|_| {
                    scope.spawn(|| {
                        let mut accepted = 0;
                        sending.wait();
                        while !done.load(Ordering::Acquire) {
                            let sent = host.cast_if_here(&source.key, None, encoded(3));
                            accepted += usize::from(sent == Ok(Ok(())));
                        }
                        accepted
                    })
                })
                .collect();
            sending.wait();
            std::thread::sleep(Duration::from_millis(2));
            let completed = source.complete(1);
            done.store(true, Ordering::Release);
            completed.expect("complete");
            casters.into_iter().map(|c| c.join().expect("join")).sum()
        });
        release(DURABLE);
        waited.await.expect("answered").expect("ran");
        assert_eq!(accepted, 2, "one queue, in round {round}");
    }
    pair.stop().await;
}

/// A grain that stops before its slot opens leaves its mail to its successor, ahead of the
/// mail that came too late for it, the mail held in the slot, and any new mail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_arrival_leaves_its_mail_in_order() {
    let pair = Pair::start().await;
    let host = &pair.hosts[1];
    let source = Source::new::<DURABLE>(&pair, &pair.names[0], "k");
    source.install().await;
    let arrival = source.cs.arrival(&source.id).expect("installed");
    let ResidentHandle::Async(handle) = &arrival.resident else {
        panic!("a Rust grain");
    };
    let (wait, stopped) = call(WAIT);
    handle.mail.deliver(wait).expect("runs");
    waits(DURABLE).await;
    source.cast(0, 2).expect("tail");
    for note in [20, 21] {
        host.dispatch_async_cast(&source.key, None, encoded(note))
            .expect("held");
    }
    let last = {
        let (host, cs, key) = (Arc::clone(host), Arc::clone(&source.cs), source.key.clone());
        tokio::spawn(async move {
            loop {
                match host.run_if_here(&cs, &key, 0, &read()).await {
                    Err(GrainError::ActivationQueueFull) => tokio::task::yield_now().await,
                    ran => break ran,
                }
            }
        })
    };
    handle.mail.process_exit_eviction()();
    stopped.await.expect("answered").expect_err("stopped");
    until("ended", || arrival.has_ended(host)).await;
    source.cast(1, 3).expect("too late for the grain");
    source.complete(2).expect("complete");

    let ran = tokio::time::timeout(HANG, last).await.expect("answered");
    let (notes, residence) = ran.expect("join").expect("ran").expect("here");
    // The moved state was never stored.
    assert_eq!(decode_grain_bytes(&notes), Ok(vec![2_i64, 3, 20, 21]));
    let epoch = residence.expect("known").epoch;
    assert!(epoch > source.epoch, "the successor ran it");
    pair.stop().await;
}

/// A durable grain that fails once its state is stored starts again from there, and runs the
/// waiting cast before any new mail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_failure_restarts_the_grain_with_its_cast_first() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<DURABLE>("k").await;
    let held = fence(&pair.store, &key);
    let (second, answer) = call(9);
    let second = Mutex::new(Some(second));
    pair.on_frame(move |frame| match frame {
        HandoffFrame::BeginHandoff { .. } => {
            let _ = handle.mail.send(cast(2)).expect("frozen");
            let second = lock(&second).take().expect("one move");
            handle.mail.deliver(second).expect("frozen");
            Fate::Arrives
        }
        HandoffFrame::ForwardedEnvelope { .. } => Fate::Lost,
        _ => Fate::Arrives,
    });
    let err = pair.move_over(&key).await.expect_err("the mail was lost");
    assert_eq!(pair.call(0, &key, 3).await, Ok(vec![1, 2, 3]));
    assert_eq!(answer.await, Ok(Err(err)));
    assert!(pair.hosts[0].slots.is_live_resident(&key));
    assert_eq!(fence(&pair.store, &key), held + 2);
    pair.stop().await;
}

/// A cast sent again waits for room in a full queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cast_sent_again_waits_for_room() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<DURABLE>("k").await;
    let (wait, _answer) = call(WAIT);
    handle.mail.deliver(wait).expect("runs");
    waits(DURABLE).await;
    assert_eq!(handle.mail.send(cast(2)).expect("runs"), Ok(()));
    let full = Err(GrainError::ActivationQueueFull);
    assert_eq!(handle.mail.send(cast(9)).expect("runs"), full);
    pair.hosts[0].dispatch_mail_again(&key, vec![cast(3), cast(4)]);
    tokio::time::sleep(QUEUE_FULL_PAUSE * 3).await;
    release(DURABLE);
    let ran = async {
        while pair.call(0, &key, READ).await != Ok(vec![1, 2, 3, 4]) {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(HANG, ran).await.expect("all ran");
    pair.stop().await;
}

/// A move gives up on a grain that does not finish its turn, and the grain serves on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_grain_outlasts_the_freeze_deadline() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<VOLATILE>("k").await;
    let (wait, _answer) = call(WAIT);
    handle.mail.deliver(wait).expect("runs");
    waits(VOLATILE).await;
    let moved = pair.move_over(&key).await;
    assert!(
        matches!(&moved, Err(GrainError::HandoffFailed(why)) if why.contains("timed out")),
        "{moved:?}"
    );
    release(VOLATILE);
    assert_eq!(pair.call(0, &key, 2).await, Ok(vec![1, 2]));
    pair.move_over(&key).await.expect("moved");
    assert_eq!(pair.call(0, &key, READ).await, Ok(vec![1, 2]));
    pair.stop().await;
}

/// The target gives up on a grain that does not start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stuck_start_frees_the_slot() {
    let pair = Pair::start().await;
    let source = Source::new::<GATED>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.state().expect("state");
    let installing = tokio::spawn(source.flush(0));
    waits(GATED).await;
    source.quiet_for(HANDOFF_QUIET / 2);
    assert!(pair.hosts[1].slots.is_moving_in(&source.key));
    source.quiet_for(HANDOFF_QUIET);
    let refused = tokio::time::timeout(HANG, installing).await.expect("ends");
    assert!(
        matches!(refused, Ok(ClusterGrainRpcResp::Err(_))),
        "{refused:?}"
    );
    source.assert_refused();
    pair.stop().await;
}

/// One whose source has left the cluster ends at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_departed_source_cancels_a_stuck_start() {
    let pair = Pair::start().await;
    let mut source = Source::new::<GATED>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.state().expect("state");
    let installing = tokio::spawn(source.flush(0));
    waits(GATED).await;
    source.departs();
    let ended = tokio::time::timeout(HANDOFF_QUIET / 2, installing).await;
    let refused = ended.expect("not only once the source was quiet");
    assert!(
        matches!(refused, Ok(ClusterGrainRpcResp::Err(_))),
        "{refused:?}"
    );
    source.assert_refused();
    pair.stop().await;
}

/// A grain whose fence another activation takes while it starts is not confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_taken_during_the_start_refuses_the_grain() {
    let pair = Pair::start().await;
    let source = Source::new::<GATED>(&pair, &pair.names[0], "k");
    source.begin().expect("begin");
    source.state().expect("state");
    let installing = tokio::spawn(source.flush(0));
    waits(GATED).await;
    let taken = pair.store.fence_bump_and_load(&source.key, 0);
    let taken = taken.expect("fence").epoch;
    release(GATED);
    let refused = tokio::time::timeout(HANG, installing).await.expect("ends");
    assert!(
        matches!(
            refused,
            Ok(ClusterGrainRpcResp::Err(GrainError::StaleEpoch(_)))
        ),
        "{refused:?}"
    );
    source.assert_refused();
    assert_eq!(fence(&pair.store, &source.key), taken);
    pair.stop().await;
}

/// A source whose state does not get through tells the target at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_state_transfer_is_aborted() {
    let pair = Pair::start().await;
    let (key, _) = pair.started::<DURABLE>("k").await;
    pair.on_frame(|frame| match frame {
        HandoffFrame::StateChunk { .. } => Fate::Lost,
        _ => Fate::Arrives,
    });
    pair.move_over(&key).await.expect_err("the state was lost");
    let cs = pair.cluster(1);
    let aborted = || {
        let handoffs = lock(&cs.incoming_handoffs);
        let mut stages = handoffs.values().map(|handoff| &handoff.stage);
        stages.all(|stage| matches!(stage, IncomingStage::Done(Err(_))))
    };
    let waited = tokio::time::timeout(HANDOFF_QUIET / 4, until("aborted", aborted));
    waited.await.expect("long before the target gives up");
    pair.stop().await;
}

/// A lease round ends with the majority, whatever the other members do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_round_does_not_wait_for_stragglers() {
    let pair = Pair::start_with(None, 1).await;
    let unanswered = pair.hosts[0]
        .renew_cluster_lease_once(&pair.cluster(0))
        .await;
    assert_eq!(unanswered.len(), 1);
    pair.stop().await;
}

#[cfg(feature = "test-observability")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_lease_fences_grains_in_single_and_multi_voter_clusters() {
    use crate::grain_host::PassivationOutcome;

    struct Consistent;
    impl GrainSpec for Consistent {
        const GRAIN_TYPE: &'static str = "lease_consistency_probe";
        const OPTIONS: GrainOptions = GrainOptions::single()
            .partition(PartitionPolicy::Consistency {
                lease_ttl: Duration::from_secs(10),
            })
            .idle_timeout(None);
        type Key = String;
        type State = ();
        type Call = ();
        type Reply = ();
        type Cast = crate::NoMessage;

        fn initial_state(_: &String) {}

        async fn handle_call((): (), _: &GrainCtx<Self>) -> Result<(), GrainError> {
            Ok(())
        }

        async fn on_passivate(ctx: &GrainCtx<Self>) -> Result<(), GrainError> {
            ctx.extension::<AtomicBool>()
                .expect("hook witness")
                .store(true, Ordering::Release);
            Ok(())
        }
    }

    for voters in [1, 2] {
        let pair = Pair::start_with(None, voters).await;
        let host = Arc::clone(&pair.hosts[0]);
        let cs = pair.cluster(0);
        let hook_ran = Arc::new(AtomicBool::new(false));
        host.insert_extension(Arc::clone(&hook_ran));
        host.register_grain::<Consistent>(pair.store.clone())
            .expect("register");
        let ring = cs.coord.current_ring();
        let grain = (0..100)
            .map(|id| host.grain::<Consistent>(&id.to_string()).expect("ref"))
            .find(|grain| ring.owner_for(grain.key()).expect("owner").node == pair.names[0])
            .expect("local grain");
        let key = grain.key();
        grain
            .call((), Duration::from_secs(5))
            .await
            .expect("lease valid");
        let (epoch, _) = host.slots.lookup_resident(key).expect("resident");
        assert_eq!(
            host.directory().lookup(key).expect("directory").epoch,
            epoch
        );

        let observer = host.await_passivation(key, HANG);
        tokio::pin!(observer);
        assert!(futures_util::poll!(&mut observer).is_pending());
        let departed = tokio::task::block_in_place(|| pair.vms[0].expire_grain_lease_now(HANG))
            .expect("expire lease and wait");
        assert_eq!(departed, [(key.clone(), epoch)]);
        assert_eq!(
            observer.await,
            Ok(PassivationOutcome::Fenced(GrainError::LeaseExpired))
        );
        assert!(host.slots.lookup_resident(key).is_none());
        assert!(host.directory().lookup(key).is_none());
        assert!(!hook_ran.load(Ordering::Acquire));
        assert_eq!(
            grain.call((), Duration::from_secs(5)).await,
            Err(GrainError::LeaseExpired)
        );

        pair.vms[0].restore_grain_lease_heartbeats();
        host.refresh_connected_ring_members().await;
        grain
            .call((), Duration::from_secs(5))
            .await
            .expect("heartbeat renewed the lease");
        assert!(host.directory().lookup(key).expect("new residence").epoch > epoch);
        pair.stop().await;
    }
}

/// A cast that its arbiter passes on reports what the grain's node said.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_cast_reports_a_full_queue() {
    let pair = Pair::start().await;
    let key = pair.owned_by_second(Notes::<DURABLE>::GRAIN_TYPE);
    let host = &pair.hosts[0];
    let handle = host.resolve_or_activate_async(&key).await.expect("start");
    let residence = host.async_residence(&handle).expect("runs");
    let node = pair.names[0].clone();
    let residence = ClusterGrainResidence::from_local_residence(node, residence);
    pair.cluster(1)
        .adopt_residence(&pair.hosts[1], &key, Some(residence));
    let (wait, _answer) = call(WAIT);
    handle.mail.deliver(wait).expect("runs");
    waits(DURABLE).await;
    let cs = pair.cluster(0);
    let send = async || {
        let cast = RemoteCast {
            node: pair.names[1].clone(),
            cached_epoch: None,
            chain_id: None,
            payload: encoded(2),
        };
        host.send_remote_cast(&cs, &key, cast).await
    };
    assert_eq!(send().await, Ok(()));
    assert_eq!(send().await, Err(GrainError::ActivationQueueFull));
    release(DURABLE);
    assert_eq!(pair.call(1, &key, READ).await, Ok(vec![2]));
    pair.stop().await;
}

/// A cast sent to a node that no longer runs its grain is routed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cast_follows_a_stale_residence() {
    let pair = Pair::start().await;
    let (key, handle) = pair.started::<DURABLE>("k").await;
    let cs = pair.cluster(0);
    let cast = RemoteCast {
        node: pair.names[1].clone(),
        cached_epoch: Some(handle.epoch),
        chain_id: None,
        payload: encoded(2),
    };
    assert_eq!(
        pair.hosts[0].send_remote_cast(&cs, &key, cast).await,
        Ok(())
    );
    assert_eq!(pair.call(0, &key, READ).await, Ok(vec![1, 2]));
    pair.stop().await;
}

#[cfg(feature = "beam-core")]
mod beam {
    use super::*;
    use crate::grain_beam::{BeamGrainActor, test_vm::compile_probe};

    const PROBE: &str = r#"
-module(move_probe).
-export([register/0, register_again/0, activate/2, handle_call/3, handle_cast/2, started/0,
         release/0]).

register() ->
    dreamvm_grain:register_type(move_probe, #{module => ?MODULE, durability => snapshot}).

register_again() ->
    dreamvm_grain:register_type(move_probe, #{
        module => ?MODULE, durability => snapshot, max_queued_requests => 7
    }).

activate(<<"gated">>, {snapshot, S}) ->
    persistent_term:put(?MODULE, self()),
    receive go -> {ok, S} end;
activate(_Id, fresh) -> {ok, []};
activate(_Id, {snapshot, S}) -> {ok, S}.

handle_call(wait, _From, S) ->
    persistent_term:put(?MODULE, self()),
    receive go -> {reply, lists:reverse(S), S} end;
handle_call(read, _From, S) -> {reply, lists:reverse(S), S};
handle_call(N, _From, S) -> {reply, lists:reverse([N | S]), [N | S]}.

handle_cast(N, S) -> {noreply, [N | S]}.

started() -> is_pid(persistent_term:get(?MODULE, none)).

release() -> persistent_term:get(?MODULE) ! go, ok.
"#;

    async fn eval(pair: &Pair, at: usize, function: &str) -> erly_etf::Term {
        pair.vms[at]
            .node()
            .eval("move_probe", function, Vec::<i64>::new(), HANG)
            .await
            .expect(function)
    }

    /// Wait until a grain on node `at` waits for `release`.
    async fn started(pair: &Pair, at: usize) {
        let waits = async {
            loop {
                if let erly_etf::Term::Atom(ref a) = eval(pair, at, "started").await
                    && a.as_str() == "true"
                {
                    break;
                }
            }
        };
        tokio::time::timeout(HANG, waits).await.expect("started");
    }

    fn resident(host: &GrainHost, key: &GrainKey) -> Arc<BeamGrainActor> {
        match host.slots.lookup_resident(key) {
            Some((_, ResidentHandle::Beam(actor))) => actor,
            _ => panic!("the grain runs"),
        }
    }

    /// A BEAM grain whose move fails before its mail was sent resumes, and runs that mail.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_early_failure_resumes_a_beam_grain_with_its_mail() {
        let pair = Pair::start_with(Some(compile_probe("move_probe", PROBE)), 2).await;
        for at in [0, 1] {
            eval(&pair, at, "register").await;
        }
        let host = &pair.hosts[0];
        let key = GrainKey::from_static("move_probe", "k");
        host.resolve_or_activate_beam(&key).expect("start");
        let wait = encode_grain_bytes(&Atom::known("wait")).expect("encode");
        let waiting = tokio::spawn({
            let (host, key) = (Arc::clone(host), key.clone());
            async move {
                host.dispatch_polyglot_async_call(&key, None, None, wait)
                    .await
            }
        });
        started(&pair, 0).await;

        pair.on_frame(|_| Fate::Lost);
        let actor = resident(host, &key);
        let moving = tokio::spawn({
            let (host, key, to) = (Arc::clone(host), key.clone(), pair.names[1].clone());
            async move { host.migrate_grain_to(&key, &to).await }
        });
        until("freezing", || actor.is_freezing()).await;
        let (second, answer) = call(2);
        host.enqueue_envelope_to_beam_actor(&actor, second);
        host.enqueue_envelope_to_beam_actor(&actor, cast(3));
        eval(&pair, 0, "release").await;

        waiting.await.expect("join").expect("the running call");
        moving.await.expect("join").expect_err("lost");
        let two = encode_grain_bytes(&vec![2_i64]).expect("encode");
        let answer = tokio::time::timeout(HANG, answer).await.expect("answered");
        assert_eq!(answer, Ok(Ok(two)));
        assert_eq!(read_notes(host, &key).await, Ok(vec![2, 3]));
        pair.stop().await;
    }

    async fn read_notes(host: &Arc<GrainHost>, key: &GrainKey) -> Result<Vec<i64>, GrainError> {
        let read = encode_grain_bytes(&Atom::known("read")).expect("encode");
        let notes = host.dispatch_polyglot_async_call(key, None, None, read);
        decode_grain_bytes(&tokio::time::timeout(HANG, notes).await.expect("answered")?)
    }

    /// [`super::a_failed_state_transfer_leaves_the_fence`] for a BEAM grain, whose state was
    /// never stored.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_state_transfer_leaves_a_beam_grains_fence() {
        let pair = Pair::start_with(Some(compile_probe("move_probe", PROBE)), 2).await;
        for at in [0, 1] {
            pair.hosts[at].set_default_store(pair.store.clone());
            eval(&pair, at, "register").await;
        }
        let host = &pair.hosts[0];
        let key = GrainKey::from_static("move_probe", "k");
        let epoch = host.resolve_or_activate_beam(&key).expect("start").epoch;
        let held = fence(&pair.store, &key);
        let mut expected = Vec::new();
        for (note, lose_begin) in [(1, true), (2, false)] {
            host.enqueue_envelope_to_beam_actor(&resident(host, &key), cast(note));
            expected.push(note);
            pair.on_frame(move |frame| match frame {
                HandoffFrame::BeginHandoff { .. } if lose_begin => Fate::Lost,
                HandoffFrame::StateChunk { .. } => Fate::Lost,
                _ => Fate::Arrives,
            });
            pair.move_over(&key).await.expect_err("the frame was lost");
            assert_eq!(fence(&pair.store, &key), held);
            assert_eq!(resident(host, &key).epoch, epoch);
            assert_eq!(read_notes(host, &key).await, Ok(expected.clone()));
        }
        pair.on_frame(|_| Fate::Arrives);
        pair.move_over(&key).await.expect("moved");
        assert_eq!(read_notes(host, &key).await, Ok(expected));
        pair.stop().await;
    }

    /// [`super::a_store_swapped_after_begin_refuses_the_grain`] for a BEAM grain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_store_swapped_after_begin_refuses_a_beam_grain() {
        for fenced in [false, true] {
            let pair = Pair::start_with(Some(compile_probe("move_probe", PROBE)), 2).await;
            let host = &pair.hosts[1];
            host.set_default_store(pair.store.clone());
            eval(&pair, 1, "register").await;
            let key = GrainKey::from_static("move_probe", "k");
            let source = Source::of(&pair, &pair.names[0], key);
            source.begin().expect("begin");
            source.state().expect("state");
            let other = source.other_store(fenced);
            let held = fence(&other, &source.key);
            host.set_default_store(other.clone());
            eval(&pair, 1, "register_again").await;
            let refused = source.flush(0).await;
            assert!(
                matches!(
                    refused,
                    ClusterGrainRpcResp::Err(GrainError::StoreMismatch { .. })
                ),
                "{refused:?}"
            );
            source.assert_refused();
            assert_eq!(fence(&other, &source.key), held);
            pair.stop().await;
        }
    }

    /// [`super::a_new_registration_refuses_a_grain_moving_in_under_the_old`] for a BEAM grain.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_registration_refuses_a_beam_grain_moving_in_under_the_old() {
        let pair = Pair::start_with(Some(compile_probe("move_probe", PROBE)), 2).await;
        let host = &pair.hosts[1];
        host.set_default_store(pair.store.clone());
        eval(&pair, 1, "register").await;
        let key = GrainKey::from_static("move_probe", "gated");
        let source = Source::of(&pair, &pair.names[0], key);
        source.begin().expect("begin");
        source.state().expect("state");
        let installing = tokio::spawn(source.flush(0));
        started(&pair, 1).await;
        let other = Arc::new(InMemoryGrainStore::new());
        host.set_default_store(other.clone());
        eval(&pair, 1, "register_again").await;
        eval(&pair, 1, "release").await;
        let refused = tokio::time::timeout(HANG, installing).await.expect("ends");
        assert!(
            matches!(refused, Ok(ClusterGrainRpcResp::Err(_))),
            "{refused:?}"
        );
        assert!(!source.runs() && !host.slots.is_moving_in(&source.key));
        assert!(host.directory.lookup(&source.key).is_none());
        assert_eq!(fence(&other, &source.key), 0);
        pair.stop().await;
    }
}
