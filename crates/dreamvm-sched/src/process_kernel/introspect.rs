//! Selected process and port introspection: request parsing, info plans and snapshots.

#[cfg(feature = "beam")]
use crate::process_kernel::*;

#[cfg(feature = "beam")]
pub(crate) fn selected_introspect_list<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    values: &[dreamvm_term::BuiltTerm<'build>],
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for value in values.iter().rev().copied() {
        list = builder.cons(value, list)?;
    }
    Ok(list)
}

#[cfg(feature = "beam")]
pub(crate) fn selected_introspect_pair<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    key: dreamvm_term::BuiltTerm<'build>,
    value: dreamvm_term::BuiltTerm<'build>,
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.tuple(&[key, value])
}

#[cfg(feature = "beam")]
pub(crate) fn selected_introspect_bool<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    value: bool,
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.atom(erly_symbols::Atom::known(if value {
        "true"
    } else {
        "false"
    }))
}

#[cfg(feature = "beam")]
pub(crate) fn selected_port_charlist<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    value: &str,
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for byte in value.bytes().rev() {
        let byte = builder.small(i64::from(byte))?;
        list = builder.cons(byte, list)?;
    }
    Ok(list)
}

#[cfg(feature = "beam")]
pub(crate) fn selected_static_charlist<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    value: &'static str,
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for byte in value.bytes().rev() {
        let byte = builder.small(i64::from(byte))?;
        list = builder.cons(byte, list)?;
    }
    Ok(list)
}

#[cfg(feature = "beam")]
pub(crate) fn selected_existing_build_root<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
    ordinal: usize,
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.existing(
        roots
            .get(ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
    )
}

/// Split one already-detached proper Args list into independently retained
/// roots without revisiting the caller heap. The lexical BIF supplied its
/// length, so every path is a validated cons head at this boundary.
#[cfg(feature = "beam")]
pub(crate) fn selected_local_spawn_arguments(
    source: dreamvm_term::OwnedTerm,
    arity: usize,
) -> Result<Vec<dreamvm_term::OwnedTerm>, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure;
    if arity == 0 {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    paths
        .try_reserve_exact(arity)
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    let mut cursor = dreamvm_term::OwnedTermRolePath::root();
    for ordinal in 0..arity {
        paths.push(
            cursor
                .cons_head()
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?,
        );
        if ordinal + 1 < arity {
            cursor = cursor
                .cons_tail()
                .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
        }
    }
    source
        .select_same_backing_roles(paths.into_boxed_slice())
        .map(|selected| selected.into_roles())
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
}

