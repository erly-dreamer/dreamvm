//! Source guard for the selected `erlang:hibernate/3` authority cut.

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_hibernate_three_projects_under_the_exact_process_owner() {
    let process = include_str!("../../dreamvm-process/src/resident_ops.rs");
    let classify = rust_item(process, "pub fn classify_hibernate3_arguments(");
    let project = rust_item(process, "pub fn project_hibernate3_arguments_into(");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let resolve = rust_item(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn resolve_hibernate3(",
    );

    assert!(classify.contains("with_term_ref_pair(module, function"));
    assert!(classify.contains("resident_hibernate3_list_arity"));
    assert!(project.contains("project_list_cell_into"));
    assert!(project.contains("terminal.is_nil()"));
    assert!(!classify.contains("TermBuilder"));
    assert!(!project.contains("OffHeapTerm"));

    let classified = resolve.find("classify_hibernate3_arguments").unwrap();
    let projected = resolve.find("project_hibernate3_arguments_into").unwrap();
    let native = resolve.find("lookup_native_entry").unwrap();
    let bytecode = resolve.find("resolve_function").unwrap();
    assert!(classified < projected);
    assert!(projected < native);
    assert!(native < bytecode);
    assert!(!resolve.contains(".view()"));
    assert!(!resolve.contains("Vec<Term>"));
}

#[test]
fn selected_hibernate_three_prevalidates_before_the_one_way_commit() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let dispatch = rust_item(interp, "fn try_intercept_hibernate(");
    let commit = rust_item(interp, "fn do_hibernate3<P: SchedulingPolicy>(");

    let reserve = dispatch.find("try_reserve_exact").unwrap();
    let invoke = dispatch.find("do_hibernate3(").unwrap();
    assert!(reserve < invoke);

    let clear = commit.find("process.call_stack.clear()").unwrap();
    let install = commit.find("process.x_regs[i] = arg.clone()").unwrap();
    let owner = commit
        .find("ExecutionModuleOwner::activated(target_mod)")
        .unwrap();
    let publish = commit.find("process.dispatch_module = Some").unwrap();
    assert!(clear < install);
    assert!(install < owner);
    assert!(owner < publish);
}

#[test]
fn selected_hibernate_three_gates_collection_on_queued_work() {
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let park = rust_item(run_loop, "fn hibernate_park(");
    let process_kernel = include_str!("../src/process_kernel.rs");
    let inventory = rust_item(
        process_kernel,
        "/// Lend one complete selected hibernate holder to its exact collection.",
    );

    let clear = park.find("prepare_hibernate_collection").unwrap();
    let message_gate = park.find("inbox.message_is_empty()").unwrap();
    let signal_gate = park.find("has_pending_signals()").unwrap();
    let collect = park.find("RegionSetCollectionKind::Hibernate").unwrap();
    let waiting = park.find("ProcessStatus::Waiting").unwrap();
    assert!(clear < message_gate);
    assert!(clear < signal_gate);
    assert!(message_gate < collect);
    assert!(signal_gate < collect);
    assert!(collect < waiting);

    assert!(inventory.contains("RootScope::split_hibernate"));
    assert!(inventory.contains("HibernateRootInventory::new(scope, plan)"));
    assert!(!inventory.contains("split_running"));
}
