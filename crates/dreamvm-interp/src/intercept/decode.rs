//! Decoding of selected intercept arguments.

use crate::*;

pub(crate) fn decode_selected_term_string(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<String, ()> {
    with_selected_resident_term(context, word, |value| {
        if let Some(atom) = value.as_atom().map_err(|_| ())? {
            return Ok(atom.as_str().to_owned());
        }
        if let Some(bytes) = value.as_binary_bytes().map_err(|_| ())? {
            return String::from_utf8(bytes).map_err(|_| ());
        }

        let mut decoded = String::new();
        let mut rejected = false;
        let visit = value
            .visit_list(usize::MAX, |item| match item {
                RegionSetListItem::Element(character) => {
                    let Some(codepoint) = character
                        .as_small()
                        .and_then(|value| u32::try_from(value).ok())
                        .and_then(char::from_u32)
                    else {
                        rejected = true;
                        return false;
                    };
                    decoded.push(codepoint);
                    true
                }
                RegionSetListItem::ImproperTail(_) => {
                    rejected = true;
                    false
                }
            })
            .map_err(|_| ())?;
        if rejected || !matches!(visit, RegionSetListVisit::Proper { .. }) {
            return Err(());
        }
        Ok(decoded)
    })
}

pub(crate) fn decode_selected_charlist(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<String, ()> {
    with_selected_resident_term(context, word, decode_selected_charlist_ref)
}

pub(crate) fn decode_selected_charlist_ref(value: RegionSetTermRef<'_>) -> Result<String, ()> {
    let mut decoded = String::new();
    let mut rejected = false;
    let visit = value
        .visit_list(usize::MAX, |item| match item {
            RegionSetListItem::Element(character) => {
                let Some(codepoint) = character
                    .as_small()
                    .and_then(|value| u32::try_from(value).ok())
                    .and_then(char::from_u32)
                else {
                    rejected = true;
                    return false;
                };
                decoded.push(codepoint);
                true
            }
            RegionSetListItem::ImproperTail(_) => {
                rejected = true;
                false
            }
        })
        .map_err(|_| ())?;
    if rejected || !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return Err(());
    }
    Ok(decoded)
}

pub(crate) fn decode_selected_integer_list_ref(
    value: RegionSetTermRef<'_>,
) -> Result<Vec<num_bigint::BigInt>, ()> {
    let mut integers = Vec::new();
    let mut rejected = false;
    let visit = value
        .visit_list(usize::MAX, |item| match item {
            RegionSetListItem::Element(value) => {
                let integer = match value.as_number() {
                    Ok(Some(dreamvm_term::RegionSetNumber::Small(value))) => value.into(),
                    Ok(Some(dreamvm_term::RegionSetNumber::BigInt(value))) => value,
                    Ok(Some(dreamvm_term::RegionSetNumber::Float(_)) | None) | Err(_) => {
                        rejected = true;
                        return false;
                    }
                };
                integers.push(integer);
                true
            }
            RegionSetListItem::ImproperTail(_) => {
                rejected = true;
                false
            }
        })
        .map_err(|_| ())?;
    if rejected || !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return Err(());
    }
    Ok(integers)
}

