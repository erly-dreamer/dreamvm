//! Conformance and behavioral verification of [`DirectNodeSubstrate`] and
//! [`QueuedNodeSubstrate`] over `dreamvm-core-actor` (`ActorKernel`,
//! `PidSlotDirectory`, and `LocalTimerWheel`) + `dreamvm-core-word::erly_bridge`.

use std::thread;

use dreamvm_core_actor::substrate::{
    ActorKernelHandle, CoreMailbox, CoreSubstrateError, DirectNodeSubstrate, QueuedNodeSubstrate,
};
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{NodeSubstrate, SendTarget, SpawnOptions};
use erly_node_substrate_conformance::{
    ConformanceSubject, DownTarget, EchoHost, Observed, demonitor_by_name_stops_down,
    demonitor_stops_down, exit_kill_rewrites_reason_to_killed,
    exit_normal_to_non_trapping_is_ignored, kill_is_untrappable, link_nonnormal_kills,
    link_normal_does_not_propagate, link_to_missing_pid_returns_error,
    link_to_trapping_delivers_exit, monitor_by_registered_name_fires_down_on_target_exit,
    monitor_by_unregistered_name_fires_noproc, monitor_down_on_exit, monitor_down_on_terminate,
    monitor_stale_incarnation_pid_fires_noproc, monitor_terminated_local_pid_fires_noproc,
    monitor_untraced_local_pid_fires_noproc, reply_gen_call_returns_ok,
    reply_spawn_request_returns_ok, run_identity, run_timers, send_to_alias_ref_records_attempt,
    send_to_local_pid_delivers_message, send_to_registered_name_delivers_to_pid,
    send_to_remote_name_records_attempt, send_to_remote_pid_records_attempt,
    send_to_unregistered_name_fails, spawn_local_named_name_collision_returns_error,
    trap_exit_delivers_signal, unlink_stops_propagation,
};
use erly_symbols::{Atom, MonitorTarget, Pid as ErlPid, Ref as ErlRef};

const TEST_NODE: &str = "core@127.0.0.1";
const TEST_CREATION: u32 = 3;

fn classify_mailbox_message(message: EtfTerm) -> Observed {
    if let EtfTerm::Tuple(fields) = &message {
        if fields.len() == 3 && fields[0] == EtfTerm::Atom(Atom::known("EXIT")) {
            return Observed::Exit {
                reason: fields[2].clone(),
            };
        }
        if fields.len() == 5 && fields[0] == EtfTerm::Atom(Atom::known("DOWN")) {
            let target = match &fields[3] {
                EtfTerm::Tuple(object) if object.len() == 2 => match (&object[0], &object[1]) {
                    (EtfTerm::Atom(name), EtfTerm::Atom(_)) => {
                        DownTarget::Name { name: name.clone() }
                    }
                    _ => DownTarget::Pid,
                },
                _ => DownTarget::Pid,
            };
            return Observed::Down {
                reason: fields[4].clone(),
                target,
            };
        }
    }
    Observed::Message(message)
}

fn drain_observed_mailbox(mailbox: &CoreMailbox) -> Vec<Observed> {
    let mut out: Vec<Observed> = mailbox
        .drain_messages()
        .into_iter()
        .map(classify_mailbox_message)
        .collect();
    if let Some(reason) = mailbox.take_killed_reason() {
        out.push(Observed::Killed { reason });
    }
    out
}

// ============================================================================
// 1. DirectNodeSubstrate Conformance Subject (0 MPSC, 0 pump()!)
// ============================================================================

struct DirectSubject {
    sub: DirectNodeSubstrate,
}

impl DirectSubject {
    fn new() -> Self {
        Self {
            sub: DirectNodeSubstrate::new_standalone(TEST_NODE, TEST_CREATION)
                .expect("valid DirectNodeSubstrate"),
        }
    }
}

impl ConformanceSubject for DirectSubject {
    type Substrate = DirectNodeSubstrate;

    fn substrate(&mut self) -> &mut Self::Substrate {
        &mut self.sub
    }