/// Try constructing inline spawn arguments directly from the caller heap when
/// `arity <= 8` and at most one element is a non-immediate compound value
/// (such as `[Fun, []]` in `spawn_monitor(erlang, apply, [Fun, []])`), avoiding
/// cons-spine Fragment detachment and `select_same_backing_roles` allocation.
#[cfg(feature = "beam")]
pub(crate) fn try_fast_local_spawn_arguments(
    interp: &mut dreamvm_interp::ProcessImpl,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    domain: &dreamvm_term::VmIdentityDomain,
    args_word: dreamvm_term::ExecutionWord,
    arity: usize,
) -> Option<dreamvm_process::SpawnIntentArgs> {
    use dreamvm_interp::ResidentCodeMutationRetirement;
    use dreamvm_process::{FastSpawnArg, FastSpawnArgs, PortableZeroEnvFun, SpawnIntentArgs};
    use dreamvm_term::{DecodedExecutionWord, OwnedTerm, Pid, RegionSetResidentListCell};

    if arity == 0 {
        if args_word == heap_scope.nil() {
            return Some(SpawnIntentArgs::Fast(FastSpawnArgs::empty()));
        }
        return None;
    }

    if arity > 8 {
        return None;
    }

    let mut cursor_word = args_word;
    let mut head_word = heap_scope.nil();
    let mut raw_slots: [Option<FastSpawnArg>; 8] = core::array::from_fn(|_| None);
    let mut single_compound: Option<(usize, dreamvm_term::ExecutionWord)> = None;
    let mut has_non_owned_fast = false;

    for (slot_idx, slot) in raw_slots.iter_mut().enumerate().take(arity) {
        match heap_scope.project_list_cell_into(&mut cursor_word, &mut head_word) {
            Ok(RegionSetResidentListCell::Cons) => {}
            _ => return None,
        }
        let decoded = dreamvm_term::execution_word_proof()
            .classify(head_word)
            .ok()?;
        match decoded {
            DecodedExecutionWord::Small(val) => {
                let _ = OwnedTerm::portable_small(val).ok()?;
                *slot = Some(FastSpawnArg::Small(val));
            }
            DecodedExecutionWord::Atom(idx) => {
                let entry = dreamvm_term::atom_registry::resolve(idx)?;
                *slot = Some(FastSpawnArg::Atom(entry.atom_index().atom().clone()));
            }
            DecodedExecutionWord::Nil => {
                *slot = Some(FastSpawnArg::Nil);
            }
            DecodedExecutionWord::EmptyTuple => {
                *slot = Some(FastSpawnArg::EmptyTuple);
            }
            DecodedExecutionWord::LocalPid { id, serial } => {
                let pid = Pid::try_from_internal_domain(domain, id, serial)?;
                has_non_owned_fast = true;
                *slot = Some(FastSpawnArg::LocalPid(pid));
            }
            _ => {
                if let Some(meta) = heap_scope
                    .with_term_ref(head_word, |term| {
                        term.resident_zero_env_local_fun_metadata()
                    })
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
                {
                    let creator = meta.creator()?.fun_creator_anchor();
                    let new_uniq = meta.new_uniq().copied();
                    let arity = meta.arity();
                    let fun_label = meta.fun_label();
                    let index = meta.index();
                    let old_index = meta.old_index();
                    let old_uniq = meta.old_uniq();
                    let (module, function) = meta.into_names();
                    has_non_owned_fast = true;
                    *slot = Some(FastSpawnArg::LocalZeroEnvFun(Box::new(
                        PortableZeroEnvFun {
                            module,
                            function,
                            creator,
                            new_uniq,
                            arity,
                            fun_label,
                            index,
                            old_index,
                            old_uniq,
                        },
                    )));
                } else {
                    if single_compound.is_some() {
                        return None;
                    }
                    single_compound = Some((slot_idx, head_word));
                }
            }
        }
    }

    if cursor_word != heap_scope.nil() {
        return None;
    }

    if let Some((slot_idx, elem_word)) = single_compound {
        if has_non_owned_fast {
            return None;
        }
        let mut owned = Vec::new();
        if owned.try_reserve_exact(arity).is_err() {
            return None;
        }
        for (idx, item) in raw_slots.iter_mut().enumerate().take(arity) {
            if idx == slot_idx {
                owned.push(OwnedTerm::portable_nil());
                continue;
            }
            let arg = match item.take()? {
                FastSpawnArg::Nil => OwnedTerm::portable_nil(),
                FastSpawnArg::EmptyTuple => OwnedTerm::portable_empty_tuple(),
                FastSpawnArg::Small(val) => OwnedTerm::portable_small(val).ok()?,
                FastSpawnArg::Atom(atom) => OwnedTerm::portable_atom(atom),
                FastSpawnArg::LocalPid(_) | FastSpawnArg::LocalZeroEnvFun(_) => return None,
            };
            owned.push(arg);
        }
        let mut retirement = None;
        let detached = heap_scope.detach_owned_term(term_lease, elem_word, &mut retirement);
        if let Some(cancellation) = retirement {
            interp.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        owned[slot_idx] = detached.result.ok()?;
        return Some(SpawnIntentArgs::Owned(owned));
    }

    if arity <= 2 {
        let f0 = raw_slots[0].take().unwrap_or(FastSpawnArg::Nil);
        let f1 = raw_slots[1].take().unwrap_or(FastSpawnArg::Nil);
        return Some(SpawnIntentArgs::Fast(FastSpawnArgs::Inline2 {
            buf: [f0, f1],
            len: arity as u8,
        }));
    }

    let mut boxed = Vec::new();
    if boxed.try_reserve_exact(arity).is_err() {
        return None;
    }
    for slot in raw_slots.iter_mut().take(arity) {
        boxed.push(slot.take()?);
    }
    Some(SpawnIntentArgs::Fast(FastSpawnArgs::Boxed(
        boxed.into_boxed_slice(),
    )))
}

/// Select one arbitrary custom DOWN tag by the path the lexical option parser
/// validated. The detached Opts owner retires after its tag role is retained.
#[cfg(feature = "beam")]
pub(crate) fn selected_local_spawn_monitor_tag(
    source: dreamvm_term::OwnedTerm,
    path: dreamvm_process::SelectedSpawnTagPath,
) -> Result<dreamvm_term::OwnedTerm, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure;
    let mut selected = dreamvm_term::OwnedTermRolePath::root();
    for _ in 0..path.option_index {
        selected = selected
            .cons_tail()
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    }
    selected = selected
        .cons_head()
        .and_then(|path| path.tuple_field(1))
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    for _ in 0..path.monitor_option_index {
        selected = selected
            .cons_tail()
            .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    }
    selected = selected
        .cons_head()
        .and_then(|path| path.tuple_field(1))
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)?;
    source
        .select_same_backing_roles(vec![selected].into_boxed_slice())
        .map(|roles| {
            roles
                .into_roles()
                .pop()
                .expect("one tag path selects one role")
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
}

#[cfg(feature = "beam")]
pub(crate) fn selected_port_info_value<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    snapshot: &dreamvm_port::ResidentPortInfoSnapshot,
    registered_name: Option<&dreamvm_term::AtomIndex>,
    monitored_by: &[DreamPid],
    item: dreamvm_port::ResidentPortInfoItem,
) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
    use dreamvm_port::ResidentPortInfoItem;

    Ok(match item {
        ResidentPortInfoItem::Connected => builder.pid(snapshot.owner.clone())?,
        ResidentPortInfoItem::Id => builder.small(snapshot.id.id() as i64)?,
        ResidentPortInfoItem::Name => selected_port_charlist(
            builder,
            snapshot
                .name
                .as_deref()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?,
        ResidentPortInfoItem::OsPid => match snapshot.os_pid {
            Some(pid) => builder.small(i64::from(pid))?,
            None => builder.atom(erly_symbols::Atom::known("undefined"))?,
        },
        ResidentPortInfoItem::RegisteredName => match registered_name {
            Some(name) => builder.atom(name.atom().clone())?,
            None => builder.nil()?,
        },
        ResidentPortInfoItem::Links => {
            let mut list = builder.nil()?;
            for linked in snapshot.links.iter().rev() {
                let linked = builder.pid(linked.clone())?;
                list = builder.cons(linked, list)?;
            }
            list
        }
        ResidentPortInfoItem::Monitors => builder.nil()?,
        ResidentPortInfoItem::MonitoredBy => {
            let mut values = Vec::new();
            values
                .try_reserve_exact(monitored_by.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for observer in monitored_by {
                values.push(builder.pid(observer.clone())?);
            }
            selected_introspect_list(builder, &values)?
        }
        ResidentPortInfoItem::Input => builder.small(snapshot.input_bytes as i64)?,
        ResidentPortInfoItem::Output => builder.small(snapshot.output_bytes as i64)?,
        ResidentPortInfoItem::Memory => {
            let name_len = snapshot.name.as_ref().map_or(0, String::len);
            builder.small(48_i64.saturating_add(name_len as i64))?
        }
        ResidentPortInfoItem::QueueSize => builder.small(snapshot.queue_bytes as i64)?,
        ResidentPortInfoItem::Parallelism => {
            builder.atom(erly_symbols::Atom::known(if snapshot.parallelism {
                "true"
            } else {
                "false"
            }))?
        }
        ResidentPortInfoItem::Locking => builder.atom(erly_symbols::Atom::known("port_level"))?,
    })
}

#[cfg(feature = "beam")]
pub(crate) fn selected_port_info_term_plan(
    snapshot: Option<&dreamvm_port::ResidentPortInfoSnapshot>,
    item: Option<dreamvm_port::ResidentPortInfoItem>,
    registered_name: Option<&dreamvm_term::AtomIndex>,
    monitored_by: &[DreamPid],
) -> Result<PreparedTermBuildPlan, dreamvm_interp::ResidentStatelessBifFailure> {
    use dreamvm_interp::ResidentStatelessBifFailure;
    use dreamvm_port::ResidentPortInfoItem;

    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let Some(snapshot) = snapshot else {
            let undefined = builder.atom(erly_symbols::Atom::known("undefined"))?;
            return builder.select_result(undefined);
        };

        if let Some(item) = item {
            let value =
                selected_port_info_value(builder, snapshot, registered_name, monitored_by, item)?;
            if matches!(item, ResidentPortInfoItem::RegisteredName) && registered_name.is_none() {
                return builder.select_result(value);
            }
            let key = builder.atom(erly_symbols::Atom::known(match item {
                ResidentPortInfoItem::Connected => "connected",
                ResidentPortInfoItem::Id => "id",
                ResidentPortInfoItem::Name => "name",
                ResidentPortInfoItem::OsPid => "os_pid",
                ResidentPortInfoItem::RegisteredName => "registered_name",
                ResidentPortInfoItem::Links => "links",
                ResidentPortInfoItem::Monitors => "monitors",
                ResidentPortInfoItem::MonitoredBy => "monitored_by",
                ResidentPortInfoItem::Input => "input",
                ResidentPortInfoItem::Output => "output",
                ResidentPortInfoItem::Memory => "memory",
                ResidentPortInfoItem::QueueSize => "queue_size",
                ResidentPortInfoItem::Parallelism => "parallelism",
                ResidentPortInfoItem::Locking => "locking",
            }))?;
            let pair = builder.tuple(&[key, value])?;
            return builder.select_result(pair);
        }

        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(8)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if let Some(name) = registered_name {
            let key = builder.atom(erly_symbols::Atom::known("registered_name"))?;
            let name = builder.atom(name.atom().clone())?;
            pairs.push(builder.tuple(&[key, name])?);
        }
        for item in [
            ResidentPortInfoItem::Name,
            ResidentPortInfoItem::Links,
            ResidentPortInfoItem::Id,
            ResidentPortInfoItem::Connected,
            ResidentPortInfoItem::Input,
            ResidentPortInfoItem::Output,
            ResidentPortInfoItem::OsPid,
        ] {
            let key = builder.atom(erly_symbols::Atom::known(match item {
                ResidentPortInfoItem::Name => "name",
                ResidentPortInfoItem::Links => "links",
                ResidentPortInfoItem::Id => "id",
                ResidentPortInfoItem::Connected => "connected",
                ResidentPortInfoItem::Input => "input",
                ResidentPortInfoItem::Output => "output",
                ResidentPortInfoItem::OsPid => "os_pid",
                _ => unreachable!("the default selected port-info cohort is fixed"),
            }))?;
            let value =
                selected_port_info_value(builder, snapshot, registered_name, monitored_by, item)?;
            pairs.push(builder.tuple(&[key, value])?);
        }
        let list = selected_introspect_list(builder, &pairs)?;
        builder.select_result(list)
    })
    .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
}

