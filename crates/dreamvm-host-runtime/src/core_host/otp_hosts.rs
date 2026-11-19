//! All 7 `erly-*-host-core` OTP runtime hosts wired directly onto
//! `dreamvm_core_actor::substrate::{ActorKernelHandle, DirectNodeSubstrate, QueuedNodeSubstrate}`:
//!
//! 1. [`CoreSupervisorHost`] (`erly-supervisor-host-core`, available in both
//!    `native-processes` and `beam`): `one_for_one`, `one_for_all`, `rest_for_one`,
//!    restart intensity, `auto_shutdown`, and dynamic child management.
//! 2. `CorePgHost` (`erly-pg-host-core`, `beam`): per-scope process-group
//!    registries with automatic member and subscriber cleanup on `DOWN`.
//! 3. `CoreGlobalHost` (`erly-global-host-core`, `beam`): `global_name_server`
//!    with lock-free `is_process_alive` dead-holder release.
//! 4. `CoreCodeHost` (`erly-code-host-core`, `beam`): `code_server` serving
//!    `get_object_code` and `all_loaded` over `$gen_call` and `{code_call, ...}`.
//! 5. `CoreIoHost` (`erly-io-host-core`, `beam`): `group_leader`
//!    `{io_request, From, ReplyAs, Req} -> {io_reply, ReplyAs, Reply}`.
//! 6. `CoreFileHost` (`erly-file-host-core`, `beam`): sandboxed `file_server_2`
//!    and streaming file device PIDs driven over `QueuedNodeSubstrate`.
//! 7. `CoreErpcHost` (`erly-erpc-host-tokio`, `beam`): async `SpawnRequest`
//!    `erpc:execute_call/4` execution + `SpawnReply` + monitor-down result delivery
//!    over `QueuedNodeSubstrate`.

use std::collections::{HashMap, HashSet};
#[cfg(feature = "beam")]
use std::path::PathBuf;
#[cfg(feature = "beam")]
use std::sync::{Arc, Mutex};

use dreamvm_core_actor::substrate::{
    ActorKernelHandle, CoreMailbox, CoreSubstrateError, DirectNodeSubstrate,
};
#[cfg(feature = "beam")]
use dreamvm_core_actor::substrate::{CoreOutboundEffect, QueuedNodeSubstrate};
#[cfg(feature = "beam")]
use erly_code_host_core::{CodeHost, CodeHostError, ModuleEntry};
#[cfg(feature = "beam")]
use erly_erpc_host_tokio::{ErpcCall, ErpcHost};
use erly_etf::Term as EtfTerm;
#[cfg(feature = "beam")]
use erly_file_host_core::{FileHost, FileHostConfig, FileHostError, FileRoot};
#[cfg(feature = "beam")]
use erly_global_host_core::GlobalHost;
#[cfg(feature = "beam")]
use erly_io_host_core::{IoHost, IoHostError, IoRequest, IoSink};
#[cfg(feature = "beam")]
use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, SendTarget, SpawnRequest, SpawnResponse, TimerError,
};
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
#[cfg(feature = "beam")]
use erly_pg_host_core::{PgHost, PgHostError};
use erly_supervisor_host_core::{
    AutoShutdown, ChildCounts, ChildSpec, ChildStatus, ChildType, Modules, RestartStrategy,
    RestartType, Shutdown, SupervisorHost, SupervisorHostError, WhichChild,
};
use erly_symbols::{Atom, Pid as ErlPid};
#[cfg(feature = "beam")]
use erly_symbols::{MonitorTarget, NodeName, Ref as ErlRef};

use crate::core_host::gen_server::classify_mailbox_etf_event;

// ============================================================================
// 1. `CoreSupervisorHost` (`erly-supervisor-host-core` — `native-processes` + `beam`)
// ============================================================================

/// Child factory closure invoked on initial start and every supervisor restart.
pub type CoreChildStarter =
    Box<dyn FnMut(&mut DirectNodeSubstrate) -> Result<ErlPid, String> + 'static>;

/// Specification + starter pair passed to [`CoreSupervisorHost::start`] or
/// [`CoreSupervisorHost::start_child`].
pub struct CoreSupervisedChild {
    /// OTP `ChildSpec` (`id`, `restart_type`, `shutdown`, `child_type`, `significant`).
    pub spec: ChildSpec,
    /// Repeatable factory spawning a fresh child actor on `DirectNodeSubstrate`.
    pub starter: CoreChildStarter,
}

impl CoreSupervisedChild {
    /// Creates a permanent worker child with a repeatable starter closure.
    pub fn worker<F>(id: &str, starter: F) -> Self
    where
        F: FnMut(&mut DirectNodeSubstrate) -> Result<ErlPid, String> + 'static,
    {
        Self {
            spec: ChildSpec {
                id: Atom::from_utf8(id.as_bytes()).expect("valid child id atom"),
                restart_type: RestartType::Permanent,
                shutdown: Shutdown::Timeout(5_000),
                child_type: ChildType::Worker,
                modules: Modules::Dynamic,
                significant: false,
            },
            starter: Box::new(starter),
        }
    }

    /// Overrides the OTP `ChildSpec` metadata on this child.
    #[must_use]
    pub fn with_spec(mut self, spec: ChildSpec) -> Self {
        self.spec = spec;
        self
    }
}

