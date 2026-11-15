//! Selected lexical `pg` provider installed by one distributed VM.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeCall, NativeOutcome, RegionSetListVisit, TermRefListItem,
};
use dreamvm_error::{
    Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeFailureKind, ResumeRecipe,
    TrapCompletion,
};
use dreamvm_host_runtime::{
    HostEvent, HostRuntimeError, PgHostEvents, PgHostEventsProbe, PgHostHandle,
};
use dreamvm_process::ProcessBifContext;
use dreamvm_term::{Pid, Ref, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

struct SelectedPgEventState {
    receiver: PgHostEvents,
    source: VecDeque<HostEvent>,
    restored: VecDeque<dreamvm_resources::pg_service::SelectedPgNotification>,
}

/// One installed VM's concrete process-group host and event FIFO.
#[doc(hidden)]
pub struct SelectedPgService {
    handle: PgHostHandle,
    identity_domain: VmIdentityDomain,
    rx_probe: PgHostEventsProbe,
    buffered: AtomicUsize,
    events: Mutex<SelectedPgEventState>,
}

impl SelectedPgService {
    /// Join a bound host handle to its membership-event receiver.
    #[must_use]
    pub fn new(handle: PgHostHandle, receiver: PgHostEvents) -> Self {
        let rx_probe = receiver.probe();
        Self {
            identity_domain: handle.identity_domain().clone(),
            handle,
            rx_probe,
            buffered: AtomicUsize::new(0),
            events: Mutex::new(SelectedPgEventState {
                receiver,
                source: VecDeque::new(),
                restored: VecDeque::new(),
            }),
        }
    }

    #[inline]
    fn sync_buffered(&self, events: &SelectedPgEventState) {
        self.buffered.store(
            events.source.len().saturating_add(events.restored.len()),
            Ordering::Release,
        );
    }

    fn next_notification(&self) -> Option<dreamvm_resources::pg_service::SelectedPgNotification> {
        if self.buffered.load(Ordering::Acquire) == 0 && self.rx_probe.is_empty() {
            return None;
        }
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(notification) = events.restored.pop_front() {
            self.sync_buffered(&events);
            return Some(notification);
        }
        if events.source.is_empty() {
            self.buffered.store(1, Ordering::Release);
            let SelectedPgEventState {
                receiver, source, ..
            } = &mut *events;
            receiver.drain_into(source);
        }
        loop {
            let Some(event) = events.source.front() else {
                self.sync_buffered(&events);
                return None;
            };
            let subscriber = match self
                .identity_domain
                .classify_pid(event.subscriber.clone(), None)
            {
                Ok(subscriber) => subscriber,
                Err(_) => {
                    events.source.pop_front();
                    continue;
                }
            };
            let Some(reference) =
                selected_notification_reference(&event.notification, &self.identity_domain)
            else {
                events.source.pop_front();
                continue;
            };
            let payload = match selected_recipe(&event.notification, &self.identity_domain) {
                Ok(payload) => payload,
                Err(_) => {
                    self.sync_buffered(&events);
                    return None;
                }
            };
            events.source.pop_front();
            self.sync_buffered(&events);
            return Some(dreamvm_resources::pg_service::SelectedPgNotification {
                subscriber,
                reference,
                payload,
            });
        }
    }

    fn restore_notification(
        &self,
        notification: dreamvm_resources::pg_service::SelectedPgNotification,
    ) {
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        events.restored.push_front(notification);
        self.sync_buffered(&events);
    }

    fn flush_notifications(&self, reference: &Ref) {
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.buffered.store(1, Ordering::Release);
        let SelectedPgEventState {
            receiver, source, ..
        } = &mut *events;
        receiver.drain_into(source);
        source.retain(|event| {
            selected_notification_reference(&event.notification, &self.identity_domain)
                .is_none_or(|queued| &queued != reference)
        });
        events
            .restored
            .retain(|notification| &notification.reference != reference);
        self.sync_buffered(&events);
    }

    fn cleanup_process(&self, pid: &Pid) {
        let _ = self.handle.subscriber_down(pid.clone());
        let _ = self.handle.member_down(pid.clone());
    }

    async fn execute(&self, request: SelectedPgRequest, group: Option<EtfTerm>) -> PgResumeRecipe {
        let terminal = match request {
            SelectedPgRequest::Join { scope, pids } => {
                let Some(group) = group else {
                    return PgResumeRecipe::badarg();
                };
                match self.handle.join_in(scope, group, pids).await {
                    Ok(()) => PgResumeTerminal::Term(etf_atom("ok")),
                    Err(error) => PgResumeTerminal::Host(error),
                }
            }
            SelectedPgRequest::Leave { scope, pids } => {
                let Some(group) = group else {
                    return PgResumeRecipe::badarg();
                };
                match self.handle.leave_in(scope, group, pids).await {
                    Ok(true) => PgResumeTerminal::Term(etf_atom("ok")),
                    Ok(false) => PgResumeTerminal::Term(etf_atom("not_joined")),
                    Err(error) => PgResumeTerminal::Host(error),
                }
            }
            SelectedPgRequest::MonitorScope { scope, subscriber } => {
                match self.handle.monitor_scope_in(scope, subscriber).await {
                    Ok((reference, snapshot)) => {
                        let pairs = snapshot
                            .into_iter()
                            .map(|(group, members)| (group, etf_pid_list(members)))
                            .collect();
                        PgResumeTerminal::Term(EtfTerm::Tuple(vec![
                            EtfTerm::Reference(reference),
                            EtfTerm::Map(pairs),
                        ]))
                    }
                    Err(error) => PgResumeTerminal::Host(error),
                }
            }
            SelectedPgRequest::Monitor { scope, subscriber } => {
                let Some(group) = group else {
                    return PgResumeRecipe::badarg();
                };
                match self.handle.monitor_in(scope, group, subscriber).await {
                    Ok((reference, members)) => PgResumeTerminal::Term(EtfTerm::Tuple(vec![
                        EtfTerm::Reference(reference),
                        etf_pid_list(members),
                    ])),
                    Err(error) => PgResumeTerminal::Host(error),
                }
            }
            SelectedPgRequest::Demonitor { scope, reference } => {
                match self.handle.demonitor_in(scope, reference.clone()).await {
                    Ok(_) => {
                        self.flush_notifications(&reference);
                        PgResumeTerminal::Demonitor(reference)
                    }
                    Err(error) => PgResumeTerminal::Host(error),
                }
            }
            SelectedPgRequest::GetMembers { scope, local_only } => {
                let Some(group) = group else {
                    return PgResumeRecipe::term(EtfTerm::Nil, &self.identity_domain);
                };
                let result = if local_only {
                    self.handle.get_local_members_in(scope, group).await
                } else {
                    self.handle.get_members_in(scope, group).await
                };
                match result {
                    Ok(members) => PgResumeTerminal::Term(etf_pid_list(members)),
                    Err(error) => PgResumeTerminal::Host(error),
                }
            }
            SelectedPgRequest::WhichGroups { scope } => {
                match self.handle.which_groups_in(scope).await {
                    Ok(groups) => PgResumeTerminal::Term(etf_list(groups)),
                    Err(error) => PgResumeTerminal::Host(error),
                }
            }
        };
        PgResumeRecipe::new(terminal, &self.identity_domain)
    }
}

/// Install one concrete PG host into the VM's single-assignment service slot.
///
/// # Errors
///
/// Returns the supplied service when the VM already owns a PG host.
#[doc(hidden)]
pub fn install_selected_pg_service(
    services: &dreamvm_resources::vm_services::VmServices,
    service: Arc<SelectedPgService>,
) -> Result<(), Arc<SelectedPgService>> {
    services.install_pg(
        service,
        SelectedPgService::next_notification,
        SelectedPgService::restore_notification,
        SelectedPgService::cleanup_process,
    )
}

enum SelectedPgRequest {
    Join {
        scope: Atom,
        pids: Vec<Pid>,
    },
    Leave {
        scope: Atom,
        pids: Vec<Pid>,
    },
    MonitorScope {
        scope: Atom,
        subscriber: erly_symbols::Pid,
    },
    Monitor {
        scope: Atom,
        subscriber: erly_symbols::Pid,
    },
    Demonitor {
        scope: Atom,
        reference: Ref,
    },
    GetMembers {
        scope: Atom,
        local_only: bool,
    },
    WhichGroups {
        scope: Atom,
    },
}

enum PgResumeTerminal {
    Term(EtfTerm),
    Demonitor(Ref),
    Badarg,
    Host(HostRuntimeError),
    Compiled { demonitor: Option<Ref> },
}

struct PgResumeRecipe {
    terminal: PgResumeTerminal,
    recipe: Option<dreamvm_etf::SelectedEtfTermBuildRecipe>,
    identity_domain: Option<VmIdentityDomain>,
}

impl PgResumeRecipe {
    fn new(terminal: PgResumeTerminal, identity_domain: &VmIdentityDomain) -> Self {
        Self {
            terminal,
            recipe: None,
            identity_domain: Some(identity_domain.clone()),
        }
    }

    fn term(term: EtfTerm, identity_domain: &VmIdentityDomain) -> Self {
        Self::new(PgResumeTerminal::Term(term), identity_domain)
    }

    fn badarg() -> Self {
        Self {
            terminal: PgResumeTerminal::Badarg,
            recipe: None,
            identity_domain: None,
        }
    }
}

impl ResumeRecipe for PgResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let mut this = self;
        if matches!(
            this.terminal,
            PgResumeTerminal::Term(_)
                | PgResumeTerminal::Demonitor(_)
                | PgResumeTerminal::Compiled { .. }
        ) {
            if this.recipe.is_none() {
                let domain = this
                    .identity_domain
                    .as_ref()
                    .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::Build, false))?;
                let recipe_res = match &this.terminal {
                    PgResumeTerminal::Term(term) => selected_recipe(term, domain),
                    PgResumeTerminal::Demonitor(_) => {
                        let ok = etf_atom("ok");
                        selected_recipe(&ok, domain)
                    }
                    _ => unreachable!(),
                };
                match recipe_res {
                    Ok(recipe) => {
                        this.recipe = Some(recipe);
                        let demonitor = match &this.terminal {
                            PgResumeTerminal::Demonitor(reference) => Some(reference.clone()),
                            _ => None,
                        };
                        this.terminal = PgResumeTerminal::Compiled { demonitor };
                        this.identity_domain = None;
                    }
                    Err(dreamvm_etf::SelectedEtfTermBuildRecipeFailure::Allocation) => {
                        return context.return_prepared_term_or_retry(
                            this,
                            Err(dreamvm_term::RegionSetTermBuildRejection::Allocation),
                        );
                    }
                    Err(_) => return Err(ResumeFailure::new(ResumeFailureKind::Build, false)),
                }
            }
            let plan = this
                .recipe
                .as_ref()
                .expect("compiled PG result")
                .prepare_plan();
            let reference = match &this.terminal {
                PgResumeTerminal::Compiled { demonitor } => demonitor.clone(),
                PgResumeTerminal::Demonitor(reference) => Some(reference.clone()),
                _ => None,
            };
            return match reference {
                Some(reference) => context.return_pg_demonitor_or_retry(this, reference, plan),
                None => context.return_prepared_term_or_retry(this, plan),
            };
        }
        match this.terminal {
            PgResumeTerminal::Term(_)
            | PgResumeTerminal::Demonitor(_)
            | PgResumeTerminal::Compiled { .. } => unreachable!(),
            PgResumeTerminal::Badarg => context.raise_term(Class::Error, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(Atom::known("badarg"))?;
                builder.select_result(reason)
            }),
            PgResumeTerminal::Host(_error) => context.raise_term(Class::Error, |builder, roots| {
                debug_assert!(roots.is_empty());
                let tag = builder.atom(Atom::known("pg_error"))?;
                let host = builder.atom(Atom::known("host"))?;
                let reason = builder.tuple(&[tag, host])?;
                builder.select_result(reason)
            }),
        }
    }
}

