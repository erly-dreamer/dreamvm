use erly_crashdump::{TermValue, WarningTag, from_bytes, parse_heap_entry, parse_inline_term};

fn dump(version: &str, sections: &str) -> String {
    format!(
        "=erl_crash_dump:{version}\nJan 1\nSlogan: test\nSystem version: Erlang/OTP 29\n\
         Atoms: 0\nCalling Thread: scheduler:1\n{sections}=end\n"
    )
}

#[test]
fn checked_term_extents() {
    assert!(parse_inline_term("A1:é").is_none());
    assert!(parse_inline_term("D0:E1:aaaé").is_none());
    assert!(parse_heap_entry("1:F1:é").is_none());
    assert!(parse_heap_entry("1:E1:aaaé").is_none());
    assert!(parse_heap_entry("1:Yh1:aaaé").is_none());
}

#[test]
fn binary_width_and_decoded_size() {
    let size = usize::MAX;
    assert!(parse_inline_term(&format!("D0:E{size:x}:")).is_none());
    assert!(parse_heap_entry(&format!("1:E{size:x}:")).is_none());
    assert!(parse_heap_entry(&format!("1:Yh{size:x}:")).is_none());
    assert!(parse_inline_term("D0:E2:YQ==").is_none());
    assert!(parse_heap_entry("1:E2:YQ==").is_none());
    assert!(parse_heap_entry("1:Yh2:YQ==").is_none());
    let input = dump("0.5", "=binary:AB\n2:YQ==\n");
    let (data, warnings) = from_bytes(input.as_bytes())
        .unwrap()
        .parse_binary("AB")
        .unwrap();
    assert!(data.is_none());
    assert_eq!(warnings[0].tag, WarningTag::Binary);
}

#[test]
fn addressed_rows_require_completion() {
    // Observer accepts omitted tuple separators and trailing whitespace.
    assert!(parse_heap_entry("1:t2:NI2 ").is_some());
    for row in [
        "1:t1:N,N",
        "1:Mf1:H20:N,N",
        "1:Mh1:1:N,N",
        "1:Mn1:N,N",
        "1:Mf100000001:H20:N",
        "1:Mh1:100000001:N",
        "1:Mn100000001:N",
        "1:lN|Nextra",
        "1:F3:abc",
        "1:F3:NaN",
        "1:F3:0e0",
        "1:F1:1",
        "1:F3:1.0tail",
        "1:P<0.1.0>tail",
    ] {
        assert!(parse_heap_entry(row).is_none(), "{row}");
    }
    assert!(parse_heap_entry("1:F6:-1.2e3").is_some());
}

#[test]
fn historical_hex_is_used_for_lazy_terms() {
    use erly_crashdump::HeapEntry;
    let input = dump(
        "0.4",
        "=binary:AB\n2:6162\n=literals\n1:Yh2:6162\n2:E2:8361\n\
                            =proc_messages:<0.1.0>\nD0:E2:8361:N\n",
    );
    let parsed = from_bytes(input.as_bytes()).unwrap();
    assert_eq!(parsed.parse_binary("AB").unwrap().0.unwrap().data, b"ab");
    let (literals, warnings) = parsed.parse_literals().unwrap();
    assert!(warnings.is_empty());
    assert_eq!(
        literals.entries,
        [
            (1, HeapEntry::HeapBinary(b"ab".to_vec())),
            (2, HeapEntry::ExternalFormat(vec![0x83, 0x61]))
        ]
    );
    let (messages, warnings) = parsed.parse_proc_messages("<0.1.0>").unwrap();
    assert!(warnings.is_empty());
    assert_eq!(
        messages.messages,
        [TermValue::ExternalFormat(vec![0x83, 0x61])]
    );
}