#[cfg(feature = "beam")]
pub(crate) fn parse_taskless_selected_introspect_request(
    process: &dreamvm_process::Process,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    items: &dreamvm_resources::IntrospectItems,
) -> Result<dreamvm_interp::SelectedIntrospectParsedRequest, ()> {
    use dreamvm_interp::{SelectedIntrospectParsedKey, SelectedIntrospectParsedRequest};
    use dreamvm_resources::IntrospectItems;
    use dreamvm_term::{RegionSetListItem, RegionSetListVisit};

    let mut keys = Vec::new();
    let mut pins = Vec::new();
    let mut push_static = |name| {
        keys.push(SelectedIntrospectParsedKey::Atom(
            erly_symbols::Atom::known(name),
        ));
    };
    let omit_absent_registered_name = matches!(items, IntrospectItems::DefaultList);
    let list_form = match items {
        IntrospectItems::Debugger(_) => false,
        IntrospectItems::TraceInfo { .. } => return Err(()),
        IntrospectItems::DefaultList => {
            for &name in dreamvm_bif_erlang::process::PROCESS_INFO_DEFAULT_KEYS {
                push_static(name);
            }
            true
        }
        IntrospectItems::CurrentStacktrace => {
            push_static("current_stacktrace");
            false
        }
        IntrospectItems::Dictionary => {
            push_static("dictionary");
            false
        }
        IntrospectItems::StackSize => {
            push_static("stack_size");
            false
        }
        IntrospectItems::CatchLevel => {
            push_static("catchlevel");
            false
        }
        IntrospectItems::Label => {
            push_static("label");
            false
        }
        IntrospectItems::Backtrace | IntrospectItems::ProcessDisplay => {
            push_static("backtrace");
            false
        }
        IntrospectItems::CurrentFunction => {
            push_static("current_function");
            false
        }
        IntrospectItems::CurrentLocation => {
            push_static("current_location");
            false
        }
        IntrospectItems::GcInfo => {
            push_static("garbage_collection_info");
            false
        }
        IntrospectItems::DictionaryKey(_) => {
            let pin = process
                .with_selected_taskless_introspect_source(scope, |source| source.pin())
                .map_err(|_| ())?
                .map_err(|_| ())?;
            pins.push(pin);
            keys.push(SelectedIntrospectParsedKey::DictionaryLookup { key_pin: 0 });
            false
        }
        IntrospectItems::OwnerRead(_) => {
            let name = process
                .with_selected_taskless_introspect_source(scope, |source| source.as_atom())
                .map_err(|_| ())?
                .map_err(|_| ())?
                .ok_or(())?;
            keys.push(SelectedIntrospectParsedKey::Atom(name));
            false
        }
        IntrospectItems::KeyList(_) => {
            let mut rejected = false;
            let visit = process
                .with_selected_taskless_introspect_source(scope, |source| {
                    source.visit_list(usize::MAX, |item| {
                        let RegionSetListItem::Element(item) = item else {
                            rejected = true;
                            return false;
                        };
                        match item.as_atom() {
                            Ok(Some(name)) => {
                                keys.push(SelectedIntrospectParsedKey::Atom(name));
                                true
                            }
                            Ok(None) => {
                                let pin = item
                                    .with_tuple(|tuple| {
                                        if tuple.arity() != 2 {
                                            return None;
                                        }
                                        let dictionary = tuple
                                            .with_element(0, |tag| tag.as_atom())
                                            .ok()
                                            .and_then(Result::ok)
                                            .flatten()
                                            .is_some_and(|tag| tag.as_str() == "dictionary");
                                        dictionary.then(|| {
                                            tuple
                                                .with_element(1, |key| key.pin())
                                                .ok()
                                                .and_then(Result::ok)
                                        })?
                                    })
                                    .ok()
                                    .flatten()
                                    .flatten();
                                let Some(pin) = pin else {
                                    rejected = true;
                                    return false;
                                };
                                let key_pin = pins.len();
                                pins.push(pin);
                                keys.push(SelectedIntrospectParsedKey::DictionaryLookup {
                                    key_pin,
                                });
                                true
                            }
                            Err(_) => {
                                rejected = true;
                                false
                            }
                        }
                    })
                })
                .map_err(|_| ())?
                .map_err(|_| ())?;
            if rejected || !matches!(visit, RegionSetListVisit::Proper { .. }) {
                return Err(());
            }
            true
        }
    };
    Ok(SelectedIntrospectParsedRequest {
        keys,
        pins,
        list_form,
        omit_absent_registered_name,
        debugger: match items {
            IntrospectItems::Debugger(query) => Some(*query),
            _ => None,
        },
    })
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_selected_process_display_plan(
    result: &'static str,
) -> Result<PreparedTermBuildPlan, ()> {
    PreparedTermBuildPlan::build(0, |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let result = builder.atom(erly_symbols::Atom::known(result))?;
        builder.select_result(result)
    })
    .map_err(|_| ())
}