/// OTP supervisor driver wrapping [`erly_supervisor_host_core::SupervisorHost`]
/// directly over [`DirectNodeSubstrate`].
pub struct CoreSupervisorHost {
    kernel: ActorKernelHandle,
    substrate: DirectNodeSubstrate,
    sup: SupervisorHost<CoreMailbox>,
    starters: HashMap<Atom, CoreChildStarter>,
    stopped: bool,
}

impl CoreSupervisorHost {
    /// Boots a supervisor actor on `kernel` with `strategy`, `(max_restarts, max_seconds)`,
    /// `auto_shutdown`, and initial `children` (rolling back started children in reverse
    /// order if any initial child fails to start).
    pub fn start(
        kernel: &ActorKernelHandle,
        name: Option<&str>,
        strategy: RestartStrategy,
        max_restarts: u32,
        max_seconds: u64,
        auto_shutdown: AutoShutdown,
        children: Vec<CoreSupervisedChild>,
    ) -> Result<Self, SupervisorHostError<CoreSubstrateError>> {
        let mut substrate = kernel.direct_substrate();
        let opts = SpawnOptions { trap_exit: true };
        let (sup_pid, mailbox) = match name {
            Some(reg_name) => {
                let atom_name = Atom::from_utf8(reg_name.as_bytes()).map_err(|e| {
                    SupervisorHostError::Substrate(CoreSubstrateError::TermConversion(
                        e.to_string(),
                    ))
                })?;
                substrate
                    .spawn_local_named(atom_name, opts)
                    .map_err(SupervisorHostError::Substrate)?
            }
            None => substrate
                .spawn_local(opts)
                .map_err(SupervisorHostError::Substrate)?,
        };

        let mut sup = SupervisorHost::with_pid(
            sup_pid.clone(),
            mailbox,
            strategy,
            max_restarts,
            max_seconds,
        );
        sup.set_auto_shutdown(auto_shutdown)?;

        let mut host = Self {
            kernel: kernel.clone(),
            substrate,
            sup,
            starters: HashMap::new(),
            stopped: false,
        };

        for mut child in children {
            if let Err(err) = host.start_initial_one(&mut child) {
                host.shutdown_all_surviving();
                host.substrate.terminate_local(&sup_pid);
                host.stopped = true;
                return Err(err);
            }
        }
        Ok(host)
    }

    fn start_initial_one(
        &mut self,
        child: &mut CoreSupervisedChild,
    ) -> Result<ErlPid, SupervisorHostError<CoreSubstrateError>> {
        self.sup.validate_for_start(&child.spec)?;
        let pid = (child.starter)(&mut self.substrate).map_err(|msg| {
            SupervisorHostError::ChildStartFailed {
                id: child.spec.id.clone(),
                source: msg.into(),
            }
        })?;
        let id = child.spec.id.clone();
        let placeholder: CoreChildStarter = Box::new(|_| Err("placeholder".to_owned()));
        let real_starter = core::mem::replace(&mut child.starter, placeholder);
        self.starters.insert(id.clone(), real_starter);
        if let Err(e) =
            self.sup
                .register_started_child(&mut self.substrate, child.spec.clone(), pid.clone())
        {
            self.starters.remove(&id);
            self.substrate.terminate_local(&pid);
            return Err(e);
        }
        self.drain_pending_starts()?;
        Ok(pid)
    }

    /// Returns the supervisor's own [`ErlPid`].
    #[inline(always)]
    #[must_use]
    pub fn pid(&self) -> &ErlPid {
        self.sup.self_pid()
    }

    /// Returns `true` if the supervisor has shut down (e.g. due to exceeding
    /// `max_restarts` or `auto_shutdown`).
    #[inline(always)]
    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Lists all current child specifications and statuses (`supervisor:which_children/1`).
    #[must_use]
    pub fn which_children(&self) -> Vec<WhichChild> {
        self.sup.which_children()
    }

    /// Returns aggregate child counts (`supervisor:count_children/1`).
    #[must_use]
    pub fn count_children(&self) -> ChildCounts {
        self.sup.count_children()
    }

    /// Dynamically starts a new child (`supervisor:start_child/2`).
    pub fn start_child(
        &mut self,
        mut child: CoreSupervisedChild,
    ) -> Result<ErlPid, SupervisorHostError<CoreSubstrateError>> {
        if self.sup.strategy() == RestartStrategy::SimpleOneForOne {
            self.sup.validate_for_dynamic_start(&child.spec)?;
        } else {
            self.sup.validate_for_start(&child.spec)?;
        }
        let pid = (child.starter)(&mut self.substrate).map_err(|msg| {
            SupervisorHostError::ChildStartFailed {
                id: child.spec.id.clone(),
                source: msg.into(),
            }
        })?;
        let id = child.spec.id.clone();
        let placeholder: CoreChildStarter = Box::new(|_| Err("placeholder".to_owned()));
        let real_starter = core::mem::replace(&mut child.starter, placeholder);
        self.starters.insert(id.clone(), real_starter);
        if let Err(e) =
            self.sup
                .register_dynamic_started_child(&mut self.substrate, child.spec, pid.clone())
        {
            self.starters.remove(&id);
            self.substrate.terminate_local(&pid);
            return Err(e);
        }
        Ok(pid)
    }

    /// Explicitly terminates a child by ID (`supervisor:terminate_child/2`).
    pub fn terminate_child(
        &mut self,
        id: &str,
    ) -> Result<(), SupervisorHostError<CoreSubstrateError>> {
        let id_atom = Atom::from_utf8(id.as_bytes()).map_err(|e| {
            SupervisorHostError::Substrate(CoreSubstrateError::TermConversion(e.to_string()))
        })?;
        self.sup
            .request_terminate_child(&mut self.substrate, &id_atom)?;
        self.step_events()?;
        self.discard_removed_starters();
        Ok(())
    }