fn selected_recipe(
    term: &EtfTerm,
    identity_domain: &VmIdentityDomain,
) -> Result<dreamvm_etf::SelectedEtfTermBuildRecipe, dreamvm_etf::SelectedEtfTermBuildRecipeFailure>
{
    dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        term,
        identity_domain,
        dreamvm_etf::SelectedEtfTermBuildLimits::unlimited(),
    )
}

fn selected_notification_reference(
    notification: &EtfTerm,
    identity_domain: &VmIdentityDomain,
) -> Option<Ref> {
    let EtfTerm::Tuple(elements) = notification else {
        return None;
    };
    if elements.len() != 4 {
        return None;
    }
    let EtfTerm::Reference(reference) = &elements[0] else {
        return None;
    };
    identity_domain.classify_ref(reference.clone(), None).ok()
}

fn etf_atom(name: &'static str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn etf_list(elements: Vec<EtfTerm>) -> EtfTerm {
    if elements.is_empty() {
        return EtfTerm::Nil;
    }
    EtfTerm::List {
        elements,
        tail: Box::new(EtfTerm::Nil),
    }
}

fn etf_pid_list(pids: Vec<erly_symbols::Pid>) -> EtfTerm {
    etf_list(pids.into_iter().map(EtfTerm::Pid).collect())
}