#[cfg(feature = "beam")]
pub(crate) fn selected_process_info_requires_heap_inventory(
    parsed: &dreamvm_interp::SelectedIntrospectParsedRequest,
) -> bool {
    parsed.keys.iter().any(|key| {
        matches!(key,
            dreamvm_interp::SelectedIntrospectParsedKey::Atom(name)
                if matches!(name.as_str(), "garbage_collection_info" | "memory"))
    })
}

#[cfg(feature = "beam")]
pub(crate) fn selected_introspect_requires_canonical_frames(
    parsed: &dreamvm_interp::SelectedIntrospectParsedRequest,
) -> bool {
    parsed.debugger.is_some()
        || parsed.keys.iter().any(|key| {
            matches!(key,
                dreamvm_interp::SelectedIntrospectParsedKey::Atom(name)
                    if matches!(name.as_str(),
                        "current_function" | "current_location" | "current_stacktrace" | "backtrace"))
        })
}

#[cfg(feature = "beam")]
pub(crate) fn selected_process_info_heap_observation(
    scope: &dreamvm_gc::ProcessTermScope<'_>,
    parsed: &dreamvm_interp::SelectedIntrospectParsedRequest,
) -> dreamvm_gc::ProcessHeapObservation {
    if parsed.keys.iter().any(|key| {
        matches!(key,
        dreamvm_interp::SelectedIntrospectParsedKey::Atom(name)
            if name.as_str() == "garbage_collection_info")
    }) {
        scope.gc_info_observation()
    } else {
        scope.observation()
    }
}