    /// Explicitly restarts a stopped child by ID (`supervisor:restart_child/2`).
    pub fn restart_child(
        &mut self,
        id: &str,
    ) -> Result<ErlPid, SupervisorHostError<CoreSubstrateError>> {
        let id_atom = Atom::from_utf8(id.as_bytes()).map_err(|e| {
            SupervisorHostError::Substrate(CoreSubstrateError::TermConversion(e.to_string()))
        })?;
        let _idx = self.sup.validate_for_restart(&id_atom)?;
        let starter = self.starters.get_mut(&id_atom).ok_or_else(|| {
            SupervisorHostError::ChildStartFailed {
                id: id_atom.clone(),
                source: "missing child starter".into(),
            }
        })?;
        let pid = (starter)(&mut self.substrate).map_err(|msg| {
            SupervisorHostError::ChildStartFailed {
                id: id_atom.clone(),
                source: msg.into(),
            }
        })?;
        if let Err(e) =
            self.sup
                .register_restarted_child(&mut self.substrate, &id_atom, pid.clone())
        {
            self.substrate.terminate_local(&pid);
            return Err(e);
        }
        Ok(pid)
    }

    /// Deletes a stopped child specification (`supervisor:delete_child/2`).
    pub fn delete_child(
        &mut self,
        id: &str,
    ) -> Result<(), SupervisorHostError<CoreSubstrateError>> {
        let id_atom = Atom::from_utf8(id.as_bytes()).map_err(|e| {
            SupervisorHostError::Substrate(CoreSubstrateError::TermConversion(e.to_string()))
        })?;
        self.sup.delete_child(&mut self.substrate, &id_atom)?;
        self.starters.remove(&id_atom);
        Ok(())
    }

    /// Services the underlying `ActorKernel` and drains all queued child `'DOWN'` /
    /// `'EXIT'` signals through `SupervisorHost::handle_event`, applying group
    /// shutdowns (`one_for_all` / `rest_for_one`), restarts, and restart-intensity
    /// termination!
    pub fn step_events(&mut self) -> Result<usize, SupervisorHostError<CoreSubstrateError>> {
        if self.stopped {
            return Ok(0);
        }
        self.kernel.service();
        let mut count = 0usize;
        loop {
            let mut progressed = false;
            while let Some(raw_etf) = self.sup.mailbox().try_recv() {
                let ev = classify_mailbox_etf_event(raw_etf, true);
                if !matches!(
                    ev,
                    SubstrateEvent::MonitorDown { .. } | SubstrateEvent::Exit { .. }
                ) {
                    continue;
                }
                count += 1;
                progressed = true;
                if let Err(err) = self.apply_event_cascade(ev) {
                    self.shutdown_all_surviving();
                    let sup_pid = self.sup.self_pid().clone();
                    let _ = self
                        .substrate
                        .exit(sup_pid, EtfTerm::Atom(Atom::known("shutdown")));
                    self.stopped = true;
                    return Err(err);
                }
                if self.stopped {
                    return Ok(count);
                }
            }
            self.kernel.service();
            if !progressed {
                break;
            }
        }
        self.discard_removed_starters();
        Ok(count)
    }

    fn apply_event_cascade(
        &mut self,
        initial_ev: SubstrateEvent,
    ) -> Result<(), SupervisorHostError<CoreSubstrateError>> {
        let mut next = Some(initial_ev);
        while let Some(ev) = next {
            self.sup.handle_event(&mut self.substrate, ev)?;
            self.kernel.service();
            if self.sup.has_pending_termination() {
                return Ok(());
            }
            self.drain_pending_starts()?;
            while self.sup.has_pending_retries() {
                self.sup.drive_retries(&mut self.substrate)?;
                self.drain_pending_starts()?;
            }
            if self.sup.has_pending_termination() {
                return Ok(());
            }
            next = self.sup.next_buffered();
        }
        Ok(())
    }

    fn drain_pending_starts(&mut self) -> Result<(), SupervisorHostError<CoreSubstrateError>> {
        while let Some(idx) = self.sup.next_pending_start() {
            let id = self.sup.spec_at(idx).id.clone();
            let start_res = match self.starters.get_mut(&id) {
                Some(starter) => (starter)(&mut self.substrate).map_err(|msg| {
                    SupervisorHostError::ChildStartFailed {
                        id: id.clone(),
                        source: msg.into(),
                    }
                }),
                None => Err(SupervisorHostError::ChildStartFailed {
                    id: id.clone(),
                    source: "missing child starter".into(),
                }),
            };
            self.sup
                .apply_start_result(&mut self.substrate, idx, start_res)?;
            self.kernel.service();
        }
        Ok(())
    }

    fn discard_removed_starters(&mut self) {
        let retained: HashSet<Atom> = self
            .sup
            .which_children()
            .into_iter()
            .map(|c| c.id)
            .collect();
        self.starters.retain(|k, _| retained.contains(k));
    }

