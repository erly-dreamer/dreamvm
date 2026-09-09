//! Source guards for the selected port registration and trap boundary.

use std::fs;
use std::path::{Path, PathBuf};

const MANIFEST: &str = include_str!("../Cargo.toml");
const IP_TRACER_SOURCE: &str = include_str!("../src/ip_tracer.rs");
const LIB_SOURCE: &str = include_str!("../src/lib.rs");
const PORT_SOURCE: &str = include_str!("../src/port.rs");
const RAM_FILE_SOURCE: &str = include_str!("../src/ram_file.rs");
const OPS_SOURCE: &str = include_str!("../src/ops.rs");
const SELECTED_SOURCE: &str = include_str!("../src/selected.rs");
const TABLE_SOURCE: &str = include_str!("../src/table.rs");
const NATIVE_TRAP_SOURCE: &str = include_str!("../../dreamvm-resources/src/native_trap.rs");
const TRACE_SOURCE: &str = include_str!("../../dreamvm-bif-erlang/src/trace.rs");
const INTERP_SOURCE: &str = include_str!("../../dreamvm-interp/src/lib.rs");
const PROCESS_KERNEL_SOURCE: &str = include_str!("../../dreamvm-sched/src/process_kernel.rs");
const SCHED_DRAIN_SOURCE: &str = include_str!("../../dreamvm-sched/src/run_loop/drain.rs");

fn declaration_body<'a>(source: &'a str, declaration: &str) -> &'a str {
    let start = source.find(declaration).expect("declaration exists");
    let open = start + source[start..].find('{').expect("declaration opens");
    let mut depth = 0_usize;
    for (offset, byte) in source[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration closes")
}

fn production_rust_sources(root: &Path) -> Vec<(PathBuf, String)> {
    fn visit(path: &Path, sources: &mut Vec<(PathBuf, String)>) {
        for entry in fs::read_dir(path).expect("production source directory is readable") {
            let path = entry.expect("production source entry is readable").path();
            if path.is_dir() {
                visit(&path, sources);
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
                sources.push((
                    path.clone(),
                    fs::read_to_string(&path).expect("production Rust source is readable"),
                ));
            }
        }
    }

    let mut sources = Vec::new();
    for entry in fs::read_dir(root).expect("workspace crate directory is readable") {
        let source_root = entry
            .expect("workspace crate entry is readable")
            .path()
            .join("src");
        if source_root.is_dir() {
            visit(&source_root, &mut sources);
        }
    }
    sources
}

fn selected_production_projection(source: &str) -> String {
    fn brace_delta(line: &str) -> (isize, bool) {
        let mut depth = 0_isize;
        let mut opened = false;
        let mut quoted = false;
        let mut escaped = false;
        for byte in line.bytes() {
            if quoted {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    quoted = false;
                }
                continue;
            }
            if byte == b'"' {
                quoted = true;
            } else if byte == b'/' {
                // Comments in these formatted production sources are line
                // comments. The second slash contributes no braces, so a
                // later comment brace cannot affect the attached cfg range.
                continue;
            } else if byte == b'{' {
                opened = true;
                depth += 1;
            } else if byte == b'}' {
                depth -= 1;
            }
        }
        (depth, opened)
    }

    let lines: Vec<_> = source.lines().collect();
    let mut hidden = vec![false; lines.len()];

    for (cfg_line, line) in lines.iter().enumerate() {
        if !line.contains("#[cfg(")
            || !line.contains("not(feature = \"term-heap-kernel-migration\")")
        {
            continue;
        }
        hidden[cfg_line] = true;
        let Some(start) = (cfg_line + 1..lines.len()).find(|&index| {
            let line = lines[index].trim();
            !line.is_empty() && !line.starts_with("#[")
        }) else {
            continue;
        };

        let mut depth = 0_isize;
        let mut opened = false;
        for index in start..lines.len() {
            hidden[index] = true;
            let code = lines[index]
                .split_once("//")
                .map_or(lines[index], |part| part.0);
            let (line_depth, line_opened) = brace_delta(code);
            opened |= line_opened;
            depth += line_depth;
            if (opened && depth == 0)
                || (!opened && (code.trim_end().ends_with(';') || code.trim_end().ends_with(',')))
            {
                break;
            }
        }
    }

    lines
        .into_iter()
        .enumerate()
        .filter(|(index, line)| {
            !hidden[*index]
                && !line.trim_start().starts_with("//")
                && !line.trim_start().starts_with("/*")
                && !line.trim_start().starts_with('*')
        })
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn selected_composition_forwards_every_feature_split_direct_dependency() {
    for dependency in [
        "dreamvm-bif-inet",
        "dreamvm-error",
        "dreamvm-etf",
        "dreamvm-process",
        "dreamvm-resources",
        "dreamvm-term",
    ] {
        assert!(
            MANIFEST.contains(&format!("{dependency}/term-heap-kernel-migration")),
            "selected port composition omits {dependency}"
        );
    }
}