fn current_service() -> Option<Arc<SelectedPgService>> {
    dreamvm_resources::vm_settings::current_services()?.pg_arc::<SelectedPgService>()
}

fn required_scope(args: BifArgs<'_>, index: usize) -> Result<Atom, ()> {
    args.with_term_ref(index, |scope| scope.as_atom())
        .map_err(drop)?
        .map_err(drop)?
        .ok_or(())
}

fn required_reference(args: BifArgs<'_>, index: usize) -> Result<Ref, ()> {
    args.with_term_ref(index, |reference| reference.with_ordinary_ref(Clone::clone))
        .map_err(drop)?
        .map_err(drop)?
        .ok_or(())
}

fn raise<'call>(call: &mut NativeCall<'call>, exception: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("an argument rejection leaves the exception terminal available")
}

fn selected_pids<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &ProcessBifContext<'_>,
    index: usize,
) -> Result<Vec<Pid>, NativeOutcome<'call>> {
    args.with_term_ref(index, |value| {
        match value.with_pid(Clone::clone) {
            Ok(Some(pid)) => {
                if process.is_local_pid(&pid) {
                    return Ok(vec![pid]);
                }
                return Err(call
                    .raise_pg_not_local(value)
                    .expect("a non-local bare pid leaves the exception terminal available"));
            }
            Ok(None) => {}
            Err(_) => return Err(raise(call, ExceptionSpec::RustPanic)),
        }

        let mut pids = Vec::new();
        let mut failure = None;
        let visit =
            value.visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(pid_value) => {
                    let pid = match pid_value.with_pid(Clone::clone) {
                        Ok(Some(pid)) => pid,
                        Ok(None) => {
                            failure = Some(call.raise_pg_not_local(pid_value).expect(
                                "a non-pid list item leaves the exception terminal available",
                            ));
                            return false;
                        }
                        Err(_) => {
                            failure = Some(raise(call, ExceptionSpec::RustPanic));
                            return false;
                        }
                    };
                    if !process.is_local_pid(&pid) {
                        failure = Some(call.raise_pg_not_local(pid_value).expect(
                            "a non-local list item leaves the exception terminal available",
                        ));
                        return false;
                    }
                    if pids.try_reserve(1).is_err() {
                        failure = Some(raise(call, ExceptionSpec::SystemLimit));
                        return false;
                    }
                    pids.push(pid);
                    true
                }
                TermRefListItem::ImproperTail(_) => true,
            });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            Ok(RegionSetListVisit::Proper { .. }) => Ok(pids),
            Ok(
                RegionSetListVisit::Improper { .. }
                | RegionSetListVisit::Stopped { .. }
                | RegionSetListVisit::Limit { .. }
                | RegionSetListVisit::Cycle { .. },
            ) => Err(raise(call, ExceptionSpec::FunctionClause)),
            Err(_) => Err(raise(call, ExceptionSpec::RustPanic)),
        }
    })
    .unwrap_or_else(|_| Err(raise(call, ExceptionSpec::RustPanic)))
}