#[test]
fn bulk_warnings_are_published_once_and_point_reads_use_source() {
    let input = dump(
        "0.5",
        "=persistent_terms\ninvalid\n=literals\n1:t0:\n=binary:AB\nbad\n",
    );
    let mut parsed = from_bytes(input.as_bytes()).unwrap();
    parsed.load_all_terms();
    let first = parsed.parse_warnings().len();
    assert_eq!(first, 2);
    parsed.load_all_terms();
    assert_eq!(parsed.parse_warnings().len(), first);
    parsed.literals.as_mut().unwrap().entries.clear();
    assert_eq!(parsed.parse_literals().unwrap().0.entries.len(), 1);
}

#[test]
fn binary_iterator_reports_unusable_ids() {
    let input = dump("0.5", "=binary\n1:YQ==\n=binary:xyz\n1:YQ==\n");
    let parsed = from_bytes(input.as_bytes()).unwrap();
    let mut callbacks = 0;
    parsed.iter_binaries(|value, warnings| {
        callbacks += 1;
        assert!(value.is_none());
        assert_eq!(warnings[0].tag, WarningTag::Binary);
    });
    assert_eq!(callbacks, 2);
}

#[test]
fn mailbox_warns_when_annotations_are_lost_or_invalid() {
    let input = dump(
        "0.5",
        "=proc_messages:<0.1.0>\nI1:N\nI2:I3\nI4:Ngarbage\n\
                              I5\nD1:A3:fooE1:gw==:N\nD0:E1:gw==Yg==:N\n",
    );
    let parsed = from_bytes(input.as_bytes()).unwrap();
    let (messages, warnings) = parsed.parse_proc_messages("<0.1.0>").unwrap();
    assert_eq!(messages.messages.len(), 6);
    assert_eq!(
        warnings.iter().map(|w| w.line).collect::<Vec<_>>(),
        [2, 3, 4, 5]
    );
}

#[test]
fn otp_summary_grammar() {
    let input = dump(
        "0.5",
        "=node:'local@host'\n=visible_node:9\nName: 'peer@host'\n\
         =proc:<0.1.0>\nName: 'worker one'\nSpawned as: 'm:1':'f/2'/3\n\
         Last calls: 'm:1':'f /2'/3\n\n\
         Link list: [<9.8.7>, {to,{'a, ]','peer@host'},#Ref<0.0.0.8>}, <0.4.0>, <10.7.0>]\n\
         =port:#Port<0.1>\nLinks: <0.1.0><0.2.0>\nSuspended: <0.3.0><0.4.0>\n\
         Monitors: (<0.8.0>,#Ref<0.0.0.9>)(<0.9.0>,#Ref<0.0.0.10>)\n\
         Registered as: 'port one'\nPort is UNIX fd not opened by emulator: 0/1\n\
         =ets:<0.1.0>\nName: 'table one'\nFixed: 0\n=mod:'m:1'\nCurrent size: 1\n\
         =fun\nModule: 'm:1'\n",
    );
    let parsed = from_bytes(input.as_bytes()).unwrap();
    let process = &parsed.processes.processes[0];
    assert_eq!(
        process.registered_name.as_ref().unwrap().as_str(),
        "worker one"
    );
    let mfa = process.spawned_as.as_ref().unwrap();
    assert_eq!(mfa.module.as_str(), "m:1");
    assert_eq!(mfa.function.as_str(), "f/2");
    assert_eq!(process.last_calls.len(), 1);
    let erly_crashdump::SavedCall::Mfa(call) = &process.last_calls[0] else {
        panic!("quoted MFA parsed as {:?}", process.last_calls[0]);
    };
    assert_eq!(call.module.as_str(), "m:1");
    assert_eq!(call.function.as_str(), "f /2");
    assert!(matches!(call.args, erly_crashdump::MfaArgsKind::Arity(3)));
    assert_eq!(process.links.len(), 2);
    assert_eq!(process.links[0].node().as_str(), "peer@host");
    assert_eq!(process.monitors.len(), 1);
    let monitor = parsed.link_monitors("<0.1.0>").unwrap().pop().unwrap();
    assert!(
        matches!(monitor.target, erly_crashdump::LinkMonitorTarget::Name { name, .. }
        if name.as_str() == "a, ]")
    );
    let port = &parsed.ports.ports[0];
    assert_eq!(port.links.len(), 2);
    assert_eq!(port.suspended.len(), 2);
    assert_eq!(port.monitors.len(), 2);
    assert_eq!(port.registered_name.as_ref().unwrap().as_str(), "port one");
    assert_eq!(port.driver, "0/1");
    let table = &parsed.ets_tables.tables[0];
    assert_eq!(
        table.registered_name.as_ref().unwrap().as_str(),
        "table one"
    );
    assert_eq!(table.fixed, Some(true));
    assert_eq!(parsed.loaded_modules.modules[0].module.as_str(), "m:1");
    assert_eq!(parsed.funs[0].module.as_ref().unwrap().as_str(), "m:1");
}