#[test]
fn selected_composition_does_not_export_the_legacy_dispatch_table() {
    let gate = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let module = LIB_SOURCE
        .find("mod dispatch;")
        .expect("port dispatch module declaration");
    let export = LIB_SOURCE
        .find("pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};")
        .expect("default port dispatch export");

    assert!(LIB_SOURCE[..module].ends_with(&format!("{gate}\n")));
    assert!(LIB_SOURCE[..export].ends_with(&format!("{gate}\n")));
}

#[test]
fn selected_composition_hides_every_legacy_term_facing_port_entrypoint() {
    let test_or_default = "#[cfg(any(test, not(feature = \"term-heap-kernel-migration\")))]";
    for declaration in [
        "pub fn port_data_message",
        "pub fn port_data_payload",
        "pub fn port_line_data_payload",
        "pub fn port_eof_message",
        "pub fn port_closed_message",
        "pub fn port_exit_message",
        "pub fn port_exit_status_message",
        "pub fn open_port(",
        "pub fn port_control(",
        "pub fn port_unlink(",
        "pub fn port_info_1(",
        "pub fn port_info_2(",
        "pub type PortConnectInfo",
        "pub fn port_connect(",
        "pub fn port_connected_message",
        "fn atom(",
        "fn atom_term(",
        "fn badarg(",
        "fn system_limit(",
        "fn is_ram_file_drv(",
        "fn fd_port_fds(",
        "fn opts_contains_binary(",
        "pub(crate) enum PortNameTag",
        "fn parse_port_name(",
        "fn parse_port_opts(",
        "struct OptAcc",
        "fn parse_one_opt(",
        "fn parse_env_list(",
        "fn parse_packet_mode(",
        "fn parse_busy_limits(",
        "fn term_to_uint(",
        "fn extract_pid(",
        "fn extract_port(",
        "fn local_port_term(",
        "fn local_pid_term(",
        "fn term_to_string(",
        "enum IodataPosition",
        "fn flatten_iodata(",
        "fn list_to_strings(",
        "fn info_pair(",
        "fn string_to_charlist(",
    ] {
        let start = OPS_SOURCE.find(declaration).expect("legacy declaration");
        assert!(
            OPS_SOURCE[..start].ends_with(&format!("{test_or_default}\n")),
            "selected production still exposes {declaration}"
        );
    }

    let export = LIB_SOURCE
        .find("pub use ops::{BangOpResult, dispatch_bang_op, port_connected_message};")
        .expect("default connected-message export");
    assert!(
        LIB_SOURCE[..export].ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n")
    );
}