fn selected_pg_trap<'call>(
    call: &mut NativeCall<'call>,
    process: &mut ProcessBifContext<'_>,
    service: Arc<SelectedPgService>,
    group_argument: Option<usize>,
    request: SelectedPgRequest,
    read_group: bool,
) -> NativeOutcome<'call> {
    let Some(wait) = process.pg_host_request(group_argument) else {
        return raise(call, ExceptionSpec::RustPanic);
    };
    NativeOutcome::TrapFuture(dreamvm_resources::native_trap::unconstrained_trap_future(
        async move {
            let group = match wait.wait().await {
                Ok(Some(group)) => match dreamvm_etf::owned_to_etf(group) {
                    Ok(group) => Some(group),
                    Err(_) if read_group => None,
                    Err(_) => {
                        return TrapCompletion::Resume(Box::new(PgResumeRecipe::badarg()));
                    }
                },
                Ok(None) => None,
                Err(()) => {
                    return TrapCompletion::Resume(Box::new(PgResumeRecipe::new(
                        PgResumeTerminal::Host(HostRuntimeError::HostGone),
                        &service.identity_domain,
                    )));
                }
            };
            TrapCompletion::Resume(Box::new(service.execute(request, group).await))
        },
    ))
}

#[bif(
    module = "pg",
    name = "join",
    arity = 3,
    cost = 3,
    wants_process = true
)]
fn bif_pg_join_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Some(service) = current_service() else {
        return NativeOutcome::NotHandled;
    };
    let scope = match required_scope(args, 0) {
        Ok(scope) => scope,
        Err(()) => return raise(call, ExceptionSpec::Badarg),
    };
    let pids = match selected_pids(call, args, process, 2) {
        Ok(pids) => pids,
        Err(outcome) => return outcome,
    };
    selected_pg_trap(
        call,
        process,
        service,
        Some(1),
        SelectedPgRequest::Join { scope, pids },
        false,
    )
}