    fn observe(mailbox: &mut CoreMailbox) -> Vec<Observed> {
        drain_observed_mailbox(mailbox)
    }
}

#[test]
fn direct_node_substrate_passes_identity_and_timer_tiers() {
    let mut subject = DirectSubject::new();
    run_identity(&mut subject);
    run_timers(&mut subject);
}

#[test]
fn direct_node_substrate_passes_all_27_signal_and_reply_scenarios() {
    monitor_down_on_terminate(&mut DirectSubject::new());
    monitor_down_on_exit(&mut DirectSubject::new());
    trap_exit_delivers_signal(&mut DirectSubject::new());
    exit_normal_to_non_trapping_is_ignored(&mut DirectSubject::new());
    exit_kill_rewrites_reason_to_killed(&mut DirectSubject::new());
    kill_is_untrappable(&mut DirectSubject::new());
    link_normal_does_not_propagate(&mut DirectSubject::new());
    link_nonnormal_kills(&mut DirectSubject::new());
    link_to_trapping_delivers_exit(&mut DirectSubject::new());
    link_to_missing_pid_returns_error(&mut DirectSubject::new());
    unlink_stops_propagation(&mut DirectSubject::new());
    demonitor_stops_down(&mut DirectSubject::new());
    monitor_by_unregistered_name_fires_noproc(&mut DirectSubject::new());
    monitor_untraced_local_pid_fires_noproc(&mut DirectSubject::new());
    monitor_terminated_local_pid_fires_noproc(&mut DirectSubject::new());
    monitor_stale_incarnation_pid_fires_noproc(&mut DirectSubject::new());
    monitor_by_registered_name_fires_down_on_target_exit(&mut DirectSubject::new());
    demonitor_by_name_stops_down(&mut DirectSubject::new());
    send_to_local_pid_delivers_message(&mut DirectSubject::new());
    send_to_registered_name_delivers_to_pid(&mut DirectSubject::new());
    send_to_unregistered_name_fails(&mut DirectSubject::new());
    send_to_remote_pid_records_attempt(&mut DirectSubject::new());
    send_to_remote_name_records_attempt(&mut DirectSubject::new());
    send_to_alias_ref_records_attempt(&mut DirectSubject::new());
    spawn_local_named_name_collision_returns_error(&mut DirectSubject::new());
    reply_gen_call_returns_ok(&mut DirectSubject::new());
    reply_spawn_request_returns_ok(&mut DirectSubject::new());
}

#[test]
fn direct_node_substrate_local_timer_wheel_fire_and_o1_cancel() {
    let kernel = ActorKernelHandle::new(TEST_NODE, TEST_CREATION).expect("valid kernel");
    let mut sub = kernel.direct_substrate();
    let (owner, _ob) = sub.spawn_local(SpawnOptions::default()).expect("owner");
    let (dest, db) = sub.spawn_local(SpawnOptions::default()).expect("dest");

    // 1. Wrapped timer (`erlang:start_timer/3`) delivers `{timeout, Ref, Payload}`.
    let payload = EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("tick")),
        EtfTerm::SmallInteger(42),
    ]);
    let tref_wrapped = sub
        .start_timer(owner.clone(), dest.clone(), 50, payload.clone(), true)
        .expect("arm wrapped timer");

    // 2. Unwrapped timer (`erlang:send_after/3`) delivers bare `Payload`.
    let bare_msg = EtfTerm::Binary(b"send_after_bytes".to_vec());
    let _tref_bare = sub
        .start_timer(owner.clone(), dest.clone(), 75, bare_msg.clone(), false)
        .expect("arm bare timer");

    // 3. Cancelled timer returns remaining ms and never fires.
    let tref_cancel = sub
        .start_timer(
            owner.clone(),
            dest.clone(),
            120,
            EtfTerm::Atom(Atom::known("cancelled")),
            false,
        )
        .expect("arm cancellable timer");

    kernel.advance_timers_to(20);
    assert!(db.drain_messages().is_empty());

    let rem = sub
        .cancel_timer(owner.clone(), &tref_cancel)
        .expect("cancel active timer");
    assert_eq!(rem, Some(100));
    assert_eq!(
        sub.cancel_timer(owner.clone(), &tref_cancel)
            .expect("second cancel"),
        None
    );

    // Advance past 50ms -> wrapped timer fires.
    kernel.advance_timers_to(50);
    assert_eq!(
        db.drain_messages(),
        vec![EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("timeout")),
            EtfTerm::Reference(tref_wrapped.clone()),
            payload,
        ])]
    );
    // Cancel after fire -> None.
    assert_eq!(
        sub.cancel_timer(owner, &tref_wrapped)
            .expect("post-fire cancel"),
        None
    );

    // Advance past 150ms -> bare timer at 75ms fires; cancelled timer at 120ms does NOT fire.
    kernel.advance_timers_to(150);
    assert_eq!(db.drain_messages(), vec![bare_msg]);
}

