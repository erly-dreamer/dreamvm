//! The send and port intercepts.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, 'term_scope> Dispatcher<'a, 'ctx, 'term_scope> {
    /// Decode a selected port-targeted `send/2,3` without allocating under the
    /// resident term lender. The message and options remain lexical argument
    /// ordinals until the scheduler detaches their exact owned sources.
    fn advance_selected_send_options(
        &mut self,
        site: SelectedSendSite,
    ) -> Result<SelectedSendOptionsStep, InterpError> {
        let state = self
            .process
            .selected_send
            .take()
            .ok_or(SelectedSendFailure::StaleRequest)?;
        let SelectedSendState::Options(mut holder) = state else {
            self.process.selected_send = Some(state);
            return Err(SelectedSendFailure::StaleRequest.into());
        };
        if holder.resume_ip != self.process.ip || holder.site != site {
            return Err(SelectedSendFailure::StaleRequest.into());
        }
        let step = self.scan_selected_send_options(&mut holder)?;
        if matches!(step, SelectedSendOptionsStep::Pending) {
            self.process.selected_send = Some(SelectedSendState::Options(holder));
        }
        Ok(step)
    }

    fn scan_selected_send_options(
        &mut self,
        holder: &mut SelectedSendOptionsHolder,
    ) -> Result<SelectedSendOptionsStep, InterpError> {
        self.scan_selected_send_options_with_scope(holder, None)
    }

    fn scan_selected_send_options_with_scope(
        &mut self,
        holder: &mut SelectedSendOptionsHolder,
        mut scope: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
    ) -> Result<SelectedSendOptionsStep, InterpError> {
        const OPTIONS_PER_SLICE: usize = 32;
        let context = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.term_context)
            .ok_or(SelectedSendFailure::StaleRequest)?;
        let mut work = 0_u32;
        for _ in 0..OPTIONS_PER_SLICE {
            let mut head = self.process.nil_word;
            let shape = match scope.as_deref_mut() {
                Some(scope) => scope.project_list_cell_into(&mut holder.cursor, &mut head),
                None => context.project_list_cell_into(&mut holder.cursor, &mut head),
            }
            .map_err(|_| SelectedSendFailure::StaleRequest)?;
            match shape {
                dreamvm_term::RegionSetResidentListCell::Nil => {
                    self.process.charge_raw_reductions(work);
                    return Ok(SelectedSendOptionsStep::Ready(holder.policy));
                }
                dreamvm_term::RegionSetResidentListCell::Improper => {
                    self.process.charge_raw_reductions(work);
                    return Ok(SelectedSendOptionsStep::Badopt);
                }
                dreamvm_term::RegionSetResidentListCell::Cons => {}
            }
            work = work.saturating_add(1);
            let option = match scope.as_deref_mut() {
                Some(scope) => scope
                    .with_term_ref(head, |term| term.as_atom().map_err(|_| ()))
                    .map_err(|_| SelectedSendFailure::StaleRequest)?,
                None => with_selected_resident_term(context, head, |term| {
                    term.as_atom().map_err(|_| ())
                }),
            }
            .map_err(|_| SelectedSendFailure::StaleRequest)?;
            let Some(option) = option else {
                self.process.charge_raw_reductions(work);
                return Ok(SelectedSendOptionsStep::Badopt);
            };
            match option.as_str() {
                "noconnect" => holder.policy.noconnect = true,
                "nosuspend" => holder.policy.nosuspend = true,
                "priority" => holder.policy.priority = true,
                _ => {
                    self.process.charge_raw_reductions(work);
                    return Ok(SelectedSendOptionsStep::Badopt);
                }
            }
        }
        self.process.charge_raw_reductions(work);
        Ok(SelectedSendOptionsStep::Pending)
    }

    pub(crate) fn try_intercept_send(
        &mut self,
        module_name: &str,
        func_name: &str,
        _dest_arity: u32,
        arity: u32,
        is_tail: bool,
        dispatch_site: DispatchSite,
    ) -> Option<Result<DispatchStep, InterpError>> {
        self.try_intercept_send_with_scope(
            module_name,
            func_name,
            arity,
            is_tail,
            dispatch_site,
            None,
        )
    }

    /// A supplied scope requires a prequalified PID or ordinary alias target
    /// and no retained send. Other destinations retain the original intercept.
    pub(crate) fn try_intercept_send_with_scope(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
        dispatch_site: DispatchSite,
        mut scope: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang" || !matches!((func_name, arity), ("send", 2 | 3) | ("!", 2)) {
            return None;
        }
        let function = if func_name == "!" { "!" } else { "send" };
        let site = SelectedSendSite::External {
            function,
            diagnostic_site: dispatch_site.trace_label(),
            tail: is_tail,
            return_role: if arity == 3 {
                SelectedSendReturnRole::Ok
            } else {
                SelectedSendReturnRole::Message
            },
            arity: u8::try_from(arity).expect("send arity is two or three"),
        };
        let policy = if arity == 3 {
            if matches!(
                self.process.selected_send,
                Some(SelectedSendState::Ready(_))
            ) {
                return Some(self.selected_process_send_opcode(None, site, None));
            }
            let step = if self.process.selected_send.is_none() {
                let cursor = match self.process.x_regs.get(2).copied() {
                    Some(cursor) => cursor,
                    None => return Some(Err(SelectedSendFailure::StaleRequest.into())),
                };
                if function == "send" {
                    self.trace_selected_send_roles(dispatch_site.trace_label());
                }
                let mut holder = SelectedSendOptionsHolder {
                    resume_ip: self.process.ip,
                    site,
                    cursor,
                    policy: SelectedSendPolicy::default(),
                };
                let step =
                    self.scan_selected_send_options_with_scope(&mut holder, scope.as_deref_mut());
                if matches!(step, Ok(SelectedSendOptionsStep::Pending)) {
                    self.process.selected_send = Some(SelectedSendState::Options(
                        SelectedSendOptionsOwner::new_boxed(holder),
                    ));
                }
                step
            } else {
                self.advance_selected_send_options(site)
            };
            match step {
                Ok(SelectedSendOptionsStep::Pending) => {
                    return Some(Err(InterpError::SelectedSendOptionsPending {
                        resume_ip: self.process.ip,
                    }));
                }
                Ok(SelectedSendOptionsStep::Ready(policy)) => policy,
                Ok(SelectedSendOptionsStep::Badopt) => {
                    return Some(Err(self
                        .process
                        .request_bif_badopt_materialization("erlang", "send", 3)
                        .unwrap_or_else(
                            InterpError::ResidentExceptionMaterializationFailed,
                        )));
                }
                Err(error) => return Some(Err(error)),
            }
        } else {
            if self.process.selected_send.is_some() {
                return Some(self.selected_process_send_opcode(None, site, None));
            }
            SelectedSendPolicy::default()
        };
        let decoded = (|| {
            let ctx = self
                .proc_ctx
                .as_deref()
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            let context = ctx
                .term_context
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            let arguments = self
                .process
                .x_regs
                .get(..arity as usize)
                .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
            let target_word = arguments
                .first()
                .copied()
                .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
            let designator = match scope.as_deref_mut() {
                Some(scope) => {
                    decode_selected_send_designator_with_scope(scope, &ctx.services, target_word)
                }
                None => decode_selected_send_designator(context, &ctx.services, target_word),
            }
            .map_err(|()| ResidentStatelessBifFailure::ForeignOperand)?;
            let operation = matches!(designator, SelectedSendDesignator::Port { .. })
                .then(|| {
                    let backend = DirectProcessBifTermBackend { arguments, context };
                    let brand = NativeCallBrand::new();
                    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
                    selected_port_bang_operation(args, 1)
                })
                .transpose()?;
            Ok::<_, ResidentStatelessBifFailure>((designator, operation))
        })();
        let (designator, operation) = match decoded {
            Ok(decoded) => decoded,
            Err(ResidentStatelessBifFailure::Dispatch) => return None,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        let SelectedSendDesignator::Port {
            target,
            authored: ordinary_trace_target,
        } = designator
        else {
            return Some(match designator {
                SelectedSendDesignator::Process(target) => self
                    .selected_process_send_opcode_with_scope(
                        Some(target),
                        site,
                        Some(policy),
                        scope,
                    ),
                SelectedSendDesignator::MalformedTuple => {
                    if function == "send" && arity == 2 {
                        self.trace_selected_send_roles(dispatch_site.trace_label());
                    }
                    Err(self
                        .process
                        .request_bif_badarg_materialization("erlang", function, arity as usize)
                        .unwrap_or_else(InterpError::ResidentExceptionMaterializationFailed))
                }
                SelectedSendDesignator::InvalidTraceable => self.selected_process_send_opcode(
                    Some(SelectedSendTarget::InvalidTraceable {
                        role: SelectedSendAuthoredTargetRole::TargetArgument,
                    }),
                    site,
                    Some(policy),
                ),
                SelectedSendDesignator::Port { .. } => unreachable!(),
            });
        };
        Some(self.selected_process_send_opcode(
            Some(SelectedSendTarget::Port {
                port: target,
                authored: ordinary_trace_target,
                operation: operation.expect("one selected port designator prepares its operation"),
            }),
            site,
            Some(policy),
        ))
    }

    /// Route selected port unlink and exit through lexical settlement without
    /// constructing a legacy `Term` or replaying the calling instruction.
    pub(crate) fn try_intercept_port_signal(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang"
            || !matches!(
                (func_name, arity),
                ("link", 1 | 2) | ("unlink", 1) | ("exit", 2) | ("exit_signal", 2)
            )
        {
            return None;
        }
        let decoded = (|| {
            let process_context = self.proc_ctx.as_deref()?;
            let context = process_context.term_context?;
            let arguments = self.process.x_regs.get(..arity as usize)?;
            let backend = DirectProcessBifTermBackend { arguments, context };
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
            let priority = if func_name == "link" && arity == 2 {
                dreamvm_process::process_bif::selected_link_priority(args).ok()?
            } else {
                false
            };
            let port = selected_port_arg_port(args, 0).ok()?;
            // The Port Home owns only this VM's current local identities.
            // External exit targets retain the selected exit producer's OTP
            // stale-local no-op and foreign-port badarg classification.
            if !matches!(func_name, "link" | "unlink")
                && port
                    .local_parts(process_context.services.identity_domain())
                    .is_none()
            {
                return None;
            }
            Some(if func_name == "link" {
                ResidentPortCallRecipe::Link { port, priority }
            } else if func_name == "unlink" {
                ResidentPortCallRecipe::Unlink { port }
            } else {
                ResidentPortCallRecipe::Exit {
                    port,
                    reason_argument: 1,
                }
            })
        })()?;
        let request = match self.process.prepare_direct_port_call(
            Register::X(0),
            is_tail,
            self.cur_module.owner().dispatch_borrow(),
            arity as usize,
            decoded,
            module_name,
            func_name,
        ) {
            Ok(request) => request,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        Some(Err(InterpError::ResidentPortSettlementRequested {
            request,
        }))
    }

    /// Decode a selected port monitor without constructing a legacy term.
    ///
    /// The fresh reference, destination terminal, target-table half, and
    /// process-owned origin half are all prepared together by the scheduler
    /// settlement frame. An unresolved registered name remains a valid port
    /// monitor request and selects OTP's immediate `noproc` DOWN there.
    pub(crate) fn try_intercept_monitor_port(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if module_name != "erlang" || func_name != "monitor" || arity != 2 {
            return None;
        }
        let decoded = (|| {
            let ctx = self.proc_ctx.as_deref()?;
            ctx.port_table.as_ref()?;
            let context = ctx.term_context?;
            let arguments = self.process.x_regs.get(..2)?;
            let backend = DirectProcessBifTermBackend { arguments, context };
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
            if selected_port_arg_atom(args, 0).ok()?.as_str() != "port" {
                return None;
            }
            args.with_term_ref(1, |target| {
                if let Ok(Some(port)) = target.as_port() {
                    Some(ResidentPortTarget::Port(port))
                } else if let Ok(Some(name)) = target.as_atom() {
                    Some(ResidentPortTarget::Registered(name))
                } else {
                    None
                }
            })
            .ok()?
        })()?;
        let request = match self.process.prepare_direct_port_call(
            Register::X(0),
            is_tail,
            self.cur_module.owner().dispatch_borrow(),
            2,
            ResidentPortCallRecipe::Monitor { target: decoded },
            module_name,
            func_name,
        ) {
            Ok(request) => request,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        Some(Err(InterpError::ResidentPortSettlementRequested {
            request,
        }))
    }

    /// Decode a selected demonitor for one process-owned port monitor.
    ///
    /// A reference owned by any other monitor family falls through to the
    /// ordinary process monitor implementation. The selected scheduler frame
    /// withdraws both port-monitor halves and performs an optional DOWN sweep
    /// before completing the prearmed boolean terminal.
    pub(crate) fn try_intercept_demonitor_port(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        use dreamvm_bif_traits::{RegionSetListVisit, TermRefListItem};

        if module_name != "erlang" || func_name != "demonitor" || !(arity == 1 || arity == 2) {
            return None;
        }
        let decoded = (|| {
            let ctx = self.proc_ctx.as_deref()?;
            let port_table = ctx.port_table.as_ref()?;
            let context = ctx.term_context?;
            let arguments = self.process.x_regs.get(..arity as usize)?;
            let backend = DirectProcessBifTermBackend { arguments, context };
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
            let reference = selected_port_arg_ref(args, 0).ok()?;
            let active = ctx
                .resident_ops
                .actor_port_monitor_target(&self.process.pid, &reference)
                .is_some();
            let pending = port_table.has_pending_monitor_down(&reference).ok()?;
            let delivered = ctx
                .resident_ops
                .has_exact_current_delivered_monitor_down(&reference);
            if !active && !pending && !delivered {
                return None;
            }
            let mut options = dreamvm_port::ResidentPortDemonitorOptions::default();
            if arity == 2 {
                let mut invalid = false;
                let visit = args
                    .with_term_ref(1, |value| {
                        value.visit_list(usize::MAX, |item| match item {
                            TermRefListItem::ImproperTail(_) => {
                                invalid = true;
                                false
                            }
                            TermRefListItem::Element(value) => match value.as_atom() {
                                Ok(Some(atom)) if atom.as_str() == "flush" => {
                                    options.flush = true;
                                    true
                                }
                                Ok(Some(atom)) if atom.as_str() == "info" => {
                                    options.info = true;
                                    true
                                }
                                _ => {
                                    invalid = true;
                                    false
                                }
                            },
                        })
                    })
                    .ok()?
                    .ok()?;
                if invalid || !matches!(visit, RegionSetListVisit::Proper { .. }) {
                    return Some(Err(ResidentStatelessBifFailure::Dispatch));
                }
            }
            Some(Ok((reference, options)))
        })()?;
        let (reference, options) = match decoded {
            Ok(decoded) => decoded,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        let request = match self.process.prepare_direct_port_call(
            Register::X(0),
            is_tail,
            self.cur_module.owner().dispatch_borrow(),
            arity as usize,
            ResidentPortCallRecipe::Demonitor { reference, options },
            module_name,
            func_name,
        ) {
            Ok(request) => request,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        Some(Err(InterpError::ResidentPortSettlementRequested {
            request,
        }))
    }

    /// Admit selected classic-inet owner transfer without materializing either
    /// argument as an owning `Term`.
    pub(crate) fn try_intercept_inet_controlling_process(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        let protocol = match module_name {
            "gen_tcp" => dreamvm_resources::inet_control::SelectedInetControlProtocol::Tcp,
            "gen_udp" => dreamvm_resources::inet_control::SelectedInetControlProtocol::Udp,
            "gen_sctp" => dreamvm_resources::inet_control::SelectedInetControlProtocol::Udp,
            _ => return None,
        };
        if func_name != "controlling_process" || arity != 2 {
            return None;
        }
        let terms = self.proc_ctx.as_deref().and_then(|ctx| ctx.term_context)?;
        let arguments = self.process.x_regs.get(..arity as usize)?;
        let backend = DirectProcessBifTermBackend {
            arguments,
            context: terms,
        };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        let socket = match args.with_term_ref(0, dreamvm_bif_inet::project_selected_classic_socket)
        {
            Ok(Ok(Some(dreamvm_bif_inet::SelectedClassicSocketInput::Live {
                resource, ..
            }))) => resource,
            // The loaded wrapper retains invalid-input and other canonical
            // driver boundaries when this provider has no backing.
            _ => return None,
        };
        let new_owner = match decode_selected_pid(terms, self.process.x_regs[1]) {
            Ok(owner) => owner,
            Err(()) => return None,
        };
        let caller = self.process.pid.clone();
        let admission =
            dreamvm_bif_inet::admit_selected_inet_control(socket, protocol, &caller, &new_owner);
        if matches!(
            admission,
            dreamvm_bif_inet::SelectedInetControlAdmission::FallThrough
        ) {
            return None;
        }

        let (ack, wait) = dreamvm_resources::inet_control::SelectedInetControlAck::channel();
        let final_trap = dreamvm_bif_inet::selected_inet_control_wait_trap(wait);
        let trapped = match self.bif_trap_step(final_trap, is_tail, arity as usize) {
            Err(InterpError::Trapped { resume_ip, future }) => (resume_ip, future.0),
            other => return Some(other),
        };
        match admission {
            dreamvm_bif_inet::SelectedInetControlAdmission::Return(result) => {
                ack.complete(result);
                Some(Err(InterpError::Trapped {
                    resume_ip: trapped.0,
                    future: DebugFuture(trapped.1),
                }))
            }
            dreamvm_bif_inet::SelectedInetControlAdmission::Transfer(source) => {
                Some(Err(InterpError::SelectedInetControlRequested {
                    request: SelectedInetControlRequest {
                        caller,
                        new_owner,
                        source,
                        ack,
                        final_trap: trapped.1,
                        resume_ip: trapped.0,
                    },
                }))
            }
            dreamvm_bif_inet::SelectedInetControlAdmission::FallThrough => {
                unreachable!("bytecode fallthrough returned before allocating completion")
            }
        }
    }

    pub(crate) fn try_intercept_port(
        &mut self,
        module_name: &str,
        func_name: &str,
        _dest_arity: u32,
        arity: u32,
        is_tail: bool,
        _site: DispatchSite,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if !matches!(module_name, "erlang" | "erts_internal")
            || !matches!(
                (func_name, arity),
                ("ports", 0)
                    | ("open_port", 2)
                    | ("port_command", 3)
                    | ("port_control", 3)
                    | ("port_close", 1)
                    | ("port_connect", 2)
                    | ("port_info", 1 | 2)
                    | ("port_get_data", 1)
                    | ("port_set_data", 2)
            )
            // Loaded erlang.erl owns the primitive sentinel, scheduled Ref
            // receive and public error translation for these callbacks.
            || (matches!(func_name, "open_port" | "port_command" | "port_info" | "port_close"
                | "port_connect" | "port_control") && module_name != "erts_internal")
        {
            return None;
        }

        let decoded = (|| {
            let ctx = self
                .proc_ctx
                .as_deref()
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            ctx.port_table
                .as_ref()
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            let context = ctx
                .term_context
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            let arguments = self
                .process
                .x_regs
                .get(..arity as usize)
                .ok_or(ResidentStatelessBifFailure::ForeignOperand)?;
            let backend = DirectProcessBifTermBackend { arguments, context };
            let brand = NativeCallBrand::new();
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));

            let resolve_target = |index| {
                enum Target {
                    Port(dreamvm_term::Port),
                    Atom(Atom),
                    Other,
                }
                let target = args
                    .with_term_ref(index, |value| {
                        if let Ok(Some(port)) = value.as_port() {
                            Target::Port(port)
                        } else if let Ok(Some(atom)) = value.as_atom() {
                            Target::Atom(atom)
                        } else {
                            Target::Other
                        }
                    })
                    .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?;
                match target {
                    Target::Port(port) => Ok(ResidentPortTarget::Port(port)),
                    Target::Atom(atom) => Ok(ResidentPortTarget::Registered(atom)),
                    Target::Other => Err(ResidentStatelessBifFailure::Dispatch),
                }
            };

            let recipe = match (func_name, arity) {
                ("ports", 0) if module_name == "erlang" => {
                    ResidentPortCallRecipe::Ready(dreamvm_port::ResidentPortCall::Ports)
                }
                ("open_port", 2) => ResidentPortCallRecipe::OpenOwned {
                    name_argument: 0,
                    options_argument: 1,
                },
                ("port_command", 3) => ResidentPortCallRecipe::CommandOwned {
                    target_argument: 0,
                    data_argument: 1,
                    options_argument: 2,
                },
                ("port_control", 3) => {
                    // erl_bif_port.c returns a raw badarg sentinel. The loaded
                    // public wrapper owns the exception and its argument frame.
                    let badarg = || {
                        ResidentPortCallRecipe::Immediate(
                            dreamvm_port::ResidentPortSettlementPlan::Atom(Atom::known("badarg")),
                        )
                    };
                    let target = match resolve_target(0) {
                        Ok(target) => target,
                        Err(ResidentStatelessBifFailure::Dispatch) => return Ok(badarg()),
                        Err(error) => return Err(error),
                    };
                    let operation = match selected_port_arg_small(args, 1) {
                        Ok(value) => match u32::try_from(value) {
                            Ok(operation) => operation,
                            Err(_) => return Ok(badarg()),
                        },
                        Err(ResidentStatelessBifFailure::Dispatch) => return Ok(badarg()),
                        Err(error) => return Err(error),
                    };
                    ResidentPortCallRecipe::ControlOwned {
                        target,
                        operation,
                        data_argument: 2,
                    }
                }
                ("port_close", 1) => {
                    // The private NIF returns a raw badarg atom when the port
                    // is absent or closed. erlang.erl raises it at the public
                    // boundary (erl_bif_port.c::erts_internal_port_close_1).
                    let badarg = || {
                        ResidentPortCallRecipe::Immediate(
                            dreamvm_port::ResidentPortSettlementPlan::Atom(Atom::known("badarg")),
                        )
                    };
                    let target = match resolve_target(0) {
                        Ok(ResidentPortTarget::Port(port)) => port,
                        Ok(ResidentPortTarget::Registered(name)) => {
                            let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                            match ctx.services.whereis_name(&name) {
                                Some(dreamvm_process::RegName::Port(port)) => port,
                                _ => return Ok(badarg()),
                            }
                        }
                        Err(ResidentStatelessBifFailure::Dispatch) => return Ok(badarg()),
                        Err(error) => return Err(error),
                    };
                    match ctx
                        .port_table
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .selected_port_home(&target)
                        .map(|home| home.is_some())
                    {
                        Ok(true) => ResidentPortCallRecipe::Close {
                            target: ResidentPortTarget::Port(target),
                        },
                        Ok(false) | Err(dreamvm_port::PortIdentityError::NonLocalPort) => badarg(),
                        Err(dreamvm_port::PortIdentityError::Storage) => {
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                        Err(_) => return Err(ResidentStatelessBifFailure::Dispatch),
                    }
                }
                ("port_connect", 2) => {
                    // The private NIF returns the raw badarg sentinel for an
                    // absent port or invalid new owner. erlang.erl raises it
                    // at the public boundary. Decode the port first, as OTP
                    // does in erl_bif_port.c::erts_internal_port_connect_2.
                    let badarg = || {
                        ResidentPortCallRecipe::Immediate(
                            dreamvm_port::ResidentPortSettlementPlan::Atom(Atom::known("badarg")),
                        )
                    };
                    let target = match resolve_target(0) {
                        Ok(ResidentPortTarget::Port(port)) => port,
                        Ok(ResidentPortTarget::Registered(name)) => {
                            let name = dreamvm_term::AtomIndex::pack(name, 0, 0);
                            match ctx.services.whereis_name(&name) {
                                Some(dreamvm_process::RegName::Port(port)) => port,
                                _ => return Ok(badarg()),
                            }
                        }
                        Err(ResidentStatelessBifFailure::Dispatch) => return Ok(badarg()),
                        Err(error) => return Err(error),
                    };
                    match ctx
                        .port_table
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .selected_port_home(&target)
                        .map(|home| home.is_some())
                    {
                        Ok(true) => {}
                        Ok(false) | Err(dreamvm_port::PortIdentityError::NonLocalPort) => {
                            return Ok(badarg());
                        }
                        Err(dreamvm_port::PortIdentityError::Storage) => {
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                        Err(_) => return Err(ResidentStatelessBifFailure::Dispatch),
                    }
                    let new_owner = match selected_port_arg_pid(args, 1) {
                        Ok(pid) if pid.local_parts(ctx.services.identity_domain()).is_some() => pid,
                        Ok(_) | Err(ResidentStatelessBifFailure::Dispatch) => return Ok(badarg()),
                        Err(error) => return Err(error),
                    };
                    ResidentPortCallRecipe::Connect {
                        target: ResidentPortTarget::Port(target),
                        new_owner,
                    }
                }
                ("port_info", 1 | 2) => {
                    // OTP's private port_info NIFs return sentinel atoms for a
                    // non-port target. The public erlang.erl wrappers map them
                    // to exceptions; they must not become a dispatch failure.
                    // The target check precedes Item validation in both OTP
                    // arities (`erl_bif_port.c::erts_internal_port_info_1/2`).
                    let mut target = match resolve_target(0) {
                        Ok(target) => target,
                        Err(ResidentStatelessBifFailure::Dispatch) => {
                            let reason = if arity == 1 { "badarg" } else { "badtype" };
                            return Ok(ResidentPortCallRecipe::Immediate(
                                dreamvm_port::ResidentPortSettlementPlan::Atom(Atom::known(reason)),
                            ));
                        }
                        Err(error) => return Err(error),
                    };
                    if let ResidentPortTarget::Registered(name) = &target {
                        let name = dreamvm_term::AtomIndex::pack(name.clone(), 0, 0);
                        target = match ctx.services.whereis_name(&name) {
                            Some(dreamvm_process::RegName::Port(port)) => {
                                ResidentPortTarget::Port(port)
                            }
                            _ => {
                                return Ok(ResidentPortCallRecipe::Immediate(
                                    dreamvm_port::ResidentPortSettlementPlan::Atom(Atom::known(
                                        "undefined",
                                    )),
                                ));
                            }
                        };
                    }
                    let ResidentPortTarget::Port(port) = &target else {
                        return Err(ResidentStatelessBifFailure::Dispatch);
                    };
                    match ctx
                        .port_table
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                        .selected_port_info_home(port)
                        .map(|home| home.is_some())
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            return Ok(ResidentPortCallRecipe::Immediate(
                                dreamvm_port::ResidentPortSettlementPlan::Atom(Atom::known(
                                    "undefined",
                                )),
                            ));
                        }
                        Err(dreamvm_port::PortIdentityError::NonLocalPort) => {
                            let reason = if arity == 1 { "badarg" } else { "badtype" };
                            return Ok(ResidentPortCallRecipe::Immediate(
                                dreamvm_port::ResidentPortSettlementPlan::Atom(Atom::known(reason)),
                            ));
                        }
                        Err(dreamvm_port::PortIdentityError::Storage) => {
                            return Err(ResidentStatelessBifFailure::TerminalInstall);
                        }
                        Err(_) => return Err(ResidentStatelessBifFailure::Dispatch),
                    }
                    let item = if arity == 1 {
                        Ok(None)
                    } else {
                        let item_atom = match selected_port_arg_atom(args, 1) {
                            Ok(atom) => Some(atom),
                            Err(ResidentStatelessBifFailure::Dispatch) => None,
                            Err(error) => return Err(error),
                        };
                        item_atom
                            .and_then(|atom| match atom.as_str() {
                                "connected" => Some(dreamvm_port::ResidentPortInfoItem::Connected),
                                "id" => Some(dreamvm_port::ResidentPortInfoItem::Id),
                                "name" => Some(dreamvm_port::ResidentPortInfoItem::Name),
                                "os_pid" => Some(dreamvm_port::ResidentPortInfoItem::OsPid),
                                "registered_name" => {
                                    Some(dreamvm_port::ResidentPortInfoItem::RegisteredName)
                                }
                                "links" => Some(dreamvm_port::ResidentPortInfoItem::Links),
                                "monitors" => Some(dreamvm_port::ResidentPortInfoItem::Monitors),
                                "monitored_by" => {
                                    Some(dreamvm_port::ResidentPortInfoItem::MonitoredBy)
                                }
                                "input" => Some(dreamvm_port::ResidentPortInfoItem::Input),
                                "output" => Some(dreamvm_port::ResidentPortInfoItem::Output),
                                "memory" => Some(dreamvm_port::ResidentPortInfoItem::Memory),
                                "queue_size" => Some(dreamvm_port::ResidentPortInfoItem::QueueSize),
                                "parallelism" => {
                                    Some(dreamvm_port::ResidentPortInfoItem::Parallelism)
                                }
                                "locking" => Some(dreamvm_port::ResidentPortInfoItem::Locking),
                                _ => None,
                            })
                            .ok_or(())
                            .map(Some)
                    };
                    ResidentPortCallRecipe::Info { target, item }
                }
                ("port_get_data", 1) => ResidentPortCallRecipe::GetData {
                    target: resolve_target(0)?,
                },
                ("port_set_data", 2) => ResidentPortCallRecipe::SetData {
                    target: resolve_target(0)?,
                    source_argument: 1,
                },
                _ => return Err(ResidentStatelessBifFailure::Dispatch),
            };
            Ok(recipe)
        })();

        let recipe = match decoded {
            Ok(recipe) => recipe,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        let request = match self.process.prepare_direct_port_call(
            Register::X(0),
            is_tail,
            self.cur_module.owner().dispatch_borrow(),
            arity as usize,
            recipe,
            module_name,
            func_name,
        ) {
            Ok(request) => request,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        Some(Err(InterpError::ResidentPortSettlementRequested {
            request,
        }))
    }

    /// Select the classic birth target before wrapper readiness and dispatch.
    pub(crate) fn is_direct_classic_birth_target(module: &str, function: &str, arity: u32) -> bool {
        matches!(
            (module, function, arity),
            ("inet_tcp" | "inet6_tcp" | "local_tcp", "listen", 2)
                | ("inet_tcp" | "inet6_tcp" | "local_tcp", "connect", 3 | 4)
                | ("gen_udp" | "inet_udp", "open", 1 | 2)
        )
    }

    // Canonical Port calls execute these loaded wrappers; native Resource
    // arguments retain their selected provider. The same predicate precedes
    // wrapper admission and later selects bytecode after named call tracing.
    pub(crate) fn is_canonical_inet_wrapper_call(
        &self,
        module_name: &str,
        func_name: &str,
        arity: u32,
    ) -> bool {
        matches!(
            (module_name, func_name, arity),
            ("gen_tcp" | "inet_tcp", "send", 2)
                | ("inet_tcp", "send", 3)
                | (
                    "gen_tcp" | "inet_tcp" | "inet6_tcp" | "local_tcp",
                    "accept",
                    1 | 2
                )
                | (
                    "gen_tcp"
                        | "inet_tcp"
                        | "inet6_tcp"
                        | "local_tcp"
                        | "gen_udp"
                        | "inet_udp"
                        | "inet6_udp"
                        | "local_udp",
                    "recv",
                    2 | 3
                )
                | (
                    "gen_tcp" | "gen_udp" | "inet_tcp" | "inet_udp",
                    "controlling_process",
                    2
                )
        ) && self
            .proc_ctx
            .as_ref()
            .and_then(|ctx| ctx.term_context)
            .is_some_and(|terms| {
                with_selected_resident_term(terms, self.process.x_regs[0], |value| {
                    value.as_port().map(|port| port.is_some()).map_err(|_| ())
                })
                .unwrap_or(false)
            })
    }

    /// Prepare canonical classic birth through the original lexical lender.
    pub(crate) fn try_intercept_direct_classic_birth(
        &mut self,
        module_name: &str,
        func_name: &str,
        arity: u32,
        is_tail: bool,
    ) -> Option<Result<DispatchStep, InterpError>> {
        if !Self::is_direct_classic_birth_target(module_name, func_name, arity) {
            return None;
        }
        let ctx = self.proc_ctx.as_deref()?;
        ctx.port_table.as_ref()?;
        let context = ctx.term_context?;
        let arguments = self.process.x_regs.get(..arity as usize)?;
        let backend = DirectProcessBifTermBackend { arguments, context };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        let recipe = prepare_classic_birth_recipe(module_name, func_name, arity as usize, args)?;
        let request = match self.process.prepare_direct_port_call(
            Register::X(0),
            is_tail,
            self.cur_module.owner().dispatch_borrow(),
            arity as usize,
            recipe,
            module_name,
            func_name,
        ) {
            Ok(request) => request,
            Err(failure) => {
                return Some(Err(InterpError::ResidentPortPrepublicationFailed {
                    failure,
                }));
            }
        };
        Some(Err(InterpError::ResidentPortSettlementRequested {
            request,
        }))
    }
}