#[test]
fn selected_ip_tracer_has_no_constructible_or_raw_delivery_source() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root exists");
    let production = production_rust_sources(&workspace.join("crates"));
    for dormant in [
        "SelectedEncodedTraceAdmission",
        "route_encoded_trace_to_ip_tracer",
        "open_selected_ip_tracer",
        "ResidentPortOpen::IpTracer",
        "PreparedPortOpenSlot::Tracer",
        "SelectedPortSlotKind::Tracer",
    ] {
        let sites: Vec<_> = production
            .iter()
            .filter(|(_, source)| source.contains(dormant))
            .map(|(path, _)| {
                path.strip_prefix(&workspace)
                    .unwrap_or(path)
                    .display()
                    .to_string()
            })
            .collect();
        assert!(
            sites.is_empty(),
            "production retains dormant IP-tracer source {dormant}: {sites:?}"
        );
    }

    for test_or_default in [
        (IP_TRACER_SOURCE, "pub fn new(sock: TcpStream"),
        (IP_TRACER_SOURCE, "pub fn listen(listener: TcpListener"),
    ] {
        let start = test_or_default
            .0
            .find(test_or_default.1)
            .unwrap_or_else(|| panic!("missing IP-tracer fixture surface {}", test_or_default.1));
        let cfg = test_or_default.0[..start]
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .expect("IP-tracer fixture surface has an attribute")
            .trim();
        assert!(
            cfg == "#[cfg(any(test, not(feature = \"term-heap-kernel-migration\")))]",
            "selected production compiles {}",
            test_or_default.1
        );
    }

    for default_only in [
        (OPS_SOURCE, "struct IpTracerSpec"),
        (OPS_SOURCE, "fn ip_tracer_spec("),
        (OPS_SOURCE, "fn parse_trace_ip_drv_cmd("),
        (OPS_SOURCE, "fn open_ip_tracer_port("),
        (IP_TRACER_SOURCE, "pub fn flush(&mut self)"),
        (TABLE_SOURCE, "pub fn register_ip_tracer("),
        (TABLE_SOURCE, "pub fn route_trace_to_ip_tracer("),
        (TABLE_SOURCE, "pub fn flush_ip_tracers(&mut self)"),
        (TABLE_SOURCE, "fn close_port_with_retained_reason("),
        (TABLE_SOURCE, "fn close_ports_for_owner_retained_reason("),
        (TRACE_SOURCE, "fn record_port_tracer("),
        (TRACE_SOURCE, "pub fn port_tracer_for("),
        (TRACE_SOURCE, "fn route_trace_event_with_prepared_nif("),
        (TRACE_SOURCE, "pub fn drain_pending_ip_traces("),
        (TRACE_SOURCE, "pub fn has_pending_ip_traces("),
    ] {
        let start = default_only
            .0
            .find(default_only.1)
            .unwrap_or_else(|| panic!("missing default IP-tracer surface {}", default_only.1));
        let cfg = default_only.0[..start]
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .expect("default IP-tracer surface has an attribute")
            .trim();
        assert!(
            cfg == "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
            "selected production compiles {}",
            default_only.1
        );
    }

    let pending = TRACE_SOURCE
        .find("static PENDING_IP_TRACE")
        .expect("default pending IP trace queue");
    let thread_local = TRACE_SOURCE[..pending]
        .rfind("thread_local!")
        .expect("pending queue thread local");
    assert!(
        TRACE_SOURCE[..thread_local]
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n")
    );

    let raw_drain = SCHED_DRAIN_SOURCE
        .find("if self.io.port_table.has_ip_tracers()")
        .expect("default raw IP-tracer drain");
    let drain_cfg = SCHED_DRAIN_SOURCE[..raw_drain]
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .expect("raw drain has an attribute")
        .trim();
    assert_eq!(
        drain_cfg,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]"
    );
    let block = declaration_body(SCHED_DRAIN_SOURCE, "if self.io.port_table.has_ip_tracers()");
    assert!(block.contains("drain_pending_ip_traces"));
    assert!(block.contains("route_trace_to_ip_tracer"));
    assert!(block.contains("flush_ip_tracers"));

    let legacy_open = declaration_body(OPS_SOURCE, "pub fn open_port(");
    let tracer_branch = legacy_open
        .find("if let Some(spec) = ip_tracer_spec(&port_name)")
        .expect("default open recognizes the linked-in tracer driver");
    assert_eq!(
        legacy_open[..tracer_branch]
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .expect("default tracer open branch has a cfg")
            .trim(),
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]"
    );

    let legacy_control = declaration_body(OPS_SOURCE, "pub fn port_control(");
    let tracer_control = legacy_control
        .find("if operation == u32::from(b'p')")
        .expect("default control recognizes its tracer port");
    assert_eq!(
        legacy_control[..tracer_control]
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .expect("default tracer control branch has a cfg")
            .trim(),
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]"
    );

    let decode = declaration_body(SELECTED_SOURCE, "pub fn decode_owned_port_open");
    let validate = decode
        .find("config.direction =")
        .expect("options are fully validated");
    let reject = decode
        .find("is_valid_trace_ip_drv_command(&command)")
        .expect("selected decoder recognizes only the exact driver command");
    let reserve = decode
        .find("ResidentPortOpen::RamFile")
        .expect("selected decoder reaches constructible drivers after rejection");
    assert!(validate < reject && reject < reserve);
    assert!(decode[reject..reserve].contains("ResidentPortCallError::Notsup"));
    assert!(!decode.contains("ResidentPortOpen::IpTracer"));

    let module = LIB_SOURCE
        .find("pub mod ip_tracer;")
        .expect("default tracer module");
    assert!(
        LIB_SOURCE[..module].ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n")
    );

    let flags = declaration_body(INTERP_SOURCE, "fn decode_selected_process_trace_flags");
    assert!(flags.contains("SelectedProcessTraceFlagsRejection::UnsupportedTracer"));
    let trace = declaration_body(INTERP_SOURCE, "fn try_intercept_selected_trace");
    let unsupported = trace
        .find("SelectedProcessTraceFlagsRejection::UnsupportedTracer")
        .expect("selected trace distinguishes unsupported tracer targets");
    let mutation = trace
        .find("update_process_trace")
        .expect("selected trace mutation remains downstream");
    assert!(unsupported < mutation);
    assert!(trace[unsupported..mutation].contains("selected_trace_notsup"));

    let settlement = &PROCESS_KERNEL_SOURCE[PROCESS_KERNEL_SOURCE
        .find("ResidentPortCallRecipe::OpenOwned")
        .expect("selected direct port open settlement")..];
    let notsup = settlement
        .find("ResidentPortCallError::Notsup")
        .expect("selected direct open preserves notsup");
    let prepare = settlement
        .find("prepare_selected_port_open")
        .expect("selected open reservation follows decoding");
    let finish = settlement
        .find("finish_direct_port_exception")
        .expect("selected direct open installs its typed exception");
    let host = settlement
        .find("prepare_host(handle)")
        .expect("host spawn preparation remains downstream");
    assert!(notsup < prepare);
    assert!(settlement[notsup..prepare].contains("bif_error_with_synthetic_frame(17)"));
    assert!(prepare < finish && finish < host);

    let tracer_module = LIB_SOURCE
        .find("pub mod ip_tracer;")
        .expect("default IP-tracer module declaration");
    assert!(
        LIB_SOURCE[..tracer_module]
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n")
    );
    let tracer_export = LIB_SOURCE
        .find("pub use ip_tracer::{")
        .expect("default IP-tracer export");
    assert!(
        LIB_SOURCE[..tracer_export]
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n")
    );

    let selected_only_forbidden = [
        "IpTracerPort",
        "ip_tracers",
        "port_tracers",
        "register_ip_tracer",
        "route_trace_to_ip_tracer",
        "flush_ip_tracers",
        "has_ip_tracers",
        "ip_tracer_local_port",
        "is_ip_tracer",
        "open_ip_tracer_port",
        "ip_tracer_spec",
        "PENDING_IP_TRACE",
    ];
    for (path, source) in &production {
        if path.ends_with("dreamvm-port/src/ip_tracer.rs") {
            continue;
        }
        let mut censused = source.clone();
        if path.ends_with("dreamvm-bif-erlang/src/trace.rs") {
            for declaration in [
                "fn record_port_tracer(",
                "pub fn port_tracer_for(",
                "fn route_trace_event_with_prepared_nif(",
                "pub fn drain_pending_ip_traces(",
                "pub fn has_pending_ip_traces(",
            ] {
                let body = declaration_body(source, declaration);
                censused = censused.replace(body, "");
            }
        } else if path.ends_with("dreamvm-port/src/ops.rs") {
            for declaration in [
                "fn ip_tracer_spec(",
                "fn parse_trace_ip_drv_cmd(",
                "fn open_ip_tracer_port(",
            ] {
                let body = declaration_body(source, declaration);
                censused = censused.replace(body, "");
            }
        } else if path.ends_with("dreamvm-port/src/table.rs") {
            for declaration in [
                "pub fn register_ip_tracer(",
                "pub fn route_trace_to_ip_tracer(",
                "pub fn is_ip_tracer(",
                "pub fn has_ip_tracers(",
                "pub fn ip_tracer_local_port(",
                "pub fn flush_ip_tracers(",
                "fn close_port_with_retained_reason(",
                "fn close_ports_for_owner_retained_reason(",
            ] {
                let body = declaration_body(source, declaration);
                censused = censused.replace(body, "");
            }
        }
        let selected = selected_production_projection(&censused);
        for forbidden in selected_only_forbidden {
            let sites: Vec<_> = selected
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains(forbidden))
                .map(|(line, source)| (line + 1, source.trim()))
                .collect();
            assert!(
                sites.is_empty(),
                "selected production retains {forbidden} in {}: {sites:?}",
                path.strip_prefix(&workspace).unwrap_or(path).display(),
            );
        }
    }

    let live_selected_classification =
        declaration_body(INTERP_SOURCE, "fn decode_selected_process_trace_flags");
    assert!(live_selected_classification.contains("value.as_port()"));
    assert!(live_selected_classification.contains("module.as_atom()"));
    assert_eq!(
        live_selected_classification
            .matches("SelectedProcessTraceFlagsRejection::UnsupportedTracer")
            .count(),
        2,
    );
}