#[cfg(feature = "encode")]
#[test]
fn export_omits_empty_process_link_list() {
    let input = dump("0.5", "=proc:<0.1.0>\nState: Waiting\n");
    let parsed = from_bytes(input.as_bytes()).unwrap();
    let output = erly_crashdump::encode::encode(&parsed);
    assert!(output.contains("=proc:<0.1.0>\n"));
    assert!(!output.lines().any(|line| line.starts_with("Link list:")));
}

#[cfg(feature = "encode")]
#[test]
fn export_preserves_otp_record_shapes() {
    let input = dump(
        "0.5",
        "=node:'local@host'\n=visible_node:9\nName: 'peer@host'\n\
         =hidden_node:hidden@host\n\
         =not_connected:12\nName: 'old@host'\n\
         =proc:<0.1.0>\nName: 'worker one'\nSpawned as: 'm:1':'f/2'/3\n\
         Last calls: send\ntimeout\n\n\
         Link list: [<9.1.0>, {to,<9.8.7>,#Ref<0.0.0.7>}, {to,{'a, svc','peer@host'},#Ref<0.0.0.8>}]\n\
         =port:#Port<0.1>\nMonitors: (<9.8.7>,#Ref<0.0.0.10>)\n\
         =mod:'m:1'\nCurrent size: 1\n",
    );
    let mut parsed = from_bytes(input.as_bytes()).unwrap();
    parsed.processes.processes[0].registered_name = Some("renamed worker".parse().unwrap());
    parsed.processes.processes[0].links[0] = parsed.ports.ports[0].monitors[0].clone();
    let output = erly_crashdump::encode::encode(&parsed);
    for expected in [
        "=visible_node:1\nName: 'peer@host'\n",
        "=hidden_node:2\nName: 'hidden@host'\n",
        "=not_connected:3\nName: 'old@host'\n",
        "Name: 'renamed worker'\n",
        "Last calls: send\n timeout\n\n",
        "Link list: [<1.8.7>, {to,<1.8.7>,#Ref<0.0.0.0>}, {to,{'a, svc','local@host'},#Ref<0.0.0.0>}]\n",
        "Monitors: (<1.8.7>,#Ref<0.0.0.0>)\n",
        "Spawned as: 'm:1':'f/2'/3\n",
        "=mod:'m:1'\n",
    ] {
        assert!(output.contains(expected), "{expected:?}");
    }
    let reread = from_bytes(output.as_bytes()).unwrap();
    assert_eq!(reread.distribution.hidden_nodes.len(), 1);

    parsed.distribution.local_node = None;
    assert!(
        erly_crashdump::encode::encode(&parsed)
            .contains("{to,{'a, svc','nonode@nohost'},#Ref<0.0.0.0>}")
    );
}