#[test]
fn direct_node_substrate_drives_erly_echo_host_with_zero_channels() {
    let mut sub =
        DirectNodeSubstrate::new_standalone(TEST_NODE, TEST_CREATION).expect("valid substrate");
    let mut echo_host = EchoHost::start(&mut sub, Atom::known("echo_srv")).expect("start EchoHost");
    let (caller, caller_mb) = sub.spawn_local(SpawnOptions::default()).expect("caller");
    let call_ref = sub.local_ref();

    let gen_call = EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("$gen_call")),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller),
            EtfTerm::Reference(call_ref.clone()),
        ]),
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("echo")),
            EtfTerm::Atom(Atom::known("ping_direct")),
        ]),
    ]);
    sub.send(SendTarget::LocalName(Atom::known("echo_srv")), gen_call)
        .expect("send $gen_call by registered name");

    let ev = echo_host
        .mailbox()
        .try_recv_event()
        .expect("$gen_call decoded as SubstrateEvent::GenCall");
    echo_host
        .handle_event(&mut sub, ev)
        .expect("EchoHost handles $gen_call synchronously");

    assert_eq!(
        caller_mb.try_recv(),
        Some(EtfTerm::Tuple(vec![
            EtfTerm::Reference(call_ref),
            EtfTerm::Atom(Atom::known("ping_direct")),
        ]))
    );
}

// ============================================================================
// 2. QueuedNodeSubstrate Conformance Subject + Off-Thread Lock-Free Reads
// ============================================================================

struct QueuedSubject {
    kernel: ActorKernelHandle,
    queued: QueuedNodeSubstrate,
}

impl QueuedSubject {
    fn new() -> Self {
        let kernel = ActorKernelHandle::new(TEST_NODE, TEST_CREATION).expect("valid kernel");
        let queued = kernel.queued_substrate();
        Self { kernel, queued }
    }
}

impl NodeSubstrate for QueuedSubject {
    type Mailbox = CoreMailbox;
    type Error = CoreSubstrateError;

    fn local_pid(&mut self) -> ErlPid {
        self.queued.local_pid()
    }

    fn local_ref(&mut self) -> ErlRef {
        self.queued.local_ref()
    }

    fn spawn_local(
        &mut self,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        let out = self.queued.spawn_local(options)?;
        self.kernel.service();
        Ok(out)
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        let out = self.queued.spawn_local_named(name, options)?;
        self.kernel.service();
        Ok(out)
    }

    fn terminate_local(&mut self, pid: &ErlPid) {
        self.queued.terminate_local(pid);
        self.kernel.service();
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        self.queued.send(target, message)?;
        self.kernel.service();
        Ok(())
    }

    fn monitor(&mut self, from: ErlPid, target: MonitorTarget) -> Result<ErlRef, Self::Error> {
        let r = self.queued.monitor(from, target)?;
        self.kernel.service();
        Ok(r)
    }

    fn demonitor(&mut self, from: ErlPid, ref_: ErlRef) -> Result<(), Self::Error> {
        self.queued.demonitor(from, ref_)?;
        self.kernel.service();
        Ok(())
    }