#[test]
fn selected_write_trap_carries_a_host_completion_into_the_destination() {
    let future_start = PORT_SOURCE
        .find("let fut = async move {")
        .expect("port write future");
    let selected_marker = "#[cfg(feature = \"term-heap-kernel-migration\")]\n        let outcome = SelectedPortWriteOutcome::Command";
    let selected_start = PORT_SOURCE[future_start..]
        .find(selected_marker)
        .map(|offset| future_start + offset)
        .expect("selected destination-scoped trap call");
    let producer = &PORT_SOURCE[future_start..selected_start];

    assert!(producer.contains("PortWriteCompletion::Success"));
    assert!(producer.contains("PortWriteCompletion::Error"));
    assert!(!producer.contains("Term::"));
    assert!(!producer.contains("OffHeapTerm"));
    assert!(!producer.contains("Rc<"));

    let selected = &PORT_SOURCE[selected_start..];
    assert!(selected.contains("|| PortWriteCompletion::Error,"));
    assert!(selected.contains("dreamvm_error::resume::return_build"));
    assert!(selected.contains("builder.atom(erly_symbols::Atom::known(\"true\"))?"));
    assert!(selected.contains("selected_port_command_badarg_recipe()"));
    assert!(selected.contains("dreamvm_error::resume::raise_build"));
    assert!(selected.contains("builder.atom(erly_symbols::Atom::known(\"badarg\"))?"));
    assert!(!selected.contains("builder.atom(erly_symbols::Atom::known(\"error\"))?"));
    assert!(!selected.contains("resume::return_tuple"));
    assert!(!selected.contains("NativeOutcome::Return"));
}