#[test]
fn scheduler_retains_internal_state_and_limited_stack_trace() {
    let input = dump(
        "0.5",
        "=scheduler:1\nScheduler Sleep Info Flags: \nScheduler Sleep Info Aux Work: \n\
         Current Port: \nRun Queue Flags: EXEC\nCurrent Process: <0.10.0>\n\
         Current Process State: Running\n\
         Current Process Internal State: ACTIVE | RUNNING\n\
         Current Process Program counter: 0x1 (m:f/1 + 4)\n\
         Current Process Limited Stack Trace:\n\
         0x2:SReturn addr 0x3 (m:f/1 + 4)\n\
         0x4: skipping 7 frames\n\
         =scheduler:2\nCurrent Process: \n",
    );
    let parsed = from_bytes(input.as_bytes()).unwrap();
    let busy = &parsed.schedulers[0];
    assert_eq!(
        busy.current_process_internal_state.as_deref(),
        Some("ACTIVE | RUNNING")
    );
    assert_eq!(
        busy.current_process_stack_trace,
        ["0x2:SReturn addr 0x3 (m:f/1 + 4)", "0x4: skipping 7 frames"]
    );
    // The trace does not leak into the next scheduler.
    let idle = &parsed.schedulers[1];
    assert_eq!(idle.current_process_internal_state, None);
    assert!(idle.current_process_stack_trace.is_empty());
}

#[test]
fn dirty_schedulers_retain_internal_state_and_limited_stack_trace() {
    // OTP emits the same current-process block for dirty CPU and dirty I/O
    // schedulers as for regular ones.
    let input = dump(
        "0.5",
        "=dirty_cpu_scheduler:1\nScheduler Sleep Info Flags: \n\
         Scheduler Sleep Info Aux Work: \nCurrent Process: <0.10.0>\n\
         Current Process State: Running\n\
         Current Process Internal State: ACTIVE | DIRTY_CPU_PROC\n\
         Current Process Program counter: 0x1 (m:f/1 + 4)\n\
         Current Process Limited Stack Trace:\n\
         0x2:SReturn addr 0x3 (m:f/1 + 4)\n\
         =dirty_io_scheduler:1\nCurrent Process: <0.11.0>\n\
         Current Process Internal State: ACTIVE | DIRTY_IO_PROC\n\
         Current Process Limited Stack Trace:\n\
         0x4: skipping 7 frames\n\
         =dirty_io_scheduler:2\nCurrent Process: \n",
    );
    let parsed = from_bytes(input.as_bytes()).unwrap();
    let [cpu, io, idle] = parsed.dirty_schedulers.as_slice() else {
        panic!("{:?}", parsed.dirty_schedulers);
    };
    assert_eq!(
        cpu.scheduler_type,
        erly_crashdump::DirtySchedulerType::DirtyCpu
    );
    assert_eq!(
        cpu.current_process_internal_state.as_deref(),
        Some("ACTIVE | DIRTY_CPU_PROC")
    );
    assert_eq!(
        cpu.current_process_stack_trace,
        ["0x2:SReturn addr 0x3 (m:f/1 + 4)"]
    );
    assert_eq!(
        io.scheduler_type,
        erly_crashdump::DirtySchedulerType::DirtyIo
    );
    assert_eq!(
        io.current_process_internal_state.as_deref(),
        Some("ACTIVE | DIRTY_IO_PROC")
    );
    assert_eq!(io.current_process_stack_trace, ["0x4: skipping 7 frames"]);
    // Neither the block nor the trace leaks into the next scheduler.
    assert_eq!(idle.current_process, None);
    assert_eq!(idle.current_process_internal_state, None);
    assert!(idle.current_process_stack_trace.is_empty());
}

#[test]
fn missing_proc_and_port_ids_warn() {
    let input = dump(
        "0.5",
        "=proc\nState: Running\n=proc:\nState: Running\n=port\nState: Running\n",
    );
    let parsed = from_bytes(input.as_bytes()).unwrap();
    let tags: Vec<_> = parsed.parse_warnings().iter().map(|w| w.tag).collect();
    assert_eq!(
        tags,
        [WarningTag::Process, WarningTag::Process, WarningTag::Port],
        "{:?}",
        parsed.parse_warnings()
    );
    assert!(parsed.processes.processes.is_empty());
}
