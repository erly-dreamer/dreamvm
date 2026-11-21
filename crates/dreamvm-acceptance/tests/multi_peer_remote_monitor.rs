//! Mutual-TLS process monitors across real `CoreDreamNode` coordinators.
//!
//! Exercises remote PID and `{RegName, Node}` process monitors (`DOP_MONITOR_P`,
//! `DOP_DEMONITOR_P`, `DOP_MONITOR_P_EXIT` / `DOP_PAYLOAD_MONITOR_P_EXIT`, and
//! `nodedown -> noconnection`) over mutual-TLS distribution sockets and a
//! private EPMD instance. Covers normal and abnormal target exit, `demonitor`
//! cancellation before exit, `demonitor(..., [flush])` scrubbing after `'DOWN'`
//! delivery, absent PID / unregistered-name `noproc`, name rebinding, watcher
//! retirement, and connection loss / reconnect isolation.

mod harness;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_core_actor::kernel::{PidSlotDirectory, fold_signal_into_actor};
use dreamvm_core_actor::{
    Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm, LocalTimerWheel,
};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_heap::region::TurnRead;
use dreamvm_core_word::{
    AtomTable, BrandWord, HDR_EXTERNAL_ID, HDR_LOCAL_REF, HDR_SUBTAG_MASK, NodeIdentityTable,
    RawWord, TAG_BOXED,
};
use dreamvm_distribution::core_dist::{CoreDistPeer, CoreMonitorTarget};
use dreamvm_node::{CoreDistributionRuntime, CoreDreamNode, CoreTlsConfig};
use erly_symbols::NodeName;

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "monitorteststcookie";
const NODE_NAMES: [&str; 2] = ["mon1@127.0.0.1", "mon2@127.0.0.1"];

struct NoopBody;

impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DownObject {
    ExternalPid { packed_id_serial: u64 },
    Name { reg_name: String, node_name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedDown {
    mon_ref_id: u64,
    object: DownObject,
    reason: String,
}

fn pack_local_pid_id_serial(pid: RawWord) -> u64 {
    let (sched, gen_val, local_id) = pid.as_pid().expect("local pid");
    let serial = ((u32::from(sched) & 0x3FF) << 14) | (u32::from(gen_val) & 0x3FFF);
    (u64::from(serial) << 32) | u64::from(local_id)
}

fn read_tuple_elem<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    tup: BrandWord<'turn>,
    one_based: usize,
) -> RawWord {
    read.tuple_element_1based(tup, one_based)
        .expect("tuple element")
        .raw()
}

fn read_atom_str(atoms: &AtomTable, word: RawWord) -> String {
    let id = word.as_atom().expect("atom word");
    atoms.resolve(id).expect("atom id")
}

fn parse_down_message(atoms: &AtomTable, actor: &Actor, msg: RawWord) -> Option<ObservedDown> {
    actor
        .exec
        .heap
        .with_turn_read(msg, |read, w| {
            if read.tuple_arity(w) != Some(5) {
                return None;
            }
            if read_atom_str(atoms, read_tuple_elem(read, w, 1)) != "DOWN" {
                return None;
            }
            if read_atom_str(atoms, read_tuple_elem(read, w, 3)) != "process" {
                return None;
            }
            let ref_w = read_tuple_elem(read, w, 2);
            if ref_w.tag() != TAG_BOXED {
                return None;
            }
            let ref_tail = read.space_slice(ref_w.0);
            let ridx = ref_w.ptr_index();
            if (ref_tail.get(ridx)?.0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF {
                return None;
            }
            let mon_ref_id = ref_tail.get(ridx + 1)?.0;

            let obj_w = read_tuple_elem(read, w, 4);
            let object =
                if let Some(2) = read.tuple_arity(BrandWord::from_raw_unchecked_brand(obj_w)) {
                    let obj_bw = read.tuple_element_1based(w, 4)?;
                    let reg_name = read_atom_str(atoms, read_tuple_elem(read, obj_bw, 1));
                    let node_name = read_atom_str(atoms, read_tuple_elem(read, obj_bw, 2));
                    DownObject::Name {
                        reg_name,
                        node_name,
                    }
                } else {
                    let obj_tail = read.space_slice(obj_w.0);
                    let oidx = obj_w.ptr_index();
                    assert_eq!(
                        obj_tail.get(oidx)?.0 & HDR_SUBTAG_MASK,
                        HDR_EXTERNAL_ID,
                        "expected external PID in DOWN tuple"
                    );
                    let packed_id_serial = obj_tail.get(oidx + 1)?.0;
                    DownObject::ExternalPid { packed_id_serial }
                };

            let reason = read_atom_str(atoms, read_tuple_elem(read, w, 5));
            Some(ObservedDown {
                mon_ref_id,
                object,
                reason,
            })
        })
        .flatten()
}

struct MonitorNode {
    name: NodeName,
    atoms: Arc<AtomTable>,
    dir: Arc<PidSlotDirectory>,
    wheel: LocalTimerWheel,
    actors: HashMap<RawWord, Actor>,
    active_out: HashMap<u64, (RawWord, NodeName, CoreMonitorTarget)>,
    rt: Option<CoreDistributionRuntime>,
}

impl MonitorNode {
    async fn start(name: &str, epmd: SocketAddr, cert: &Path, key: &Path, ca: &Path) -> Self {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let dir = PidSlotDirectory::new(
            2,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let parsed = NodeName::parse(name).expect("valid node name");
        let node = CoreDreamNode::start(
            parsed.clone(),
            COOKIE,
            Arc::clone(&atoms),
            nodes,
            Arc::clone(&dir),
        )
        .expect("start CoreDreamNode")
        .with_visibility(true)
        .with_epmd(epmd)
        .with_tls(CoreTlsConfig::mutual_auth(cert, key, ca));
        node.listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("listen and register on private EPMD");
        let rt = CoreDistributionRuntime::start(node, None).expect("start runtime");
        Self {
            name: parsed,
            atoms,
            dir,
            wheel: LocalTimerWheel::new(1),
            actors: HashMap::new(),
            active_out: HashMap::new(),
            rt: Some(rt),
        }
    }

    fn node(&self) -> &CoreDreamNode {
        self.rt.as_ref().expect("runtime active").node()
    }

    fn spawn_actor(&mut self) -> RawWord {
        let (_, pid, _) = self.dir.reserve_pid_on(0);
        self.actors.insert(
            pid,
            Actor::new_rust_async(pid, Box::new(NoopBody), 2048, 512),
        );
        pid
    }

    fn drain_signals(&mut self) {
        for (&pid, actor) in &mut self.actors {
            let Some((sched, _, slot_idx)) = pid.as_pid() else {
                continue;
            };
            let Some(slot) = self.dir.shards[sched as usize].slot_arc(slot_idx) else {
                continue;
            };
            let mut drained = Vec::new_in(OriginAlloc::new());
            slot.drain_into(&mut drained);
            for sig in drained {
                let _ = fold_signal_into_actor(actor, sig, &self.dir, &mut self.wheel);
            }
        }
    }

    fn monitor_in_count(&mut self, target_pid: RawWord) -> usize {
        self.drain_signals();
        self.actors
            .get(&target_pid)
            .map_or(0, |actor| actor.exec.monitors.len())
    }

    fn unread_mailbox_len(&mut self, pid: RawWord) -> usize {
        self.drain_signals();
        self.actors.get(&pid).map_or(0, |actor| {
            actor
                .exec
                .mailbox
                .entries
                .len()
                .saturating_sub(actor.hot.msg_head as usize)
        })
    }

    fn monitor_remote_pid(
        &mut self,
        watcher: RawWord,
        peer: &NodeName,
        remote_pid: RawWord,
    ) -> u64 {
        let peer_slot = self
            .node()
            .peer_handle(peer)
            .expect("connected peer handle")
            .peer_slot();
        let target = CoreMonitorTarget::Pid {
            node_slot: peer_slot,
            packed_id_serial: pack_local_pid_id_serial(remote_pid),
        };
        let mon_ref_id = CoreDistPeer::alloc_monitor_ref_id();
        self.node()
            .monitor_p(peer, watcher, target, mon_ref_id, None)
            .expect("send DOP_MONITOR_P");
        self.active_out
            .insert(mon_ref_id, (watcher, peer.clone(), target));
        mon_ref_id
    }

    fn monitor_remote_name(&mut self, watcher: RawWord, peer: &NodeName, reg_name: &str) -> u64 {
        let name_atom = self.atoms.intern(reg_name);
        let target = CoreMonitorTarget::RegisteredName { name_atom };
        let mon_ref_id = CoreDistPeer::alloc_monitor_ref_id();
        self.node()
            .monitor_p(peer, watcher, target, mon_ref_id, None)
            .expect("send named DOP_MONITOR_P");
        self.active_out
            .insert(mon_ref_id, (watcher, peer.clone(), target));
        mon_ref_id
    }

    /// Cancels `mon_ref_id` (`erlang:demonitor(Ref, [info[, flush]])`), returning
    /// `true` if the monitor had not yet delivered a `'DOWN'` message into `watcher`'s
    /// mailbox and scrubbing any matching `'DOWN'` when `flush` is `true`.
    fn demonitor(&mut self, watcher: RawWord, mon_ref_id: u64, flush: bool) -> bool {
        self.drain_signals();
        if let Some((_, peer, target)) = self.active_out.remove(&mon_ref_id) {
            let _ = self.node().demonitor_p(&peer, watcher, target, mon_ref_id);
        }
        let atoms = Arc::clone(&self.atoms);
        let Some(actor) = self.actors.get_mut(&watcher) else {
            return false;
        };
        let start = actor.hot.msg_head as usize;
        let matching_idx = (start..actor.exec.mailbox.entries.len()).find(|&idx| {
            let msg = actor.exec.mailbox.entries[idx];
            parse_down_message(&atoms, actor, msg).is_some_and(|d| d.mon_ref_id == mon_ref_id)
        });
        if let Some(idx) = matching_idx {
            if flush {
                let mut mh = actor.hot.msg_head;
                let mut sc = (idx - start) as u32;
                let mut psc = actor.hot.prio_save_cursor;
                let _ = actor
                    .exec
                    .mailbox
                    .remove_at_cursor_with_prio_and_seq(&mut mh, &mut sc, &mut psc);
                actor.hot.msg_head = mh;
                actor.hot.prio_save_cursor = psc;
            }
            false
        } else {
            true
        }
    }

    fn take_down(&mut self, watcher: RawWord) -> Option<ObservedDown> {
        self.drain_signals();
        let atoms = Arc::clone(&self.atoms);
        let actor = self.actors.get_mut(&watcher)?;
        let start = actor.hot.msg_head as usize;
        for idx in start..actor.exec.mailbox.entries.len() {
            let msg = actor.exec.mailbox.entries[idx];
            if let Some(down) = parse_down_message(&atoms, actor, msg) {
                let mut mh = actor.hot.msg_head;
                let mut sc = (idx - start) as u32;
                let mut psc = actor.hot.prio_save_cursor;
                let _ = actor
                    .exec
                    .mailbox
                    .remove_at_cursor_with_prio_and_seq(&mut mh, &mut sc, &mut psc);
                actor.hot.msg_head = mh;
                actor.hot.prio_save_cursor = psc;
                self.active_out.remove(&down.mon_ref_id);
                return Some(down);
            }
        }
        None
    }

    async fn await_down(&mut self, watcher: RawWord, timeout: Duration) -> ObservedDown {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(down) = self.take_down(watcher) {
                return down;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for remote DOWN on {:?}",
                self.name
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn exit_actor(&mut self, pid: RawWord, reason_atom: &str) {
        let Some((sched, _, _)) = pid.as_pid() else {
            return;
        };
        let _ = self.dir.shards[sched as usize].release_slot(pid);
        if let Some(name_atom) = self.dir.registered_name_of(pid) {
            let _ = self.dir.unregister_name(name_atom);
        }
        self.actors.remove(&pid);
        let to_cancel: Vec<(NodeName, CoreMonitorTarget, u64)> = self
            .active_out
            .iter()
            .filter(|(_, (w, _, _))| *w == pid)
            .map(|(&ref_id, (_, peer, tgt))| (peer.clone(), *tgt, ref_id))
            .collect();
        for (peer, tgt, ref_id) in to_cancel {
            self.active_out.remove(&ref_id);
            let _ = self.node().demonitor_p(&peer, pid, tgt, ref_id);
        }
        let reason_id = self.atoms.intern(reason_atom);
        self.node().notify_local_process_exit(
            pid,
            DetachedTerm::immediate(RawWord::atom(reason_id)),
            None,
        );
    }

    fn register(&self, name: &str, pid: RawWord) {
        let atom = self.atoms.intern(name);
        assert!(self.dir.register_name(atom, pid), "register {name}");
    }

    fn unregister(&self, name: &str) {
        let atom = self.atoms.intern(name);
        assert!(self.dir.unregister_name(atom), "unregister {name}");
    }

    async fn shutdown(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.finish_shutdown().await;
        }
    }
}

async fn setup(tag: &str) -> Option<(EpmdGuard, ClusterPki, MonitorNode, MonitorNode)> {
    if !epmd_available() {
        return None;
    }
    let epmd = EpmdGuard::start()?;
    let address: SocketAddr = epmd.address().parse().expect("epmd socket addr");
    let pki = ClusterPki::generate(tag, 2);
    let a = MonitorNode::start(
        NODE_NAMES[0],
        address,
        &pki.node_dist[0].cert_pem,
        &pki.node_dist[0].key_pem,
        &pki.ca_pem,
    )
    .await;
    let b = MonitorNode::start(
        NODE_NAMES[1],
        address,
        &pki.node_dist[1].cert_pem,
        &pki.node_dist[1].key_pem,
        &pki.ca_pem,
    )
    .await;

    assert!(
        a.node()
            .connect_node(&b.name)
            .await
            .expect("mutual-TLS connect a -> b")
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while !b.node().is_connected(&a.name) {
        assert!(
            Instant::now() < deadline,
            "b did not admit mutual-TLS peer a"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Some((epmd, pki, a, b))
}

async fn wait_monitor_count(node: &mut MonitorNode, pid: RawWord, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while node.monitor_in_count(pid) != expected {
        assert!(
            Instant::now() < deadline,
            "expected monitor_in_count={expected}, got {}",
            node.monitor_in_count(pid)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn remote_exit_case(tag: &str) {
    let Some((_epmd, _pki, mut a, mut b)) = setup(tag).await else {
        return;
    };
    let target = b.spawn_actor();
    let watcher = a.spawn_actor();
    let mon_ref = a.monitor_remote_pid(watcher, &b.name, target);
    wait_monitor_count(&mut b, target, 1).await;
    b.exit_actor(target, "normal");
    let down = a.await_down(watcher, Duration::from_secs(3)).await;
    assert_eq!(
        down,
        ObservedDown {
            mon_ref_id: mon_ref,
            object: DownObject::ExternalPid {
                packed_id_serial: pack_local_pid_id_serial(target),
            },
            reason: "normal".to_owned(),
        }
    );
    assert!(a.take_down(watcher).is_none(), "only one DOWN fires");
    b.shutdown().await;
    a.shutdown().await;
}

async fn cancelled_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-cancel").await else {
        return;
    };
    let target = b.spawn_actor();
    let watcher = a.spawn_actor();
    let mon_ref = a.monitor_remote_pid(watcher, &b.name, target);
    wait_monitor_count(&mut b, target, 1).await;
    assert!(a.demonitor(watcher, mon_ref, true));
    wait_monitor_count(&mut b, target, 0).await;
    b.exit_actor(target, "normal");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        a.take_down(watcher).is_none(),
        "cancelled monitor cannot fire"
    );
    b.shutdown().await;
    a.shutdown().await;
}

async fn delivered_flush_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-flush").await else {
        return;
    };
    let target = b.spawn_actor();
    let watcher = a.spawn_actor();
    let mon_ref = a.monitor_remote_pid(watcher, &b.name, target);
    wait_monitor_count(&mut b, target, 1).await;
    b.exit_actor(target, "boom");

    let deadline = Instant::now() + Duration::from_secs(3);
    while a.unread_mailbox_len(watcher) == 0 {
        assert!(
            Instant::now() < deadline,
            "delivered DOWN did not reach watcher mailbox"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(a.unread_mailbox_len(watcher), 1);
    assert!(
        !a.demonitor(watcher, mon_ref, true),
        "delivered monitor reports false under [info, flush]"
    );
    assert_eq!(
        a.unread_mailbox_len(watcher),
        0,
        "flush scrubs delivered DOWN from mailbox"
    );
    assert!(a.take_down(watcher).is_none());
    b.shutdown().await;
    a.shutdown().await;
}

async fn node_down_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-node-down").await else {
        return;
    };
    let target = b.spawn_actor();
    let watcher = a.spawn_actor();
    let mon_ref = a.monitor_remote_pid(watcher, &b.name, target);
    wait_monitor_count(&mut b, target, 1).await;
    b.shutdown().await;
    let down = a.await_down(watcher, Duration::from_secs(3)).await;
    assert_eq!(
        down,
        ObservedDown {
            mon_ref_id: mon_ref,
            object: DownObject::ExternalPid {
                packed_id_serial: pack_local_pid_id_serial(target),
            },
            reason: "noconnection".to_owned(),
        }
    );
    a.shutdown().await;
}

async fn nonexistent_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-noproc").await else {
        return;
    };
    let absent_target = RawWord::local_pid(0, 1, 424_242);
    let watcher = a.spawn_actor();
    let mon_ref = a.monitor_remote_pid(watcher, &b.name, absent_target);
    let down = a.await_down(watcher, Duration::from_secs(3)).await;
    assert_eq!(
        down,
        ObservedDown {
            mon_ref_id: mon_ref,
            object: DownObject::ExternalPid {
                packed_id_serial: pack_local_pid_id_serial(absent_target),
            },
            reason: "noproc".to_owned(),
        }
    );
    b.shutdown().await;
    a.shutdown().await;
}

async fn pending_reconnect_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-pending-reconnect").await else {
        return;
    };
    let target = b.spawn_actor();
    let watcher = a.spawn_actor();
    let mon_ref = a.monitor_remote_pid(watcher, &b.name, target);
    wait_monitor_count(&mut b, target, 1).await;

    // Tear down the connection; the active monitor must retire with `noconnection`
    // and never leak as a phantom monitor onto a subsequent connection incarnation.
    assert!(
        a.node()
            .disconnect_node(&b.name)
            .await
            .expect("disconnect b")
    );
    let down = a.await_down(watcher, Duration::from_secs(3)).await;
    assert_eq!(
        down,
        ObservedDown {
            mon_ref_id: mon_ref,
            object: DownObject::ExternalPid {
                packed_id_serial: pack_local_pid_id_serial(target),
            },
            reason: "noconnection".to_owned(),
        }
    );

    // Wait for B to observe disconnect, then reconnect A -> B and verify target has 0 monitors.
    let disc_deadline = Instant::now() + Duration::from_secs(3);
    while b.node().is_connected(&a.name) {
        assert!(
            Instant::now() < disc_deadline,
            "b did not observe disconnect"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        a.node()
            .connect_node(&b.name)
            .await
            .expect("reconnect a -> b")
    );
    wait_monitor_count(&mut b, target, 0).await;
    assert!(a.take_down(watcher).is_none());

    b.shutdown().await;
    a.shutdown().await;
}

async fn registered_name_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-name-lifecycle").await else {
        return;
    };
    let absent_watcher = a.spawn_actor();
    let absent_ref = a.monitor_remote_name(absent_watcher, &b.name, "missing_worker");
    assert_eq!(
        a.await_down(absent_watcher, Duration::from_secs(3)).await,
        ObservedDown {
            mon_ref_id: absent_ref,
            object: DownObject::Name {
                reg_name: "missing_worker".to_owned(),
                node_name: NODE_NAMES[1].to_owned(),
            },
            reason: "noproc".to_owned(),
        }
    );

    let exit_target = b.spawn_actor();
    b.register("exit_worker", exit_target);
    let exit_watcher = a.spawn_actor();
    let exit_ref = a.monitor_remote_name(exit_watcher, &b.name, "exit_worker");
    wait_monitor_count(&mut b, exit_target, 1).await;
    b.exit_actor(exit_target, "normal");
    assert_eq!(
        a.await_down(exit_watcher, Duration::from_secs(3)).await,
        ObservedDown {
            mon_ref_id: exit_ref,
            object: DownObject::Name {
                reg_name: "exit_worker".to_owned(),
                node_name: NODE_NAMES[1].to_owned(),
            },
            reason: "normal".to_owned(),
        }
    );

    let old_target = b.spawn_actor();
    let replacement = b.spawn_actor();
    b.register("moving_worker", old_target);
    let move_watcher = a.spawn_actor();
    let move_ref = a.monitor_remote_name(move_watcher, &b.name, "moving_worker");
    wait_monitor_count(&mut b, old_target, 1).await;
    b.unregister("moving_worker");
    b.register("moving_worker", replacement);
    assert!(a.demonitor(move_watcher, move_ref, false));
    wait_monitor_count(&mut b, old_target, 0).await;
    assert_eq!(
        b.monitor_in_count(replacement),
        0,
        "replacement has no original monitor"
    );

    let watched = b.spawn_actor();
    b.register("watcher_exit_worker", watched);
    let dying_watcher = a.spawn_actor();
    let _ = a.monitor_remote_name(dying_watcher, &b.name, "watcher_exit_worker");
    wait_monitor_count(&mut b, watched, 1).await;
    a.exit_actor(dying_watcher, "normal");
    wait_monitor_count(&mut b, watched, 0).await;

    let down_target = b.spawn_actor();
    b.register("down_worker", down_target);
    let down_watcher = a.spawn_actor();
    let down_ref = a.monitor_remote_name(down_watcher, &b.name, "down_worker");
    wait_monitor_count(&mut b, down_target, 1).await;
    b.shutdown().await;
    assert_eq!(
        a.await_down(down_watcher, Duration::from_secs(3)).await,
        ObservedDown {
            mon_ref_id: down_ref,
            object: DownObject::Name {
                reg_name: "down_worker".to_owned(),
                node_name: NODE_NAMES[1].to_owned(),
            },
            reason: "noconnection".to_owned(),
        }
    );
    assert!(a.take_down(absent_watcher).is_none());
    assert!(a.take_down(exit_watcher).is_none());
    a.shutdown().await;
}

#[tokio::test(flavor = "current_thread")]
async fn remote_process_exit_delivers_down() {
    remote_exit_case("monitor-exit").await;
}

#[tokio::test(flavor = "current_thread")]
async fn demonitor_with_flush_suppresses_down() {
    cancelled_case().await;
}

#[tokio::test(flavor = "current_thread")]
async fn demonitor_flush_scrubs_already_delivered_remote_down() {
    delivered_flush_case().await;
}

#[tokio::test(flavor = "current_thread")]
async fn nodedown_delivers_noconnection_down() {
    node_down_case().await;
}

#[tokio::test(flavor = "current_thread")]
async fn bif_monitor_2_round_trip_delivers_remote_down() {
    remote_exit_case("monitor-bif").await;
}

#[tokio::test(flavor = "current_thread")]
async fn monitor_nonexistent_pid_delivers_noproc_down() {
    nonexistent_case().await;
}

#[tokio::test(flavor = "current_thread")]
async fn pending_dist_monitor_reconnect_race_no_phantom() {
    pending_reconnect_case().await;
}

#[tokio::test(flavor = "current_thread")]
async fn registered_name_monitor_lifecycle_is_ref_owned() {
    registered_name_case().await;
}