    fn link(
        &mut self,
        from: ErlPid,
        to: erly_node_substrate::LinkTarget,
    ) -> Result<(), Self::Error> {
        self.queued.link(from, to)?;
        self.kernel.service();
        Ok(())
    }

    fn unlink(
        &mut self,
        from: ErlPid,
        to: erly_node_substrate::LinkTarget,
    ) -> Result<(), Self::Error> {
        self.queued.unlink(from, to)?;
        self.kernel.service();
        Ok(())
    }

    fn exit(&mut self, to: ErlPid, reason: EtfTerm) -> Result<(), Self::Error> {
        self.queued.exit(to, reason)?;
        self.kernel.service();
        Ok(())
    }

    fn register(&mut self, name: Atom, pid: ErlPid) -> Result<(), Self::Error> {
        self.queued.register(name, pid)
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.queued.unregister(name)
    }

    fn whereis(&self, name: &Atom) -> Option<ErlPid> {
        self.queued.whereis(name)
    }

    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        self.queued.is_process_alive(pid)
    }

    fn is_local_pid(&self, pid: &ErlPid) -> bool {
        self.queued.is_local_pid(pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &erly_node_substrate::GenCallEnvelope,
        reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        self.queued.reply_gen_call(envelope, reply)?;
        self.kernel.service();
        Ok(())
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &ErlRef,
        requester: &ErlPid,
        response: erly_node_substrate::SpawnResponse,
    ) -> Result<(), Self::Error> {
        self.queued
            .reply_spawn_request(request_ref, requester, response)?;
        self.kernel.service();
        Ok(())
    }

    fn request_apply(
        &mut self,
        device: ErlPid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        self.queued
            .request_apply(device, token, module, function, args)?;
        self.kernel.service();
        Ok(())
    }
}

impl ConformanceSubject for QueuedSubject {
    type Substrate = Self;

    fn substrate(&mut self) -> &mut Self::Substrate {
        self
    }

    fn observe(mailbox: &mut CoreMailbox) -> Vec<Observed> {
        drain_observed_mailbox(mailbox)
    }
}

#[test]
fn queued_node_substrate_passes_full_conformance_battery() {
    let mut subject = QueuedSubject::new();
    run_identity(&mut subject);
    run_timers(&mut subject);

    monitor_down_on_terminate(&mut QueuedSubject::new());
    monitor_down_on_exit(&mut QueuedSubject::new());
    trap_exit_delivers_signal(&mut QueuedSubject::new());
    exit_normal_to_non_trapping_is_ignored(&mut QueuedSubject::new());
    exit_kill_rewrites_reason_to_killed(&mut QueuedSubject::new());
    kill_is_untrappable(&mut QueuedSubject::new());
    link_normal_does_not_propagate(&mut QueuedSubject::new());
    link_nonnormal_kills(&mut QueuedSubject::new());
    link_to_trapping_delivers_exit(&mut QueuedSubject::new());
    link_to_missing_pid_returns_error(&mut QueuedSubject::new());
    unlink_stops_propagation(&mut QueuedSubject::new());
    demonitor_stops_down(&mut QueuedSubject::new());
    monitor_by_unregistered_name_fires_noproc(&mut QueuedSubject::new());
    monitor_untraced_local_pid_fires_noproc(&mut QueuedSubject::new());
    monitor_terminated_local_pid_fires_noproc(&mut QueuedSubject::new());
    monitor_stale_incarnation_pid_fires_noproc(&mut QueuedSubject::new());
    monitor_by_registered_name_fires_down_on_target_exit(&mut QueuedSubject::new());
    demonitor_by_name_stops_down(&mut QueuedSubject::new());
    send_to_local_pid_delivers_message(&mut QueuedSubject::new());
    send_to_registered_name_delivers_to_pid(&mut QueuedSubject::new());
    send_to_unregistered_name_fails(&mut QueuedSubject::new());
    send_to_remote_pid_records_attempt(&mut QueuedSubject::new());
    send_to_remote_name_records_attempt(&mut QueuedSubject::new());
    send_to_alias_ref_records_attempt(&mut QueuedSubject::new());
    spawn_local_named_name_collision_returns_error(&mut QueuedSubject::new());
    reply_gen_call_returns_ok(&mut QueuedSubject::new());
    reply_spawn_request_returns_ok(&mut QueuedSubject::new());
}