#[test]
fn selected_command_policy_uses_one_busy_snapshot_before_mutation() {
    let policy = declaration_body(TABLE_SOURCE, "pub fn write_owned_command_policy");
    assert!(policy.contains("policy.force"));
    assert!(policy.contains("ResidentPortCommandError::Notsup"));
    assert!(policy.contains("Port::selected_busy_snapshot"));
    assert!(policy.contains("policy.nosuspend && already_busy"));
    assert!(policy.contains("reserve_selected_busy_suspend(current_pid.is_some())"));
    assert!(policy.contains("write_owned_with_busy_snapshot(data, already_busy)"));
    assert_eq!(policy.matches("selected_busy_snapshot").count(), 1);
    assert!(
        policy.find("reserve_selected_busy_suspend").unwrap()
            < policy.find("write_owned_with_busy_snapshot").unwrap()
    );

    let upper = declaration_body(OPS_SOURCE, "pub fn port_command_owned_policy");
    assert!(upper.contains("ResidentPortCommandPolicy"));
    assert!(upper.contains("ResidentPortCommandAdmission"));
    assert!(upper.contains("ResidentPortCommandError"));
    assert!(!upper.contains("Term"));
    assert!(!upper.contains("OffHeapTerm"));
    assert!(!OPS_SOURCE.contains("pub fn port_command_owned("));
}

#[test]
fn selected_control_returns_only_host_bytes_and_typed_error() {
    let control = declaration_body(OPS_SOURCE, "pub fn port_control_identity");
    assert!(control.contains("Result<Vec<u8>, crate::ResidentPortControlError>"));
    assert!(control.contains("Err(crate::ResidentPortControlError::Badarg)"));
    assert!(!control.contains("try_reserve"));
    assert!(!control.contains("Exception"));
    assert!(!control.contains("Term"));
    assert!(!control.contains("OffHeapTerm"));
}

#[test]
fn selected_owned_port_decode_is_source_free_and_retains_owned_roles() {
    let decoder = declaration_body(SELECTED_SOURCE, "pub fn decode_owned_port_iodata");
    assert!(decoder.contains("source: OwnedTerm"));
    assert!(decoder.contains("visit_consuming"));
    assert!(decoder.contains("try_reserve"));
    assert!(!decoder.contains("TermRef"));
    assert!(!decoder.contains("ProcessTermContext"));
}

#[test]
fn selected_lexical_call_and_settlement_are_word_free_and_complete() {
    let call = declaration_body(SELECTED_SOURCE, "pub enum ResidentPortCall {");
    for variant in [
        "Ports",
        "Open",
        "Command",
        "Control",
        "Close",
        "Connect",
        "Info",
        "GetData",
        "SetData",
        "Send",
        "Monitor",
        "Demonitor",
        "Unlink",
        "Exit",
    ] {
        assert!(call.contains(variant), "missing selected call {variant}");
    }
    for forbidden in ["OffHeapTerm", "ExecutionWord", "usize", "source: Term"] {
        assert!(
            !call.contains(forbidden),
            "selected call contains {forbidden}"
        );
    }
    assert!(call.contains("source: OwnedTerm"));
    assert!(call.contains("reason: OwnedTerm"));
    assert!(call.contains("return_value: ResidentPortSendReturn"));
    assert!(call.contains("target: ResidentPortOpen"));
    assert!(call.contains("registered_name: Option<AtomIndex>"));

    let open = declaration_body(SELECTED_SOURCE, "pub enum ResidentPortOpen");
    for target in ["Spawn", "FileDescriptor", "RamFile"] {
        assert!(
            open.contains(target),
            "missing selected open target {target}"
        );
    }
    assert!(!open.contains("Term"));
    assert!(!open.contains("OffHeapTerm"));

    let send_return = declaration_body(SELECTED_SOURCE, "pub enum ResidentPortSendReturn");
    assert!(send_return.contains("Message(OwnedTerm)"));
    assert!(send_return.contains("Ok"));

    let settlement = declaration_body(SELECTED_SOURCE, "pub enum ResidentPortSettlementPlan");
    for terminal in [
        "Bool(bool)",
        "Atom(Atom)",
        "Port(Port)",
        "Ref(Ref)",
        "Argument(u16)",
        "Build(ResidentPortBuildPlan)",
        "SelectedPortWriteOutcome",
        "Effect(ResidentPortEffectPlan)",
    ] {
        assert!(settlement.contains(terminal), "missing terminal {terminal}");
    }

    for carrier in [
        "impl ResidentPortCall",
        "impl ResidentPortBuildPlan",
        "impl ResidentPortEffectPlan",
        "impl ResidentPortSettlementPlan",
    ] {
        let retire = declaration_body(SELECTED_SOURCE, carrier);
        assert!(retire.contains("catch_unwind"));
        assert!(retire.contains("drop(self)"));
    }
}