pub(crate) fn decode_selected_code_paths(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
    mut normalize_charlist: impl FnMut(String) -> Option<std::path::PathBuf>,
) -> Result<Option<Vec<std::path::PathBuf>>, ()> {
    with_selected_resident_term(context, word, |list| {
        let mut paths = Vec::new();
        let mut bad_directory = false;
        let mut allocation_failed = false;
        let visit = list
            .visit_list(usize::MAX, |item| {
                let RegionSetListItem::Element(path) = item else {
                    return false;
                };
                let path = match path.as_atom() {
                    Ok(Some(atom)) => std::path::PathBuf::from(atom.as_str()),
                    Ok(None) => match decode_selected_charlist_ref(path) {
                        Ok(path) => match normalize_charlist(path) {
                            Some(normalized) => normalized,
                            None => {
                                allocation_failed = true;
                                return false;
                            }
                        },
                        Err(()) => {
                            bad_directory = true;
                            return true;
                        }
                    },
                    Err(_) => {
                        allocation_failed = true;
                        return false;
                    }
                };
                if paths.try_reserve(1).is_err() {
                    allocation_failed = true;
                    return false;
                }
                paths.push(path);
                true
            })
            .map_err(|_| ())?;
        if allocation_failed || !matches!(visit, RegionSetListVisit::Proper { .. }) {
            return Err(());
        }
        Ok((!bad_directory).then_some(paths))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedVirtualFileTimeOption {
    Valid,
    Badarg,
    Malformed,
}

pub(crate) fn decode_selected_virtual_file_time_option(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> SelectedVirtualFileTimeOption {
    with_selected_resident_term(context, word, |list| {
        let mut result = SelectedVirtualFileTimeOption::Valid;
        let visit = list.visit_list(usize::MAX, |item| {
            let RegionSetListItem::Element(item) = item else {
                result = SelectedVirtualFileTimeOption::Malformed;
                return false;
            };
            let time_option = match item.with_tuple(|tuple| {
                if tuple.arity() != 2 {
                    return None;
                }
                let is_time = tuple
                    .with_element(0, |key| {
                        key.as_atom()
                            .ok()
                            .flatten()
                            .is_some_and(|atom| atom.as_str() == "time")
                    })
                    .ok()
                    .unwrap_or(false);
                if !is_time {
                    return None;
                }
                let valid = tuple
                    .with_element(1, |value| {
                        value.as_atom().ok().flatten().is_some_and(|atom| {
                            matches!(atom.as_str(), "local" | "universal" | "posix")
                        })
                    })
                    .ok()
                    .unwrap_or(false);
                Some(valid)
            }) {
                Ok(time_option) => time_option,
                Err(_) => {
                    result = SelectedVirtualFileTimeOption::Malformed;
                    return false;
                }
            };
            if let Some(Some(valid)) = time_option {
                result = if valid {
                    SelectedVirtualFileTimeOption::Valid
                } else {
                    SelectedVirtualFileTimeOption::Badarg
                };
                return false;
            } else if item
                .as_atom()
                .ok()
                .flatten()
                .is_some_and(|atom| atom.as_str() == "time")
            {
                result = SelectedVirtualFileTimeOption::Badarg;
                return false;
            }
            true
        });
        Ok(match visit {
            Ok(RegionSetListVisit::Proper { .. } | RegionSetListVisit::Stopped { .. }) => result,
            Ok(
                RegionSetListVisit::Improper { .. }
                | RegionSetListVisit::Limit { .. }
                | RegionSetListVisit::Cycle { .. },
            )
            | Err(_) => SelectedVirtualFileTimeOption::Malformed,
        })
    })
    .unwrap_or(SelectedVirtualFileTimeOption::Malformed)
}

pub(crate) fn decode_selected_atom_list(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<Vec<erly_symbols::Atom>, ()> {
    with_selected_resident_term(context, word, |list| {
        let mut rejected = false;
        let measured = list
            .visit_list(usize::MAX, |item| match item {
                RegionSetListItem::Element(module) => {
                    let valid = module
                        .atom_registry_index()
                        .is_some_and(|index| dreamvm_term::atom_registry::resolve(index).is_some());
                    if !valid {
                        rejected = true;
                    }
                    valid
                }
                RegionSetListItem::ImproperTail(_) => {
                    rejected = true;
                    false
                }
            })
            .map_err(|_| ())?;
        let RegionSetListVisit::Proper { elements } = measured else {
            return Err(());
        };
        if rejected {
            return Err(());
        }

        let mut modules = Vec::new();
        modules.try_reserve_exact(elements).map_err(|_| ())?;
        let replayed = list
            .visit_list(usize::MAX, |item| match item {
                RegionSetListItem::Element(module) => {
                    let Some(module) = module.as_atom().ok().flatten() else {
                        rejected = true;
                        return false;
                    };
                    modules.push(module);
                    true
                }
                RegionSetListItem::ImproperTail(_) => {
                    rejected = true;
                    false
                }
            })
            .map_err(|_| ())?;
        if rejected || !matches!(replayed, RegionSetListVisit::Proper { .. }) {
            return Err(());
        }
        Ok(modules)
    })
}

pub(crate) fn selected_resident_pid(value: &RegionSetTermRef<'_>) -> Result<Pid, ()> {
    value.with_pid(Clone::clone).map_err(|_| ())?.ok_or(())
}

pub(crate) fn decode_selected_pid(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<Pid, ()> {
    with_selected_resident_term(context, word, |value| selected_resident_pid(&value))
}

#[derive(Clone, Debug)]
pub(crate) enum SelectedSendDesignator {
    Process(SelectedSendTarget),
    Port {
        target: dreamvm_term::Port,
        authored: dreamvm_process::ResidentSendTraceTarget,
    },
    MalformedTuple,
    InvalidTraceable,
}

pub(crate) fn decode_selected_send_designator(
    context: &dreamvm_process::ProcessTermContext<'_>,
    services: &ProcessServices,
    word: ExecutionWord,
) -> Result<SelectedSendDesignator, ()> {
    if let Ok(dreamvm_term::DecodedExecutionWord::LocalPid { id, serial }) =
        dreamvm_term::execution_word_proof().classify(word)
        && id < (1 << 28)
    {
        let valid = context
            .with_current_scope(|scope| scope.owner_lexical_class(word))
            .is_ok_and(|c| c.is_ok());
        if !valid {
            return Err(());
        }
        if let Some(pid) = Pid::try_from_internal_domain(services.identity_domain(), id, serial) {
            return Ok(SelectedSendDesignator::Process(SelectedSendTarget::Pid(
                pid,
            )));
        }
    }
    with_selected_resident_term(context, word, |value| {
        selected_send_designator(value, services)
    })
}

/// Decode the same send designator under an already-open current heap loan.
pub(crate) fn decode_selected_send_designator_with_scope(
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    services: &ProcessServices,
    word: ExecutionWord,
) -> Result<SelectedSendDesignator, ()> {
    if let Ok(dreamvm_term::DecodedExecutionWord::LocalPid { id, serial }) =
        dreamvm_term::execution_word_proof().classify(word)
        && id < (1 << 28)
    {
        scope
            .owner_lexical_class(word)
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if let Some(pid) = Pid::try_from_internal_domain(services.identity_domain(), id, serial) {
            return Ok(SelectedSendDesignator::Process(SelectedSendTarget::Pid(
                pid,
            )));
        }
    }
    scope
        .with_term_ref(word, |value| selected_send_designator(value, services))
        .map_err(|_| ())?
}

fn selected_send_designator(
    value: RegionSetTermRef<'_>,
    services: &ProcessServices,
) -> Result<SelectedSendDesignator, ()> {
    if let Some(target) = value
        .with_pid(|pid| SelectedSendDesignator::Process(SelectedSendTarget::Pid(pid.clone())))
        .map_err(|_| ())?
    {
        return Ok(target);
    }
    if let Some(port) = value.as_port().map_err(|_| ())? {
        return Ok(SelectedSendDesignator::Port {
            target: port.clone(),
            authored: dreamvm_process::ResidentSendTraceTarget::Port(port),
        });
    }
    if let Some(reference) = value.with_ordinary_ref(Clone::clone).map_err(|_| ())? {
        return Ok(SelectedSendDesignator::Process(SelectedSendTarget::Alias(
            reference,
        )));
    }
    if let Some(reference) = value
        .with_magic_ref(|reference, _payload| reference.clone())
        .map_err(|_| ())?
    {
        return Ok(SelectedSendDesignator::Process(SelectedSendTarget::Alias(
            reference,
        )));
    }
    if let Some(name) = value.as_atom().map_err(|_| ())? {
        let lookup = dreamvm_term::AtomIndex::pack(name.clone(), 0, 0);
        return Ok(match services.whereis_name(&lookup) {
            Some(dreamvm_process::RegName::Pid(target)) => {
                SelectedSendDesignator::Process(SelectedSendTarget::Registered { name, target })
            }
            Some(dreamvm_process::RegName::Port(target)) => SelectedSendDesignator::Port {
                target: target.clone(),
                authored: dreamvm_process::ResidentSendTraceTarget::Port(target),
            },
            None => SelectedSendDesignator::Process(SelectedSendTarget::MissingRegistered { name }),
        });
    }

    let Some(parsed) = value
        .with_tuple(|tuple| {
            if tuple.arity() != 2 {
                return Err(SelectedSendDesignator::MalformedTuple);
            }
            let Some(name) = tuple
                .with_element(0, |field| field.as_atom())
                .ok()
                .and_then(Result::ok)
                .flatten()
            else {
                return Err(SelectedSendDesignator::MalformedTuple);
            };
            let Some(node) = tuple
                .with_element(1, |field| field.as_atom())
                .ok()
                .and_then(Result::ok)
                .flatten()
            else {
                return Err(SelectedSendDesignator::MalformedTuple);
            };
            Ok((name, node))
        })
        .map_err(|_| ())?
    else {
        return Ok(SelectedSendDesignator::InvalidTraceable);
    };
    let (name, node) = match parsed {
        Ok(parsed) => parsed,
        Err(malformed) => return Ok(malformed),
    };
    if services.is_local_node(&node) {
        let lookup = dreamvm_term::AtomIndex::pack(name.clone(), 0, 0);
        return Ok(match services.whereis_name(&lookup) {
            Some(dreamvm_process::RegName::Pid(target)) => {
                SelectedSendDesignator::Process(SelectedSendTarget::LocalRegistered {
                    name,
                    node,
                    target: Some(target),
                })
            }
            Some(dreamvm_process::RegName::Port(target)) => SelectedSendDesignator::Port {
                target,
                authored: dreamvm_process::ResidentSendTraceTarget::RegisteredAtNode { name, node },
            },
            None => SelectedSendDesignator::Process(SelectedSendTarget::LocalRegistered {
                name,
                node,
                target: None,
            }),
        });
    }
    Ok(SelectedSendDesignator::Process(
        SelectedSendTarget::RemoteRegistered { name, node },
    ))
}

pub(crate) fn decode_selected_boolean(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<bool, ()> {
    with_selected_resident_term(context, word, |value| {
        if value.atom_name_is("true").map_err(|_| ())? {
            Ok(true)
        } else if value.atom_name_is("false").map_err(|_| ())? {
            Ok(false)
        } else {
            Err(())
        }
    })
}

pub(crate) fn decode_selected_trace_pattern_subject(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<SelectedTracePatternSubject, ()> {
    with_selected_resident_term(context, word, |subject| {
        if subject.atom_name_is("on_load").map_err(|_| ())? {
            return Ok(SelectedTracePatternSubject::OnLoad);
        }
        if subject.atom_name_is("receive").map_err(|_| ())? {
            return Ok(SelectedTracePatternSubject::Message(
                dreamvm_trace::registry::SelectedMessageTraceClass::Receive,
            ));
        }
        if subject.atom_name_is("send").map_err(|_| ())? {
            return Ok(SelectedTracePatternSubject::Message(
                dreamvm_trace::registry::SelectedMessageTraceClass::Send,
            ));
        }
        let Some(parsed) = subject
            .with_tuple(|tuple| {
                if tuple.arity() != 3 {
                    return Ok(None);
                }
                let module = tuple
                    .with_element(0, |value| value.as_atom())
                    .map_err(|_| ())?
                    .map_err(|_| ())?
                    .ok_or(())?;
                let function = tuple
                    .with_element(1, |value| value.as_atom())
                    .map_err(|_| ())?
                    .map_err(|_| ())?
                    .ok_or(())?;
                let arity = tuple
                    .with_element(2, |value| {
                        if value.atom_name_is("_").map_err(|_| ())? {
                            return Ok(None);
                        }
                        let value = value.as_small().ok_or(())?;
                        // OTP's signed small range is narrower than the execution
                        // word's range. A boxed OTP arity is invalid, not unmatched.
                        if !(-(1_i64 << 59)..(1_i64 << 59)).contains(&value) {
                            return Err(());
                        }
                        // Signed small arities outside the callable range match no
                        // functions. Keep them distinct from the wildcard sentinel.
                        Ok(Some(u32::try_from(value).unwrap_or(u32::MAX - 1)))
                    })
                    .map_err(|_| ())?
                    .map_err(|_| ())?;
                Ok(Some((module, function, arity)))
            })
            .map_err(|_| ())?
        else {
            return Err(());
        };
        let (module, function, arity) = parsed?.ok_or(())?;
        let module_wild = module.as_str() == "_";
        let function_wild = function.as_str() == "_";
        if (module_wild && (!function_wild || arity.is_some()))
            || (function_wild && arity.is_some())
        {
            return Err(());
        }
        Ok(SelectedTracePatternSubject::Call(
            SelectedTracePatternCallSubject {
                key: dreamvm_trace::registry::MfaKey {
                    module: if module_wild {
                        "$all$".to_string()
                    } else {
                        module.as_str().to_string()
                    },
                    function: if function_wild {
                        "$all$".to_string()
                    } else {
                        function.as_str().to_string()
                    },
                    arity: arity.unwrap_or(u32::MAX),
                },
                module: (!module_wild).then_some(module),
                function: (!function_wild).then_some(function),
                arity,
            },
        ))
    })
}

pub(crate) fn decode_selected_trace_pattern_meta_flag(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
    options: &mut dreamvm_bif_erlang::trace::SelectedTraceCallPatternOptions,
    plan: &mut SelectedTracePatternPlan,
    caller: &Pid,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<bool, ()> {
    use dreamvm_trace::registry::{MetaTracer, SelectedSessionTracer};
    let (is_meta, arity) = with_selected_resident_term(context, word, |value| {
        Ok((
            value.atom_name_is("meta").map_err(|_| ())?,
            value.tuple_arity().map_err(|_| ())?,
        ))
    })?;
    if !is_meta && arity.is_none() {
        return Ok(false);
    }
    if options.global {
        return Err(());
    }
    let session_tracer = plan.session_handle.as_ref().map(|handle| handle.tracer());
    if is_meta {
        if plan.meta_tracer.is_none() && plan.meta_state.is_none() {
            plan.meta_tracer = Some(match session_tracer {
                None | Some(SelectedSessionTracer::Undefined) => {
                    MetaTracer::Process(caller.clone())
                }
                Some(SelectedSessionTracer::Pid(pid)) => MetaTracer::Process(pid.clone()),
                Some(SelectedSessionTracer::Port(port)) => MetaTracer::Port(port.clone()),
                Some(SelectedSessionTracer::Module { module, state }) => {
                    plan.meta_module_pending =
                        (module.as_str() != "erl_tracer").then(|| module.clone());
                    MetaTracer::Module {
                        module: module.clone(),
                        state: state.clone(),
                    }
                }
            });
        }
    } else {
        if !matches!(
            session_tracer,
            None | Some(SelectedSessionTracer::Undefined)
        ) {
            return Err(());
        }
        let arity = arity.ok_or(())?;
        if !matches!(arity, 2 | 3) {
            return Err(());
        }
        let mut tag = word;
        let mut target = word;
        context
            .project_tuple_element_into(word, 0, &mut tag)
            .map_err(|_| ())?;
        context
            .project_tuple_element_into(word, 1, &mut target)
            .map_err(|_| ())?;
        if !with_selected_resident_term(context, tag, |tag| {
            tag.atom_name_is("meta").map_err(|_| ())
        })? {
            return Err(());
        }
        if arity == 2 {
            let tracer = with_selected_resident_term(context, target, |target| {
                if let Some(pid) = target.with_pid(Clone::clone).map_err(|_| ())?
                    && pid.local_parts(domain).is_some()
                {
                    return Ok(MetaTracer::Process(pid));
                }
                if let Some(port) = target.as_port().map_err(|_| ())?
                    && port.local_parts(domain).is_some()
                {
                    return Ok(MetaTracer::Port(port));
                }
                Err(())
            })?;
            plan.meta_state = None;
            plan.meta_tracer = Some(tracer);
        } else {
            let module = with_selected_resident_term(context, target, |target| {
                target.as_atom().map_err(|_| ())?.ok_or(())
            })?;
            let mut state = word;
            context
                .project_tuple_element_into(word, 2, &mut state)
                .map_err(|_| ())?;
            plan.meta_module_pending = (module.as_str() != "erl_tracer").then(|| module.clone());
            plan.meta_state = Some((module, state));
            plan.meta_tracer = None;
        }
    }
    options.meta = true;
    Ok(true)
}

pub(crate) fn decode_selected_trace_pattern_flag(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
    options: &mut dreamvm_bif_erlang::trace::SelectedTraceCallPatternOptions,
) -> Result<(), ()> {
    with_selected_resident_term(context, word, |value| {
        if value.atom_name_is("local").unwrap_or(false) && !options.global {
            options.local = true;
        } else if value.atom_name_is("call_count").unwrap_or(false) && !options.global {
            options.call_count =
                Some(dreamvm_bif_erlang::trace::SelectedCallCountOperation::Enable);
        } else if value.atom_name_is("call_time").unwrap_or(false) && !options.global {
            options.call_time = Some(dreamvm_bif_erlang::trace::SelectedCallCountOperation::Enable);
        } else if value.atom_name_is("call_memory").unwrap_or(false) && !options.global {
            options.call_memory =
                Some(dreamvm_bif_erlang::trace::SelectedCallCountOperation::Enable);
        } else if value.atom_name_is("global").unwrap_or(false)
            && !options.local
            && !options.meta
            && options.call_count.is_none()
            && options.call_time.is_none()
            && options.call_memory.is_none()
        {
            options.global = true;
        } else {
            return Err(());
        }
        Ok(())
    })
}

pub(crate) fn classify_selected_trace_pattern_source(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<SelectedTracePatternSourceKind, ()> {
    with_selected_resident_term(context, word, |source| {
        if source.atom_name_is("true").map_err(|_| ())? || source.is_nil() {
            Ok(SelectedTracePatternSourceKind::Enable)
        } else if source.atom_name_is("false").map_err(|_| ())? {
            Ok(SelectedTracePatternSourceKind::Disable)
        } else if source.atom_name_is("pause").map_err(|_| ())? {
            Ok(SelectedTracePatternSourceKind::Pause)
        } else if source.atom_name_is("restart").map_err(|_| ())? {
            Ok(SelectedTracePatternSourceKind::Restart)
        } else {
            Ok(SelectedTracePatternSourceKind::Compile)
        }
    })
}

pub(crate) fn decode_selected_prepared_code_handles(
    context: &dreamvm_process::ProcessTermContext<'_>,
    word: ExecutionWord,
) -> Result<
    Vec<dreamvm_term::MagicPayload>,
    dreamvm_bif_erlang::prepared_code::PreparedCodeClaimRejection,
> {
    use dreamvm_bif_erlang::prepared_code::PreparedCodeClaimRejection;
    let projection_error = |error| match error {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            PreparedCodeClaimRejection::Allocation
        }
        _ => PreparedCodeClaimRejection::InvalidHandle,
    };
    let read = |list: RegionSetTermRef<'_>| {
        let mut rejected = None;
        let measured = list.visit_list(usize::MAX, |item| match item {
            RegionSetListItem::Element(handle) => match handle.with_magic_ref(|identity, payload| {
                payload.downcast_ref::<dreamvm_bif_erlang::prepared_code::SelectedPreparedCodeHandle>()
                    .is_some_and(|handle| handle.reference() == identity)
            }) {
                Ok(Some(true)) => true,
                Ok(Some(false) | None) => {
                    rejected = Some(PreparedCodeClaimRejection::InvalidHandle);
                    false
                }
                Err(error) => {
                    rejected = Some(projection_error(error));
                    false
                }
            },
            RegionSetListItem::ImproperTail(_) => {
                rejected = Some(PreparedCodeClaimRejection::InvalidHandle);
                false
            }
        }).map_err(projection_error)?;
        if let Some(error) = rejected {
            return Err(error);
        }
        let RegionSetListVisit::Proper { elements } = measured else {
            return Err(PreparedCodeClaimRejection::InvalidHandle);
        };
        let mut handles = Vec::new();
        handles
            .try_reserve_exact(elements)
            .map_err(|_| PreparedCodeClaimRejection::Allocation)?;
        let replayed = list.visit_list(usize::MAX, |item| match item {
            RegionSetListItem::Element(handle) => match handle.with_magic_ref(|identity, payload| {
                payload.downcast_ref::<dreamvm_bif_erlang::prepared_code::SelectedPreparedCodeHandle>()
                    .filter(|handle| handle.reference() == identity)
                    .map(|_| payload.clone())
            }) {
                Ok(Some(Some(handle))) => { handles.push(handle); true }
                Ok(_) => { rejected = Some(PreparedCodeClaimRejection::InvalidHandle); false }
                Err(error) => { rejected = Some(projection_error(error)); false }
            },
            RegionSetListItem::ImproperTail(_) => {
                rejected = Some(PreparedCodeClaimRejection::InvalidHandle);
                false
            }
        }).map_err(projection_error)?;
        if let Some(error) = rejected {
            return Err(error);
        }
        if !matches!(replayed, RegionSetListVisit::Proper { .. }) {
            return Err(PreparedCodeClaimRejection::InvalidHandle);
        }
        Ok(handles)
    };
    let mut result = None;
    context
        .with_term_ref(word, &mut |list| {
            result = Some(read(list));
        })
        .map_err(|_| PreparedCodeClaimRejection::InvalidHandle)?;
    result.expect("an admitted loader list read invokes its callback")
}