    fn shutdown_all_surviving(&mut self) {
        let running: Vec<(ErlPid, Shutdown)> = self
            .sup
            .which_children()
            .into_iter()
            .enumerate()
            .rev()
            .filter_map(|(idx, child)| match child.status {
                ChildStatus::Running(pid) => Some((pid, self.sup.spec_at(idx).shutdown)),
                ChildStatus::Restarting | ChildStatus::NotRunning => None,
            })
            .collect();
        for (pid, shutdown) in running {
            let reason = match shutdown {
                Shutdown::BrutalKill => EtfTerm::Atom(Atom::known("kill")),
                Shutdown::Timeout(_) | Shutdown::Infinity => EtfTerm::Atom(Atom::known("shutdown")),
            };
            let _ = self.substrate.exit(pid, reason);
        }
        self.kernel.service();
    }
}

// ============================================================================
// 2. `CorePgHost` (`erly-pg-host-core` over `DirectNodeSubstrate` — `beam`)
// ============================================================================

/// Snapshot of `(Group, Members)` entries returned by [`CorePgHost::monitor_scope`].
#[cfg(feature = "beam")]
pub type CorePgScopeSnapshot = Vec<(EtfTerm, Vec<ErlPid>)>;

/// Per-scope `pg` process-group host driven synchronously over [`DirectNodeSubstrate`].
#[cfg(feature = "beam")]
pub struct CorePgHost {
    kernel: ActorKernelHandle,
    substrate: DirectNodeSubstrate,
    pg: PgHost<CoreMailbox>,
}

#[cfg(feature = "beam")]
impl CorePgHost {
    /// Spawns and registers a `pg` scope under `scope_name` on `kernel`.
    pub fn new(
        kernel: &ActorKernelHandle,
        scope_name: &str,
    ) -> Result<Self, PgHostError<CoreSubstrateError>> {
        let scope = Atom::from_utf8(scope_name.as_bytes()).map_err(|e| {
            PgHostError::Substrate(CoreSubstrateError::TermConversion(e.to_string()))
        })?;
        let mut substrate = kernel.direct_substrate();
        let mut pg = PgHost::with_substrate(&mut substrate, scope)?;
        pg.enable_peer_broadcast(&mut substrate, &[])?;
        Ok(Self {
            kernel: kernel.clone(),
            substrate,
            pg,
        })
    }

    /// Returns the registered scope process PID.
    #[inline(always)]
    #[must_use]
    pub fn pid(&self) -> &ErlPid {
        self.pg.self_pid()
    }

    /// Joins `pids` to `group` (`pg:join/3`).
    pub fn join_many(
        &mut self,
        group: EtfTerm,
        pids: &[ErlPid],
    ) -> Result<(), PgHostError<CoreSubstrateError>> {
        self.pg
            .join_many(&mut self.substrate, group, pids.to_vec())?;
        self.kernel.service();
        Ok(())
    }

    /// Removes `pids` from `group` (`pg:leave/3`).
    pub fn leave_many(
        &mut self,
        group: &EtfTerm,
        pids: &[ErlPid],
    ) -> Result<(), PgHostError<CoreSubstrateError>> {
        self.pg.leave_many(&mut self.substrate, group, pids)?;
        self.kernel.service();
        Ok(())
    }

    /// Returns local members of `group` (`pg:get_local_members/2`).
    #[must_use]
    pub fn get_local_members(&self, group: &EtfTerm) -> Vec<ErlPid> {
        self.pg.get_local_members(group)
    }

    /// Returns all members of `group` (`pg:get_members/2`).
    #[must_use]
    pub fn get_members(&self, group: &EtfTerm) -> Vec<ErlPid> {
        self.pg.get_members(group)
    }

    /// Lists all non-empty groups (`pg:which_groups/1`).
    #[must_use]
    pub fn which_groups(&self) -> Vec<EtfTerm> {
        self.pg.which_groups()
    }

    /// Subscribes `subscriber` to scope-wide membership updates (`pg:monitor_scope/1`).
    pub fn monitor_scope(
        &mut self,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, CorePgScopeSnapshot), PgHostError<CoreSubstrateError>> {
        let out = self.pg.monitor_scope(&mut self.substrate, subscriber)?;
        self.kernel.service();
        Ok(out)
    }

    /// Subscribes `subscriber` to a single `group` (`pg:monitor/2`).
    pub fn monitor_group(
        &mut self,
        group: EtfTerm,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, Vec<ErlPid>), PgHostError<CoreSubstrateError>> {
        let out = self.pg.monitor(&mut self.substrate, group, subscriber)?;
        self.kernel.service();
        Ok(out)
    }

    /// Removes an active subscription (`pg:demonitor/2`).
    pub fn demonitor(&mut self, ref_: &ErlRef) -> bool {
        let removed = self.pg.demonitor(&mut self.substrate, ref_.clone());
        self.kernel.service();
        removed
    }

    /// Drains pending `'DOWN'` monitor notifications in the scope mailbox so exited
    /// members and subscribers are evicted automatically!
    pub fn step_events(&mut self) -> Result<usize, PgHostError<CoreSubstrateError>> {
        self.kernel.service();
        let mut count = 0usize;
        while let Some(raw_etf) = self.pg.mailbox().try_recv() {
            let ev = classify_mailbox_etf_event(raw_etf, false);
            if matches!(ev, SubstrateEvent::MonitorDown { .. }) {
                count += 1;
                self.pg.handle_event(&mut self.substrate, ev)?;
            }
        }
        self.kernel.service();
        Ok(count)
    }
}

// ============================================================================
// 3. `CoreGlobalHost` (`erly-global-host-core` over `DirectNodeSubstrate` — `beam`)
// ============================================================================