#[test]
fn selected_busy_send_retains_one_owned_return_source() {
    let outcome = declaration_body(PORT_SOURCE, "pub enum SelectedPortWriteOutcome");
    assert!(outcome.contains("SelectedTrapAdmission<PortWriteCompletion>"));
    assert!(outcome.contains("SelectedTrapAdmission<SelectedPortWriteReturn>"));

    let retained = declaration_body(
        PORT_SOURCE,
        "pub(crate) fn write_owned_return_with_busy_snapshot",
    );
    assert!(retained.contains("return_value: SelectedPortWriteReturn"));
    assert!(retained.contains("Err((error, return_value))"));

    let framing = declaration_body(PORT_SOURCE, "fn write_framed");
    assert!(!framing.contains("SelectedPortWriteReturn"));
    assert!(!framing.contains("return_value"));
    assert!(!framing.contains("OffHeapTerm"));

    let selected_frame = declaration_body(PORT_SOURCE, "fn frame_packet_output_owned_selected");
    assert!(selected_frame.contains("try_reserve_exact(pb)"));
    assert!(selected_frame.contains("SelectedPortWriteError::SystemLimit"));
    assert!(!selected_frame.contains("Exception"));

    let selected_write = declaration_body(
        PORT_SOURCE,
        "pub(crate) fn write_owned_return_with_busy_snapshot",
    );
    assert!(selected_write.contains("frame_packet_output_owned_selected"));
    assert!(selected_write.contains("let _host_only = completion.await"));
    assert!(selected_write.contains("return_value.into_resume_recipe()"));
    assert!(!selected_write.contains("Arc<Mutex"));
    assert!(
        selected_write
            .find("frame_packet_output_owned_selected")
            .unwrap()
            < selected_write.find("io_accounting.record_output").unwrap()
    );
    assert!(!selected_write.contains("Exception"));

    let write = declaration_body(TABLE_SOURCE, "pub fn write_owned_return");
    assert_eq!(write.matches("selected_busy_snapshot()").count(), 1);
    assert!(write.contains("reserve_selected_busy_suspend(current_pid.is_some())"));
    assert!(
        write.find("reserve_selected_busy_suspend").unwrap()
            < write
                .find("port.write_owned_return_with_busy_snapshot")
                .unwrap()
    );
    assert!(write.contains(
        "SelectedTrapAdmission::Immediate(\n                                return_value"
    ));
    assert!(write.contains("write_owned_return_with_busy_snapshot(data, return_value, true)"));
    assert!(!write.contains("Exception"));

    let prepared = declaration_body(TABLE_SOURCE, "impl PreparedPortCommand");
    assert!(
        prepared.find("table.record_busy_suspend").unwrap()
            < prepared.find("write.commit()").unwrap(),
        "the selected busy event must exist before the dormant worker can run"
    );

    let guard = declaration_body(TABLE_SOURCE, "pub struct GuardedBusyPortSuspends");
    assert!(guard.contains("&'table mut VecDeque<(DreamPid, DreamPort)>"));
    let commit = declaration_body(
        TABLE_SOURCE,
        "pub fn commit_front(&mut self) -> Option<(DreamPid, DreamPort)>",
    );
    assert!(commit.contains("pending.pop_front()"));
}

#[test]
fn selected_ram_file_prepares_every_growth_before_semantic_commit() {
    let prepare = declaration_body(RAM_FILE_SOURCE, "pub(crate) fn prepare_command");
    assert!(prepare.contains("reserve_selected_pending_reply()?"));
    for operation in [
        "prepare_selected_open",
        "prepare_selected_read",
        "prepare_selected_write",
        "prepare_selected_pread",
        "prepare_selected_pwrite",
        "prepare_selected_get",
    ] {
        assert!(prepare.contains(operation), "missing selected {operation}");
    }

    let commit = declaration_body(RAM_FILE_SOURCE, "pub(crate) fn commit(self)");
    assert!(commit.contains("file.pending.push(reply)"));
    assert!(!commit.contains("try_reserve"));
    assert!(!commit.contains("to_vec"));

    let table = declaration_body(TABLE_SOURCE, "pub fn write_owned_return");
    assert!(
        table.find("ram.prepare_command(&data)").unwrap()
            < table.find("io_accounting.record_output").unwrap()
    );
    assert!(
        table.find("ram.prepare_command(&data)").unwrap()
            < table.find("pending_messages.fetch_add").unwrap()
    );
}