#[cfg(feature = "beam")]
pub(crate) fn selected_process_info_fields(
    parsed: &dreamvm_interp::SelectedIntrospectParsedRequest,
) -> dreamvm_process::SelectedProcessInfoFields {
    let mut fields = dreamvm_process::SelectedProcessInfoFields::default();
    for key in &parsed.keys {
        let dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) = key else {
            continue;
        };
        match name.as_str() {
            "links" => fields.links = true,
            "monitors" => fields.monitors = true,
            "monitored_by" => fields.monitored_by = true,
            "suspending" => fields.suspending = true,
            "last_calls" => fields.last_calls = true,
            "binary" => fields.binary = true,
            _ => {}
        }
    }
    fields
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the parsed request, execution snapshot, process snapshot and pin ordinals remain separately validated inputs"
)]
pub(crate) fn complete_selected_introspect_snapshot(
    snapshot: &mut dreamvm_process::SelectedProcessInfoSnapshot,
    heap_scope: &dreamvm_gc::ProcessTermScope<'_>,
    parsed: &dreamvm_interp::SelectedIntrospectParsedRequest,
    table: Option<&dreamvm_port::PortTable>,
    state: &ProcessState,
) -> Result<(), dreamvm_interp::ResidentStatelessBifFailure> {
    if parsed.keys.iter().any(|key| {
        matches!(key,
        dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "priority_messages")
    }) {
        snapshot.priority_messages |= state.has_priority_aliases(&snapshot.pid);
    }
    if parsed.keys.iter().any(|key| {
        matches!(key,
        dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "binary")
    }) {
        snapshot.binary = heap_scope.collect_live_binary_process_info();
    }
    if !parsed.keys.iter().any(|key| {
        matches!(key,
        dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "links")
    }) {
        return Ok(());
    }
    let Some(table) = table else {
        return Ok(());
    };
    let ports = table
        .linked_ports_for_owner(&snapshot.pid)
        .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?;
    snapshot
        .links
        .try_reserve(ports.len())
        .map_err(|_| dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation)?;
    snapshot.links.extend(
        ports
            .into_iter()
            .map(dreamvm_process::SelectedProcessInfoLink::Port),
    );
    Ok(())
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "explicit original source and destination loans preserve the settlement boundary"
)]
pub(crate) fn prepare_selected_introspect_plan(
    parsed: dreamvm_interp::SelectedIntrospectParsedRequest,
    execution: dreamvm_interp::SelectedIntrospectExecutionSnapshot,
    process: dreamvm_process::SelectedProcessInfoSnapshot,
    registered_name: Option<erly_symbols::Atom>,
    local_node: erly_symbols::Atom,
    message_pins: Vec<usize>,
    seq_trace: Option<dreamvm_process::SelectedProcessInfoSeqTraceSnapshot>,
    pin_count: usize,
) -> Result<(PreparedTermBuildPlan, u32), ()> {
    use dreamvm_interp::SelectedIntrospectParsedKey;
    use dreamvm_process::{ProcessPriority, SelectedProcessInfoStatus};
    use dreamvm_term::OwnedBinaryBytes;

    if parsed.debugger.is_some() {
        return match execution.debugger_plan {
            Some(plan) => Ok((plan, 0)),
            None => prepare_selected_process_display_plan("running").map(|plan| (plan, 0)),
        };
    }

    // OTP-29.0.5 erl_bif_info.c::erts_process_info caches each atom item
    // once, while dictionary tuple occurrences each pay their base item cost.
    // process_info_aux adds these collection fees to that base after observing
    // the target. Use the exact prepared collections, including sensitive
    // message/dictionary masking, rather than measuring the rebuilt result.
    let requested = |name: &str| {
        parsed.keys.iter().any(
            |key| matches!(key, SelectedIntrospectParsedKey::Atom(atom) if atom.as_str() == name),
        )
    };
    let mut work_reductions = 0u32;
    for (name, count) in [
        ("messages", message_pins.len()),
        ("links", process.links.len()),
        (
            "monitors",
            process
                .monitors
                .len()
                .saturating_add(process.port_monitors.len()),
        ),
        ("monitored_by", process.monitored_by.len()),
        ("suspending", process.suspending.len()),
        ("dictionary", execution.dictionary.len()),
        ("memory", process.message_queue_len),
        (
            "total_heap_size",
            if process.message_queue_data_off_heap {
                0
            } else {
                process.message_queue_len
            },
        ),
    ] {
        if requested(name) {
            work_reductions =
                work_reductions.saturating_add(u32::try_from(count / 4).unwrap_or(u32::MAX));
        }
    }
    if requested("magic_ref") {
        work_reductions = work_reductions.saturating_add(10);
    }

    let dreamvm_interp::SelectedIntrospectParsedRequest {
        keys,
        pins: _,
        list_form,
        omit_absent_registered_name,
        debugger: _,
    } = parsed;
    // OTP resolves a requested `messages` item before emitting any list
    // entries, independent of caller order. For a sensitive target that
    // shared preparation scrubs the cached queue length as well as the
    // message list. A singleton `message_queue_len` has no such item-set
    // dependency and still reports the physical queue length.
    let sensitive_messages_requested = process.sensitive
        && keys.iter().any(|key| {
            matches!(key, SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "messages")
        });
    let plan = PreparedTermBuildPlan::build(pin_count, move |builder, roots| {
        let mut results = Vec::new();
        results
            .try_reserve_exact(keys.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (key_index, key) in keys.iter().enumerate() {
            let (key_term, value, omit) = match key {
                SelectedIntrospectParsedKey::DictionaryLookup { key_pin, .. } => {
                    let lookup = selected_existing_build_root(builder, roots, *key_pin)?;
                    let tag = builder.atom(erly_symbols::Atom::known("dictionary"))?;
                    let key_term = builder.tuple(&[tag, lookup])?;
                    let value = match execution
                        .lookup_value_pins
                        .get(key_index)
                        .copied()
                        .flatten()
                    {
                        Some(ordinal) => selected_existing_build_root(builder, roots, ordinal)?,
                        None => builder.atom(erly_symbols::Atom::known("undefined"))?,
                    };
                    (key_term, value, false)
                }
                SelectedIntrospectParsedKey::Atom(key) => {
                    let name = key.as_str();
                    let key_term = builder.atom(key.clone())?;
                    let value = match name {
                        "registered_name" => match registered_name.clone() {
                            Some(name) => builder.atom(name)?,
                            None => builder.nil()?,
                        },
                        "messages" => {
                            let mut values = Vec::new();
                            values
                                .try_reserve_exact(message_pins.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for ordinal in &message_pins {
                                values.push(selected_existing_build_root(
                                    builder, roots, *ordinal,
                                )?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "links" => {
                            let mut values = Vec::new();
                            values.try_reserve_exact(process.links.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for link in &process.links {
                                values.push(match link {
                                    dreamvm_process::SelectedProcessInfoLink::Pid(pid) => builder.pid(pid.clone())?,
                                    dreamvm_process::SelectedProcessInfoLink::Port(port) => builder.port(port.clone())?,
                                });
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "monitored_by" => {
                            let mut values = Vec::new();
                            values.try_reserve_exact(process.monitored_by.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for pid in &process.monitored_by {
                                values.push(builder.pid(pid.clone())?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "monitors" => {
                            let mut values = Vec::new();
                            values
                                .try_reserve_exact(
                                    process.monitors.len() + process.port_monitors.len(),
                                )
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for monitor in &process.monitors {
                                let inner = match monitor {
                                    dreamvm_process::OutgoingMonitorTarget::TimeOffset => builder.atom(erly_symbols::Atom::known("clock_service"))?,
                                    dreamvm_process::OutgoingMonitorTarget::Pid(pid) => {
                                        builder.pid(pid.clone())?
                                    }
                                    dreamvm_process::OutgoingMonitorTarget::Name {
                                        name,
                                        node,
                                        ..
                                    } => {
                                        let name = builder.atom(name.atom().clone())?;
                                        let node = builder.atom(node.atom().clone())?;
                                        builder.tuple(&[name, node])?
                                    }
                                };
                                let kind = builder.atom(erly_symbols::Atom::known(if matches!(monitor, dreamvm_process::OutgoingMonitorTarget::TimeOffset) { "time_offset" } else { "process" }))?;
                                values.push(builder.tuple(&[kind, inner])?);
                            }
                            for monitor in &process.port_monitors {
                                let inner = match &monitor.name {
                                    Some(name) => {
                                        let name = builder.atom(name.atom().clone())?;
                                        let node = builder.atom(local_node.clone())?;
                                        builder.tuple(&[name, node])?
                                    }
                                    None => builder.port(monitor.port.clone())?,
                                };
                                let kind = builder.atom(erly_symbols::Atom::known("port"))?;
                                values.push(builder.tuple(&[kind, inner])?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "priority" => builder.atom(erly_symbols::Atom::known(match process.priority {
                            ProcessPriority::Max => "max",
                            ProcessPriority::High => "high",
                            ProcessPriority::Normal => "normal",
                            ProcessPriority::Low => "low",
                        }))?,
                        "trap_exit" => selected_introspect_bool(builder, process.trap_exit)?,
                        "status" => builder.atom(erly_symbols::Atom::known(match process.status {
                            SelectedProcessInfoStatus::Runnable => "runnable",
                            SelectedProcessInfoStatus::Running => "running",
                            SelectedProcessInfoStatus::Waiting => "waiting",
                            SelectedProcessInfoStatus::Suspended => "suspended",
                            SelectedProcessInfoStatus::Exiting => "exiting",
                        }))?,
                        "message_queue_len" => builder.unsigned_integer(
                            if sensitive_messages_requested {
                                0
                            } else {
                                process.message_queue_len as u64
                            },
                        )?,
                        "current_stacktrace" => {
                            let mut values = Vec::new();
                            values.try_reserve_exact(execution.frames.len()).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for (module, function, arity) in &execution.frames {
                                let module = builder.atom(module.clone())?;
                                let function = builder.atom(function.clone())?;
                                let arity = builder.unsigned_integer(u64::from(*arity))?;
                                let location = builder.nil()?;
                                values.push(builder.tuple(&[module, function, arity, location])?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "current_function" | "current_location" => match &execution.current {
                            Some((module, function, arity)) => {
                                let module = builder.atom(module.clone())?;
                                let function = builder.atom(function.clone())?;
                                let arity = builder.unsigned_integer(u64::from(*arity))?;
                                if name == "current_function" {
                                    builder.tuple(&[module, function, arity])?
                                } else {
                                    let location = if let Some((file, line)) = &execution.current_location {
                                        let line_key = builder.atom(erly_symbols::Atom::known("line"))?;
                                        let line_val = builder.small(i64::from(*line))?;
                                        let line_row = builder.tuple(&[line_key, line_val])?;
                                        let nil = builder.nil()?;
                                        let tail = builder.cons(line_row, nil)?;
                                        let mut file_val = builder.nil()?;
                                        for character in file.chars().rev() {
                                            let character = builder.small(i64::from(u32::from(character)))?;
                                            file_val = builder.cons(character, file_val)?;
                                        }
                                        let file_key = builder.atom(erly_symbols::Atom::known("file"))?;
                                        let file_row = builder.tuple(&[file_key, file_val])?;
                                        builder.cons(file_row, tail)?
                                    } else {
                                        builder.nil()?
                                    };
                                    builder.tuple(&[module, function, arity, location])?
                                }
                            }
                            None => builder.atom(erly_symbols::Atom::known("undefined"))?,
                        },
                        "dictionary" => {
                            let mut values = Vec::new();
                            values.try_reserve_exact(execution.dictionary.len()).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for (key, value) in &execution.dictionary {
                                let key = selected_existing_build_root(builder, roots, *key)?;
                                let value = selected_existing_build_root(builder, roots, *value)?;
                                values.push(builder.tuple(&[key, value])?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "heap_size" => builder.unsigned_integer(process.heap_size as u64)?,
                        "total_heap_size" => builder.unsigned_integer(process.total_heap_size as u64)?,
                        "stack_size" => builder.unsigned_integer(execution.stack_size as u64)?,
                        "catchlevel" => builder.unsigned_integer(execution.catch_level as u64)?,
                        "reductions" => builder.unsigned_integer(process.reductions)?,
                        "memory" => builder.unsigned_integer(process.memory_bytes as u64)?,
                        "error_handler" => builder.atom(
                            process.error_handler.as_ref().map_or_else(
                                || erly_symbols::Atom::known("error_handler"),
                                |handler| handler.atom().clone(),
                            ),
                        )?,
                        "initial_call" => match &process.initial_call {
                            Some((module, function, arity)) => {
                                let module = builder.atom(module.atom().clone())?;
                                let function = builder.atom(function.atom().clone())?;
                                let arity = builder.unsigned_integer(u64::from(*arity))?;
                                builder.tuple(&[module, function, arity])?
                            }
                            None => builder.atom(erly_symbols::Atom::known("undefined"))?,
                        },
                        "backtrace" => builder.binary(OwnedBinaryBytes::from_vec(execution.backtrace.clone()))?,
                        "last_calls" => {
                            if !process.save_calls_enabled {
                                builder.atom(erly_symbols::Atom::known("false"))?
                            } else {
                                let mut values = Vec::new();
                                values.try_reserve_exact(process.last_calls.len()).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                                for event in &process.last_calls {
                                    use dreamvm_process::SavedCallEvent;
                                    let value = match event {
                                        SavedCallEvent::Mfa(module, function, arity) => {
                                            let module = builder.atom(module.clone())?;
                                            let function = builder.atom(function.clone())?;
                                            let arity = builder.unsigned_integer(u64::from(*arity))?;
                                            builder.tuple(&[module, function, arity])?
                                        }
                                        SavedCallEvent::Send => builder.atom(erly_symbols::Atom::known("send"))?,
                                        SavedCallEvent::Receive => builder.atom(erly_symbols::Atom::known("receive"))?,
                                        SavedCallEvent::Timeout => builder.atom(erly_symbols::Atom::known("timeout"))?,
                                    };
                                    values.push(value);
                                }
                                selected_introspect_list(builder, &values)?
                            }
                        }
                        "group_leader" => builder.pid(
                            process.group_leader.clone().unwrap_or_else(|| process.pid.clone()),
                        )?,
                        "suspending" => {
                            let mut values = Vec::new();
                            values.try_reserve_exact(process.suspending.len()).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for (pid, active, pending) in &process.suspending {
                                let pid = builder.pid(pid.clone())?;
                                let active = builder.unsigned_integer(u64::from(*active))?;
                                let pending = builder.unsigned_integer(u64::from(*pending))?;
                                values.push(builder.tuple(&[pid, active, pending])?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "binary" => {
                            let mut values = Vec::new();
                            values
                                .try_reserve_exact(process.binary.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for &(id, size, refc) in &process.binary {
                                let id = builder.unsigned_integer(id as u64)?;
                                let size = builder.unsigned_integer(size as u64)?;
                                let refc = builder.unsigned_integer(refc as u64)?;
                                values.push(builder.tuple(&[id, size, refc])?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "magic_ref" => builder.nil()?,
                        "sequential_trace_token" => match &seq_trace {
                            Some(token) => {
                                let flags = builder.signed_integer(token.flags)?;
                                let label = selected_existing_build_root(
                                    builder,
                                    roots,
                                    token.label_pin,
                                )?;
                                let serial = builder.signed_integer(token.serial)?;
                                let sender = match &token.sender {
                                    dreamvm_resources::SeqTraceSender::Pid(pid) => builder.pid(pid.clone())?,
                                    dreamvm_resources::SeqTraceSender::Node(node) => builder.atom(node.clone())?,
                                };
                                let last_count = builder.signed_integer(token.last_count)?;
                                builder.tuple(&[flags, label, serial, sender, last_count])?
                            }
                            None => builder.nil()?,
                        },
                        "trace" => builder.unsigned_integer(u64::from(process.trace_flags))?,
                        "min_heap_size" => builder.unsigned_integer(process.min_heap_size as u64)?,
                        "min_bin_vheap_size" => builder.unsigned_integer(process.min_bin_vheap_size as u64)?,
                        "message_queue_data" => builder.atom(erly_symbols::Atom::known(
                            if process.message_queue_data_off_heap { "off_heap" } else { "on_heap" },
                        ))?,
                        "fullsweep_after" => builder.unsigned_integer(u64::from(process.fullsweep_after))?,
                        "parent" => match &process.parent {
                            Some(parent) => builder.pid(parent.clone())?,
                            None => builder.atom(erly_symbols::Atom::known("undefined"))?,
                        },
                        "async_dist" => selected_introspect_bool(builder, process.async_dist)?,
                        "label" => match execution.label_pin {
                            Some(ordinal) => {
                                selected_existing_build_root(builder, roots, ordinal)?
                            }
                            None => builder.atom(erly_symbols::Atom::known("undefined"))?,
                        },
                        "priority_messages" => selected_introspect_bool(builder, process.priority_messages)?,
                        "max_heap_size" => {
                            let error_logger = selected_introspect_bool(builder, process.max_heap_size_error_logger)?;
                            let include_shared_binaries = selected_introspect_bool(
                                builder,
                                process.max_heap_size_include_shared_binaries,
                            )?;
                            let kill = selected_introspect_bool(builder, process.max_heap_size_kill)?;
                            let size = builder.unsigned_integer(process.max_heap_size.unwrap_or(0) as u64)?;
                            builder.ordered_atom_map(&[
                                (erly_symbols::Atom::known("error_logger"), error_logger),
                                (
                                    erly_symbols::Atom::known("include_shared_binaries"),
                                    include_shared_binaries,
                                ),
                                (erly_symbols::Atom::known("kill"), kill),
                                (erly_symbols::Atom::known("size"), size),
                            ])?
                        }
                        "garbage_collection" => {
                            let error_logger = selected_introspect_bool(builder, process.max_heap_size_error_logger)?;
                            let include_shared_binaries = selected_introspect_bool(
                                builder,
                                process.max_heap_size_include_shared_binaries,
                            )?;
                            let kill = selected_introspect_bool(builder, process.max_heap_size_kill)?;
                            let size = builder.unsigned_integer(process.max_heap_size.unwrap_or(0) as u64)?;
                            let max = builder.ordered_atom_map(&[
                                (erly_symbols::Atom::known("error_logger"), error_logger),
                                (
                                    erly_symbols::Atom::known("include_shared_binaries"),
                                    include_shared_binaries,
                                ),
                                (erly_symbols::Atom::known("kill"), kill),
                                (erly_symbols::Atom::known("size"), size),
                            ])?;
                            let min_bin_vheap_size = builder.unsigned_integer(process.min_bin_vheap_size as u64)?;
                            let min_heap_size = builder.unsigned_integer(process.min_heap_size as u64)?;
                            let fullsweep_after = builder.unsigned_integer(u64::from(process.fullsweep_after))?;
                            let minor_gcs = builder.unsigned_integer(u64::from(process.minor_gcs))?;
                            let mut values = Vec::new();
                            for (name, value) in [
                                ("max_heap_size", max),
                                ("min_bin_vheap_size", min_bin_vheap_size),
                                ("min_heap_size", min_heap_size),
                                ("fullsweep_after", fullsweep_after),
                                ("minor_gcs", minor_gcs),
                            ] {
                                let key = builder.atom(erly_symbols::Atom::known(name))?;
                                values.push(builder.tuple(&[key, value])?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        "garbage_collection_info" => {
                            let gc = process.gc_info;
                            let mut values = Vec::new();
                            for (name, value) in [
                                ("old_heap_block_size", gc.old_heap_block_size),
                                ("heap_block_size", gc.heap_block_size),
                                ("mbuf_size", gc.mbuf_size),
                                ("recent_size", gc.recent_size),
                                ("stack_size", execution.stack_size),
                                ("old_heap_size", gc.old_heap_size),
                                ("heap_size", gc.heap_size),
                                ("bin_vheap_size", gc.bin_vheap_size),
                                ("bin_vheap_block_size", gc.bin_vheap_block_size),
                                ("bin_old_vheap_size", gc.bin_old_vheap_size),
                                ("bin_old_vheap_block_size", gc.bin_old_vheap_block_size),
                            ] {
                                let key = builder.atom(erly_symbols::Atom::known(name))?;
                                let value = builder.unsigned_integer(value as u64)?;
                                values.push(builder.tuple(&[key, value])?);
                            }
                            selected_introspect_list(builder, &values)?
                        }
                        _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
                    };
                    let omit = name == "registered_name"
                        && registered_name.is_none()
                        && omit_absent_registered_name;
                    (key_term, value, omit)
                }
            };
            if omit {
                continue;
            }
            let result = if list_form {
                selected_introspect_pair(builder, key_term, value)?
            } else if matches!(key, SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "registered_name")
                && registered_name.is_none()
            {
                value
            } else {
                selected_introspect_pair(builder, key_term, value)?
            };
            results.push(result);
        }
        let result = if list_form {
            selected_introspect_list(builder, &results)?
        } else {
            results
                .first()
                .copied()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
        };
        builder.select_result(result)
    })
    .map_err(|_| ())?;
    Ok((plan, work_reductions))
}

/// Build the same selected reply outside the observed process's heap.
#[cfg(feature = "beam")]
pub(crate) fn build_selected_introspect_result(
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
    atoms: &AtomTable,
    plan: PreparedTermBuildPlan,
    pins: Vec<dreamvm_term::RegionSetPinnedTerm>,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) -> Result<(dreamvm_term::DetachedTerm, bool), SelectedIntrospectTargetBuildFailure> {
    use dreamvm_gc::{
        ProcessDetachedReplyBuildFailure as Failure, ProcessDetachedTermDetachFailure,
        ProcessOwnedTermCohortDetachFailure,
    };
    use dreamvm_term::{RegionSetDetachedTermDetachRejection, RegionSetFragmentDetachRejection};
    scope
        .build_detached_reply_with_pins(
            lease,
            plan,
            pins,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            retirement,
        )
        .map_err(|failure| {
            // Original target roots retain every imported user owner here.
            // The private plan creates only closed introspection metadata.
            // A contained lower retirement is reported through the existing
            // mechanism; it does not authorize repeating a published reply.
            let incident = match &failure {
                Failure::Build(failure) => failure.retirement_incident,
                Failure::Detach {
                    retirement_incident,
                    ..
                } => *retirement_incident,
                _ => false,
            };
            report_running_resident_stateless_build_retirement(incident, "introspect-reply");
            match failure {
                Failure::TermDomain(_)
                | Failure::Pins(_)
                | Failure::Owner(_)
                | Failure::Preparation(_)
                | Failure::Build(_)
                | Failure::Sources(ProcessOwnedTermCohortDetachFailure::Scratch)
                | Failure::Sources(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::AllocationFailure,
                ))
                | Failure::Detach {
                    failure:
                        ProcessDetachedTermDetachFailure::Detach(
                            RegionSetDetachedTermDetachRejection::Fragment(
                                RegionSetFragmentDetachRejection::AllocationFailure,
                            ),
                        ),
                    ..
                } => {
                    // No reply build has touched the target. Private destination
                    // allocation refusal can retry from the same request source.
                    SelectedIntrospectTargetBuildFailure::Retry
                }
                Failure::Sources(_) | Failure::Detach { .. } => {
                    SelectedIntrospectTargetBuildFailure::Fatal
                }
            }
        })
}