/// Local-node `global_name_server` host driven over [`DirectNodeSubstrate`] with
/// lock-free `is_process_alive` dead-holder release.
#[cfg(feature = "beam")]
pub struct CoreGlobalHost {
    kernel: ActorKernelHandle,
    substrate: DirectNodeSubstrate,
    host: GlobalHost<CoreMailbox>,
}

#[cfg(feature = "beam")]
impl CoreGlobalHost {
    /// Spawns and registers `global_name_server` on `kernel`.
    pub fn new(kernel: &ActorKernelHandle) -> Result<Self, CoreSubstrateError> {
        let mut substrate = kernel.direct_substrate();
        let (pid, mailbox) = substrate.spawn_local_named(
            Atom::known("global_name_server"),
            SpawnOptions { trap_exit: false },
        )?;
        let host = GlobalHost::with_pid(pid, mailbox);
        Ok(Self {
            kernel: kernel.clone(),
            substrate,
            host,
        })
    }

    /// Returns the registered `global_name_server` PID.
    #[inline(always)]
    #[must_use]
    pub fn pid(&self) -> &ErlPid {
        self.host.self_pid()
    }

    /// Registers `name -> pid` (`yes` on success, `no` on conflict).
    pub fn register_name(&mut self, name: EtfTerm, pid: ErlPid) -> bool {
        let ok = self
            .host
            .register_name(&mut self.substrate, name, pid)
            .is_ok();
        self.kernel.service();
        ok
    }

    /// Unregisters `name`.
    pub fn unregister_name(&mut self, name: &EtfTerm) {
        self.host.unregister_name(&mut self.substrate, name);
        self.kernel.service();
    }

    /// Looks up `name`, checking authoritative process liveness via `DirectNodeSubstrate`.
    #[must_use]
    pub fn whereis_name(&self, name: &EtfTerm) -> Option<ErlPid> {
        self.host.whereis_name(&self.substrate, name)
    }

    /// Drains `$gen_call` requests (`{register, ...}`, `{unregister, ...}`,
    /// `{whereis_name, ...}`, `{send, ...}`) and `'DOWN'` holder-exit signals!
    pub fn step_events(&mut self) -> usize {
        self.kernel.service();
        let mut count = 0usize;
        while let Some(raw_etf) = self.host.mailbox().try_recv() {
            match classify_mailbox_etf_event(raw_etf, false) {
                SubstrateEvent::GenCall { envelope } => {
                    count += 1;
                    let reply = serve_global_call(&mut self.host, &mut self.substrate, &envelope);
                    let _ = self.substrate.reply_gen_call(&envelope, reply);
                }
                ev @ SubstrateEvent::MonitorDown { .. } => {
                    count += 1;
                    self.host.handle_event(ev);
                }
                _ => {}
            }
        }
        self.kernel.service();
        count
    }
}

#[cfg(feature = "beam")]
fn serve_global_call(
    host: &mut GlobalHost<CoreMailbox>,
    substrate: &mut DirectNodeSubstrate,
    envelope: &GenCallEnvelope,
) -> EtfTerm {
    let EtfTerm::Tuple(elems) = &envelope.request else {
        return EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("error")),
            EtfTerm::Atom(Atom::known("not_supported")),
        ]);
    };
    let Some(EtfTerm::Atom(tag)) = elems.first() else {
        return EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("error")),
            EtfTerm::Atom(Atom::known("not_supported")),
        ]);
    };
    match (tag.as_str(), elems.len()) {
        ("register", 3) | ("register", 4) => {
            if let EtfTerm::Pid(pid) = &elems[2] {
                if host
                    .register_name(substrate, elems[1].clone(), pid.clone())
                    .is_ok()
                {
                    EtfTerm::Atom(Atom::known("yes"))
                } else {
                    EtfTerm::Atom(Atom::known("no"))
                }
            } else {
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("error")),
                    EtfTerm::Atom(Atom::known("not_supported")),
                ])
            }
        }
        ("unregister", 2) => {
            host.unregister_name(substrate, &elems[1]);
            EtfTerm::Atom(Atom::known("ok"))
        }
        ("whereis_name", 2) => match host.whereis_name(substrate, &elems[1]) {
            Some(pid) => EtfTerm::Pid(pid),
            None => EtfTerm::Atom(Atom::known("undefined")),
        },
        ("send", 3) => match host.send(substrate, &elems[1], elems[2].clone()) {
            Ok(pid) => EtfTerm::Pid(pid),
            Err(_) => EtfTerm::Atom(Atom::known("undefined")),
        },
        _ => EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("error")),
            EtfTerm::Atom(Atom::known("not_supported")),
        ]),
    }
}

// ============================================================================
// 4. `CoreCodeHost` (`erly-code-host-core` over `DirectNodeSubstrate` — `beam`)
// ============================================================================

/// Read-only `code_server` query host (`get_object_code` / `all_loaded`) driven
/// over [`DirectNodeSubstrate`].
#[cfg(feature = "beam")]
pub struct CoreCodeHost {
    kernel: ActorKernelHandle,
    substrate: DirectNodeSubstrate,
    host: CodeHost<CoreMailbox>,
}

#[cfg(feature = "beam")]
impl CoreCodeHost {
    /// Spawns and registers `code_server` on `kernel` with `modules`.
    pub fn new(
        kernel: &ActorKernelHandle,
        modules: Vec<ModuleEntry>,
    ) -> Result<Self, CodeHostError<CoreSubstrateError>> {
        let mut substrate = kernel.direct_substrate();
        let host = CodeHost::with_substrate(&mut substrate, modules)?;
        Ok(Self {
            kernel: kernel.clone(),
            substrate,
            host,
        })
    }