#[test]
fn selected_info_plan_allocates_only_requested_owned_cohorts() {
    let plan = declaration_body(TABLE_SOURCE, "pub fn selected_port_info_plan");
    assert!(plan.contains("needs_monitored_by"));
    assert!(plan.contains("try_reserve_exact(monitored.len())"));
    assert!(plan.contains("selected_info_snapshot(id, item)?"));
    assert!(!plan.contains("info_snapshot(port)?"));

    let snapshot = declaration_body(TABLE_SOURCE, "fn selected_info_snapshot");
    assert!(snapshot.contains("needs_name"));
    assert!(snapshot.contains("try_reserve_exact(name.len())"));
    assert!(snapshot.contains("name: try_name"));
}

#[test]
fn selected_port_data_reserves_before_consuming_owned_source() {
    let setter = declaration_body(TABLE_SOURCE, "pub fn set_port_data_owned");
    assert!(setter.contains("self.port_data.try_reserve(1)"));
    assert!(setter.contains("Err((PortIdentityError::Storage, data))"));
    assert!(
        setter.find("try_reserve(1)").unwrap() < setter.find("port_data.insert").unwrap(),
        "the selected opaque source cannot enter a growing table"
    );
}

#[test]
fn selected_monitor_target_stays_borrowed_through_allocation_free_commit() {
    let prepared = declaration_body(TABLE_SOURCE, "pub struct PreparedPortMonitor");
    assert!(prepared.contains("&'table mut PortTable"));
    assert!(prepared.contains("new_cohort: Option<Vec<PortMonitor>>"));

    let prepare = declaration_body(TABLE_SOURCE, "pub fn prepare_port_monitor");
    assert!(prepare.contains("try_reserve_exact(1)"));
    let compact: String = prepare.split_whitespace().collect();
    assert!(compact.contains("self.monitored_by.try_reserve(1)"));
    assert!(
        prepare.find("try_reserve").unwrap() < prepare.find("Ok(Some(PreparedPortMonitor").unwrap()
    );

    let commit = declaration_body(TABLE_SOURCE, "pub fn commit(self, monitor: PortMonitor)");
    assert!(commit.contains("monitors.push(monitor)"));
    assert!(!commit.contains("try_reserve"));

    let compatibility = declaration_body(TABLE_SOURCE, "pub fn add_port_monitor");
    assert!(compatibility.contains("self.prepare_port_monitor("));
    assert!(compatibility.contains("prepared.commit(monitor)"));

    let observers = declaration_body(TABLE_SOURCE, "pub fn port_monitored_by");
    assert!(observers.contains("try_reserve_exact(monitored.len())"));
    assert!(!observers.contains(".collect()"));
}

#[test]
fn selected_demonitor_flush_returns_the_owned_down_source() {
    let take = declaration_body(TABLE_SOURCE, "pub fn take_pending_monitor_down");
    assert!(take.contains("Result<Option<PortMonitorDown>, PortIdentityError>"));
    assert!(take.contains("pending_monitor_downs.remove(position)"));
    assert!(!take.contains("retain("));
    assert!(!take.contains("drop("));

    let compatibility = declaration_body(TABLE_SOURCE, "pub fn discard_pending_monitor_down");
    assert!(compatibility.contains("self.take_pending_monitor_down(mref)?"));
    assert!(compatibility.contains(".retire()"));
    assert!(compatibility.contains("PortIdentityError::Storage"));
}