#[bif(
    module = "pg",
    name = "leave",
    arity = 3,
    cost = 3,
    wants_process = true
)]
fn bif_pg_leave_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Some(service) = current_service() else {
        return NativeOutcome::NotHandled;
    };
    let scope = match required_scope(args, 0) {
        Ok(scope) => scope,
        Err(()) => return raise(call, ExceptionSpec::Badarg),
    };
    let pids = match selected_pids(call, args, process, 2) {
        Ok(pids) => pids,
        Err(outcome) => return outcome,
    };
    selected_pg_trap(
        call,
        process,
        service,
        Some(1),
        SelectedPgRequest::Leave { scope, pids },
        false,
    )
}

#[bif(
    module = "pg",
    name = "monitor_scope",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_pg_monitor_scope_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Some(service) = current_service() else {
        return NativeOutcome::NotHandled;
    };
    let scope = match required_scope(args, 0) {
        Ok(scope) => scope,
        Err(()) => return raise(call, ExceptionSpec::Badarg),
    };
    selected_pg_trap(
        call,
        process,
        service,
        None,
        SelectedPgRequest::MonitorScope {
            scope,
            subscriber: caller.to_erly(),
        },
        false,
    )
}

#[bif(
    module = "pg",
    name = "monitor",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_pg_monitor_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Some(service) = current_service() else {
        return NativeOutcome::NotHandled;
    };
    let scope = match required_scope(args, 0) {
        Ok(scope) => scope,
        Err(()) => return raise(call, ExceptionSpec::Badarg),
    };
    selected_pg_trap(
        call,
        process,
        service,
        Some(1),
        SelectedPgRequest::Monitor {
            scope,
            subscriber: caller.to_erly(),
        },
        false,
    )
}

#[bif(
    module = "pg",
    name = "demonitor",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_pg_demonitor_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Some(service) = current_service() else {
        return NativeOutcome::NotHandled;
    };
    let scope = match required_scope(args, 0) {
        Ok(scope) => scope,
        Err(()) => return raise(call, ExceptionSpec::Badarg),
    };
    let reference = match required_reference(args, 1) {
        Ok(reference) => reference,
        Err(()) => return raise(call, ExceptionSpec::Badarg),
    };
    selected_pg_trap(
        call,
        process,
        service,
        None,
        SelectedPgRequest::Demonitor { scope, reference },
        false,
    )
}

fn bif_pg_get_members_common<'call>(
    local_only: bool,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Some(service) = current_service() else {
        return NativeOutcome::NotHandled;
    };
    let scope = match required_scope(args, 0) {
        Ok(scope) => scope,
        Err(()) => {
            return call
                .return_nil(args)
                .unwrap_or_else(|_| raise(call, ExceptionSpec::SystemLimit));
        }
    };
    selected_pg_trap(
        call,
        process,
        service,
        Some(1),
        SelectedPgRequest::GetMembers { scope, local_only },
        true,
    )
}

#[bif(
    module = "pg",
    name = "get_members",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_pg_get_members_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    bif_pg_get_members_common(false, call, args, process)
}

#[bif(
    module = "pg",
    name = "get_local_members",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_pg_get_local_members_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    bif_pg_get_members_common(true, call, args, process)
}

#[bif(
    module = "pg",
    name = "which_groups",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_pg_which_groups_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Some(service) = current_service() else {
        return NativeOutcome::NotHandled;
    };
    let scope = match required_scope(args, 0) {
        Ok(scope) => scope,
        Err(()) => return raise(call, ExceptionSpec::FunctionClause),
    };
    selected_pg_trap(
        call,
        process,
        service,
        None,
        SelectedPgRequest::WhichGroups { scope },
        false,
    )
}