    /// Returns the registered `code_server` PID.
    #[inline(always)]
    #[must_use]
    pub fn pid(&self) -> &ErlPid {
        self.host.pid()
    }

    /// Drains `$gen_call` and `{code_call, Caller, Request}` queries.
    pub fn step_events(&mut self) -> Result<usize, CodeHostError<CoreSubstrateError>> {
        self.kernel.service();
        let mut count = 0usize;
        while let Some(raw_etf) = self.host.mailbox().try_recv() {
            let ev = match GenCallEnvelope::try_from_term(&raw_etf) {
                Some(envelope) => SubstrateEvent::GenCall { envelope },
                None => SubstrateEvent::Message(raw_etf),
            };
            count += 1;
            self.host.handle_event(&mut self.substrate, ev)?;
        }
        self.kernel.service();
        Ok(count)
    }
}

// ============================================================================
// 5. `CoreIoHost` (`erly-io-host-core` over `DirectNodeSubstrate` — `beam`)
// ============================================================================

/// Thread-safe capturing [`IoSink`] collecting rendered output text for tests
/// and embedded hosts.
#[cfg(feature = "beam")]
#[derive(Clone, Default)]
pub struct CoreCapturingIoSink {
    chunks: Arc<Mutex<Vec<String>>>,
}

#[cfg(feature = "beam")]
impl CoreCapturingIoSink {
    /// Creates an empty capturing sink.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns all concatenated output captured so far.
    #[must_use]
    pub fn text(&self) -> String {
        self.chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .concat()
    }

    /// Returns individual captured request strings.
    #[must_use]
    pub fn chunks(&self) -> Vec<String> {
        self.chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(feature = "beam")]
impl IoSink for CoreCapturingIoSink {
    fn handle(&mut self, req: &IoRequest) {
        let text = match req {
            IoRequest::PutChars { text, .. } => text.clone(),
            IoRequest::Requests { requests } => {
                let mut acc = String::new();
                for sub in requests {
                    if let IoRequest::PutChars { text, .. } = sub {
                        acc.push_str(text);
                    }
                }
                acc
            }
            _ => String::new(),
        };
        if !text.is_empty() {
            self.chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(text);
        }
    }
}

/// OTP `group_leader` I/O protocol host (`{io_request, From, ReplyAs, Req}` ->
/// `{io_reply, ReplyAs, Reply}`) driven over [`DirectNodeSubstrate`].
#[cfg(feature = "beam")]
pub struct CoreIoHost<S: IoSink = CoreCapturingIoSink> {
    kernel: ActorKernelHandle,
    substrate: DirectNodeSubstrate,
    host: IoHost<CoreMailbox, S>,
}

#[cfg(feature = "beam")]
impl<S: IoSink> CoreIoHost<S> {
    /// Spawns and registers `group_leader` on `kernel` backed by `sink`.
    pub fn new(
        kernel: &ActorKernelHandle,
        sink: S,
    ) -> Result<Self, IoHostError<CoreSubstrateError>> {
        let mut substrate = kernel.direct_substrate();
        let host = IoHost::with_substrate(&mut substrate, sink)?;
        Ok(Self {
            kernel: kernel.clone(),
            substrate,
            host,
        })
    }

    /// Returns the registered `group_leader` PID.
    #[inline(always)]
    #[must_use]
    pub fn pid(&self) -> &ErlPid {
        self.host.pid()
    }

    /// Drains queued `{io_request, ...}` messages and delivers `{io_reply, ...}` replies.
    pub fn step_events(&mut self) -> Result<usize, IoHostError<CoreSubstrateError>> {
        self.kernel.service();
        let mut count = 0usize;
        while let Some(raw_etf) = self.host.mailbox().try_recv() {
            count += 1;
            self.host
                .handle_event(&mut self.substrate, SubstrateEvent::Message(raw_etf))?;
        }
        self.kernel.service();
        Ok(count)
    }
}

// ============================================================================
// 6. `CoreFileHost` (`erly-file-host-core` over `QueuedNodeSubstrate` — `beam`)
// ============================================================================

#[cfg(feature = "beam")]
struct DeviceTrackingQueued<'a> {
    inner: &'a mut QueuedNodeSubstrate,
    devices: &'a mut HashMap<ErlPid, CoreMailbox>,
}