#[test]
fn selected_port_slot_reservation_precedes_host_or_table_mutation() {
    let open = declaration_body(TABLE_SOURCE, "pub fn open_port");
    assert!(open.contains("reserve_selected_port_slot(SelectedPortSlotKind::Os)"));
    assert!(
        open.find("reserve_selected_port_slot").unwrap()
            < open.find("Port::spawn_with_pending_counter").unwrap()
    );

    let ram = declaration_body(TABLE_SOURCE, "pub fn register_ram_file");
    assert!(ram.contains("reserve_selected_port_slot(SelectedPortSlotKind::Ram)"));
    assert!(
        ram.find("reserve_selected_port_slot").unwrap() < ram.find("ram_files.insert").unwrap()
    );

    let reserve = declaration_body(TABLE_SOURCE, "pub fn prepare_selected_port_open");
    assert!(reserve.contains("self.at_port_limit()"));
    assert!(reserve.contains("reserve_selected_port_slot(kind)"));
    assert!(reserve.contains("PreparedPortOpenIdentity"));
    assert!(
        reserve.find("reserve_selected_port_slot").unwrap() < reserve.find("mint_port").unwrap()
    );

    let host = declaration_body(TABLE_SOURCE, "pub fn prepare_host");
    assert!(host.contains("PreparedPortOpenCommit"));
    assert!(host.contains("Port::spawn_with_pending_counter"));
    assert!(!host.contains(".insert("));

    let commit = declaration_body(TABLE_SOURCE, "impl PreparedPortOpenCommit");
    assert!(commit.contains("PreparedPortOpenSlot::Os"));
    assert!(commit.contains("table.ports.insert"));

    let selected_open = declaration_body(OPS_SOURCE, "pub fn open_port_selected");
    assert!(selected_open.contains("prepare_selected_port_open"));
    assert!(selected_open.contains("prepare_host(handle)"));
    assert!(!selected_open.contains("Term"));
    assert!(!selected_open.contains("OffHeapTerm"));
}

#[test]
fn selected_close_keeps_table_authority_borrowed_and_reserves_before_removal() {
    let close = declaration_body(TABLE_SOURCE, "pub struct PreparedPortClose");
    assert!(close.contains("&'table mut PortTable"));

    let prepare = declaration_body(TABLE_SOURCE, "pub fn prepare_port_close");
    assert!(prepare.contains("reserve_selected_monitor_downs(down_count)?"));
    assert!(prepare.contains("table: self"));
    assert!(
        prepare.find("reserve_selected_monitor_downs").unwrap()
            < prepare.find("Ok(Some(PreparedPortClose").unwrap()
    );

    let selected_exit = declaration_body(OPS_SOURCE, "pub fn prepare_port_exit_owned");
    assert!(selected_exit.contains("SelectedPortExitPreparation"));
    assert!(selected_exit.contains("SelectedPortExitRejection"));
    assert!(selected_exit.contains("SelectedPortExitPreparation::Missing(reason)"));
    assert!(selected_exit.contains("source: reason"));
    assert!(selected_exit.contains("Some(reason)"));
    assert!(selected_exit.contains("table.prepare_port_close(&port)"));
    assert!(
        selected_exit
            .find("table.prepare_port_close(&port)")
            .unwrap()
            < selected_exit.find("OwnedTerm::portable_atom").unwrap()
    );
    assert!(!selected_exit.contains("port_term"));
    assert!(!selected_exit.contains("reason: Term"));
    assert!(!selected_exit.contains("OffHeapTerm"));

    let owner_close = declaration_body(TABLE_SOURCE, "pub fn prepare_close_ports_for_owner");
    assert!(owner_close.contains("try_reserve_exact(os_count)"));
    assert!(owner_close.contains("try_reserve_exact(ram_count)"));
    assert!(!owner_close.contains("tracer_count"));
    assert!(!owner_close.contains("ip_tracers"));
    assert!(owner_close.contains("reserve_selected_monitor_downs(down_count)?"));
    assert!(!owner_close.contains(".collect()"));
    assert!(!owner_close.contains(".remove("));

    let owner_commit = declaration_body(TABLE_SOURCE, "impl PreparedPortOwnerClose<'_>");
    let owner_commit: String = owner_commit.split_whitespace().collect();
    assert!(owner_commit.contains("self.table.port_data.remove(&key)"));
    assert!(owner_commit.contains("self.table.drain_monitors_to_downs"));
    assert!(owner_commit.contains("port.close_on_admitting_runtime()"));
    assert!(owner_commit.contains("catch_unwind"));
    assert!(owner_commit.contains("self.closed.push(SelectedClosedPort"));
}

#[test]
fn selected_unlink_reserves_before_removing_the_live_owner_link() {
    let unlink = declaration_body(TABLE_SOURCE, "pub fn drop_owner_link");
    let compact: String = unlink.split_whitespace().collect();
    assert!(compact.contains("self.owner_unlinked.try_reserve(1)"));
    assert!(unlink.find("try_reserve(1)").unwrap() < unlink.find("owner_unlinked.insert").unwrap());
}

#[test]
fn selected_host_trap_admission_has_no_off_slot_term_terminal() {
    let admission = declaration_body(NATIVE_TRAP_SOURCE, "pub fn trap_future_resume_host");
    assert!(admission.contains("SelectedTrapAdmission::Immediate(data)"));
    assert!(admission.contains("SelectedTrapAdmission::Trap"));
    assert!(!admission.contains("NativeOutcome::Return"));
    assert!(!admission.contains("Term::"));
}