#[test]
fn queued_node_substrate_serves_off_thread_whereis_and_liveness_without_kernel_service() {
    let kernel = ActorKernelHandle::new(TEST_NODE, TEST_CREATION).expect("valid kernel");
    let mut direct = kernel.direct_substrate();
    let reg_name = Atom::known("file_server_2");
    let (server_pid, server_mb) = direct
        .spawn_local_named(reg_name.clone(), SpawnOptions::default())
        .expect("spawn_local_named on direct");

    let mut queued = kernel.queued_substrate();
    let server_pid_for_thread = server_pid.clone();
    let reg_for_thread = reg_name.clone();

    // Off-thread worker queries `whereis`, `is_process_alive`, spawns its own pid, and pushes
    // a message while the owning kernel thread is NOT running `service()` — proving zero
    // `SubstrateQuery` round-trip stall!
    let (worker_pid, _worker_mb) = thread::spawn(move || {
        assert_eq!(
            queued.whereis(&reg_for_thread),
            Some(server_pid_for_thread.clone())
        );
        assert!(queued.is_process_alive(&server_pid_for_thread));
        let (wp, wmb) = queued
            .spawn_local(SpawnOptions::default())
            .expect("off-thread spawn_local");
        assert!(queued.is_process_alive(&wp));
        queued
            .send(
                SendTarget::LocalName(reg_for_thread),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("from_thread")),
                    EtfTerm::Pid(wp.clone()),
                ]),
            )
            .expect("off-thread send by name");
        (wp, wmb)
    })
    .join()
    .expect("off-thread substrate operations succeed without kernel blocking");

    // Kernel services queued ingress -> message lands in `server_mb`.
    kernel.service();
    assert_eq!(
        server_mb.try_recv(),
        Some(EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("from_thread")),
            EtfTerm::Pid(worker_pid),
        ]))
    );
}

#[test]
fn core_substrate_etf_to_detached_handles_large_lists_and_overflow_charlists() {
    let kernel = ActorKernelHandle::new(TEST_NODE, TEST_CREATION).expect("valid kernel");
    let mut direct = kernel.direct_substrate();
    let (rx_pid, rx_mb) = direct
        .spawn_local(SpawnOptions::default())
        .expect("spawn receiver");

    // 1. > 256-element heterogeneous proper list (`LIST_EXT`) round-trips losslessly.
    let large_list = EtfTerm::List {
        elements: (1..=400_i32)
            .map(|i| {
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("entry")),
                    EtfTerm::Integer(i * 1000),
                    EtfTerm::Binary(format!("payload-{i}").into_bytes()),
                ])
            })
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    };

    // 2. 1 KiB ASCII charlist (`STRING_EXT`: 1027 wire bytes -> 257 initial young words,
    //    decoding 1024 cons cells = 2048 words and spilling into `OverflowScratch`!).
    let charlist_etf = EtfTerm::List {
        elements: (0..1024_usize)
            .map(|i| EtfTerm::SmallInteger(b'a' + ((i % 26) as u8)))
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    };

    // Deliver both through `DirectNodeSubstrate::send` -> `CoreMailbox`!
    direct
        .send(SendTarget::LocalPid(rx_pid.clone()), large_list.clone())
        .expect("send large_list");
    direct
        .send(SendTarget::LocalPid(rx_pid), charlist_etf.clone())
        .expect("send charlist");
    kernel.service();
    assert_eq!(rx_mb.try_recv(), Some(large_list));
    assert_eq!(rx_mb.try_recv(), Some(charlist_etf));
}