#[cfg(feature = "beam")]
impl NodeSubstrate for DeviceTrackingQueued<'_> {
    type Mailbox = CoreMailbox;
    type Error = CoreSubstrateError;

    fn local_pid(&mut self) -> ErlPid {
        self.inner.local_pid()
    }

    fn local_ref(&mut self) -> ErlRef {
        self.inner.local_ref()
    }

    fn spawn_local(
        &mut self,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        let (pid, mb) = self.inner.spawn_local(options)?;
        self.devices.insert(pid.clone(), mb.clone());
        Ok((pid, mb))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        self.inner.spawn_local_named(name, options)
    }

    fn terminate_local(&mut self, pid: &ErlPid) {
        self.devices.remove(pid);
        self.inner.terminate_local(pid);
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        self.inner.send(target, message)
    }

    fn monitor(&mut self, from: ErlPid, target: MonitorTarget) -> Result<ErlRef, Self::Error> {
        self.inner.monitor(from, target)
    }

    fn demonitor(&mut self, from: ErlPid, ref_: ErlRef) -> Result<(), Self::Error> {
        self.inner.demonitor(from, ref_)
    }

    fn link(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.link(from, to)
    }

    fn unlink(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.unlink(from, to)
    }

    fn exit(&mut self, to: ErlPid, reason: EtfTerm) -> Result<(), Self::Error> {
        self.inner.exit(to, reason)
    }

    fn register(&mut self, name: Atom, pid: ErlPid) -> Result<(), Self::Error> {
        self.inner.register(name, pid)
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.inner.unregister(name)
    }

    fn whereis(&self, name: &Atom) -> Option<ErlPid> {
        self.inner.whereis(name)
    }

    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        self.inner.is_process_alive(pid)
    }

    fn is_local_pid(&self, pid: &ErlPid) -> bool {
        self.inner.is_local_pid(pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        self.inner.reply_gen_call(envelope, reply)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &ErlRef,
        requester: &ErlPid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        self.inner
            .reply_spawn_request(request_ref, requester, response)
    }

    fn request_apply(
        &mut self,
        device: ErlPid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        self.inner
            .request_apply(device, token, module, function, args)
    }

    fn start_timer(
        &mut self,
        owner: ErlPid,
        dest: ErlPid,
        after_ms: u64,
        msg: EtfTerm,
        wrapped: bool,
    ) -> Result<ErlRef, TimerError<Self::Error>> {
        self.inner.start_timer(owner, dest, after_ms, msg, wrapped)
    }

    fn cancel_timer(
        &mut self,
        owner: ErlPid,
        ref_: &ErlRef,
    ) -> Result<Option<u64>, TimerError<Self::Error>> {
        self.inner.cancel_timer(owner, ref_)
    }
}

/// Sandboxed `file_server_2` + streaming file-device host driven off-scheduler
/// over [`QueuedNodeSubstrate`] (`Send + Sync`).
#[cfg(feature = "beam")]
pub struct CoreFileHost {
    substrate: QueuedNodeSubstrate,
    host: FileHost<CoreMailbox>,
    devices: HashMap<ErlPid, CoreMailbox>,
}

#[cfg(feature = "beam")]
impl CoreFileHost {
    /// Spawns a read-only `file_server_2` over `queued` rooted at `sandbox_root`
    /// (caller runs `kernel.service()` once to publish the actor slot).
    pub fn new(
        queued: QueuedNodeSubstrate,
        sandbox_root: PathBuf,
    ) -> Result<Self, FileHostError<CoreSubstrateError>> {
        Self::with_config(queued, sandbox_root, FileHostConfig::default())
    }

    /// Spawns a read-write `file_server_2` over `queued` rooted at `sandbox_root`.
    pub fn new_read_write(
        queued: QueuedNodeSubstrate,
        sandbox_root: PathBuf,
    ) -> Result<Self, FileHostError<CoreSubstrateError>> {
        Self::with_config(queued, sandbox_root, FileHostConfig { read_only: false })
    }

    /// Spawns `file_server_2` over `queued` rooted at `sandbox_root` with explicit `config`.
    pub fn with_config(
        mut queued: QueuedNodeSubstrate,
        sandbox_root: PathBuf,
        config: FileHostConfig,
    ) -> Result<Self, FileHostError<CoreSubstrateError>> {
        let host = FileHost::with_substrate(&mut queued, FileRoot::new(sandbox_root), config)?;
        Ok(Self {
            substrate: queued,
            host,
            devices: HashMap::new(),
        })
    }

    /// Returns the registered `file_server_2` PID.
    #[inline(always)]
    #[must_use]
    pub fn pid(&self) -> &ErlPid {
        self.host.pid()
    }

    /// Returns the number of currently open file-device actors.
    #[inline]
    #[must_use]
    pub fn active_device_count(&self) -> usize {
        self.devices.len()
    }

    /// Services off-scheduler `file_server_2` `$gen_call` requests AND open
    /// `DevicePid` `{io_request, ...}` / `{file_request, ...}` / `'DOWN'` messages!
    pub fn step_with_kernel(
        &mut self,
        kernel: &ActorKernelHandle,
    ) -> Result<usize, FileHostError<CoreSubstrateError>> {
        kernel.service();
        let mut count = 0usize;

        while let Some(raw_etf) = self.host.mailbox().try_recv() {
            let ev = classify_mailbox_etf_event(raw_etf, false);
            count += 1;
            let mut tracking = DeviceTrackingQueued {
                inner: &mut self.substrate,
                devices: &mut self.devices,
            };
            self.host.handle_event(&mut tracking, ev)?;
        }
        kernel.service();

        let dev_pids: Vec<ErlPid> = self.devices.keys().cloned().collect();
        for dev_pid in dev_pids {
            let mut batch = Vec::new();
            if let Some(mb) = self.devices.get(&dev_pid) {
                while let Some(raw_etf) = mb.try_recv() {
                    batch.push(classify_mailbox_etf_event(raw_etf, false));
                }
            }
            for ev in batch {
                count += 1;
                let mut tracking = DeviceTrackingQueued {
                    inner: &mut self.substrate,
                    devices: &mut self.devices,
                };
                self.host.handle_device_event(&mut tracking, &dev_pid, ev)?;
            }
        }
        kernel.service();
        Ok(count)
    }
}

// ============================================================================
// 7. `CoreErpcHost` (`erly-erpc-host-tokio` over `QueuedNodeSubstrate` — `beam`)
// ============================================================================

#[cfg(feature = "beam")]
struct ErpcWorkSlotQueued<'a> {
    inner: &'a mut QueuedNodeSubstrate,
}

#[cfg(feature = "beam")]
impl NodeSubstrate for ErpcWorkSlotQueued<'_> {
    type Mailbox = CoreMailbox;
    type Error = CoreSubstrateError;

    fn local_pid(&mut self) -> ErlPid {
        self.inner
            .spawn_local(SpawnOptions { trap_exit: false })
            .map(|(pid, _)| pid)
            .unwrap_or_else(|_| self.inner.local_pid())
    }

    fn local_ref(&mut self) -> ErlRef {
        self.inner.local_ref()
    }

    fn spawn_local(
        &mut self,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        self.inner.spawn_local(options)
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        self.inner.spawn_local_named(name, options)
    }

    fn terminate_local(&mut self, pid: &ErlPid) {
        self.inner.terminate_local(pid);
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        self.inner.send(target, message)
    }

    fn monitor(&mut self, from: ErlPid, target: MonitorTarget) -> Result<ErlRef, Self::Error> {
        self.inner.monitor(from, target)
    }

    fn demonitor(&mut self, from: ErlPid, ref_: ErlRef) -> Result<(), Self::Error> {
        self.inner.demonitor(from, ref_)
    }

    fn link(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.link(from, to)
    }

    fn unlink(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.unlink(from, to)
    }

    fn exit(&mut self, to: ErlPid, reason: EtfTerm) -> Result<(), Self::Error> {
        self.inner.exit(to, reason)
    }

    fn register(&mut self, name: Atom, pid: ErlPid) -> Result<(), Self::Error> {
        self.inner.register(name, pid)
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.inner.unregister(name)
    }

    fn whereis(&self, name: &Atom) -> Option<ErlPid> {
        self.inner.whereis(name)
    }

    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        self.inner.is_process_alive(pid)
    }

    fn is_local_pid(&self, pid: &ErlPid) -> bool {
        self.inner.is_local_pid(pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        self.inner.reply_gen_call(envelope, reply)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &ErlRef,
        requester: &ErlPid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        self.inner
            .reply_spawn_request(request_ref, requester, response)
    }

    fn request_apply(
        &mut self,
        device: ErlPid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        self.inner
            .request_apply(device, token, module, function, args)
    }

    fn start_timer(
        &mut self,
        owner: ErlPid,
        dest: ErlPid,
        after_ms: u64,
        msg: EtfTerm,
        wrapped: bool,
    ) -> Result<ErlRef, TimerError<Self::Error>> {
        self.inner.start_timer(owner, dest, after_ms, msg, wrapped)
    }

    fn cancel_timer(
        &mut self,
        owner: ErlPid,
        ref_: &ErlRef,
    ) -> Result<Option<u64>, TimerError<Self::Error>> {
        self.inner.cancel_timer(owner, ref_)
    }
}

/// Distributed `erpc:execute_call/4` `SpawnRequest` host driven over
/// [`QueuedNodeSubstrate`].
#[cfg(feature = "beam")]
pub struct CoreErpcHost {
    substrate: QueuedNodeSubstrate,
    host: ErpcHost,
}

#[cfg(feature = "beam")]
impl CoreErpcHost {
    /// Builds a `CoreErpcHost` over `queued` with async `handler`.
    pub fn new<F, Fut>(queued: QueuedNodeSubstrate, handler: F) -> Self
    where
        F: Fn(ErpcCall) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = EtfTerm> + Send + 'static,
    {
        Self {
            substrate: queued,
            host: ErpcHost::build(handler),
        }
    }

    /// Submits an inbound `SpawnRequest` from `peer_node` into `ErpcHost`.
    /// Must be invoked inside an active Tokio runtime context (`ErpcHost` spawns
    /// the handler task via `tokio::spawn`).
    pub fn submit_spawn_request(
        &mut self,
        peer_node: NodeName,
        request: SpawnRequest,
    ) -> Result<(), CoreSubstrateError> {
        let req_ref = request.ref_.clone();
        self.substrate
            .remember_spawn_request_peer(req_ref.clone(), peer_node);
        let mut tracking = ErpcWorkSlotQueued {
            inner: &mut self.substrate,
        };
        let res = self.host.handle_event(
            &mut tracking,
            SubstrateEvent::SpawnRequest {
                request: Box::new(request),
            },
        );
        self.substrate.forget_spawn_request_peer(&req_ref);
        res.map_err(|e| CoreSubstrateError::TermConversion(format!("{e:?}")))
    }

    /// Drains completed async `erpc` results into `QueuedNodeSubstrate`, exiting
    /// each `work_pid` with `{Ref, return, Value}` (or `{Ref, error, ...}`) and
    /// returning any outbound effects recorded on `kernel`.
    pub fn drain_with_kernel(
        &mut self,
        kernel: &ActorKernelHandle,
    ) -> Result<Vec<CoreOutboundEffect>, CoreSubstrateError> {
        let mut tracking = ErpcWorkSlotQueued {
            inner: &mut self.substrate,
        };
        self.host
            .drain_results(&mut tracking)
            .map_err(|e| CoreSubstrateError::TermConversion(format!("{e:?}")))?;
        kernel.service();
        Ok(kernel.with_kernel_mut(|k| k.drain_outbound_effects()))
    }
}
