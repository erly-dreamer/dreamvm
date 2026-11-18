use super::*;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, Instruction, Label, ModuleAtomIndex, ModuleValue, Operand,
    PortableModuleAtomImage, Register, lower,
};
use dreamvm_loader::parse_beam;

fn portable_test_atoms<const N: usize>(
    atoms: [erly_symbols::Atom; N],
) -> (PortableModuleAtomImage, [ModuleAtomIndex; N]) {
    let image = PortableModuleAtomImage::new(Vec::from(atoms.clone()))
        .expect("a test module atom image contains unique canonical atoms");
    let loci = std::array::from_fn(|ordinal| {
        image
            .locus_of(&atoms[ordinal])
            .expect("each test atom belongs to its exact portable image")
    });
    (image, loci)
}

fn portable_empty_module(
    name: erly_symbols::Atom,
    instructions: Vec<Instruction>,
    label_offsets: dreamvm_ir::LabelOffsets,
) -> DreamModule {
    let (atom_image, [name]) = portable_test_atoms([name]);
    DreamModule::with_defaults(atom_image, name, Vec::new(), instructions, label_offsets)
}

pub(super) fn activated_empty_test_module(
    name: &str,
    instructions: Vec<Instruction>,
    label_offsets: dreamvm_ir::LabelOffsets,
) -> Arc<ActivatedExecutionModule> {
    let atoms = Arc::new(make_atom_table());
    let canonical = erly_symbols::Atom::from_utf8(name.as_bytes())
        .expect("a test module name is a canonical atom");
    activate_test_module(
        portable_empty_module(canonical, instructions, label_offsets),
        &atoms,
    )
}

fn portable_test_module<const N: usize>(
    atoms: [erly_symbols::Atom; N],
    module_ordinal: usize,
    functions: &[(usize, u32, Label)],
    instructions: impl FnOnce(&[ModuleAtomIndex; N]) -> Vec<Instruction>,
    label_offsets: dreamvm_ir::LabelOffsets,
) -> DreamModule {
    let (atom_image, loci) = portable_test_atoms(atoms);
    let functions = functions
        .iter()
        .map(|&(name, arity, entry)| dreamvm_ir::FunctionIr {
            name: loci[name],
            arity,
            entry,
        })
        .collect();
    let instructions = instructions(&loci);
    DreamModule::with_defaults(
        atom_image,
        loci[module_ordinal],
        functions,
        instructions,
        label_offsets,
    )
}

fn activated_portable_test_module<const N: usize>(
    atoms: [erly_symbols::Atom; N],
    module_ordinal: usize,
    functions: &[(usize, u32, Label)],
    instructions: impl FnOnce(&[ModuleAtomIndex; N]) -> Vec<Instruction>,
    label_offsets: dreamvm_ir::LabelOffsets,
) -> Arc<ActivatedExecutionModule> {
    let module = portable_test_module(
        atoms,
        module_ordinal,
        functions,
        instructions,
        label_offsets,
    );
    let atom_table = Arc::new(make_atom_table());
    activate_test_module(module, &atom_table)
}

#[cfg(target_pointer_width = "64")]
fn complete_old_callable_purge_for_test(
    server: &mut dreamvm_code_server::CodeServer,
    name: &erly_symbols::Atom,
) {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            _ => panic!("the isolated fixture admits its mutation"),
        };
    let result = match server
        .prepare_old_callable_purge(&permission, name)
        .expect("the exact permission admits preparation")
    {
        dreamvm_code_server::PrepareCallablePurge::Prepared(token) => {
            server.complete_old_callable_purge(&permission, &mut Some(token))
        }
        dreamvm_code_server::PrepareCallablePurge::NoOldGeneration => Ok(()),
        other => panic!("the focused test must prepare or find no old code: {other:?}"),
    };
    permission.release().expect("retire fixture permission");
    result.expect("the focused test completes its exact purge attempt");
}

#[cfg(target_pointer_width = "64")]
fn inline_test_exception(process: &Process) -> ResidentException {
    ResidentExceptionInstallMetadata::fresh_reason(dreamvm_error::Class::Error)
        .finish_owner_minted_value(process.nil_word, process.nil_word)
}

#[cfg(target_pointer_width = "64")]
fn finish_test_caught_unwind(process: &mut Process, target_y_depth: usize) {
    let generation = core::num::NonZeroU64::MIN;
    let resume_ip = process.ip;
    process.install_resident_exception(inline_test_exception(process));
    process.cold.ensure_mut().pending_resident_exception_unwind =
        Some(PendingResidentExceptionUnwind {
            generation,
            resume_ip,
            handler_ip: Some(0),
        });
    let request = ResidentExceptionUnwindRequest {
        generation,
        resume_ip: process.ip,
        exception_root_count: 1,
        class: dreamvm_error::Class::Error,
        flags: ExceptionFlags::generic_error(),
        target: ResidentExceptionUnwindTarget::Caught {
            handler_ip: 0,
            handler_owner: None,
            target_call_depth: 0,
            target_y_depth,
            target_stack_words: target_y_depth,
        },
        exception_trace_start: 0,
        exception_trace_mark_count: 0,
        exception_trace_marks: Vec::new(),
        plan: None,
        _thread_bound: core::marker::PhantomData,
    };
    let proof = dreamvm_term::execution_word_proof();
    process
        .finish_resident_exception_unwind(
            request,
            [proof.nil(); 4],
            proof.non_value(),
            None,
            None,
            0,
        )
        .expect("a valid caught resident unwind publishes");
}

/// Caught publication scrubs only the Y tail that no surviving catch or
/// return frame can restore. An outer catch may raise the watermark again,
/// so its latent values remain exact resident roots.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_caught_unwind_preserves_restore_ceiling_and_scrubs_only_dead_tail() {
    let proof = dreamvm_term::execution_word_proof();
    let mut process = make_process();
    let preserved = proof.small(42).unwrap();
    let dead = proof.small(99).unwrap();
    process.y_stack = vec![proof.nil(), proof.nil(), preserved, dead];
    process.y_top = 1;
    let module = activated_empty_test_module(
        "caught_unwind_restore_ceiling_test",
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let owner = ExecutionModuleOwner::activated(module);
    process.push_catch_frame(
        dreamvm_error::CatchFrame {
            label: 0,
            stack_depth: 0,
            y_stack_depth: 3,
            stack_words: 3,
            heap_top: 0,
        },
        owner.catch_owner(),
        0,
    );
    process
        .prepare_resident_lexical_pair(
            process.ip,
            PreparedLexicalSemanticPurpose::ExactEquality,
            Some(dead),
            Some(preserved),
        )
        .expect("the abandoned comparison retains its exact roots");

    finish_test_caught_unwind(&mut process, 3);

    assert_eq!(process.y_top, 3);
    assert_eq!(process.y_stack[2], preserved);
    assert_eq!(process.y_stack[3], proof.nil());
    assert!(process.resident_lexical_semantic.identity().is_none());
    assert!(process.resident_lexical_semantic.roots().is_empty());
    assert!(
        process
            .resident_lexical_semantic
            .semantic_root_admission()
            .is_none()
    );
    assert!(process.resident_lexical_semantic.is_semantics_clear());
}

/// A caught unwind below the active watermark retires every physical Y
/// slot above the highest surviving restoration authority.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_caught_unwind_scrubs_abandoned_physical_y_tail() {
    let proof = dreamvm_term::execution_word_proof();
    let mut process = make_process();
    let retained = proof.small(7).unwrap();
    process.y_stack = vec![retained, proof.small(8).unwrap(), proof.small(9).unwrap()];
    process.y_top = 3;
    let module = activated_empty_test_module(
        "caught_unwind_physical_tail_test",
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let owner = ExecutionModuleOwner::activated(module);
    process.push_catch_frame(
        dreamvm_error::CatchFrame {
            label: 0,
            stack_depth: 0,
            y_stack_depth: 1,
            stack_words: 1,
            heap_top: 0,
        },
        owner.catch_owner(),
        0,
    );

    finish_test_caught_unwind(&mut process, 1);

    assert_eq!(process.y_top, 1);
    assert_eq!(process.y_stack[0], retained);
    assert_eq!(&process.y_stack[1..], &[proof.nil(), proof.nil()]);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn resident_lexical_capacity_classification_retries_only_allocation() {
    assert!(matches!(
        classify_resident_lexical_capacity_reservation(
            Err(PreparedMapUpdateSemanticPlanRejection::Allocation),
            7,
        ),
        Ok(true)
    ));
    assert!(matches!(
        classify_resident_lexical_capacity_reservation(Ok(()), 7),
        Ok(false)
    ));
    assert!(matches!(
        classify_resident_lexical_capacity_reservation(
            Err(PreparedMapUpdateSemanticPlanRejection::Candidate),
            7,
        ),
        Err(InterpError::LexicalSemanticFailure(
            PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed
        ))
    ));
    assert!(matches!(
        classify_resident_lexical_capacity_reservation(
            Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged),
            7,
        ),
        Err(InterpError::LexicalSemanticService {
            resume_ip: 7,
            allocation_retry: false,
        })
    ));
}

// -----------------------------------------------------------------------
// Runtime intercept admission
// -----------------------------------------------------------------------

#[test]
fn runtime_bif_guard_only_admits_runtime_intercepts() {
    assert!(runtime_bif_may_intercept("erlang", "system_info", 1));
    // Canonical lexical visibility providers own these queries.
    assert!(!runtime_bif_may_intercept("erlang", "module_loaded", 1));
    assert!(runtime_bif_may_intercept(
        "erts_internal",
        "scheduler_wall_time",
        1
    ));

    assert!(runtime_bif_may_intercept(
        "erts_internal",
        "trace_pattern",
        3
    ));
    assert!(runtime_bif_may_intercept(
        "erts_internal",
        "trace_pattern",
        4
    ));
    assert!(!runtime_bif_may_intercept(
        "erts_internal",
        "trace_pattern",
        2
    ));
    assert!(!runtime_bif_may_intercept(
        "erts_internal",
        "trace_pattern",
        5
    ));

    assert!(!runtime_bif_may_intercept("erlang", "self", 0));
    assert!(!runtime_bif_may_intercept("erlang", "monitor", 2));
    assert!(!runtime_bif_may_intercept("erlang", "demonitor", 2));
    assert!(!runtime_bif_may_intercept("lists", "reverse", 2));

    // Canonical process BIFs own native-info admission and metadata.
    assert!(!runtime_bif_may_intercept("dreamvm", "native_info", 0));
    assert!(!runtime_bif_may_intercept("dreamvm", "native_info", 1));
    assert!(!runtime_bif_may_intercept("dreamvm", "resource_info", 0));
    assert!(!runtime_bif_may_intercept("dreamvm", "build_info", 0));
    assert!(!runtime_bif_may_intercept(
        "dreamvm",
        "blocking_pool_info",
        0
    ));
}

// -----------------------------------------------------------------------
// Test helpers
// -----------------------------------------------------------------------

/// Build a fresh atom table for tests.
fn make_atom_table() -> AtomTable {
    AtomTable::default()
}

// -----------------------------------------------------------------------
// is_prim_file_descriptor_term -- the predicate gating the file:pread /
// file:pwrite intercept. Only a `{file_descriptor, prim_file, _}` fd may be
// handed to the `prim_file` BIF; a pid (io-server device) or a
// `raw_file_io_list` wrapper must fall through to interpreted `file.erl`.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// init_get_argument_answer -- pure helper covering dispatch_init's
// get_argument arm.
//
// Tests pin: atom + absent + no init_args -> `error`; non-atom flag
// -> fall-through (None); the substrate-synthesised `root` /
// `mode` / `nouser` arms; and the `init_args`-driven path that
// returns OTP's `{ok, [[Value, ...]]}` shape for command-line flags.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// InitArgs plumbing: command-line flags read back through
// init:get_argument/1.
//
// Pins the OTP shapes:
// - present single-value: `{ok, [["foo"]]}` for `-progname foo`.
// - present multi-value: each occurrence is its own inner list.
// - present boolean: `{ok, [[]]}` (one occurrence, no args).
// - absent: atom `error` (matches the `-user`-not-passed path that
//   `peer:supervision_child_spec/0` relies on).
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// init:get_argument(user) -- -user flag wins over synthesised default.
//
// peer.erl passes `-user peer`; peer:supervision_child_spec/0 calls
// `init:get_argument(user)` and matches `{ok, [["peer"]]}`. When no
// `-user` flag is in init_args, the arm falls back to the DREAM default
// `{ok, [["dreamvm_user_io"]]}` so user_sup:check_flags/3 sees
// `{user, ["dreamvm_user_io"]}` and calls `dreamvm_user_io:start/0`.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Interactive-shell gate: when `InitArgs::interactive_shell` is true and
// no explicit `-user` flag was passed, drop the synthesised
// `dreamvm_user_io` answer so `user_sup:check_flags/3` falls through to
// `{user_drv, start, []}` -- the real OTP shell stack on top of
// `prim_tty`. See `docs/design/observability/interactive-erl-shell.md`.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// net_kernel:longnames/0 -- dispatch_net_kernel unit tests.
//
// OTP semantics:
//   -name  present -> true
//   -sname present -> false
//   neither        -> ignored
// -----------------------------------------------------------------------

// Direct unit calls still observe a genuine isolated VM registry. Runtime
// dispatch installs this context through the scheduler's ordinary slot.
fn dispatch_test_net_kernel(
    function: &str,
    arity: u32,
    init_args: Option<&InitArgs>,
) -> Option<erly_symbols::Atom> {
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    dreamvm_bif_erlang::set_current_vm(Arc::new(
        dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock"),
    ));
    dispatch_net_kernel(function, arity, init_args)
}

#[test]
fn net_kernel_longnames_returns_true_when_name_flag_present() {
    // -name foo@host.example.com -> long names.
    let init_args = InitArgs::from_pairs(vec![(
        "-name".to_string(),
        vec!["foo@host.example.com".to_string()],
    )]);
    let result = dispatch_test_net_kernel("longnames", 0, Some(&init_args)).expect("Some(...)");
    assert_eq!(result.as_str(), "true");
}

#[test]
fn net_kernel_longnames_returns_false_when_sname_flag_present() {
    // -sname foo -> short names.
    let init_args = InitArgs::from_pairs(vec![("-sname".to_string(), vec!["foo".to_string()])]);
    let result = dispatch_test_net_kernel("longnames", 0, Some(&init_args)).expect("Some(...)");
    assert_eq!(result.as_str(), "false");
}

#[test]
fn net_kernel_longnames_prefers_sname_when_both_raw_flags_are_present() {
    for pairs in [
        vec![
            ("-name", vec!["long@host.example".to_owned()]),
            ("-sname", vec!["short".to_owned()]),
        ],
        vec![
            ("-sname", vec!["short".to_owned()]),
            ("-name", vec!["long@host.example".to_owned()]),
        ],
    ] {
        let init_args = InitArgs::from_pairs(pairs);
        let result = dispatch_test_net_kernel("longnames", 0, Some(&init_args))
            .expect("net_kernel:longnames/0 intercept");
        assert_eq!(result.as_str(), "false");
    }
}

#[test]
fn net_kernel_longnames_uses_typed_mode_when_public_flag_is_withheld() {
    for (mode, expected) in [
        (dreamvm_config::NodeNameMode::Long, "true"),
        (dreamvm_config::NodeNameMode::Short, "false"),
    ] {
        let init_args = InitArgs::new().with_node_name_mode(Some(mode));
        let result = dispatch_test_net_kernel("longnames", 0, Some(&init_args))
            .expect("net_kernel:longnames/0 intercept");
        assert_eq!(result.as_str(), expected);
    }
}

#[test]
fn net_kernel_longnames_returns_ignored_when_neither_flag_present() {
    // No -name/-sname: non-distributed node.
    let init_args = InitArgs::new();
    let result = dispatch_test_net_kernel("longnames", 0, Some(&init_args)).expect("Some(...)");
    assert_eq!(result.as_str(), "ignored");
}

#[test]
fn net_kernel_longnames_returns_ignored_when_no_init_args() {
    // None init_args (unit-test paths with no CLI context).
    let result = dispatch_test_net_kernel("longnames", 0, None).expect("Some(...)");
    assert_eq!(result.as_str(), "ignored");
}

#[test]
fn net_kernel_unknown_function_falls_through() {
    // Unrecognised function names return None so autoload + undef fires.
    let init_args = InitArgs::new();
    let result = dispatch_test_net_kernel("get_state", 0, Some(&init_args));
    assert!(
        result.is_none(),
        "unrecognised net_kernel call must fall through"
    );
}

// init:stop/{0,1} + init:reboot/0 intercept -- dispatch_init unit tests.
//
// These call `dispatch_init` (the private module-level function) directly by
// constructing a minimal `ProcessImpl` with the required args in x_regs and a
// `ProcessBifCtx` whose `halt_request` slot we inspect after the call.
//
// Return type: `(Option<Result<Term, Exception>>, Option<i32>)`.
//   - `Some(Ok(term))` = intercepted, returned term.
//   - `Some(Err(exc))` = intercepted, raised exception (e.g. badarg).
//   - `None` = not intercepted (fell through).
//   - `Option<i32>` = halt code set during the call (None = not set).

thread_local! {
    static LOADED_RESOURCE_ROUTE_OBSERVATION:
        std::cell::RefCell<Option<dreamvm_resources::LoadedResourceCallCapability>> =
            const { std::cell::RefCell::new(None) };
    static LOADED_RESOURCE_ROUTE_INVOCATIONS: std::cell::Cell<u32> =
        const { std::cell::Cell::new(0) };
    static LOADED_RESOURCE_LOCK_PROBE:
        std::cell::RefCell<Option<Arc<Mutex<dreamvm_code_server::CodeServer>>>> =
            const { std::cell::RefCell::new(None) };
    static RETAINED_RUSTLER_ROUTE_RESOURCES:
        std::cell::RefCell<Vec<rustler::ResourceArc<RustlerRouteResource>>> =
            const { std::cell::RefCell::new(Vec::new()) };
}

fn observe_loaded_resource_route() {
    LOADED_RESOURCE_ROUTE_INVOCATIONS.with(|invocations| {
        invocations.set(invocations.get().saturating_add(1));
    });
    LOADED_RESOURCE_ROUTE_OBSERVATION.with(|observation| {
        observation.replace(dreamvm_resources::current_loaded_resource_call());
    });
    let lock_probe = LOADED_RESOURCE_LOCK_PROBE.with(|probe| probe.borrow().clone());
    if let Some(code_server) = lock_probe {
        assert!(
            code_server.try_lock().is_ok(),
            "the code-server lock must be released before a Rustler body runs"
        );
    }
}

/// Abandoning a failed transaction must release its Rustler authority
/// before the replacement exception can enter an ordinary catch body.
#[cfg(target_pointer_width = "64")]
#[test]
fn transaction_failure_retires_original_rustler_call() {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let providers = ProcessBifTable::new();
    let index = providers
        .lookup(__DREAM_RUSTLER_MODULE, "rustler_activation_normal_probe", 0)
        .and_then(|index| providers.selected_index(index))
        .expect("the original linked Rustler probe is selected");
    let selected = providers.rustler_call(index.slot()).unwrap();
    let module = activated_empty_test_module(
        "abandoned_rustler_call",
        vec![Instruction::Return],
        dreamvm_ir::LabelOffsets::new(),
    );
    for waiting_worker in [false, true] {
        let mut process = make_process();
        let resources = Arc::new(
            dreamvm_resources::NativeResourceSet::default().bind_to_domain(
                Arc::new(dreamvm_resources::NativeResourceDomain::new()),
                __DREAM_RUSTLER_MODULE,
            ),
        );
        let capability = dreamvm_resources::LoadedResourceCallCapability::new(
            __DREAM_RUSTLER_MODULE,
            Arc::clone(&resources),
            dreamvm_term::VmIdentityDomain::new(),
        );
        let (call, invocation, reply) = {
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, None);
            let owner = dispatcher.cur_module.owner().dispatch_borrow();
            let call = dispatcher
                .process
                .prepare_direct_process_bif_call(
                    index,
                    ResidentStatelessBifSite::Bif,
                    Register::X(0),
                    Label::NO_FAIL,
                    false,
                    owner.shared_dispatch_borrow(),
                    0,
                )
                .unwrap();
            dispatcher
                .process
                .prepare_resident_rustler_call(&call, &owner, selected, capability)
                .unwrap();
            dispatcher.save_dispatch_module();
            let (invocation, reply) = if waiting_worker {
                let invocation = dispatcher
                    .process
                    .take_resident_rustler_call_invocation(&call)
                    .unwrap();
                let (reply, receipt) = std::sync::mpsc::channel();
                dispatcher
                    .process
                    .install_resident_rustler_call_worker(&call, invocation.generation, receipt)
                    .unwrap();
                (Some(invocation), Some(reply))
            } else {
                (None, None)
            };
            (call, invocation, reply)
        };
        assert_eq!(
            Arc::strong_count(&resources),
            if waiting_worker { 3 } else { 2 }
        );
        let original_ip = process.ip;
        let nil = process.nil_word;
        let exception = dreamvm_error::ResidentExceptionInstallMetadata::resume_system_limit()
            .finish_owner_minted_value(nil, nil);
        process.finish_resident_transaction_failure(exception);
        assert!(process.cold.resident_rustler_call.is_none());
        assert!(process.exception.is_some());
        assert_eq!(process.ip, original_ip);
        assert_eq!(
            Arc::strong_count(&resources),
            if waiting_worker { 2 } else { 1 }
        );
        if let (Some(invocation), Some(reply)) = (invocation, reply) {
            // The detached invocation still owns its packet. This custody
            // unit does not execute or schedule a dirty callback body.
            let completion = ResidentRustlerCallCompletion::Callback {
                invocation,
                outcome: dreamvm_bif_traits::NifCallOutcome::BadArg,
            };
            contain_inline_owned_drop(
                reply
                    .send(Some(completion))
                    .expect_err("the abandoned caller receipt is closed"),
            );
            assert_eq!(Arc::strong_count(&resources), 1);
        }
        drop(call);
        process.exception = None;
    }
}

#[rustler::nif]
fn rustler_consume_timeslice(env: rustler::Env<'_>, percent: i32) -> bool {
    observe_loaded_resource_route();
    rustler::schedule::consume_timeslice(env, percent)
}

#[rustler::nif]
fn rustler_fallible_consume_timeslice(
    env: rustler::Env<'_>,
    percent: i32,
) -> rustler::NifResult<bool> {
    observe_loaded_resource_route();
    if percent < 0 {
        Err(rustler::Error::RaiseAtom("negative_percent"))
    } else {
        Ok(rustler::schedule::consume_timeslice(env, percent))
    }
}

#[rustler::nif]
fn rustler_activation_normal_probe() -> bool {
    observe_loaded_resource_route();
    true
}

#[rustler::nif(schedule = "DirtyCpu")]
fn rustler_activation_dirty_probe() -> bool {
    true
}

#[rustler::nif]
fn rustler_route_resource_new(value: i64) -> rustler::ResourceArc<RustlerRouteResource> {
    let resource = rustler::ResourceArc::new(RustlerRouteResource { value });
    RETAINED_RUSTLER_ROUTE_RESOURCES.with(|retained| {
        retained.borrow_mut().push(resource.clone());
    });
    resource
}

#[rustler::nif]
fn rustler_route_resource_read(resource: rustler::ResourceArc<RustlerRouteResource>) -> i64 {
    resource.value
}

#[rustler::nif]
fn rustler_route_resource_return_retained(
    index: usize,
) -> rustler::NifResult<rustler::ResourceArc<RustlerRouteResource>> {
    RETAINED_RUSTLER_ROUTE_RESOURCES
        .with(|retained| retained.borrow().get(index).cloned())
        .ok_or(rustler::Error::BadArg)
}

/// Process-BIF wrapper policy marks only the exact Rustler-authored owner;
/// a DREAM-native slot stays independent even in the intercepted module.
#[test]
fn wrapper_dispatch_table_remains_authoritative_without_a_code_server() {
    use dreamvm_process::{ProcessTable, SpawnOpts};

    let atom_table = Arc::new(make_atom_table());
    let bif_table = BifTable::new();
    let process_bif_table = ProcessBifTable::new();
    let target_name = atom_table.intern("prim_tty").unwrap();
    let target = activate_test_module(
        portable_empty_module(
            target_name.atom().clone(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        ),
        &atom_table,
    );
    let driver_name = atom_table.intern("wrapper_no_code_server_driver").unwrap();
    let driver = activate_test_module(
        portable_empty_module(
            driver_name.atom().clone(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        ),
        &atom_table,
    );
    let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
    let mut admission = process_table
        .reserve_direct_process(SpawnOpts::default())
        .expect("private exact table admission");
    let pid = admission.pid().clone();
    let mut process =
        admission.with_initial_term_scope(|scope| Process::new_in_term_scope(pid, scope));
    admission.publish(&mut process_table);
    let bif_services = crate::resident::lexical::TestBifServices::new();
    let mut ctx = ProcessBifCtx::for_test(
        &mut process_table,
        &process_bif_table,
        &atom_table,
        &bif_services,
    );
    let module_table = ModuleDispatchTable::default()
        .try_insert_modules(&[(target_name, target)])
        .expect("test dispatch bucket allocation");
    let module_table = Arc::new(module_table);
    ctx.module_table = Some(&module_table);
    ctx.code_server = None;

    let dispatcher = test_dispatcher(&mut process, &driver, &bif_table, Some(&mut ctx));
    let bif = bif_table
        .lookup("prim_tty", "isatty", 1)
        .expect("static prim_tty wrapper BIF");
    assert!(
        dispatcher
            .native_target_needs_autoload("prim_tty", "isatty", 1, Some(bif), None)
            .is_none()
    );
}

#[test]
fn dispatch_snapshot_retains_replaced_owner_until_old_reader_releases_it() {
    let atom_table = Arc::new(make_atom_table());
    let module_key = atom_table.intern("dispatch_snapshot_retirement").unwrap();
    let old_owner = activate_test_module(
        portable_empty_module(
            module_key.atom().clone(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        ),
        &atom_table,
    );
    let old_owner_weak = Arc::downgrade(&old_owner);
    let old_snapshot = Arc::new(
        ModuleDispatchTable::default()
            .try_insert_modules(&[(module_key.clone(), Arc::clone(&old_owner))])
            .expect("initial dispatch bucket allocation"),
    );
    let replacement = activate_test_module(
        portable_empty_module(
            module_key.atom().clone(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        ),
        &atom_table,
    );
    let current_snapshot = Arc::new(
        old_snapshot
            .try_insert_modules(&[(module_key.clone(), Arc::clone(&replacement))])
            .expect("replacement dispatch bucket allocation"),
    );

    drop(old_owner);
    let retained = old_owner_weak
        .upgrade()
        .expect("the old reader retains its exact dispatch owner");
    assert!(Arc::ptr_eq(
        old_snapshot.get(&module_key).unwrap(),
        &retained
    ));
    assert!(Arc::ptr_eq(
        current_snapshot.get(&module_key).unwrap(),
        &replacement
    ));
    drop(retained);

    drop(old_snapshot);
    assert!(old_owner_weak.upgrade().is_none());
}

// These test-only registrations land in this test binary's inventories, so
// `ProcessBifTable::new()` sees them without adding test MFAs to production.

// NIF-1: prove the `Env` verbs route through `ProcessImpl`'s `BifProcess`
// impl into the real `ProcessTable` -- not just the borrow-structure the
// prototype compile-proved, but the end-to-end wiring (self-identity, the
// `link` verb, and `monitor`'s ref-mint + table insert).

// The env.send name-resolution parity fix (known-issues register): an
// UNREGISTERED atom dest is badarg exactly as `RegName ! Msg` raises on
// BEAM; a REGISTERED name delivers; a DEAD PID stays a silent Ok (BEAM's
// one sanctioned silence). Before the fix the native seam returned Ok for
// all three -- a native sender could not observe a misspelled name.

// C6 (seq_trace): the native `env.send` seam emits the seq_trace SEND event
// with the caller's ambient token -- the same `{seq_trace, Label, {send,
// {Lastcnt, Serial}, Sender, Receiver, Msg}}` event `op_send` and the
// `erlang:send/2,3` BIF emit -- so a native send is indistinguishable from a
// BEAM send to a system seq tracer (token propagates AND the event fires).

// C6 (dist wraps): a native `env.send` to a remote `{Name, Node}` or a
// remote pid routes into the distribution send queue -- the SAME
// `deliver_send` seam a BEAM `!` funnels through -- so remote send works for
// native processes with no extra wiring. The routing already exists at
// `deliver_send_prio`; this proves the native `Env` reaches it.

// C6 (dist wraps): the native `env.monitor_name` verb accepts only a remote
// `{Name, Node}` target -- a non-tuple or a local-node target is badarg, and
// a well-formed remote target routes to the shared monitor/2 remote-arm setup
// (rejected NOT_ALIVE here since distribution is not started in this harness).

// C7: the `monitor_nodes` Env verb routes through `ProcessImpl` to arm the
// node-topology subscription flag + the native NODES classifier bit on the
// real process, and returns the connected-node snapshot read from the VM
// node pool (subscribe-then-snapshot).

// C7: the `trap_signal` Env verb routes through `ProcessImpl` to arm the
// SIGNALS classifier bit, record the process as a subscriber of the signal,
// and request that the scheduler arm the OS watcher.

// OTP: init:stop(atom) -> badarg.
// OTP source: init.erl stop/1 -- only integer and list are accepted;
// the catch-all clause raises erlang:error(badarg).

// OTP: init:stop("reason") with a valid bytelist (all bytes 0..=255) ->
// halt(Status) -> ERTS_DUMP_EXIT -> exit(1).
// DREAM logs the slogan to stderr and exits with code 1 (matching ERTS).
// OTP source: init.erl stop/1, is_bytelist/1; bif.c:4376 ERTS_DUMP_EXIT;
// erl_init.c:2738 ERTS_EXIT_AFTER_DUMP(1).

// OTP: init:stop("reason") with bytes all 0..=255 (latin-1 high byte) ->
// valid bytelist; same as above.

// OTP: init:stop(List) where List contains a codepoint > 255 -> badarg.
// OTP source: init.erl is_bytelist/1 -- `B >= 0, B < 256` guard.

// OTP: init:stop(<<"binary">>) -> badarg (binary is not a list or integer).
// OTP source: init.erl stop/1 catch-all.

// OTP: init:stop({error, reason}) -> badarg (tuple is not a list or integer).
// OTP source: init.erl stop/1 catch-all.

// init:script_id/0 -- CT startup unblock (B2).
//
// Verifies that `dispatch_init` intercepts `script_id/0` and returns
// `{dream, "29"}`, matching the `{_, OtpRelease}` shape that
// `test_server:init_target_info/0` pattern-matches on.
//
// OTP source: `erts/preloaded/src/init.erl:400-403` (script_id/0 spec).
// Boot script shape: `{script, {"Erlang/OTP", "29"}, [...]}` from
// `erts/preloaded/src/init.erl:1292`.

// -----------------------------------------------------------------------
// init:get_plain_arguments/0 -- dispatch_init unit tests.
//
// OTP contract (`erts/preloaded/src/init.erl:344-347`):
//   - Returns `[]` when no `-extra` flag was given.
//   - Returns a list of charlists (strings) when `-extra` was present.
//
// The intercept reads `InitArgs::plain_arguments` and builds
// `[[char()]]`. The `call_dispatch_init_with_init_args` helper below
// mirrors `call_dispatch_init_with_halt` but accepts an explicit
// `InitArgs` so tests can supply different plain_args.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// derive_otp_root_from_code_path -- the OTP-layout root detector. Pins
// that `-pa` overrides which do NOT match the OTP layout are skipped
// rather than fed back as a wrong root (the iter-31 regression risk).
// -----------------------------------------------------------------------

#[test]
fn derive_otp_root_handles_otp_layout() {
    use dreamvm_code_server::CodePath;
    use std::path::PathBuf;
    let cp = CodePath::from_dirs(vec![PathBuf::from("/opt/otp/lib/kernel-10.5/ebin")]);
    assert_eq!(
        derive_otp_root_from_code_path(&cp).as_deref(),
        Some("/opt/otp")
    );
}

#[test]
fn derive_otp_root_skips_non_otp_first_entry() {
    // A `-pa /tmp/myapp/ebin` prepend would derive `/tmp` under the
    // first-entry-only sample. The robust path skips the non-OTP entry
    // and picks the first OTP-layout one further in the path.
    use dreamvm_code_server::CodePath;
    use std::path::PathBuf;
    let cp = CodePath::from_dirs(vec![
        PathBuf::from("/tmp/myapp/ebin"),
        PathBuf::from("/opt/otp/lib/kernel-10.5/ebin"),
    ]);
    assert_eq!(
        derive_otp_root_from_code_path(&cp).as_deref(),
        Some("/opt/otp")
    );
}

#[test]
fn derive_otp_root_returns_none_for_empty_path() {
    use dreamvm_code_server::CodePath;
    let cp = CodePath::new();
    assert_eq!(derive_otp_root_from_code_path(&cp), None);
}

#[test]
fn derive_otp_root_returns_none_when_no_lib_layout() {
    // No entry has `lib` as the great-grandparent's filename.
    use dreamvm_code_server::CodePath;
    use std::path::PathBuf;
    let cp = CodePath::from_dirs(vec![
        PathBuf::from("/tmp/foo/ebin"),
        PathBuf::from("/home/user/proj/ebin"),
    ]);
    assert_eq!(derive_otp_root_from_code_path(&cp), None);
}

#[test]
fn debugger_breakpoint_commit_invalidates_existing_callable_epoch() {
    struct Restore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = Restore(dreamvm_bif_erlang::snapshot_current_vm());
    dreamvm_bif_erlang::set_current_vm(Arc::new(
        dreamvm_bif_erlang::VmRegistries::new().expect("actual independent VM registry"),
    ));
    let epoch = CodeLoadEpoch::new();
    let original = epoch.shared_atomic();
    assert!(std::ptr::eq(epoch.as_atomic(), original.as_ref()));
    let module = erly_symbols::Atom::known("jit_callext_b");
    let verdict = |install, count| ErlDebuggerBreakpointVerdict::MatchCount {
        module: module.clone(),
        install,
        count,
    };
    let prepared = epoch.load();
    let module_epoch = std::sync::atomic::AtomicU64::new(0);
    assert!(!dreamvm_bif_erlang::breakpoint::any_breakpoint_active());
    verdict(true, 0).commit(epoch.as_atomic(), Some(&module_epoch));
    assert_eq!(epoch.load(), prepared, "no matching code changes no policy");
    assert_eq!(module_epoch.load(std::sync::atomic::Ordering::Acquire), 0);
    verdict(true, 1).commit(epoch.as_atomic(), Some(&module_epoch));
    assert!(dreamvm_bif_erlang::breakpoint::is_interpreted(&module));
    assert_ne!(
        original.load(std::sync::atomic::Ordering::Acquire),
        prepared,
        "a policy install invalidates an already prepared native observation"
    );
    assert_ne!(
        module_epoch.load(std::sync::atomic::Ordering::Acquire),
        0,
        "a policy install also invalidates the module's scoped epoch"
    );
    let installed = epoch.load();
    let installed_mod = module_epoch.load(std::sync::atomic::Ordering::Acquire);
    verdict(true, 1).commit(epoch.as_atomic(), Some(&module_epoch));
    assert_eq!(
        epoch.load(),
        installed,
        "idempotent install changes no policy"
    );
    assert_eq!(
        module_epoch.load(std::sync::atomic::Ordering::Acquire),
        installed_mod
    );
    verdict(false, 1).commit(epoch.as_atomic(), Some(&module_epoch));
    assert!(!dreamvm_bif_erlang::breakpoint::any_breakpoint_active());
    assert_ne!(
        epoch.load(),
        installed,
        "clear also invalidates old observations"
    );
    assert_ne!(
        module_epoch.load(std::sync::atomic::Ordering::Acquire),
        installed_mod,
        "clear also invalidates the module's scoped epoch"
    );
    let cleared = epoch.load();
    let cleared_mod = module_epoch.load(std::sync::atomic::Ordering::Acquire);
    verdict(false, 1).commit(epoch.as_atomic(), Some(&module_epoch));
    assert_eq!(epoch.load(), cleared, "absent removal changes no policy");
    assert_eq!(
        module_epoch.load(std::sync::atomic::Ordering::Acquire),
        cleared_mod
    );
}

fn lower_test_module(bytes: &[u8], bif_table: &BifTable) -> DreamModule {
    let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
    lower(&module_repr, bif_table).expect("lower must succeed")
}

#[cfg(not(target_pointer_width = "64"))]
fn activate_test_module(
    module: DreamModule,
    atoms: &Arc<AtomTable>,
) -> Arc<ActivatedExecutionModule> {
    dreamvm_code_server::CodeServer::new(dreamvm_term::VmIdentityDomain::new(), Arc::clone(atoms))
        .activate_default_direct(Arc::new(module))
        .expect("test module activates in its exact VM")
}

struct TestCodeActivation {
    server: Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    #[cfg(target_pointer_width = "64")]
    lease: dreamvm_term::SchedulerTermLease,
    #[cfg(target_pointer_width = "64")]
    _term_owner: dreamvm_term::TermDomainOwner,
    #[cfg(target_pointer_width = "64")]
    _runtime_owner: dreamvm_term::VmIdentityRuntimeOwner,
}

impl TestCodeActivation {
    fn new(atoms: Arc<AtomTable>) -> Self {
        let vm = dreamvm_term::VmIdentityDomain::new();
        #[cfg(target_pointer_width = "64")]
        {
            let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(vm.clone());
            let (term_owner, lease) = runtime_owner
                .claim_term_domain_owner()
                .expect("one test VM claims one term domain");
            Self {
                server: Arc::new(std::sync::Mutex::new(dreamvm_code_server::CodeServer::new(
                    vm, atoms,
                ))),
                lease,
                _term_owner: term_owner,
                _runtime_owner: runtime_owner,
            }
        }
        #[cfg(not(target_pointer_width = "64"))]
        {
            Self {
                server: Arc::new(std::sync::Mutex::new(dreamvm_code_server::CodeServer::new(
                    vm, atoms,
                ))),
            }
        }
    }

    fn publish(
        &mut self,
        module: Arc<DreamModule>,
        info: dreamvm_loader::LoadedModuleInfo,
        source: Option<dreamvm_code_server::LoadedFilename>,
    ) -> Arc<ActivatedExecutionModule> {
        let name = info.name.clone();
        let mut server = self.server.lock().expect("test code server lock");
        let dreamvm_code_server::CodePermissionAdmission::Acquired(permission) =
            server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
        else {
            panic!("test publication must acquire mutation permission");
        };
        #[cfg(target_pointer_width = "64")]
        let published = {
            let mut claim = server
                .reserve_module_activation(module, info, source)
                .expect("test module activation reserves");
            claim
                .prepare_activation(&self.lease)
                .expect("test module activates in its exact VM");
            let prepared = claim
                .into_prepared()
                .expect("activated test module is allocation-complete");
            let mut token = Some(
                server
                    .stage_activated(prepared)
                    .expect("activated test module stages"),
            );
            server
                .commit_staged_module(&permission, &mut token)
                .expect("activated test module commits");
            server
                .acquire_current_for_dispatch(&name)
                .expect("committed test module is current")
        };
        #[cfg(not(target_pointer_width = "64"))]
        let published = {
            let mut token = Some(
                server
                    .stage_module(module, info, source)
                    .expect("test module stages"),
            );
            server
                .commit_staged_module(&permission, &mut token)
                .expect("test module commits");
            server
                .acquire_current_for_dispatch(&name)
                .expect("committed test module is current")
        };
        drop(server);
        permission
            .release()
            .expect("retire fixture permission outside the code guard");
        published
    }
}

#[cfg(target_pointer_width = "64")]
fn activate_test_module(
    module: DreamModule,
    atoms: &Arc<AtomTable>,
) -> Arc<ActivatedExecutionModule> {
    let info = dreamvm_loader::LoadedModuleInfo {
        name: module.module_name().clone(),
        md5: [0; 16],
        on_load: None,
    };
    let mut activation = TestCodeActivation::new(Arc::clone(atoms));
    activation.publish(Arc::new(module), info, None)
}

/// Make a test Pid.
fn test_pid() -> Pid {
    dreamvm_term::VmIdentityDomain::new()
        .mint_pid(0, 0)
        .expect("test pid")
}

fn test_dispatch_borrow(module: &Arc<ActivatedExecutionModule>) -> ExecutionModuleDispatchBorrow {
    ExecutionModuleOwner::activated(Arc::clone(module)).dispatch_borrow()
}

// Preserve the production move-only handoff without a new allocation.
#[allow(clippy::result_large_err)]
fn run(
    process: &mut Process,
    module: &Arc<ActivatedExecutionModule>,
    bif_table: &BifTable,
    proc_ctx: Option<&mut ProcessBifCtx<'_, '_>>,
) -> Result<ProcessWord, InterpError> {
    if process.dispatch_module.is_none() {
        process.seed_activated_dispatch_module(module);
    }
    super::run(process, module.as_ref(), bif_table, proc_ctx)
}

fn test_dispatcher<'a, 'ctx, 'term_scope>(
    process: &'a mut ProcessImpl,
    module: &Arc<ActivatedExecutionModule>,
    bif_table: &'a BifTable,
    proc_ctx: Option<&'a mut ProcessBifCtx<'ctx, 'term_scope>>,
) -> super::Dispatcher<'a, 'ctx, 'term_scope> {
    if process.dispatch_module.is_none() {
        process.seed_activated_dispatch_module(module);
    }
    super::Dispatcher::new(process, module.as_ref(), bif_table, proc_ctx)
}

// Preserve the production move-only handoff without a new allocation.
#[allow(clippy::result_large_err)]
fn dispatch_loop(
    process: &mut ProcessImpl,
    module: &Arc<ActivatedExecutionModule>,
    bif_table: &BifTable,
    proc_ctx: Option<&mut ProcessBifCtx<'_, '_>>,
    preemptible: bool,
) -> Result<ProcessWord, InterpError> {
    if process.dispatch_module.is_none() {
        process.seed_activated_dispatch_module(module);
    }
    super::dispatch_loop(process, module.as_ref(), bif_table, proc_ctx, preemptible)
}

// -----------------------------------------------------------------------
// Constructed-input unit tests: opcode-level coverage
// -----------------------------------------------------------------------

/// Build a minimal DreamModule from an instruction list (no functions).
fn minimal_module(instructions: Vec<Instruction>) -> Arc<ActivatedExecutionModule> {
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    activated_empty_test_module("test", instructions, label_offsets)
}

#[cfg(target_pointer_width = "64")]
#[test]
fn raw_cursor_cancellation_retires_deleted_table_resources_after_scope() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct CursorResource {
        drops: Arc<AtomicUsize>,
        in_scope: Arc<AtomicBool>,
        dropped_in_scope: Arc<AtomicBool>,
    }
    impl Drop for CursorResource {
        fn drop(&mut self) {
            self.dropped_in_scope
                .store(self.in_scope.load(Ordering::SeqCst), Ordering::SeqCst);
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl dreamvm_term::ErasedResource for CursorResource {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("arith"),
        &BifTable::new(),
    );
    let name = portable.module_name().clone();
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let pid = domain.mint_pid(1, 0).unwrap();
    let registry = Arc::new(ResidentEtsRegistry::new(domain));
    let prepared = registry
        .prepare_create(dreamvm_ets::ResidentEtsCreateRequest::new(
            erly_symbols::Atom::known("raw_cursor_resource"),
            pid.clone(),
            dreamvm_ets::ResidentEtsCreateOptions::default(),
        ))
        .unwrap_or_else(|_| panic!("same-VM table admission"));
    let table = registry
        .commit_create(prepared)
        .unwrap_or_else(|_| panic!("indexed table publication"));
    let drops = Arc::new(AtomicUsize::new(0));
    let in_scope = Arc::new(AtomicBool::new(false));
    let dropped_in_scope = Arc::new(AtomicBool::new(false));
    let resource = dreamvm_term::ResourceRef::from_erased(
        Arc::new(CursorResource {
            drops: Arc::clone(&drops),
            in_scope: Arc::clone(&in_scope),
            dropped_in_scope: Arc::clone(&dropped_in_scope),
        }),
        "raw_cursor_resource",
    );
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let key = builder.small(1)?;
        let resource = builder.resource(resource)?;
        let row = builder.tuple(&[key, resource])?;
        builder.select_result(row)
    })
    .unwrap();
    let (row, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        &activation.lease,
        plan,
        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    let hash = table.hash().unwrap();
    let mutation = hash
        .snapshot()
        .query(1)
        .unwrap()
        .prepare_missing_insert(
            dreamvm_term::OwnedTerm::portable_small(1).unwrap(),
            vec![row],
            0,
        )
        .unwrap_or_else(|_| panic!("one complete resource row prepares"));
    hash.commit(mutation)
        .unwrap_or_else(|_| panic!("one resource row publishes"));

    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&activation.lease).unwrap();
    let mut process = heap.with_term_scope(|scope| Process::new_in_term_scope(pid, scope));
    process.seed_activated_dispatch_module(&module);
    let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
    process
        .begin_ets_settlement(
            owner,
            ResidentEtsOperation::RawNext,
            2,
            Arc::clone(&registry),
        )
        .unwrap();
    *process.resident_ets.as_mut().unwrap().stage = ResidentEtsStage::RawKeys {
        cursor: table.begin_raw_keys(false).unwrap(),
        ordered: false,
        seen_anchor: false,
        candidate_live: true,
    };
    let delete = registry
        .prepare_delete(Arc::clone(&table))
        .unwrap_or_else(|_| panic!("exact table deletion prepares"));
    let removed = registry
        .commit_delete(delete)
        .unwrap_or_else(|_| panic!("exact table deletion commits"));
    drop(removed);
    drop(table);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        0,
        "cursor retains the final resource row"
    );
    let request = process.ets_request().unwrap();
    in_scope.store(true, Ordering::SeqCst);
    let retirement = heap.with_term_scope(|_scope| {
        process.abort_ets_settlement(request).unwrap();
        let retirement = process
            .take_ets_clear_retirement()
            .expect("cancelled raw cursor enters existing receipt");
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "cancellation cannot retire sources under the term scope"
        );
        retirement
    });
    in_scope.store(false, Ordering::SeqCst);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    retirement.retire().unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(!dropped_in_scope.load(Ordering::SeqCst));
    assert!(process.take_ets_clear_retirement().is_none());
}

static NATIVE_RETIREMENT_IN_SCOPE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static NATIVE_RETIREMENT_PAYLOAD_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static NATIVE_RETIREMENT_BODY_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

static NATIVE_REGISTRY_OWNER_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct NativeRegistryProgram {
    panics: bool,
}
impl dreamvm_trace::registry::SelectedTraceMatchProgram for NativeRegistryProgram {
    fn into_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
        self
    }
    fn source_for_trace_info(&self) -> OwnedTerm {
        OwnedTerm::portable_nil()
    }
}
impl Drop for NativeRegistryProgram {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        assert!(!NATIVE_RETIREMENT_IN_SCOPE.load(Ordering::SeqCst));
        NATIVE_REGISTRY_OWNER_DROPS.fetch_add(1, Ordering::SeqCst);
        if self.panics {
            panic!("registry program retirement incident");
        }
    }
}

static NATIVE_SESSION_PIN_DROPS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct NativeSessionPinCapture;
impl Drop for NativeSessionPinCapture {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        assert!(!NATIVE_RETIREMENT_IN_SCOPE.load(Ordering::SeqCst));
        NATIVE_SESSION_PIN_DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

struct NativeRetirementPayload;
impl Drop for NativeRetirementPayload {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        assert!(!NATIVE_RETIREMENT_IN_SCOPE.load(Ordering::SeqCst));
        NATIVE_RETIREMENT_PAYLOAD_DROPS.fetch_add(1, Ordering::SeqCst);
        panic!("secondary native incident destructor");
    }
}

#[dreamvm_bif_macro::bif(
    module = "native_retirement_probe",
    name = "accepted",
    arity = 0,
    cost = 1,
    capability = "native-retirement-probe"
)]
fn accepted_native_retirement_probe<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use std::sync::atomic::Ordering;
    struct Owner;
    impl Drop for Owner {
        fn drop(&mut self) {
            std::panic::panic_any(NativeRetirementPayload);
        }
    }
    NATIVE_RETIREMENT_BODY_CALLS.fetch_add(1, Ordering::SeqCst);
    call.prepare_trace_session_retirement()
        .expect("row custody admitted before effect");
    let identity =
        dreamvm_trace::registry::SelectedTraceSessionIdentity::mint(Atom::known("session"))
            .expect("test session identity");
    let reference = dreamvm_term::Ref::external(
        erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[identity.id() as u32]).unwrap(),
    );
    let capture = NativeSessionPinCapture;
    let handle = dreamvm_trace::registry::SelectedTraceSessionHandle::new(
        identity,
        reference,
        dreamvm_trace::registry::SelectedSessionTracer::Undefined,
        move |_| {
            let _original_capture = &capture;
            assert!(!NATIVE_RETIREMENT_IN_SCOPE.load(Ordering::SeqCst));
            NATIVE_SESSION_PIN_DROPS.fetch_add(1, Ordering::SeqCst);
            panic!("session last-owner callback incident");
        },
    );
    handle.arm_after_publish();
    let weak = Arc::downgrade(&handle);
    call.retain_trace_session_handle_with(|| weak.upgrade())
        .expect("pin custody validates before upgrade");
    drop(handle);
    assert_eq!(NATIVE_SESSION_PIN_DROPS.load(Ordering::SeqCst), 0);
    let mut upgraded_again = false;
    assert_eq!(
        call.retain_trace_session_handle_with(|| {
            upgraded_again = true;
            weak.upgrade()
        }),
        Err(NativeCallBackendRejection::Invariant)
    );
    assert!(!upgraded_again);
    let mut registry = dreamvm_trace::registry::TraceRegistry::default();
    registry.send_tracing.match_spec =
        Some(dreamvm_trace::registry::SelectedTraceMatchProgramRef::new(
            Arc::new(NativeRegistryProgram { panics: true }),
        ));
    registry.recv_tracing.match_spec =
        Some(dreamvm_trace::registry::SelectedTraceMatchProgramRef::new(
            Arc::new(NativeRegistryProgram { panics: false }),
        ));
    let outcome = call
        .return_prepared_atom(args, Atom::known("ok"))
        .expect("accepted terminal preadmitted");
    call.retain_trace_session_retirement_with(|| Some(registry))
        .expect("validated original row transfers without allocation");
    let mut removed_again = false;
    assert_eq!(
        call.retain_trace_session_retirement_with(|| {
            removed_again = true;
            None
        }),
        Err(NativeCallBackendRejection::Invariant)
    );
    assert!(!removed_again, "occupied cleanup rejects before removal");
    let incident = std::panic::catch_unwind(|| drop(Owner)).expect_err("source retirement panics");
    match call.retain_retirement_incident(incident) {
        Ok(()) => {}
        Err(dreamvm_bif_traits::NativeCallRetirementIncidentRejection::Unsupported(incident)) => {
            std::panic::resume_unwind(incident)
        }
        Err(dreamvm_bif_traits::NativeCallRetirementIncidentRejection::AlreadyRetained(
            incident,
        )) => contain_inline_owned_drop(incident),
    }
    outcome
}

#[cfg(target_pointer_width = "64")]
#[test]
fn stateless_cancellation_retires_callbacks_and_sources_after_scope() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct ResourceDrop {
        drops: Arc<AtomicUsize>,
        in_scope: Arc<AtomicBool>,
        guarded: Arc<AtomicBool>,
    }
    impl Drop for ResourceDrop {
        fn drop(&mut self) {
            if self.in_scope.load(Ordering::SeqCst) {
                self.guarded.store(true, Ordering::SeqCst);
            }
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl dreamvm_term::ErasedResource for ResourceDrop {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    struct CallbackDrop {
        drops: Arc<AtomicUsize>,
        in_scope: Arc<AtomicBool>,
        guarded: Arc<AtomicBool>,
    }
    impl std::future::Future for CallbackDrop {
        type Output = dreamvm_error::TrapCompletion;
        fn poll(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            std::task::Poll::Pending
        }
    }
    impl Drop for CallbackDrop {
        fn drop(&mut self) {
            if self.in_scope.load(Ordering::SeqCst) {
                self.guarded.store(true, Ordering::SeqCst);
            }
            self.drops.fetch_add(1, Ordering::SeqCst);
            panic!("stateless callback retirement incident");
        }
    }
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::with_capabilities(&["native-retirement-probe"]);
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("arith"), &bifs);
    let name = portable.module_name().clone();
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let pid = domain.mint_pid(1, 0).unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&activation.lease).unwrap();
    let mut process = heap.with_term_scope(|scope| Process::new_in_term_scope(pid, scope));
    process.seed_activated_dispatch_module(&module);
    let original = process.x_regs[0];
    let ip = process.ip;
    let request = match process.reserve_resident_stateless_bif(
        ResidentBifTarget::Stateless(bifs.lookup("erlang", "length", 1).unwrap()),
        ResidentStatelessBifSite::Bif,
        Register::X(0),
        Label::NO_FAIL,
        false,
        process.dispatch_module.as_ref().unwrap().dispatch_borrow(),
        vec![original],
        Vec::new(),
        Vec::new(),
        None,
    ) {
        Err(InterpError::StatelessBifDispatchRequested { request }) => request,
        _ => panic!("one canonical stateless operation is admitted"),
    };
    process.prepare_resident_stateless_bif(&request).unwrap();
    drop(request);
    let lifecycle = InterpreterExecutionRootLifecycle::Running {
        x_extent: 1,
        y_extent: 0,
    };
    assert_eq!(
        process
            .execution_root_counts(lifecycle, false)
            .get(InterpreterExecutionRootRole::ResidentStatelessBif),
        2
    );
    let mut visits = 0;
    process.visit_execution_roots_mut(
        lifecycle,
        |role, _| {
            if role == InterpreterExecutionRootRole::ResidentStatelessBif {
                visits += 1;
            }
        },
        |_, _, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _, _| {},
        |_, _, _, _, _, _| {},
    );
    assert_eq!(visits, 2);
    let in_scope = Arc::new(AtomicBool::new(false));
    let guarded = Arc::new(AtomicBool::new(false));
    let callback_drops = Arc::new(AtomicUsize::new(0));
    let source_drops = Arc::new(AtomicUsize::new(0));
    process
        .gates
        .resident_stateless_bif_mut()
        .as_mut()
        .unwrap()
        .terminal = Some(ResidentStatelessBifTerminal::Trap(Box::pin(CallbackDrop {
        drops: Arc::clone(&callback_drops),
        in_scope: Arc::clone(&in_scope),
        guarded: Arc::clone(&guarded),
    })));
    let resource = dreamvm_term::ResourceRef::from_erased(
        Arc::new(ResourceDrop {
            drops: Arc::clone(&source_drops),
            in_scope: Arc::clone(&in_scope),
            guarded: Arc::clone(&guarded),
        }),
        "stateless_cancel_resource",
    );
    let source_plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let value = builder.resource(resource)?;
        builder.select_result(value)
    })
    .unwrap();
    let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        &activation.lease,
        source_plan,
        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let nil = builder.nil()?;
        builder.select_result(nil)
    })
    .unwrap();
    // A previously retained immutable source shares the canonical receipt.
    // The callback incident must not skip this later source's retirement.
    process.retain_resident_code_mutation_retirement(
        ResidentCodeMutationRetirement::OwnedBuildRecipe(vec![source], plan),
    );
    let retirement = heap.with_term_scope(|_| {
        in_scope.store(true, Ordering::SeqCst);
        let owner = process.gates.resident_stateless_bif_mut().take().unwrap();
        let owner = match owner.try_retire_nonfinal(process.dispatch_module.as_ref().unwrap()) {
            Err(owner) => owner,
            Ok(_) => panic!("a callback-bearing cohort must retain postlease retirement"),
        };
        *process.gates.resident_stateless_bif_mut() = Some(owner);
        let retirement = process.take_resident_nif_init_cancellation().unwrap();
        assert!(process.gates.resident_stateless_bif().is_none());
        assert_eq!(process.ip, ip);
        assert_eq!(process.x_regs[0], original);
        assert_eq!(callback_drops.load(Ordering::SeqCst), 0);
        assert_eq!(source_drops.load(Ordering::SeqCst), 0);
        in_scope.store(false, Ordering::SeqCst);
        retirement
    });
    let incident = retirement
        .retire()
        .expect_err("first callback incident is preserved");
    assert_eq!(
        incident.downcast_ref::<&'static str>(),
        Some(&"stateless callback retirement incident")
    );
    assert_eq!(callback_drops.load(Ordering::SeqCst), 1);
    assert_eq!(source_drops.load(Ordering::SeqCst), 1);
    assert!(!guarded.load(Ordering::SeqCst));
    assert!(process.take_resident_code_mutation_retirement().is_none());
    // A plain completed lexical cohort can release only against the exact
    // durable record. Equal module generations in distinct records decline.
    let request = match process.reserve_resident_stateless_bif(
        ResidentBifTarget::Stateless(bifs.lookup("erlang", "length", 1).unwrap()),
        ResidentStatelessBifSite::Bif,
        Register::X(0),
        Label::NO_FAIL,
        false,
        process.dispatch_module.as_ref().unwrap().dispatch_borrow(),
        vec![original],
        Vec::new(),
        Vec::new(),
        None,
    ) {
        Err(InterpError::StatelessBifDispatchRequested { request }) => request,
        _ => panic!("one plain operation is admitted"),
    };
    process.prepare_resident_stateless_bif(&request).unwrap();
    drop(request);
    let owner = process.gates.resident_stateless_bif_mut().take().unwrap();
    let mismatch = ExecutionModuleOwner::activated(Arc::clone(&module));
    let owner = match owner.try_retire_nonfinal(&mismatch) {
        Err(owner) => owner,
        Ok(_) => panic!("same generation does not substitute for exact record identity"),
    };
    assert_eq!(owner.arguments.len(), 1);
    assert_eq!(owner.arguments[0], original);
    let durable = process.dispatch_module.as_ref().unwrap();
    let record = Arc::downgrade(&durable.record);
    let original_arguments = owner.arguments.as_ptr();
    let mut storage = owner
        .try_retire_nonfinal(durable)
        .unwrap_or_else(|_| panic!("the exact lexical lender admits plain retirement"));
    let arguments = storage
        .take_arguments(1)
        .expect("original argument capacity");
    assert!(
        arguments.is_empty(),
        "vacant custody retains no argument roots"
    );
    assert_eq!(arguments.as_ptr(), original_arguments);
    let (owner, cleanup) = storage
        .into_admission()
        .expect("original vacant storage admits its next operation");
    drop((owner, cleanup, arguments));
    assert!(
        record.upgrade().is_some(),
        "the execution lender retains the record through local drop"
    );
    assert!(process.take_resident_code_mutation_retirement().is_none());
    assert_eq!(process.ip, ip);
    assert_eq!(process.x_regs[0], original);
    // The actual body backend borrows this original cold cohort. A prior
    // trace incident remains first without dropping the new payload under loan.
    for preexisting in [false, true] {
        NATIVE_RETIREMENT_BODY_CALLS.store(0, Ordering::SeqCst);
        NATIVE_REGISTRY_OWNER_DROPS.store(0, Ordering::SeqCst);
        NATIVE_SESSION_PIN_DROPS.store(0, Ordering::SeqCst);
        NATIVE_RETIREMENT_PAYLOAD_DROPS.store(0, Ordering::SeqCst);
        let request = match process.reserve_resident_stateless_bif(
            ResidentBifTarget::Stateless(
                bifs.lookup("native_retirement_probe", "accepted", 0)
                    .unwrap(),
            ),
            ResidentStatelessBifSite::Bif,
            Register::X(0),
            Label::NO_FAIL,
            false,
            process.dispatch_module.as_ref().unwrap().dispatch_borrow(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => request,
            _ => panic!("original native operation admitted"),
        };
        let target = process.prepare_resident_stateless_bif(&request).unwrap();
        if preexisting {
            process.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::Incident(Box::new("prior trace incident")),
            );
        }
        let invocation = heap.with_term_scope(|mut scope| {
            NATIVE_RETIREMENT_IN_SCOPE.store(true, Ordering::SeqCst);
            let invocation = process
                .invoke_resident_stateless_bif(target, &mut scope, &bifs, Some(Atom::known("ok")))
                .unwrap();
            assert_eq!(NATIVE_RETIREMENT_PAYLOAD_DROPS.load(Ordering::SeqCst), 0);
            assert_eq!(NATIVE_REGISTRY_OWNER_DROPS.load(Ordering::SeqCst), 0);
            NATIVE_RETIREMENT_IN_SCOPE.store(false, Ordering::SeqCst);
            invocation
        });
        assert!(
            matches!(invocation, ResidentStatelessBifInvocation::Synchronous {
            terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(ref value), ref retained_pins
        } if value.as_str() == "ok" && retained_pins.is_empty())
        );
        assert_eq!(NATIVE_RETIREMENT_BODY_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(process.ip, ip);
        assert_eq!(process.x_regs[0], original);
        process.clear_resident_stateless_bif();
        let incident = process
            .take_resident_code_mutation_retirement()
            .unwrap()
            .retire()
            .expect_err("first incident retained");
        if preexisting {
            assert_eq!(
                incident.downcast_ref::<&'static str>(),
                Some(&"prior trace incident")
            );
            assert_eq!(NATIVE_RETIREMENT_PAYLOAD_DROPS.load(Ordering::SeqCst), 1);
        } else {
            assert!(incident.is::<NativeRetirementPayload>());
            assert_eq!(NATIVE_RETIREMENT_PAYLOAD_DROPS.load(Ordering::SeqCst), 0);
            contain_inline_owned_drop(incident);
            assert_eq!(NATIVE_RETIREMENT_PAYLOAD_DROPS.load(Ordering::SeqCst), 1);
        }
        assert_eq!(
            NATIVE_REGISTRY_OWNER_DROPS.load(Ordering::SeqCst),
            2,
            "a panicking first registry program does not skip the second owner"
        );
        assert_eq!(NATIVE_SESSION_PIN_DROPS.load(Ordering::SeqCst), 2);
        assert!(process.take_resident_code_mutation_retirement().is_none());
    }
    // The same original trace-pattern holder keeps both its session owner
    // and independent compiler source until cancellation leaves the loan.
    let generation = process.next_selected_trace_pattern_generation.unwrap();
    let mut owner =
        SelectedTracePatternCompileOwner::try_admit(SelectedTracePatternCompileHolder {
            generation,
            resume_ip: ip,
            plan: SelectedTracePatternPlan {
                session_handle: None,
                subject: SelectedTracePatternSubject::UnvalidatedCall,
                source_index: 1,
                source_kind: SelectedTracePatternSourceKind::Compile,
                meta_state: None,
                meta_admission: None,
                meta_module_pending: None,
                meta_rejected: false,
                meta_tracer: None,
                options: Default::default(),
                functions: Vec::new(),
                preparation: Default::default(),
                snapshot_ready: false,
                expected_vm_generation: 0,
                match_count: 0,
                dispatch: SelectedTracePatternDispatch {
                    site: ModuleInfoDispatchSite::CallExt,
                    destination_arity: 4,
                },
            },
            call_cost_paid: false,
            state: SelectedTracePatternCompileState::Admission,
        })
        .unwrap_or_else(|_| panic!("original cold holder admission"));
    let compiler_source_drops = Arc::new(AtomicUsize::new(0));
    let resource = dreamvm_term::ResourceRef::from_erased(
        Arc::new(ResourceDrop {
            drops: Arc::clone(&compiler_source_drops),
            in_scope: Arc::clone(&in_scope),
            guarded: Arc::clone(&guarded),
        }),
        "trace_pattern_cancel_source",
    );
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let resource = builder.resource(resource)?;
        builder.select_result(resource)
    })
    .unwrap();
    let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
        &activation.lease,
        plan,
        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
    )
    .unwrap();
    assert!(!incident);
    owner.state =
        SelectedTracePatternCompileState::Compiling(SelectedTraceMatchCompileWorkspace::new(
            source,
            dreamvm_bif_traits::TraceMatchSpecTarget::Call,
        ));
    let identity =
        dreamvm_trace::registry::SelectedTraceSessionIdentity::mint(Atom::known("session"))
            .unwrap();
    let reference = dreamvm_term::Ref::external(
        erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[identity.id() as u32]).unwrap(),
    );
    let session_callbacks = Arc::new(AtomicUsize::new(0));
    let callback_count = Arc::clone(&session_callbacks);
    let callback_scope = Arc::clone(&in_scope);
    let handle = dreamvm_trace::registry::SelectedTraceSessionHandle::new(
        identity,
        reference,
        dreamvm_trace::registry::SelectedSessionTracer::Undefined,
        move |_| {
            assert!(!callback_scope.load(Ordering::SeqCst));
            callback_count.fetch_add(1, Ordering::SeqCst);
            panic!("trace-pattern session retirement incident");
        },
    );
    handle.arm_after_publish();
    let weak = Arc::downgrade(&handle);
    let retirement = heap.with_term_scope(|_| {
        in_scope.store(true, Ordering::SeqCst);
        owner.plan.session_handle = weak.upgrade();
        drop(handle);
        process.selected_trace_pattern_compile = Some(owner);
        process.gates.note_trace_pattern();
        let retirement = process.take_resident_nif_init_cancellation().unwrap();
        assert!(process.selected_trace_pattern_compile.is_none());
        assert_eq!(process.ip, ip);
        assert_eq!(process.x_regs[0], original);
        assert_eq!(session_callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(compiler_source_drops.load(Ordering::SeqCst), 0);
        in_scope.store(false, Ordering::SeqCst);
        retirement
    });
    let incident = retirement
        .retire()
        .expect_err("session callback incident is retained");
    assert_eq!(
        incident.downcast_ref::<&'static str>(),
        Some(&"trace-pattern session retirement incident")
    );
    contain_inline_owned_drop(incident);
    assert_eq!(session_callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(
        compiler_source_drops.load(Ordering::SeqCst),
        1,
        "session panic does not skip the sibling compiler source"
    );
    assert!(!guarded.load(Ordering::SeqCst));
    assert!(weak.upgrade().is_none());
    assert!(process.take_resident_code_mutation_retirement().is_none());
    drop(process.dispatch_module.take());
    assert!(
        record.upgrade().is_none(),
        "only the durable lender remains after local retirement"
    );
}

// Constructed state tests retain only canonical immediates before admission.
fn test_process(pid: Pid) -> Process {
    Process::new_with_nil(pid, dreamvm_term::execution_word_proof().nil())
}

fn make_process() -> Process {
    test_process(test_pid())
}

#[test]
fn catch_y_ceiling_tracks_nonmonotonic_push_pop_and_clear() {
    eprintln!(
        "catch_y_ceiling_layout owner_entry_bytes={} continuation_entry_bytes={} continuation_vec_header_bytes={}",
        std::mem::size_of::<ExecutionModuleCatchOwner>(),
        std::mem::size_of::<ExecutionModuleCatchContinuation>(),
        std::mem::size_of::<Vec<ExecutionModuleCatchContinuation>>(),
    );
    let mut process = make_process();
    let word = |value: i64| {
        dreamvm_term::execution_word_proof()
            .small(value)
            .expect("a small integer test sentinel is representable")
    };
    process.y_stack = (0_i64..11).map(word).collect();
    process.y_top = 2;
    process.push_return_frame(ReturnFrame {
        return_ip: 0,
        return_module: None,
        caller_y_top: 5,
        caller_stack_words: 0,
        return_attachment: None,
        retained_y_ceiling: 0,
        native_caller: None,
        #[cfg(feature = "scoped-transaction-jit")]
        transaction_caller: false,
    });
    let module = activated_empty_test_module(
        "catch_y_ceiling_cursor_test",
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let owner = ExecutionModuleOwner::activated(module);
    let frame = |y_stack_depth| dreamvm_error::CatchFrame {
        label: 0,
        stack_depth: 0,
        y_stack_depth,
        stack_words: 0,
        heap_top: 0,
    };

    for depth in [7, 2, 9, 4] {
        process.push_catch_frame(frame(depth), owner.catch_owner(), 0);
    }
    assert_eq!(
        process
            .module_catch_stack
            .iter()
            .map(|entry| entry.retained_y_ceiling)
            .collect::<Vec<_>>(),
        [7_usize, 7, 9, 9],
        "the stored cursor is a prefix maximum, not the last raw depth"
    );

    process.scrub_unrestorable_y_tail();
    assert_eq!(process.y_stack.len(), 9);
    assert_eq!(process.y_stack[8], word(8));
    assert_eq!(process.y_top, 2, "scrubbing preserves the active watermark");
    assert_eq!(
        process.call_stack.last().unwrap().retained_y_ceiling,
        5,
        "the saved return frame remains a live restoration edge"
    );

    process.pop_catch_frame();
    assert_eq!(
        process
            .module_catch_stack
            .last()
            .unwrap()
            .retained_y_ceiling,
        9
    );
    process.scrub_unrestorable_y_tail();
    assert_eq!(
        process.y_stack.len(),
        9,
        "the inner depth-4 catch does not lower the prefix maximum"
    );
    process.pop_catch_frame();
    assert_eq!(
        process
            .module_catch_stack
            .last()
            .unwrap()
            .retained_y_ceiling,
        7
    );
    process.scrub_unrestorable_y_tail();
    assert_eq!(
        process.y_stack.len(),
        7,
        "popping the nonmonotonic depth-9 maximum exposes 7"
    );
    assert_eq!(process.y_stack[6], word(6));
    process.pop_catch_frame();
    assert_eq!(
        process
            .module_catch_stack
            .last()
            .unwrap()
            .retained_y_ceiling,
        7
    );
    process.pop_catch_frame();
    assert_eq!(
        process
            .module_catch_stack
            .last()
            .map_or(0, |entry| entry.retained_y_ceiling),
        0
    );
    process.scrub_unrestorable_y_tail();
    assert_eq!(
        process.y_stack.len(),
        5,
        "after the last catch is removed the saved return ceiling still retains Y[0..5]"
    );
    assert_eq!(process.y_stack[4], word(4));
    assert_eq!(process.y_top, 2);
    drop(process.pop_return_frame());
    process.scrub_unrestorable_y_tail();
    assert_eq!(
        process.y_stack.len(),
        2,
        "only active y_top remains after the return edge is removed"
    );
    assert_eq!(process.y_stack[1], word(1));

    for depth in [3, 1, 5] {
        process.push_catch_frame(frame(depth), owner.catch_owner(), 0);
    }
    process.clear_catch_frames();
    assert!(process.catch_stack.is_empty());
    assert!(process.module_catch_stack.is_empty());
    assert_eq!(
        process
            .module_catch_stack
            .last()
            .map_or(0, |entry| entry.retained_y_ceiling),
        0
    );
}

// Admission-only constructed law: the helper captures original words and
// coordinates; this does not execute binary matching, collection or OOM.
#[cfg(target_pointer_width = "64")]
#[test]
fn binary_match_admission_preserves_spilled_alias_roots_and_refusal_precedence() {
    let destinations = [
        Register::X(0),
        Register::X(1),
        Register::X(2),
        Register::X(1),
        Register::X(0),
    ];
    let module = minimal_module(vec![Instruction::BsMatch {
        fail: Label::NO_FAIL,
        ctx: Operand::Register(Register::X(0)),
        commands: destinations[1..]
            .iter()
            .map(|dst| BsMatchCommand::GetTail {
                live: 3,
                unit: 1,
                dst: *dst,
            })
            .collect(),
    }]);
    let owner = ExecutionModuleOwner::activated(module);
    let operation = || ResidentBinaryMatchOperation::Match {
        instruction_ip: 0,
        opcode_debit: Some(3),
    };
    let proof = dreamvm_term::execution_word_proof();
    let words = [
        proof.small(10).unwrap(),
        proof.small(11).unwrap(),
        proof.small(12).unwrap(),
    ];
    let mut process = make_process();
    process.x_regs = words.to_vec();
    let original_ip = process.ip;
    let original_debit = process.fcalls;
    let mut spilled = BinaryMatchDestinations::new();
    spilled.try_reserve_exact(destinations.len()).unwrap();
    spilled.extend(destinations);
    assert_eq!(spilled.capacity(), spilled.len());
    assert!(matches!(
        process.prepare_resident_binary_match(
            &[Operand::Register(Register::X(0))],
            spilled,
            Label::NO_FAIL,
            owner.dispatch_borrow(),
            operation(),
        ),
        Err(InterpError::StatelessBifDispatchRequested { .. })
    ));
    let holder = process.gates.resident_stateless_bif().as_ref().unwrap();
    let answer = holder.binary_match.as_ref().unwrap();
    assert_eq!(answer.input_count, 1);
    assert_eq!(answer.destinations.as_slice(), destinations.as_slice());
    assert_eq!(
        holder.arguments.as_ref(),
        &[words[0], words[0], words[1], words[2], words[1], words[0]]
    );
    assert!(matches!(
        answer.operation,
        ResidentBinaryMatchOperation::Match {
            instruction_ip: 0,
            opcode_debit: Some(3)
        }
    ));
    assert_eq!(process.x_regs.as_slice(), words.as_slice());
    assert_eq!((process.ip, process.fcalls), (original_ip, original_debit));

    for nonexact_spill in [false, true] {
        let mut process = make_process();
        let original = (
            process.ip,
            process.fcalls,
            process.next_resident_stateless_bif_generation,
            process.x_regs.clone(),
        );
        let destinations = if nonexact_spill {
            let mut backing = Vec::with_capacity(8);
            backing.extend([Register::Y(0); 5]);
            let spilled = backing;
            assert_ne!(spilled.capacity(), spilled.len());
            spilled
        } else {
            binary_match_destinations![Register::X(0), Register::Y(0)]
        };
        let result = process.prepare_resident_binary_match(
            // Y1 is absent too. Destination refusal must win before any
            // input snapshot; nonexact spill must win before either.
            &[Operand::Register(Register::Y(1))],
            destinations,
            Label::NO_FAIL,
            owner.dispatch_borrow(),
            operation(),
        );
        if nonexact_spill {
            assert!(matches!(
                result,
                Err(InterpError::StatelessBifDispatchFailed(
                    ResidentStatelessBifFailure::HolderAllocation
                ))
            ));
        } else {
            assert!(matches!(
                result,
                Err(InterpError::StatelessBifDispatchFailed(
                    ResidentStatelessBifFailure::DestinationReservation
                ))
            ));
        }
        assert!(process.gates.resident_stateless_bif().is_none());
        assert_eq!(
            (
                process.ip,
                process.fcalls,
                process.next_resident_stateless_bif_generation,
                process.x_regs.clone()
            ),
            original
        );
        assert_eq!(process.y_top, 0);
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn selected_resident_lexical_pair_uses_local_roots_then_promotes_partial_cursor() {
    use core::convert::Infallible;
    use dreamvm_term::{PreparedTermBuildPlan, TermBuildRootMap, atom_registry};

    #[allow(
        clippy::too_many_arguments,
        reason = "keep exact resident pair operands and receipt state visible in this test helper"
    )]
    #[allow(
        clippy::result_large_err,
        reason = "retain the interpreter's original move-only service handoff in this test helper"
    )]
    fn call_pair(
        process: &mut Process,
        module: &ActivatedExecutionModule,
        heap: &mut dreamvm_gc::ProcessHeap,
        lease: &dreamvm_term::SchedulerTermLease,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &mut bool,
        left: ProcessWord,
        right: ProcessWord,
        ip: usize,
        fcalls: &mut i32,
    ) -> Result<PreparedLexicalSemanticResult, InterpError> {
        let mut zero_charge_lexical_root_admissions = 0;
        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let mut context = ProcessBifLexicalSemantics {
                workspace,
                read_used_this_lease,
                zero_charge_lexical_root_admissions: &mut zero_charge_lexical_root_admissions,
            };
            shared_selected_semantic_pair(
                process,
                module,
                &terms,
                &mut context,
                lease,
                &Operand::Register(Register::X(0)),
                Some(left),
                &Operand::Register(Register::X(1)),
                Some(right),
                ip,
                fcalls,
                PreparedLexicalSemanticPurpose::ExactEquality,
            )
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "keep exact activated and resident operands visible in this test helper"
    )]
    #[allow(
        clippy::result_large_err,
        reason = "retain the interpreter's original move-only service handoff in this test helper"
    )]
    fn call_activated_resident_pair(
        process: &mut Process,
        module: &ActivatedExecutionModule,
        heap: &mut dreamvm_gc::ProcessHeap,
        lease: &dreamvm_term::SchedulerTermLease,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &mut bool,
        zero_charge_lexical_root_admissions: &mut usize,
        activated_left: &Operand,
        resident_right: ProcessWord,
        ip: usize,
        fcalls: &mut i32,
    ) -> Result<PreparedLexicalSemanticResult, InterpError> {
        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let mut context = ProcessBifLexicalSemantics {
                workspace,
                read_used_this_lease,
                zero_charge_lexical_root_admissions,
            };
            shared_selected_semantic_pair(
                process,
                module,
                &terms,
                &mut context,
                lease,
                activated_left,
                None,
                &Operand::Register(Register::X(1)),
                Some(resident_right),
                ip,
                fcalls,
                PreparedLexicalSemanticPurpose::ExactEquality,
            )
        })
    }

    fn build_tuple(
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        destination: &mut ProcessWord,
        prior_root: Option<&mut ProcessWord>,
        fields: &[i64],
    ) {
        let root_count = usize::from(prior_root.is_some());
        let plan = PreparedTermBuildPlan::build(root_count, |builder, _| {
            let mut built_fields = Vec::with_capacity(fields.len());
            for field in fields {
                built_fields.push(builder.small(*field)?);
            }
            let tuple = builder.tuple(&built_fields)?;
            builder.select_result(tuple)
        })
        .expect("test tuple plan is valid");
        let built = scope
            .prepare_term_build(
                lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(
                    root_count,
                    (0..root_count).collect::<Vec<_>>().into_boxed_slice(),
                )
                .expect("test root inventory is exact"),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |admission| {
                    let roots = if let Some(prior_root) = prior_root {
                        admission.admit(*prior_root).unwrap();
                        let mut roots = dreamvm_gc::Rootset::with_capacity(1);
                        roots.push(prior_root);
                        roots
                    } else {
                        dreamvm_gc::Rootset::with_capacity(0)
                    };
                    Ok::<_, Infallible>(roots)
                },
            )
            .expect("test tuple admits its exact roots")
            .build()
            .expect("test tuple builds")
            .into_parts()
            .0;
        built.publish_into(destination);
    }

    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(atoms);
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("map_ops_test"), &bifs);
    let activated_compound_index = portable
        .literal_image
        .indices()
        .find(|index| {
            matches!(
                portable.literal_image.get(*index),
                Some(PortableModuleTermRef::Etf(erly_etf::Term::Tuple(fields)))
                    if fields.len() == 2
                        && matches!(&fields[0], erly_etf::Term::Atom(name)
                            if name.as_str() == "c1_literal_identity")
            )
        })
        .expect("the real map fixture retains its compound literal tuple");
    let info = dreamvm_loader::LoadedModuleInfo {
        name: portable.module_name().clone(),
        md5: [0; 16],
        on_load: None,
    };
    let module = activation.publish(Arc::new(portable), info, None);
    let mut process = test_process(domain.mint_pid(0, 0).unwrap());
    let lease = &activation.lease;
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
    let proof = dreamvm_term::execution_word_proof();

    let mut short_left = proof.nil();
    let mut short_right = proof.nil();
    heap.with_term_scope(|mut scope| {
        build_tuple(&mut scope, lease, &mut short_left, None, &[1, 2]);
        build_tuple(
            &mut scope,
            lease,
            &mut short_right,
            Some(&mut short_left),
            &[1, 2],
        );
    });
    // The cold comparison may yield to reserve exact semantic capacity.
    // Its terminal cleanup retains that high-water storage for later pairs.
    let mut warm_workspace = PreparedLexicalSemanticWorkspace::new();
    let mut read_used_this_lease;
    let mut warmed = false;
    for _ in 0..8 {
        read_used_this_lease = false;
        let mut warm_fcalls = 64;
        match call_pair(
            &mut process,
            &module,
            &mut heap,
            lease,
            &mut warm_workspace,
            &mut read_used_this_lease,
            short_left,
            short_right,
            10,
            &mut warm_fcalls,
        ) {
            Ok(PreparedLexicalSemanticResult::Equality(true)) => {
                warmed = true;
                break;
            }
            Err(InterpError::LexicalSemanticService {
                allocation_retry: false,
                ..
            }) => {}
            other => panic!("cold tuple comparison admits exact capacity: {other:?}"),
        }
    }
    assert!(
        warmed,
        "the cold tuple comparison completes after capacity admission"
    );

    let mut mixed_workspace = PreparedLexicalSemanticWorkspace::new();
    let mut mixed_read_used = false;
    let mut mixed_zero_charge_admissions = 0;
    let mut mixed_fcalls = 64;
    let activated_left = Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Small(17)));
    let resident_right = proof.small(17).unwrap();
    let mixed_result = call_activated_resident_pair(
        &mut process,
        &module,
        &mut heap,
        lease,
        &mut mixed_workspace,
        &mut mixed_read_used,
        &mut mixed_zero_charge_admissions,
        &activated_left,
        resident_right,
        11,
        &mut mixed_fcalls,
    );
    assert!(
        matches!(
            mixed_result,
            Ok(PreparedLexicalSemanticResult::Equality(true))
        ),
        "an activated left role keeps the one resident root at role zero: {mixed_result:?}"
    );
    assert!(process.resident_lexical_semantic.identity().is_none());
    assert!(process.resident_lexical_semantic.roots().is_empty());

    let mut short_workspace = PreparedLexicalSemanticWorkspace::new();
    let mut short_read_used = false;
    let mut short_fcalls = 64;
    let short_result = call_pair(
        &mut process,
        &module,
        &mut heap,
        lease,
        &mut short_workspace,
        &mut short_read_used,
        short_left,
        short_right,
        12,
        &mut short_fcalls,
    );
    assert!(
        matches!(
            short_result,
            Ok(PreparedLexicalSemanticResult::Equality(true))
        ),
        "a shallow resident compound comparison completes in its first slice: {short_result:?}"
    );
    assert!(process.resident_lexical_semantic.identity().is_none());
    assert!(process.resident_lexical_semantic.roots().is_empty());

    let wide_fields: Vec<i64> = (0..256).collect();
    let mut wide_left = proof.nil();
    let mut wide_right = proof.nil();
    heap.with_term_scope(|mut scope| {
        build_tuple(&mut scope, lease, &mut wide_left, None, &wide_fields);
        build_tuple(
            &mut scope,
            lease,
            &mut wide_right,
            Some(&mut wide_left),
            &wide_fields,
        );
    });
    let mut wide_workspace = PreparedLexicalSemanticWorkspace::new();
    let mut wide_read_used = false;
    let mut wide_fcalls = 64;
    assert!(matches!(
        call_pair(
            &mut process,
            &module,
            &mut heap,
            lease,
            &mut wide_workspace,
            &mut wide_read_used,
            wide_left,
            wide_right,
            13,
            &mut wide_fcalls,
        ),
        Err(InterpError::LexicalSemanticService {
            allocation_retry: false,
            ..
        })
    ));
    assert_eq!(
        wide_fcalls, 0,
        "the first slice spends its exact work budget"
    );
    assert_eq!(
        process.resident_lexical_semantic.identity(),
        Some(ResidentLexicalSemanticIdentity::Pair {
            resume_ip: 13,
            purpose: PreparedLexicalSemanticPurpose::ExactEquality,
            left_role: Some(0),
            right_role: Some(1),
        })
    );
    assert_eq!(
        process.resident_lexical_semantic.roots(),
        [wide_left, wide_right]
    );
    assert!(!process.resident_lexical_semantic.is_semantics_clear());

    for _ in 0..8 {
        wide_read_used = false;
        wide_fcalls = 64;
        match call_pair(
            &mut process,
            &module,
            &mut heap,
            lease,
            &mut wide_workspace,
            &mut wide_read_used,
            wide_left,
            wide_right,
            13,
            &mut wide_fcalls,
        ) {
            Ok(PreparedLexicalSemanticResult::Equality(equal)) => {
                assert!(equal);
                assert!(process.resident_lexical_semantic.identity().is_none());
                assert!(process.resident_lexical_semantic.roots().is_empty());
                break;
            }
            Err(InterpError::LexicalSemanticService {
                allocation_retry: false,
                ..
            }) => {}
            other => panic!("wide exact comparison resumes its retained cursor: {other:?}"),
        }
    }
    assert!(
        process.resident_lexical_semantic.identity().is_none(),
        "wide exact comparison completes within bounded test slices"
    );

    // A real activated tuple compared with its resident copy must publish
    // the partial cursor before collection, then resume from the rewritten
    // resident root without replaying the first slice.
    let literal_tag = erly_symbols::Atom::from_utf8(b"c1_literal_identity")
        .expect("fixture literal tag is an atom");
    let mixed_plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let tag = builder.atom(literal_tag.clone())?;
        let seventeen = builder.small(17)?;
        let twenty_three = builder.small(23)?;
        let nil = builder.nil()?;
        let tail = builder.cons(twenty_three, nil)?;
        let list = builder.cons(seventeen, tail)?;
        let tuple = builder.tuple(&[tag, list])?;
        builder.select_result(tuple)
    })
    .expect("mixed comparison tuple plan is valid");
    let mut mixed_right = proof.nil();
    let mixed_built = heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                lease,
                mixed_plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .expect("mixed tuple has no prior roots"),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .expect("mixed tuple admits its exact roots")
            .build()
            .expect("mixed tuple builds")
            .into_parts()
            .0
    });
    mixed_built.publish_into(&mut mixed_right);
    process.x_regs[1] = mixed_right;
    let activated_left = Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Image(
        activated_compound_index,
    )));
    let mut mixed_compound_workspace = PreparedLexicalSemanticWorkspace::new();
    let mut mixed_compound_read;
    let mut warmed_mixed = false;
    for _ in 0..8 {
        mixed_compound_read = false;
        let mut warm_zero_charge_admissions = 0;
        let mut warm_mixed_fcalls = 64;
        match call_activated_resident_pair(
            &mut process,
            &module,
            &mut heap,
            lease,
            &mut mixed_compound_workspace,
            &mut mixed_compound_read,
            &mut warm_zero_charge_admissions,
            &activated_left,
            mixed_right,
            14,
            &mut warm_mixed_fcalls,
        ) {
            Ok(PreparedLexicalSemanticResult::Equality(true)) => {
                warmed_mixed = true;
                break;
            }
            Err(InterpError::LexicalSemanticService {
                allocation_retry: false,
                ..
            }) => {}
            other => panic!("mixed fixture comparison admits workspace capacity: {other:?}"),
        }
    }
    assert!(
        warmed_mixed,
        "the mixed fixture pair completes after capacity admission"
    );
    assert!(process.resident_lexical_semantic.identity().is_none());
    mixed_compound_read = false;
    let mut mixed_zero_charge_admissions = 0;
    let mut mixed_compound_fcalls = 1;
    let initial_mixed_right = process.x_regs[1];
    match call_activated_resident_pair(
        &mut process,
        &module,
        &mut heap,
        lease,
        &mut mixed_compound_workspace,
        &mut mixed_compound_read,
        &mut mixed_zero_charge_admissions,
        &activated_left,
        initial_mixed_right,
        15,
        &mut mixed_compound_fcalls,
    ) {
        Err(InterpError::LexicalSemanticService {
            allocation_retry: false,
            ..
        }) => {}
        other => panic!("mixed comparison yields with its exact cursor: {other:?}"),
    }
    assert_eq!(
        process.resident_lexical_semantic.identity(),
        Some(ResidentLexicalSemanticIdentity::Pair {
            resume_ip: 15,
            purpose: PreparedLexicalSemanticPurpose::ExactEquality,
            left_role: None,
            right_role: Some(0),
        })
    );
    assert_eq!(
        process.resident_lexical_semantic.roots().first().copied(),
        Some(mixed_right),
        "the resident operand keeps its base role before any descendant roots"
    );
    assert!(!process.resident_lexical_semantic.is_semantics_clear());

    let lifecycle = InterpreterExecutionRootLifecycle::Running {
        x_extent: 2,
        y_extent: 0,
    };
    let counts = process.execution_root_counts(lifecycle, false);
    let root_count: usize = counts.counts.iter().sum();
    heap.collect_with_region_root_inventory(
        lease,
        dreamvm_term::RegionSetCollectionKind::Full,
        |admission| {
            let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
            let lexical_start = core::cell::Cell::new(None);
            let mut next = 0;
            let mut post = None;
            process.visit_execution_roots_mut(
                lifecycle,
                |role, root| {
                    admission.admit(*root).unwrap();
                    if role == InterpreterExecutionRootRole::ResidentLexicalSemantic
                        && lexical_start.get().is_none()
                    {
                        lexical_start.set(Some(next));
                    }
                    roots.push(root);
                    next += 1;
                },
                |_, _, _, _, _| {},
                |_, _, _, _| {},
                |generation, roots_len, semantic_len, workspace| {
                    let start = lexical_start
                        .get()
                        .expect("the promoted pair contributes its resident root category");
                    post = Some(
                        dreamvm_gc::ProcessRegionPostCollection::none().with_lexical_semantic(
                            generation,
                            start,
                            roots_len + semantic_len,
                            roots_len,
                            semantic_len,
                            workspace,
                        ),
                    );
                },
                |_, _, _, _, _| {},
                |_, _, _, _, _, _| {},
            );
            assert_eq!(next, root_count);
            Ok::<_, Infallible>((
                roots,
                post.expect("the promoted lexical cursor registers its rewrite hook"),
            ))
        },
    )
    .expect("collection retains the promoted mixed comparison cursor");
    assert_ne!(process.x_regs[1], mixed_right);
    assert_eq!(
        process.resident_lexical_semantic.roots().first().copied(),
        Some(process.x_regs[1]),
        "the holder and live register receive the same rewritten root"
    );
    let rewritten_mixed_right = process.x_regs[1];
    let mut mixed_resumed = false;
    for _ in 0..8 {
        mixed_compound_read = false;
        let mut resume_zero_charge_admissions = 0;
        mixed_compound_fcalls = 64;
        match call_activated_resident_pair(
            &mut process,
            &module,
            &mut heap,
            lease,
            &mut mixed_compound_workspace,
            &mut mixed_compound_read,
            &mut resume_zero_charge_admissions,
            &activated_left,
            rewritten_mixed_right,
            15,
            &mut mixed_compound_fcalls,
        ) {
            Ok(PreparedLexicalSemanticResult::Equality(true)) => {
                mixed_resumed = true;
                break;
            }
            Err(InterpError::LexicalSemanticService {
                allocation_retry: false,
                ..
            }) => {}
            other => panic!("mixed comparison resumes after collection: {other:?}"),
        }
    }
    assert!(
        mixed_resumed,
        "the exact mixed comparison finishes after resume"
    );
    assert!(process.resident_lexical_semantic.identity().is_none());
    assert!(process.resident_lexical_semantic.roots().is_empty());
}

#[test]
fn yielding_semantic_pair_root_bank_downgrades_on_capacity() {
    use core::convert::Infallible;
    use core::num::NonZeroU64;
    use dreamvm_term::{
        PreparedMapUpdateCandidateSemanticProgress as Progress,
        PreparedMapUpdateCandidateSemanticRootBankStep as RootBankStep, PreparedTermBuildPlan,
        TermBuildRootMap, atom_registry,
    };

    fn start_pair<'scope>(
        scope: &mut dreamvm_gc::ProcessTermScope<'scope>,
        lease: &dreamvm_term::SchedulerTermLease,
        process: &mut Process,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        allow_root_reservation: &mut impl FnMut(usize) -> bool,
    ) -> Result<RootBankStep, dreamvm_error::YieldingResumeFailure> {
        let terms = dreamvm_process::ProcessTermContext::new(scope);
        terms.with_yielding_semantic_pair_loan(|loan| {
            process.start_or_resume_resident_yielding_semantic_pair_with_root_bank_loan(
                loan,
                lease,
                left,
                right,
                dreamvm_error::YieldingSemanticPurpose::ExactEquality,
                64,
                allow_root_reservation,
            )
        })
    }

    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(atoms);
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = portable_empty_module(
        erly_symbols::Atom::from_utf8(b"yield_pair_holder_test")
            .expect("test module name is a canonical atom"),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let info = dreamvm_loader::LoadedModuleInfo {
        name: portable.module_name().clone(),
        md5: [0; 16],
        on_load: None,
    };
    let module = activation.publish(Arc::new(portable), info, None);
    let lease = &activation.lease;
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
    let proof = dreamvm_term::execution_word_proof();
    let mut left = proof.nil();
    let mut right = proof.nil();

    heap.with_term_scope(|mut scope| {
        let left_plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let one = builder.small(1)?;
            let two = builder.small(2)?;
            let leaf = builder.tuple(&[one, two])?;
            let eight = builder.small(8)?;
            let child = builder.tuple(&[leaf, eight])?;
            let seven = builder.small(7)?;
            let parent = builder.tuple(&[child, seven])?;
            builder.select_result(parent)
        })
        .unwrap();
        let left_built = scope
            .prepare_term_build(
                lease,
                left_plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0;
        left_built.publish_into(&mut left);

        let right_plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let one = builder.small(1)?;
            let two = builder.small(2)?;
            let leaf = builder.tuple(&[one, two])?;
            let eight = builder.small(8)?;
            let child = builder.tuple(&[leaf, eight])?;
            let seven = builder.small(7)?;
            let parent = builder.tuple(&[child, seven])?;
            builder.select_result(parent)
        })
        .unwrap();
        let right_built = scope
            .prepare_term_build(
                lease,
                right_plan,
                TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |admission| {
                    admission.admit(left).unwrap();
                    let mut roots = dreamvm_gc::Rootset::with_capacity(1);
                    roots.push(&mut left);
                    Ok::<_, Infallible>(roots)
                },
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0;
        right_built.publish_into(&mut right);
    });

    let mut process = test_process(domain.mint_pid(0, 0).unwrap());
    process.seed_activated_dispatch_module(&module);
    let wrapper_generation = NonZeroU64::new(9).unwrap();
    let slot_generation = NonZeroU64::MIN;
    let roots = ResidentYieldingRootSlab::from_slots(
        wrapper_generation,
        vec![
            ResidentYieldingRootSlot::new(slot_generation, Some(left)),
            ResidentYieldingRootSlot::new(slot_generation, Some(right)),
        ],
    )
    .unwrap();
    process.yielding_bif = Some(ResidentYieldingBif::new_boxed(
        crate::resident::yielding::ResidentYieldingBifInner {
            encode_fence: None,
            continuation: None,
            roots,
            origin: None,
            trace_origin: None,
            match_spec_origin: None,
            match_spec_diagnostic_origin: None,
            map_snapshots: ResidentYieldingMapSnapshotSlab {
                wrapper_generation,
                slots: Vec::new(),
            },
            semantic_pair: ResidentYieldingSemanticPair::new(),
            portable_hash: ResidentYieldingPortableHash::new(),
            trace_change: None,
            trace_admission: None,
            trace_admission_retry: None,
            parked_purpose: None,
            _thread_bound: core::marker::PhantomData,
        },
    ));
    let left_id =
        dreamvm_error::YieldingRootId::from_resident_parts(wrapper_generation, 0, slot_generation);
    let right_id =
        dreamvm_error::YieldingRootId::from_resident_parts(wrapper_generation, 1, slot_generation);
    let mut reservation_requests = Vec::new();
    let mut rejected_pair = false;
    let mut equal = false;
    {
        let mut allow_root_reservation = |slots| {
            reservation_requests.push(slots);
            if slots == 2 && !rejected_pair {
                rejected_pair = true;
                false
            } else {
                true
            }
        };
        heap.with_term_scope(|mut scope| {
            let mut calls = 0_usize;
            loop {
                calls += 1;
                assert!(
                    calls <= 128,
                    "root-bank comparison did not make bounded progress"
                );
                let step = start_pair(
                    &mut scope,
                    lease,
                    &mut process,
                    left_id,
                    right_id,
                    &mut allow_root_reservation,
                )
                .unwrap();
                match step.progress {
                    Progress::Pending { .. } => {}
                    Progress::NeedPairCapacity { .. } => process
                        .reserve_resident_yielding_semantic_pair(
                            super::YieldingSemanticPairReservation::Pair,
                        )
                        .unwrap(),
                    Progress::NeedHashCapacity { .. } => process
                        .reserve_resident_yielding_semantic_pair(
                            super::YieldingSemanticPairReservation::Hash,
                        )
                        .unwrap(),
                    Progress::NeedResidentIdentityCapacity { .. } => process
                        .reserve_resident_yielding_semantic_pair(
                            super::YieldingSemanticPairReservation::ResidentIdentity,
                        )
                        .unwrap(),
                    Progress::NeedMapScheduleCapacity { .. } => process
                        .reserve_resident_yielding_semantic_pair(
                            super::YieldingSemanticPairReservation::Schedule,
                        )
                        .unwrap(),
                    Progress::RetireDuplicateResidentRoot {
                        duplicate_role,
                        canonical_role,
                        ..
                    } => process
                        .retire_resident_yielding_semantic_pair_duplicate_root(
                            duplicate_role,
                            canonical_role,
                        )
                        .unwrap(),
                    Progress::Ready { equal: result, .. } => {
                        equal = result;
                        break;
                    }
                    other => panic!("root bank handles descendant needs internally: {other:?}"),
                }
            }
            process.finish_resident_yielding_semantic_pair().unwrap();
        });
    }
    assert!(equal, "the complete root-bank comparison is equal");
    assert!(rejected_pair, "the pair capacity refusal was injected");
    assert!(
        reservation_requests
            .windows(2)
            .any(|request| request == [2, 1])
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn real_apply_last_retires_physical_y_roots_before_park() {
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("fun_call_test"), &bifs);
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut table = ProcessTable::new_in_domain(Arc::clone(&atoms), domain.clone());
    let lease = table.term_domain_lease();
    let mut server = dreamvm_code_server::CodeServer::new(domain, Arc::clone(&atoms));
    let name = portable.module_name().clone();
    let info = dreamvm_loader::LoadedModuleInfo {
        name: name.clone(),
        md5: [0; 16],
        on_load: None,
    };
    let mut claim = server
        .reserve_module_activation(Arc::new(portable), info, None)
        .expect("real fixture activation reservation");
    claim
        .prepare_activation(lease)
        .expect("same owner activation");
    let prepared = claim.into_prepared().expect("prepared fixture activation");
    let dreamvm_code_server::CodePermissionAdmission::Acquired(permission) =
        server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
    else {
        panic!("fixture publication must acquire mutation permission");
    };
    let mut token = Some(server.stage_activated(prepared).expect("stage fixture"));
    server
        .commit_staged_module(&permission, &mut token)
        .expect("publish fixture");
    permission
        .release()
        .expect("release standalone fixture permission");
    let module = server
        .acquire_current_for_dispatch(&name)
        .expect("current fixture");
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).expect("same VM heap");
    let mut admission = table
        .reserve_direct_process(dreamvm_process::SpawnOpts::default())
        .expect("actual process admission");
    let pid = admission.pid().clone();
    let mut process =
        admission.with_initial_term_scope(|scope| Process::new_in_term_scope(pid, scope));
    admission.publish(&mut table);
    process.ip = module
        .module()
        .resolve_function(&erly_symbols::Atom::known("tail_retire_apply"), 3)
        .expect("real tail apply entry");
    let providers = ProcessBifTable::new();
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let vm = Arc::new(dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock"));
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));
    heap.with_term_scope(|mut scope| {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.pid(process.pid.clone())?;
            builder.select_result(value)
        })
        .unwrap();
        let commit = scope
            .prepare_term_build(
                table.term_domain_lease(),
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap_or_else(|_| panic!("prepare cold argument"))
            .build()
            .unwrap();
        commit.into_parts().0.publish_into(&mut process.x_regs[0]);
        let proof = dreamvm_term::execution_word_proof();
        process.x_regs[1] = proof
            .atom(atoms.intern("fun_call_test").unwrap().index())
            .unwrap();
        process.x_regs[2] = proof
            .atom(atoms.intern("tail_park").unwrap().index())
            .unwrap();
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut ctx = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
        ctx.term_context = Some(&terms);
        ctx.vm_registries = Some(&vm);
        let entry = module
            .module()
            .resolve_function(&erly_symbols::Atom::known("tail_park"), 0)
            .expect("real tail destination");
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut ctx));
        let mut ip = dispatcher.process.ip;
        let mut fcalls = 10_000;
        let mut entered = false;
        for _ in 0..128 {
            let image = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher
                .dispatch_instr(
                    &image.instructions[ip],
                    &image,
                    fcalls,
                    &mut ip,
                    &mut fcalls,
                )
                .unwrap_or_else(|_| panic!("real fixture instruction must continue"));
            dispatcher.process.ip = ip;
            dispatcher.process.fcalls = fcalls;
            if ip == entry {
                entered = true;
                break;
            }
        }
        dispatcher.save_dispatch_module();
        assert!(entered, "real tail call must enter its destination");
    });
    assert_eq!(process.y_top, 0, "tail entry retires its logical frame");
    assert!(
        module.module().instructions.iter().any(|instruction| {
            matches!(instruction, Instruction::ApplyLast { dealloc, .. } if *dealloc > 0)
        }),
        "real fixture must contain inline deallocation"
    );
    let extent = process.y_stack.len();
    assert!(
        extent > 0,
        "the real allocated frame retains physical storage"
    );
    let nil = process.nil_word;
    process.visit_execution_roots_mut(
        InterpreterExecutionRootLifecycle::Running {
            x_extent: 0,
            y_extent: extent,
        },
        |role, slot| {
            if role == InterpreterExecutionRootRole::YStack {
                assert_eq!(*slot, nil, "committed tail frame retains a physical Y root");
            }
        },
        |_, _, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _, _| {},
        |_, _, _, _, _, _| {},
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn retained_send_survives_unrelated_module_breakpoint_publication() {
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("selected_send_destinations"),
        &bifs,
    );
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut table = ProcessTable::new_in_domain(Arc::clone(&atoms), domain.clone());
    let lease = table.term_domain_lease();
    let mut server = dreamvm_code_server::CodeServer::new(domain, Arc::clone(&atoms));
    let name = portable.module_name().clone();
    let info = dreamvm_loader::LoadedModuleInfo {
        name: name.clone(),
        md5: [0; 16],
        on_load: None,
    };
    let mut claim = server
        .reserve_module_activation(Arc::new(portable), info, None)
        .expect("real fixture activation reservation");
    claim
        .prepare_activation(lease)
        .expect("same owner activation");
    let prepared = claim.into_prepared().expect("prepared fixture activation");
    let dreamvm_code_server::CodePermissionAdmission::Acquired(permission) =
        server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
    else {
        panic!("fixture publication must acquire mutation permission");
    };
    let mut token = Some(server.stage_activated(prepared).expect("stage fixture"));
    server
        .commit_staged_module(&permission, &mut token)
        .expect("publish fixture");
    permission
        .release()
        .expect("release standalone fixture permission");
    let module = server
        .acquire_current_for_dispatch(&name)
        .expect("current fixture");
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).expect("same VM heap");
    let mut admission = table
        .reserve_direct_process(dreamvm_process::SpawnOpts::default())
        .expect("actual process admission");
    let pid = admission.pid().clone();
    let mut process =
        admission.with_initial_term_scope(|scope| Process::new_in_term_scope(pid.clone(), scope));
    admission.publish(&mut table);
    let resident = table
        .get_mut(&pid)
        .expect("original send caller remains resident");
    resident.flags.save_calls_depth = Some(4);
    resident.rare_mut().last_calls.try_reserve_exact(4).unwrap();
    process.save_calls_depth = Some(4);
    process.ip = module
        .module()
        .resolve_function(&erly_symbols::Atom::known("bang"), 2)
        .expect("real bang/2 entry");
    let proof = dreamvm_term::execution_word_proof();
    process.x_regs[0] = proof
        .atom(atoms.intern("retained_send_target").unwrap().index())
        .unwrap();
    process.x_regs[1] = proof.small(47).unwrap();
    let providers = ProcessBifTable::new();
    let vm = dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock");
    heap.with_term_scope(|mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut ctx = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
        ctx.term_context = Some(&terms);
        ctx.vm_registries = Some(&vm);
        let request = match dispatch_loop(&mut process, &module, &bifs, Some(&mut ctx), false) {
            Err(InterpError::SelectedSendRequested { request }) => request,
            other => panic!("real send must retain its request: {other:?}"),
        };
        let before = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&vm);
        process
            .selected_send_snapshot(&request)
            .expect("initial snapshot");
        process
            .validate_selected_send_completion(&request)
            .expect("initial completion");
        dreamvm_bif_erlang::trace::forget_module_breakpoints_on(&vm, "unrelated_module");
        let after = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&vm);
        assert_ne!(
            before, after,
            "unrelated publication advances the provider generation"
        );
        process
            .selected_send_snapshot(&request)
            .expect("unrelated publication preserves retained send routes");
        process
            .validate_selected_send_completion(&request)
            .expect("unrelated publication preserves exact completion");
        let repeated = match dispatch_loop(&mut process, &module, &bifs, Some(&mut ctx), false) {
            Err(InterpError::SelectedSendRequested { request }) => request,
            other => panic!("the same unpublished send must retain its request: {other:?}"),
        };
        assert_eq!(repeated.generation, request.generation);
        assert_eq!(repeated.resume_ip, request.resume_ip);
        assert_eq!(
            process.selected_send_message_word(&request).unwrap(),
            proof.small(47).unwrap()
        );
    });
    assert_eq!(
        table.get(&pid).unwrap().rare_opt().unwrap().last_calls,
        std::collections::VecDeque::from([dreamvm_process::SavedCallEvent::Mfa(
            erly_symbols::Atom::known("erlang"),
            erly_symbols::Atom::known("send"),
            2,
        )]),
        "the retained original holder records one attempted call and no accepted send",
    );
}

#[test]
fn dynamic_apply_captures_stateless_arguments_before_outer_restore() {
    let owner = ExecutionModuleOwner::activated(minimal_module(vec![Instruction::Return]));
    let bifs = BifTable::new();
    let bif = bifs.lookup("binary", "at", 2).unwrap();
    let proof = dreamvm_term::execution_word_proof();
    let target = [proof.small(11).unwrap(), proof.small(12).unwrap()];
    let outer = [
        proof.small(21).unwrap(),
        proof.small(22).unwrap(),
        proof.small(23).unwrap(),
    ];
    for outer_arity in [2, 3] {
        let mut process = make_process();
        process.x_regs[..target.len()].copy_from_slice(&target);
        let resume_ip = process.ip;
        process
            .cold
            .ensure_mut()
            .pending_dynamic_apply_outer
            .push(SelectedDynamicApplyOuter {
                resume_ip,
                owner: owner.catch_owner(),
                roots: outer,
                arity: outer_arity,
            });
        let error = process
            .prepare_resident_stateless_bif_x_prefix(
                bif,
                ResidentStatelessBifSite::CallExt,
                Register::X(0),
                Label(0),
                false,
                owner.dispatch_borrow(),
                target.len(),
            )
            .unwrap_err();
        let InterpError::StatelessBifDispatchRequested { request } = error else {
            panic!("the selected BIF must prepare its original request");
        };
        assert!(request.inline_admission.is_none());
        // The enclosing apply restores its own inputs before the BIF
        // callback and exception materializer consume the target cohort.
        process.x_regs[..outer_arity].copy_from_slice(&outer[..outer_arity]);
        let holder = process.gates.resident_stateless_bif().as_ref().unwrap();
        assert_eq!(&*holder.arguments, &target);
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn nested_dynamic_apply_retains_rewritable_outer_roots_until_exception() {
    let owner = ExecutionModuleOwner::activated(minimal_module(vec![Instruction::Return]));
    let proof = dreamvm_term::execution_word_proof();
    let roots = [
        proof.small(11).unwrap(),
        proof.small(12).unwrap(),
        proof.small(13).unwrap(),
    ];
    let replacement = proof.small(42).unwrap();
    let ready_result = proof.small(77).unwrap();
    let ready_replacement = proof.small(88).unwrap();
    let mut process = make_process();
    let nil_word = process.nil_word;
    process
        .cold
        .ensure_mut()
        .pending_dynamic_apply_outer
        .push(SelectedDynamicApplyOuter {
            resume_ip: 0,
            owner: owner.catch_owner(),
            roots,
            arity: 3,
        });
    process
        .cold
        .ensure_mut()
        .pending_dynamic_apply_outer
        .push(SelectedDynamicApplyOuter {
            resume_ip: 0,
            owner: owner.catch_owner(),
            roots: [roots[1], roots[0], nil_word],
            arity: 2,
        });
    process.pending_dynamic_apply_replay = true;
    process.cold.ensure_mut().pending_dynamic_apply_ready_result = Some(ready_result);
    let lifecycle = InterpreterExecutionRootLifecycle::Running {
        x_extent: 0,
        y_extent: 0,
    };
    assert_eq!(
        process
            .execution_root_counts(lifecycle, true)
            .get(InterpreterExecutionRootRole::PendingApply),
        6,
    );
    let mut visited = Vec::new();
    process.visit_execution_roots_mut(
        lifecycle,
        |role, slot| {
            if role == InterpreterExecutionRootRole::PendingApply {
                visited.push(*slot);
                if *slot == roots[1] {
                    *slot = replacement;
                } else if *slot == ready_result {
                    *slot = ready_replacement;
                }
            }
        },
        |_generation, _roots, _semantic, _pending_point_roots_len, _workspace| {},
        |_generation, _roots, _semantic, _workspace| {},
        |_generation, _roots, _semantic, _workspace| {},
        |_generation, _source, _start, _semantic, _workspace| {},
        |_generation, _left, _right, _start, _semantic, _workspace| {},
    );
    assert_eq!(
        visited,
        vec![
            roots[0],
            roots[1],
            roots[2],
            roots[1],
            roots[0],
            ready_result
        ]
    );
    assert_eq!(
        process.cold.pending_dynamic_apply_outer[0].roots[1],
        replacement
    );
    assert_eq!(
        process.cold.pending_dynamic_apply_outer[1].roots[0],
        replacement
    );
    assert_eq!(
        process.cold.pending_dynamic_apply_ready_result,
        Some(ready_replacement)
    );

    let exception = inline_test_exception(&process);
    process.install_resident_exception(exception);
    assert!(process.cold.pending_dynamic_apply_outer.is_empty());
    assert!(!process.pending_dynamic_apply_replay);
    assert!(process.cold.pending_dynamic_apply_ready_result.is_none());
    assert_eq!(
        process
            .execution_root_counts(lifecycle, true)
            .get(InterpreterExecutionRootRole::PendingApply),
        0,
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn dynamic_apply_ready_targets_restore_their_prepublished_x0_result() {
    use dreamvm_bif_erlang::ProcessBifTable;
    use dreamvm_process::ProcessTable;

    let proof = dreamvm_term::execution_word_proof();
    let outer_input = proof.small(11).unwrap();
    let ready_result = proof.small(42).unwrap();
    let module = minimal_module(vec![Instruction::Return]);
    let bif_table = BifTable::new();

    let mut persistent = make_process();
    let mut dispatcher = test_dispatcher(&mut persistent, &module, &bif_table, None);
    let owner = dispatcher.cur_module.owner().dispatch_borrow();
    let _ = dispatcher
        .process
        .request_persistent_term_settlement(owner, ResidentPersistentTermOperation::Get);
    dispatcher
        .process
        .cold
        .as_mut_opt()
        .and_then(|cold| cold.resident_persistent_term.as_mut())
        .expect("selected point holder")
        .stage = ResidentPersistentTermStage::Ready;
    dispatcher.process.x_regs[0] = outer_input;
    dispatcher
        .process
        .cold
        .ensure_mut()
        .pending_dynamic_apply_ready_result = Some(ready_result);
    assert!(matches!(
        dispatcher.try_intercept_persistent_term("persistent_term", "get", 1, 1, false),
        Some(Ok(DispatchStep::Continue))
    ));
    assert_eq!(dispatcher.process.x_regs[0], ready_result);
    assert!(
        dispatcher
            .process
            .cold
            .pending_dynamic_apply_ready_result
            .is_none()
    );

    let atoms = Arc::new(make_atom_table());
    let process_bifs = ProcessBifTable::new();
    let mut process_table = ProcessTable::new(Arc::clone(&atoms));
    let bif_services = crate::resident::lexical::TestBifServices::new();
    let mut context =
        ProcessBifCtx::for_test(&mut process_table, &process_bifs, &atoms, &bif_services);
    let registry = Arc::new(ResidentEtsRegistry::new(
        dreamvm_term::VmIdentityDomain::new(),
    ));
    context.resident_ets_registry = Some(&registry);
    let mut ets = make_process();
    let mut dispatcher = test_dispatcher(&mut ets, &module, &bif_table, Some(&mut context));
    let owner = dispatcher.cur_module.owner().dispatch_borrow();
    dispatcher
        .process
        .begin_ets_settlement(owner, ResidentEtsOperation::All, 0, Arc::clone(&registry))
        .expect("selected ETS point holder");
    *dispatcher
        .process
        .resident_ets
        .as_mut()
        .expect("selected ETS point holder")
        .stage = ResidentEtsStage::Ready;
    dispatcher.process.x_regs[0] = outer_input;
    dispatcher
        .process
        .cold
        .ensure_mut()
        .pending_dynamic_apply_ready_result = Some(ready_result);
    assert!(matches!(
        dispatcher.try_intercept_selected_ets_point("ets", "all", 0, false),
        Some(Ok(DispatchStep::Continue))
    ));
    assert_eq!(dispatcher.process.x_regs[0], ready_result);
    assert!(
        dispatcher
            .process
            .cold
            .pending_dynamic_apply_ready_result
            .is_none()
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn literal_move_retires_only_its_prepared_destination_before_suspension() {
    let module = minimal_module(vec![Instruction::Return]);
    let owner = ExecutionModuleOwner::activated(module).dispatch_borrow();
    let proof = dreamvm_term::execution_word_proof();
    let old = proof.small(41).expect("41 is an immediate");
    let replacement = proof.small(7).expect("7 is an immediate");

    let mut literal = make_process();
    literal.x_regs[1] = old;
    let resume_ip = literal.ip;
    let error = match literal.prepare_operand(
        &Operand::Literal(Box::new(ModuleValue::Small(7))),
        Register::X(1),
        &owner,
        resume_ip,
    ) {
        Err(error) => error,
        Ok(_) => panic!("a compound literal move suspends for resident materialization"),
    };
    let InterpError::OperandMaterializationRequested { request } = error else {
        panic!("a compound literal move emits its exact materialization request")
    };
    let generation = request.generation;

    assert_eq!(
        literal.x_regs[1], literal.nil_word,
        "the overwrite-dead destination is inventory-safe before suspension"
    );
    assert_eq!(
        literal
            .resident_operand
            .as_ref()
            .expect("the request retains one resident holder")
            .generation,
        generation,
    );
    drop(
        literal
            .prepare_resident_operand_target(&request)
            .expect("the unchanged request validates across a scheduler retry"),
    );
    assert_eq!(literal.x_regs[1], literal.nil_word);

    {
        let holder = literal
            .resident_operand
            .as_mut()
            .expect("the scheduler publishes into the retained holder");
        holder.values[0] = replacement;
        holder.ready = true;
    }
    let prepared = literal
        .prepare_operand(
            &Operand::Literal(Box::new(ModuleValue::Small(7))),
            Register::X(1),
            &owner,
            resume_ip,
        )
        .expect("same-IP replay consumes the ready holder");
    assert!(matches!(
        prepared,
        PreparedOperand::Resident {
            generation: candidate
        } if candidate == generation
    ));
    literal
        .publish_prepared_operand(prepared, Register::X(1))
        .expect("ready publication is infallible");
    assert_eq!(literal.x_regs[1], replacement);
    assert!(literal.resident_operand.is_none());

    let mut register = make_process();
    register.x_regs[0] = old;
    let resume_ip = register.ip;
    let prepared = register
        .prepare_operand(
            &Operand::Register(Register::X(0)),
            Register::X(0),
            &owner,
            resume_ip,
        )
        .expect("a register move never opens resident materialization");
    assert!(matches!(
        prepared,
        PreparedOperand::Register(Register::X(0))
    ));
    assert_eq!(register.x_regs[0], old, "source aliases remain untouched");
    assert!(register.resident_operand.is_none());
}

#[cfg(target_pointer_width = "64")]
fn resident_pdict_request(error: InterpError) -> ResidentStatelessBifRequest {
    let InterpError::StatelessBifDispatchRequested { request } = error else {
        panic!("selected process-dictionary opcode must reserve the generic holder")
    };
    request
}

/// Every registered pdict row has one typed selected operation, including
/// the zero and two-argument rows that OTP may encode as fixed BIF opcodes.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_pdict_classifier_covers_all_registered_arities() {
    let bifs = BifTable::new();
    let module = minimal_module(vec![Instruction::Return]);
    let mut process = make_process();
    let dispatcher = test_dispatcher(&mut process, &module, &bifs, None);
    for (function, arity, operation) in [
        ("get", 0, ProcessDictionaryOperation::GetAll),
        ("get", 1, ProcessDictionaryOperation::Get),
        ("put", 2, ProcessDictionaryOperation::Put),
        ("erase", 0, ProcessDictionaryOperation::EraseAll),
        ("erase", 1, ProcessDictionaryOperation::Erase),
        ("get_keys", 0, ProcessDictionaryOperation::GetKeys),
        ("get_keys", 1, ProcessDictionaryOperation::GetKeysForValue),
    ] {
        let bif = bifs
            .lookup("erlang", function, arity)
            .unwrap_or_else(|| panic!("missing erlang:{function}/{arity} registration"));
        assert!(bifs.is_pdict_bif(bif));
        assert_eq!(
            dispatcher
                .selected_pdict_target(bif)
                .expect("registered pdict row has one valid selected route"),
            Some(operation)
        );
    }
}

/// Bif0/Bif1/Bif2 preserve their exact route, arbitrary destination, and
/// source aliases in the generic resident holder before publication.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_pdict_fixed_opcodes_preserve_aliases_and_literal_coordinates() {
    let bifs = BifTable::new();
    let proof = dreamvm_term::execution_word_proof();
    let module = activated_portable_test_module(
        [
            erly_symbols::Atom::from_utf8(b"pdict_opcode_test").unwrap(),
            erly_symbols::Atom::from_utf8(b"erlang").unwrap(),
            erly_symbols::Atom::from_utf8(b"get").unwrap(),
        ],
        0,
        &[],
        |_| vec![Instruction::Return],
        dreamvm_ir::LabelOffsets::new(),
    );

    let mut zero = make_process();
    let zero_error = {
        let mut dispatcher = test_dispatcher(&mut zero, &module, &bifs, None);
        dispatcher
            .op_bif0(
                &dreamvm_ir::ExtFunc::new(
                    module
                        .module()
                        .atom_image
                        .locus_of(&erly_symbols::Atom::known("erlang"))
                        .unwrap(),
                    module
                        .module()
                        .atom_image
                        .locus_of(&erly_symbols::Atom::known("get"))
                        .unwrap(),
                    0,
                ),
                &Register::X(7),
                &test_dispatch_borrow(&module),
            )
            .expect_err("Bif0 get/0 must request resident settlement")
    };
    let zero_request = resident_pdict_request(zero_error);
    assert_eq!(
        zero_request.target,
        ResidentBifTarget::ProcessDictionary {
            bif: bifs.lookup("erlang", "get", 0).unwrap(),
            operation: ProcessDictionaryOperation::GetAll,
        }
    );
    assert_eq!(zero_request.destination, Register::X(7));
    assert!(
        zero.gates
            .resident_stateless_bif()
            .as_ref()
            .unwrap()
            .arguments
            .is_empty()
    );

    let mut one = make_process();
    let key = proof.small(17).unwrap();
    one.x_regs[3] = key;
    let one_error = {
        let mut dispatcher = test_dispatcher(&mut one, &module, &bifs, None);
        dispatcher
            .op_bif1(
                &Label::NO_FAIL,
                &bifs.lookup("erlang", "get", 1).unwrap(),
                &Operand::Register(Register::X(3)),
                &Register::X(3),
                module.module(),
            )
            .expect_err("Bif1 get/1 must request resident settlement")
    };
    let one_request = resident_pdict_request(one_error);
    assert_eq!(one_request.destination, Register::X(3));
    assert_eq!(
        one.gates
            .resident_stateless_bif()
            .as_ref()
            .unwrap()
            .arguments
            .as_ref(),
        &[key]
    );

    let mut two = make_process();
    let original_destination = proof.small(29).unwrap();
    two.y_stack.push(original_destination);
    two.y_top = 1;
    two.stack_words = 2;
    let two_error = {
        let mut dispatcher = test_dispatcher(&mut two, &module, &bifs, None);
        dispatcher
            .op_bif2(
                &Label::NO_FAIL,
                &bifs.lookup("erlang", "put", 2).unwrap(),
                &Operand::Literal(Box::new(ModuleValue::Small(23))),
                &Operand::Register(Register::Y(0)),
                &Register::Y(0),
                module.module(),
            )
            .expect_err("Bif2 put/2 must request resident settlement")
    };
    let two_request = resident_pdict_request(two_error);
    assert_eq!(two_request.destination, Register::Y(0));
    assert_eq!(two_request.literal_slots.as_ref(), &[0]);
    let holder = two.gates.resident_stateless_bif().as_ref().unwrap();
    assert_eq!(holder.arguments[0], two.nil_word);
    assert_eq!(holder.arguments[1], original_destination);
    assert_eq!(two.y_stack[0], original_destination);
}

/// Constructed-input law for both original table resolution and the cached
/// static slot. The actual generic holder must retain the caller's X/Y
/// destination; this does not claim compiled-bytecode or runtime coverage.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_bif0_static_hint_preserves_dictionary_route_and_xy_destination() {
    let bifs = BifTable::new();
    let bif = bifs.lookup("erlang", "get", 0).unwrap();
    let module = activated_portable_test_module(
        [
            erly_symbols::Atom::known("bif0_hint_test"),
            erly_symbols::Atom::known("erlang"),
            erly_symbols::Atom::known("get"),
        ],
        0,
        &[],
        |_| vec![Instruction::Return],
        dreamvm_ir::LabelOffsets::new(),
    );
    let erlang = module
        .module()
        .atom_image
        .locus_of(&erly_symbols::Atom::known("erlang"))
        .unwrap();
    let get = module
        .module()
        .atom_image
        .locus_of(&erly_symbols::Atom::known("get"))
        .unwrap();
    for hinted in [false, true] {
        for destination in [Register::X(7), Register::Y(0)] {
            let mut process = make_process();
            process.y_stack.push(process.nil_word);
            process.y_top = 1;
            process.stack_words = 2;
            let mut target = dreamvm_ir::ExtFunc::new(erlang, get, 0);
            if hinted {
                target.set_bif_ref(bif);
            }
            let request = {
                let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, None);
                resident_pdict_request(
                    dispatcher
                        .op_bif0(&target, &destination, &test_dispatch_borrow(&module))
                        .expect_err("fresh static dictionary body requests original settlement"),
                )
            };
            assert_eq!(
                request.target,
                ResidentBifTarget::ProcessDictionary {
                    bif,
                    operation: ProcessDictionaryOperation::GetAll,
                }
            );
            assert_eq!(request.destination, destination);
            assert_eq!(request.site, ResidentStatelessBifSite::Bif);
            assert!(!request.tail);
            assert!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .arguments
                    .is_empty()
            );
        }
    }
}

/// Unit-level process-slot qualification. An invalid destination stops the
/// valid routes before a provider can run; an invalid cached slot must be
/// refused even earlier. Real scheduled self/node behavior is separate.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_bif0_process_hint_validates_slot_before_destination_or_effects() {
    let bifs = BifTable::new();
    let providers = ProcessBifTable::new();
    assert!(bifs.lookup("erlang", "self", 0).is_none());
    let self_slot = providers.lookup("erlang", "self", 0).unwrap();
    assert!(providers.selected_index(self_slot).is_some());
    assert!(providers.selected_index(1_000_000).is_none());
    let atoms = Arc::new(make_atom_table());
    let module = activated_portable_test_module(
        [
            erly_symbols::Atom::known("bif0_process_hint_test"),
            erly_symbols::Atom::known("erlang"),
            erly_symbols::Atom::known("self"),
        ],
        0,
        &[],
        |_| vec![Instruction::Return],
        dreamvm_ir::LabelOffsets::new(),
    );
    let erlang = module
        .module()
        .atom_image
        .locus_of(&erly_symbols::Atom::known("erlang"))
        .unwrap();
    let self_name = module
        .module()
        .atom_image
        .locus_of(&erly_symbols::Atom::known("self"))
        .unwrap();
    for mode in 0..3 {
        let mut process = make_process();
        let original = (process.ip, process.fcalls, process.x_regs.clone());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
        let mut target = dreamvm_ir::ExtFunc::new(erlang, self_name, 0);
        if mode == 1 {
            target.set_process_bif(u32::try_from(self_slot).unwrap());
        }
        if mode == 2 {
            target.set_process_bif(1_000_000);
        }
        let failure = {
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            dispatcher
                .op_bif0(&target, &Register::Y(0), &test_dispatch_borrow(&module))
                .expect_err("Y0 is unavailable and no provider may execute")
        };
        if mode == 2 {
            assert!(matches!(
                failure,
                InterpError::StatelessBifDispatchFailed(ResidentStatelessBifFailure::Dispatch)
            ));
        } else {
            assert!(matches!(
                failure,
                InterpError::ProcessBifPrepublicationFailed {
                    failure: ResidentStatelessBifFailure::DestinationReservation,
                }
            ));
        }
        assert_eq!(
            (process.ip, process.fcalls, process.x_regs.clone()),
            original
        );
        assert!(process.gates.resident_stateless_bif().is_none());
        assert!(process.y_stack.is_empty());
    }
}

/// Constructed callback custody and debit law: prebody retains its exact
/// packet, and a paid entry remains paid through the ready terminal replay.
#[cfg(target_pointer_width = "64")]
#[test]
fn stateless_prebody_keeps_the_original_packet_and_paid_entry() {
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    dreamvm_bif_erlang::set_current_vm(Arc::new(
        dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock"),
    ));
    let bifs = BifTable::new();
    let module = activated_portable_test_module(
        [
            Atom::known("stateless_prebody"),
            Atom::known("erlang"),
            Atom::known("abs"),
        ],
        0,
        &[],
        |loci| {
            vec![
                Instruction::CallExt {
                    arity: 1,
                    dest: ExtFunc::new(loci[1], loci[2], 1),
                },
                Instruction::Return,
            ]
        },
        dreamvm_ir::LabelOffsets::new(),
    );
    let bif = bifs.lookup("erlang", "abs", 1).unwrap();
    let value = dreamvm_term::execution_word_proof().small(43).unwrap();
    for paid in [false, true] {
        let mut process = make_process();
        process.seed_activated_dispatch_module(&module);
        process.x_regs[0] = value;
        let bank = process.x_regs.clone();
        let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
        let request = match process.prepare_resident_stateless_bif_x_prefix(
            bif,
            ResidentStatelessBifSite::CallExt,
            Register::X(0),
            Label::NO_FAIL,
            false,
            owner,
            1,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => request,
            other => panic!("original packet: {other:?}"),
        };
        let generation = request.generation;
        let activated = request.activated.as_ptr();
        let request = if paid {
            process.fcalls = 0;
            process.park_stateless_bif_prebody(request).unwrap();
            assert_eq!(process.x_regs, bank);
            let original_owner = process
                .dispatch_module
                .as_ref()
                .unwrap()
                .catch_owner()
                .execution_owner();
            let foreign = minimal_module(vec![Instruction::Return]);
            let foreign_owner = ExecutionModuleOwner::activated(foreign);
            assert!(process.take_stateless_bif_prebody(&foreign_owner).is_err());
            assert!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .prebody_request
                    .is_some()
            );
            process.ip = 1;
            assert!(process.take_stateless_bif_prebody(&original_owner).is_err());
            assert!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .prebody_request
                    .is_some()
            );
            process.ip = 0;
            let request = process
                .take_stateless_bif_prebody(&original_owner)
                .unwrap()
                .unwrap();
            assert!(
                process
                    .take_stateless_bif_prebody(&original_owner)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(request.generation, generation);
            assert_eq!(
                request.activated.as_ptr(),
                activated,
                "same original packet storage"
            );
            assert_eq!(
                process.fcalls, 0,
                "retention neither refunds entry nor invokes body"
            );
            request
        } else {
            let mut request = request;
            process
                .publish_resident_stateless_bif_inline_admission(&mut request)
                .unwrap();
            request
        };
        let target = process.prepare_resident_stateless_bif(&request).unwrap();
        process
            .finish_resident_stateless_bif_return_argument(target, 0)
            .unwrap();
        process.fcalls = 100;
        let answer = test_dispatcher(&mut process, &module, &bifs, None)
            .with_preemptible(false)
            .run_slot(false)
            .unwrap();
        assert_eq!(answer, value);
        assert_eq!(
            100 - process.fcalls,
            if paid { 1 } else { 2 },
            "only an unpaid source charges CallExt before Return"
        );
        assert!(
            process.gates.resident_stateless_bif().is_none(),
            "terminal consumes the same receipt"
        );
    }
}

/// Constructed prebody handoff: exhausted admission retains the original
/// expanded prefix and outer inputs without publishing a trap future or body.
#[cfg(target_pointer_width = "64")]
#[test]
fn prebody_process_call_keeps_expanded_apply_roots_without_a_future() {
    let bifs = BifTable::new();
    let providers = ProcessBifTable::new();
    let index = providers
        .lookup("erlang", "is_process_alive", 1)
        .and_then(|index| providers.selected_index(index))
        .unwrap();
    let module = minimal_module(vec![Instruction::Return]);
    let mut process = make_process();
    let word = |value| dreamvm_term::execution_word_proof().small(value).unwrap();
    let outer = [word(11), word(12), word(13)];
    let target = word(41);
    process.x_regs[..3].copy_from_slice(&outer);
    let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, None).with_preemptible(true);
    dispatcher
        .push_selected_dynamic_apply_outer(outer, 3)
        .unwrap();
    dispatcher.process.x_regs[0] = target;
    dispatcher.process.fcalls = 0;
    let original_bank = dispatcher.process.x_regs.clone();
    let call = dispatcher
        .process
        .prepare_direct_process_bif_call(
            index,
            ResidentStatelessBifSite::CallExt,
            Register::X(0),
            Label::NO_FAIL,
            false,
            dispatcher.cur_module.owner().dispatch_borrow(),
            1,
        )
        .unwrap();
    let mut retained = Some(call);
    let fallback = ProcessBifMfaFallback {
        module: AtomIndex::pack(Atom::known("erlang"), 0, 0),
        function: AtomIndex::pack(Atom::known("is_process_alive"), 0, 0),
        arity: 1,
        site: DispatchSite::Apply3 { is_tail: false },
    };
    let step =
        dispatcher.dispatch_direct_process_bif_retaining_call(&mut retained, true, Some(fallback));
    assert!(matches!(step, Ok(DispatchStep::Yield { resume_ip: 0 })));
    assert!(retained.is_none(), "the original call moves into its phase");
    assert_eq!(dispatcher.process.fcalls, 0, "prebody has no body debit");
    assert_eq!(dispatcher.process.x_regs, original_bank);
    assert!(!dispatcher.process.has_parked_direct_process_bif_trap());
    dispatcher.finish_selected_dynamic_apply_outer(&step);
    assert!(dispatcher.process.pending_dynamic_apply_replay);
    assert_eq!(dispatcher.process.cold.pending_dynamic_apply_outer.len(), 1);
    assert_eq!(
        dispatcher.process.cold.pending_dynamic_apply_outer[0].roots,
        outer
    );
    let holder = dispatcher
        .process
        .cold
        .parked_direct_process_bif_trap
        .as_ref()
        .unwrap();
    assert_eq!(holder.stage, ParkedResidentProcessBifTrapStage::BeforeBody);
    assert_eq!(holder.call.bif, index);
    assert!(holder.fallback.is_some());
    dispatcher.save_dispatch_module();
    let holder = dispatcher
        .process
        .cold
        .parked_direct_process_bif_trap
        .as_ref()
        .unwrap();
    assert_eq!(
        dispatcher
            .process
            .direct_process_bif_argument_word(&holder.call, 0)
            .unwrap(),
        target
    );
    drop(dispatcher);
    let stopped = test_dispatcher(&mut process, &module, &bifs, None).run();
    assert!(matches!(
        stopped,
        Err(InterpError::Yielded { resume_ip: 0 })
    ));
    let holder = process
        .cold
        .parked_direct_process_bif_trap
        .as_ref()
        .unwrap();
    assert_eq!(holder.stage, ParkedResidentProcessBifTrapStage::BeforeBody);
    assert_eq!(
        process
            .direct_process_bif_argument_word(&holder.call, 0)
            .unwrap(),
        target
    );
    assert_eq!(
        process.fcalls, 0,
        "the uninvoked body retains its exhausted source"
    );
}

/// Constructed direct-call handoff: the scheduler still reads the target
/// prefix before a same-IP yield restores the original dynamic apply roots.
#[cfg(target_pointer_width = "64")]
#[test]
fn dynamic_apply_retains_outer_during_direct_process_settlement() {
    let bifs = BifTable::new();
    let providers = ProcessBifTable::new();
    let index = providers
        .lookup("erlang", "is_process_alive", 1)
        .and_then(|index| providers.selected_index(index))
        .unwrap();
    let module = minimal_module(vec![Instruction::Return, Instruction::Return]);
    for completed in [false, true] {
        let mut process = make_process();
        let word = |value| dreamvm_term::execution_word_proof().small(value).unwrap();
        let outer = [word(11), word(12), word(13)];
        let target = word(41);
        process.x_regs[..3].copy_from_slice(&outer);
        let step = {
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, None);
            dispatcher
                .push_selected_dynamic_apply_outer(outer, 3)
                .unwrap();
            dispatcher.process.x_regs[0] = target;
            let call = dispatcher
                .process
                .prepare_direct_process_bif_call(
                    index,
                    ResidentStatelessBifSite::CallExt,
                    Register::X(0),
                    Label::NO_FAIL,
                    false,
                    dispatcher.cur_module.owner().dispatch_borrow(),
                    1,
                )
                .unwrap();
            let step = Err(dispatcher.process.publish_process_bif_completion(
                ResidentProcessBifCompletion {
                    call,
                    invocation: ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnArgument(0),
                        retained_pins: Vec::new(),
                    },
                    effect: None,
                },
            ));
            assert!(!selected_dynamic_mfa_requires_register_restore(&step));
            dispatcher.finish_selected_dynamic_apply_outer(&step);
            dispatcher.save_dispatch_module();
            step
        };
        assert!(process.pending_dynamic_apply_replay);
        assert_eq!(process.cold.pending_dynamic_apply_outer.len(), 1);
        assert_eq!(process.x_regs[0], target);
        let Err(InterpError::ProcessBifSettlementReady) = step else {
            unreachable!("the original direct completion is retained");
        };
        let completion = process
            .take_process_bif_completion()
            .expect("the stop names its completion");
        assert_eq!(
            process
                .direct_process_bif_argument_word(&completion.call, 0)
                .unwrap(),
            target
        );
        if completed {
            process
                .finish_direct_process_bif_return_argument(completion.call, 0)
                .unwrap();
        }
        // A retained preparation yield does not install the staged terminal.
        // The ordinary next slot restores the original outer input cohort.
        let result = test_dispatcher(&mut process, &module, &bifs, None)
            .with_preemptible(false)
            .run_slot(false)
            .unwrap();
        let mut expected = outer;
        if completed {
            expected[0] = target;
        }
        assert_eq!(result, expected[0]);
        assert_eq!(&process.x_regs[..3], &expected);
        assert!(!process.pending_dynamic_apply_replay);
        assert!(process.cold.pending_dynamic_apply_outer.is_empty());
    }
}

/// Constructed call-terminal law. The pinned GC wrapper leaves a four-word
/// option tuple in X1 before its self-GC call; the real unread differentials
/// cover that loaded wrapper and the resulting post-Minor quantities.
#[test]
fn self_gc_external_return_retires_dead_x_before_collection() {
    use core::convert::Infallible;

    let atoms = Arc::new(make_atom_table());
    let activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let providers = ProcessBifTable::new();
    let index = providers
        .lookup("erts_internal", "garbage_collect", 1)
        .and_then(|index| providers.selected_index(index))
        .unwrap();
    let module = minimal_module(vec![Instruction::Return, Instruction::Return]);
    let proof = dreamvm_term::execution_word_proof();
    for (site, destination, self_gc, retire_x) in [
        (
            ResidentStatelessBifSite::CallExt,
            Register::X(0),
            true,
            true,
        ),
        (
            ResidentStatelessBifSite::CallExtOnly,
            Register::X(0),
            true,
            true,
        ),
        (ResidentStatelessBifSite::Bif, Register::X(0), true, false),
        (ResidentStatelessBifSite::GcBif, Register::X(0), true, false),
        (
            ResidentStatelessBifSite::NifStartBifIntercept,
            Register::X(0),
            true,
            false,
        ),
        (
            ResidentStatelessBifSite::CallExt,
            Register::X(3),
            true,
            false,
        ),
        (
            ResidentStatelessBifSite::CallExt,
            Register::X(0),
            false,
            false,
        ),
    ] {
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&activation.lease).unwrap();
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(0, 0).unwrap(), scope)
        });
        heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let tag = builder.atom(Atom::known("gcopt"))?;
                let sync = builder.atom(Atom::known("sync"))?;
                let minor = builder.atom(Atom::known("minor"))?;
                let options = builder.tuple(&[tag, sync, minor])?;
                builder.select_result(options)
            })
            .unwrap();
            scope
                .prepare_term_build(
                    &activation.lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
                    |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap_or_else(|_| panic!("the original option tuple fits"))
                .build()
                .unwrap()
                .into_parts()
                .0
                .publish_into(&mut process.x_regs[1]);
        });
        let options = process.x_regs[1];
        process.x_regs[0] = proof.atom(atoms.intern("minor").unwrap().index()).unwrap();
        process.x_regs[2] = proof.small(19).unwrap();
        let retained_y = proof.small(37).unwrap();
        process.y_stack.push(retained_y);
        process.y_top = 1;
        process.stack_words = 1;
        process.seed_activated_dispatch_module(&module);
        let call = process
            .prepare_direct_process_bif_call(
                index,
                site,
                destination,
                Label::NO_FAIL,
                matches!(
                    site,
                    ResidentStatelessBifSite::CallExtOnly
                        | ResidentStatelessBifSite::NifStartBifIntercept
                ),
                process.dispatch_module.as_ref().unwrap().dispatch_borrow(),
                1,
            )
            .unwrap();
        let result_atom = atoms.intern("true").unwrap();
        heap.with_term_scope(|scope| {
            if self_gc {
                process.finish_direct_self_gc_return_atom(&scope, call, &result_atom)
            } else {
                process.finish_direct_process_bif_return_atom(&scope, call, &result_atom)
            }
            .unwrap();
        });
        let Register::X(result_index) = destination else {
            unreachable!()
        };
        assert_eq!(
            process.x_regs[result_index as usize],
            proof.atom(result_atom.index()).unwrap()
        );
        assert_eq!(process.y_stack, [retained_y]);
        if retire_x {
            assert!(
                process.x_regs[1..]
                    .iter()
                    .all(|word| *word == process.nil_word)
            );
        } else {
            assert_eq!(process.x_regs[1], options);
            assert_eq!(process.x_regs[2], proof.small(19).unwrap());
        }
        let lifecycle = InterpreterExecutionRootLifecycle::Running {
            x_extent: process.x_regs.len(),
            y_extent: process.y_stack.len(),
        };
        let root_count = process
            .execution_root_counts(lifecycle, false)
            .counts
            .iter()
            .sum();
        heap.collect_with_region_root_inventory(
            &activation.lease,
            dreamvm_term::RegionSetCollectionKind::Full,
            |admission| {
                let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
                process.visit_execution_roots_mut(
                    lifecycle,
                    |_, root| {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    },
                    |_, _, _, _, _| unreachable!(),
                    |_, _, _, _| unreachable!(),
                    |_, _, _, _| unreachable!(),
                    |_, _, _, _, _| unreachable!(),
                    |_, _, _, _, _, _| unreachable!(),
                );
                Ok::<_, Infallible>((roots, dreamvm_gc::ProcessRegionPostCollection::none()))
            },
        )
        .unwrap();
        assert_eq!(heap.observation().young_len, if retire_x { 0 } else { 4 });
        assert_eq!(process.y_stack, [retained_y]);
    }
}

/// Constructed original-entry custody law; the paired loaded prim_inet
/// consumer proves the actual provider refusal and BEAM fallback behavior.
#[test]
fn selected_local_replacement_fallback_preserves_entry_and_rejects_terminal() {
    let bifs = BifTable::new();
    let module = activated_empty_test_module(
        "declined_local_replacement",
        vec![Instruction::Label { n: 1 }, Instruction::Return],
        dreamvm_ir::LabelOffsets::new(),
    );
    let bif = dreamvm_term::BifResolver::resolve_bif(
        &bifs,
        &erly_symbols::Atom::known("erlang"),
        &erly_symbols::Atom::known("abs"),
        1,
    )
    .expect("the actual stateless provider is linked");
    for completed in [false, true] {
        let mut process = make_process();
        process.seed_activated_dispatch_module(&module);
        let word = dreamvm_term::execution_word_proof().small(47).unwrap();
        process.x_regs[0] = word;
        let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
        let request = match process.prepare_resident_stateless_bif_x_prefix(
            bif,
            ResidentStatelessBifSite::NifStartBifIntercept,
            Register::X(0),
            Label::NO_FAIL,
            true,
            owner,
            1,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => request,
            other => panic!("original local admission: {other:?}"),
        };
        let target = process.prepare_resident_stateless_bif(&request).unwrap();
        let debit = process.fcalls;
        let depth = process.call_stack.len();
        process.ip = 1;
        assert!(
            process
                .finish_resident_stateless_local_fallback(&request)
                .is_err()
        );
        process.ip = 0;
        let original_owner = process.dispatch_module.take();
        assert!(
            process
                .finish_resident_stateless_local_fallback(&request)
                .is_err()
        );
        process.dispatch_module = original_owner;
        if completed {
            process
                .finish_resident_stateless_bif_return_immediate(target, word)
                .unwrap();
            assert!(
                process
                    .finish_resident_stateless_local_fallback(&request)
                    .is_err()
            );
            assert!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .terminal
                    .is_some()
            );
            assert_eq!(process.ip, 0);
        } else {
            process
                .finish_resident_stateless_local_fallback(&request)
                .unwrap();
            assert_eq!(process.ip, 1);
            assert!(process.gates.resident_stateless_bif().is_none());
            assert!(
                process
                    .finish_resident_stateless_local_fallback(&request)
                    .is_err()
            );
        }
        assert_eq!(process.fcalls, debit);
        assert_eq!(process.call_stack.len(), depth);
        assert_eq!(process.x_regs[0], word);
    }
}

/// Constructed replay law for a real process-resolver alias. The scheduler
/// has already installed the result; opcode replay must consume that exact
/// terminal without preparing or invoking another process-BIF body.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_process_alias_consumes_ready_terminal_once() {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let providers = ProcessBifTable::new();
    let atoms = Arc::new(make_atom_table());
    let module = activated_portable_test_module(
        [
            erly_symbols::Atom::known("ready_process_alias"),
            erly_symbols::Atom::known("erlang"),
            erly_symbols::Atom::known("self"),
        ],
        0,
        &[],
        |_| vec![Instruction::Return],
        dreamvm_ir::LabelOffsets::new(),
    );
    let bif = dreamvm_term::BifResolver::resolve_bif(
        &bifs,
        &erly_symbols::Atom::known("erlang"),
        &erly_symbols::Atom::known("self"),
        0,
    )
    .expect("the canonical resolver supplies the process alias");
    for destination in [Register::X(7), Register::Y(0)] {
        let mut process = make_process();
        process.y_stack.push(process.nil_word);
        process.y_top = 1;
        process.stack_words = 2;
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
        let request = {
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            let result = dispatcher
                .dispatch_resident_stateless_opcode(bif, &[], destination, Label::NO_FAIL, false, 0)
                .expect_err("the process alias requests original operand admission");
            dispatcher.save_dispatch_module();
            match result {
                InterpError::StatelessBifDispatchRequested { request } => request,
                error => panic!("original process alias admission: {error:?}"),
            }
        };
        assert!(matches!(
            request.target,
            ResidentBifTarget::InlineProcessBif(_)
        ));
        process.prepare_resident_stateless_bif(&request).unwrap();
        let answer = dreamvm_term::execution_word_proof().small(41).unwrap();
        arm_test_pdict_return(&mut process, answer);
        let original_ip = process.ip;
        let original_generation = process.next_resident_stateless_bif_generation;
        // A ready result does not weaken destination/request qualification.
        for (mismatched_destination, gc_aware) in [(Register::X(6), false), (destination, true)] {
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            assert!(matches!(
                dispatcher.dispatch_resident_stateless_opcode(
                    bif,
                    &[],
                    mismatched_destination,
                    Label::NO_FAIL,
                    gc_aware,
                    0,
                ),
                Err(InterpError::StatelessBifDispatchFailed(
                    ResidentStatelessBifFailure::StaleRequest
                ))
            ));
            dispatcher.save_dispatch_module();
        }
        let step = {
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            dispatcher
                .dispatch_resident_stateless_opcode(bif, &[], destination, Label::NO_FAIL, false, 0)
                .expect("ready process result replays without reinvoking its body")
        };
        assert!(matches!(step, DispatchStep::Continue));
        assert_eq!(process.ip, original_ip + 1);
        assert_eq!(
            process.next_resident_stateless_bif_generation,
            original_generation
        );
        assert!(process.gates.resident_stateless_bif().is_none());
        let actual = match destination {
            Register::X(index) => process.x_regs[usize::from(index)],
            Register::Y(_) => process.y_stack[0],
        };
        assert_eq!(actual, answer);
    }
}

#[cfg(target_pointer_width = "64")]
fn arm_test_pdict_return(process: &mut Process, result: ProcessWord) {
    let holder = process
        .gates
        .resident_stateless_bif_mut()
        .as_mut()
        .expect("the fresh pdict request retains its generic holder");
    holder.result = result;
    holder.terminal = Some(ResidentStatelessBifTerminal::Return);
}

// A direct opcode proof has no scheduler postlease callback. Withdraw only
// the original typed receipt after the dispatcher borrow has returned.
#[cfg(target_pointer_width = "64")]
#[allow(clippy::result_large_err)]
fn dispatch_pdict_with_retirement(
    process: &mut Process,
    module: &Arc<ActivatedExecutionModule>,
    bifs: &BifTable,
) -> Result<ProcessWord, InterpError> {
    loop {
        let result = dispatch_loop(process, module, bifs, None, false);
        let Err(InterpError::ResidentSourceRetirementRequired { resume_ip }) = result else {
            return result;
        };
        assert_eq!(resume_ip, process.ip);
        process
            .take_resident_code_mutation_retirement()
            .expect("retirement service retains its original receipt")
            .retire()
            .unwrap_or_else(|_| panic!("pdict proof source retirement must complete"));
    }
}

/// Pdict settlement refunds the first opcode admission. A direct light-BIF
/// replay pays ingress once; exported Apply ingress adds no debit. Both
/// paths pay their final return, and this ready-holder proof adds no body
/// work on behalf of the separately charged dictionary commit.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_pdict_external_and_dynamic_replay_charge_each_opcode_once() {
    // Direct dispatcher tests install the VM context supplied by a real slot.
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    dreamvm_bif_erlang::set_current_vm(Arc::new(
        dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock"),
    ));
    let bifs = BifTable::new();
    let (atom_image, [module_name, erlang, get]) = portable_test_atoms([
        erly_symbols::Atom::known("pdict_reduction_test"),
        erly_symbols::Atom::known("erlang"),
        erly_symbols::Atom::known("get"),
    ]);
    let external = activate_test_module(
        DreamModule::with_defaults(
            atom_image.clone(),
            module_name,
            Vec::new(),
            vec![
                Instruction::CallExt {
                    arity: 1,
                    dest: dreamvm_ir::ExtFunc::new(erlang, get, 1),
                },
                Instruction::Return,
            ],
            dreamvm_ir::LabelOffsets::new(),
        ),
        &Arc::new(make_atom_table()),
    );
    let key = dreamvm_term::execution_word_proof().small(41).unwrap();
    let mut external_process = make_process();
    external_process.x_regs[0] = key;
    let external_budget = external_process.fcalls;
    let external_error = dispatch_pdict_with_retirement(&mut external_process, &external, &bifs)
        .expect_err("fresh CallExt pdict route must request settlement");
    let external_request = resident_pdict_request(external_error);
    assert_eq!(external_request.site, ResidentStatelessBifSite::CallExt);
    assert_eq!(external_process.fcalls, external_budget);
    arm_test_pdict_return(&mut external_process, key);
    assert_eq!(
        dispatch_pdict_with_retirement(&mut external_process, &external, &bifs)
            .expect("ready CallExt pdict holder must replay"),
        key
    );
    assert_eq!(external_budget - external_process.fcalls, 2);

    let dynamic_atoms = Arc::new(make_atom_table());
    let dynamic = activate_test_module(
        DreamModule::with_defaults(
            atom_image,
            module_name,
            Vec::new(),
            vec![Instruction::Apply { arity: 1 }, Instruction::Return],
            dreamvm_ir::LabelOffsets::new(),
        ),
        &dynamic_atoms,
    );
    let proof = dreamvm_term::execution_word_proof();
    let mut dynamic_process = make_process();
    dynamic_process.x_regs[0] = key;
    dynamic_process.x_regs[1] = proof.atom(dynamic.atom(erlang).unwrap().index()).unwrap();
    dynamic_process.x_regs[2] = proof.atom(dynamic.atom(get).unwrap().index()).unwrap();
    let dynamic_budget = dynamic_process.fcalls;
    let mut dynamic_table = ProcessTable::new(Arc::clone(&dynamic_atoms));
    let mut dynamic_heap =
        dreamvm_gc::ProcessHeap::new_in_term_domain(dynamic_table.term_domain_lease())
            .expect("dynamic opcode proof heap shares its lexical term domain");
    let dynamic_providers = ProcessBifTable::new();
    let dynamic_vm = dreamvm_bif_erlang::current_vm().expect("proof installed its VM");
    // Preserve the exact source-bearing refusal while the proof services
    // its original postlease retirement; boxing would change that handoff.
    #[allow(clippy::result_large_err)]
    let mut dispatch_dynamic = |process: &mut Process| loop {
        let result = dynamic_heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut ctx = ProcessBifCtx::for_test(
                &mut dynamic_table,
                &dynamic_providers,
                &dynamic_atoms,
                &bif_services,
            );
            ctx.term_context = Some(&terms);
            ctx.vm_registries = Some(&dynamic_vm);
            dispatch_loop(process, &dynamic, &bifs, Some(&mut ctx), false)
        });
        let Err(InterpError::ResidentSourceRetirementRequired { resume_ip }) = result else {
            break result;
        };
        assert_eq!(resume_ip, process.ip);
        process
            .take_resident_code_mutation_retirement()
            .expect("dynamic replay retains its original postlease receipt")
            .retire()
            .unwrap_or_else(|_| panic!("dynamic proof retirement must complete"));
    };

    let dynamic_error = dispatch_dynamic(&mut dynamic_process)
        .expect_err("fresh Apply pdict route must request settlement");
    let dynamic_request = resident_pdict_request(dynamic_error);
    assert_eq!(dynamic_request.site, ResidentStatelessBifSite::CallExt);
    assert_eq!(dynamic_process.fcalls, dynamic_budget);
    arm_test_pdict_return(&mut dynamic_process, key);
    assert_eq!(
        dispatch_dynamic(&mut dynamic_process).expect("ready Apply pdict holder must replay"),
        key
    );
    assert_eq!(dynamic_budget - dynamic_process.fcalls, 1);
}

/// A ready CallExtOnly pdict holder consumes the existing caller frame and
/// resumes through that frame's exact owner without adding another frame.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_pdict_tail_replay_restores_the_exact_caller_owner() {
    // Direct dispatcher tests install the VM context supplied by a real slot.
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    dreamvm_bif_erlang::set_current_vm(Arc::new(
        dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock"),
    ));
    let bifs = BifTable::new();
    let caller = activated_portable_test_module(
        [
            erly_symbols::Atom::known("pdict_tail_caller"),
            erly_symbols::Atom::known("erlang"),
            erly_symbols::Atom::known("get"),
        ],
        0,
        &[],
        |loci| {
            vec![Instruction::CallExtOnly {
                arity: 1,
                dest: dreamvm_ir::ExtFunc::new(loci[1], loci[2], 1),
            }]
        },
        dreamvm_ir::LabelOffsets::new(),
    );
    let outer = minimal_module(vec![Instruction::Return]);
    let outer_owner = ExecutionModuleOwner::activated(Arc::clone(&outer));
    let key = dreamvm_term::execution_word_proof().small(43).unwrap();
    let mut process = make_process();
    process.x_regs[0] = key;
    process.push_return_frame(ReturnFrame {
        return_ip: 0,
        return_module: Some(outer_owner),
        caller_y_top: 0,
        caller_stack_words: 0,
        return_attachment: None,
        retained_y_ceiling: 0,
        native_caller: None,
        #[cfg(feature = "scoped-transaction-jit")]
        transaction_caller: false,
    });

    let error = dispatch_pdict_with_retirement(&mut process, &caller, &bifs)
        .expect_err("fresh CallExtOnly pdict route must request settlement");
    let request = resident_pdict_request(error);
    assert_eq!(request.site, ResidentStatelessBifSite::CallExtOnly);
    assert_eq!(process.call_stack.len(), 1);
    arm_test_pdict_return(&mut process, key);
    assert_eq!(
        dispatch_pdict_with_retirement(&mut process, &caller, &bifs)
            .expect("tail pdict replay must return through the outer owner"),
        key
    );
    assert!(process.call_stack.is_empty());
}

/// Preparation distinguishes replacement from insertion, and repeating a
/// prepublication preparation cannot mutate dictionary roots or execution.
#[cfg(target_pointer_width = "64")]
#[test]
fn selected_pdict_put_preparation_retains_bucket_owner_until_commit() {
    fn seed_dictionary(
        process: &mut Process,
        heap: &mut dreamvm_gc::ProcessHeap,
        lease: &dreamvm_term::SchedulerTermLease,
        key: i64,
        value: i64,
    ) {
        let proof = dreamvm_term::execution_word_proof();
        let key_word = proof.small(key).unwrap();
        let hash = heap
            .with_term_scope(|mut scope| scope.process_dictionary_key_hash(key_word))
            .expect("seed key hashes in the original heap");
        let bucket = dreamvm_term::ResidentProcessDictionary::index_for_slots(8, hash).unwrap();
        let mut candidate = process
            .pdict
            .prepare_candidate(proof.nil(), 8, 1, &[bucket])
            .expect("seed reserves one bucket");
        let plan = dreamvm_term::PreparedTermBuildCohortPlan::build(0, |builder, _| {
            let key = builder.small(key)?;
            let value = builder.small(value)?;
            let tuple = builder.tuple(&[key, value])?;
            builder.select_cohort_results(&[tuple])
        })
        .unwrap()
        .into_transaction_plan();
        let root = heap.with_term_scope(|mut scope| {
            let built = scope
                .prepare_same_vm_owned_term_term_build(
                    lease,
                    Vec::new(),
                    plan,
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .install()
                .unwrap()
                .into_parts()
                .0;
            let mut outputs = built.into_cohort().unwrap().into_values();
            let mut root = scope.nil();
            outputs.next().unwrap().publish_into(&mut root);
            assert!(outputs.next().is_none());
            root
        });
        candidate.publish_changed_root(0, root).unwrap();
        candidate.commit(&mut process.pdict).unwrap();
    }

    fn reserve_put(
        process: &mut Process,
        module: &Arc<ActivatedExecutionModule>,
        bifs: &BifTable,
        key: ProcessWord,
        value: ProcessWord,
    ) -> ResidentStatelessBifRequest {
        let mut arguments = Vec::with_capacity(2);
        arguments.extend([key, value]);
        resident_pdict_request(
            process
                .reserve_resident_stateless_bif(
                    ResidentBifTarget::ProcessDictionary {
                        bif: bifs.lookup("erlang", "put", 2).unwrap(),
                        operation: ProcessDictionaryOperation::Put,
                    },
                    ResidentStatelessBifSite::Bif,
                    Register::X(4),
                    Label::NO_FAIL,
                    false,
                    test_dispatch_borrow(module),
                    arguments,
                    Vec::new(),
                    Vec::new(),
                    None,
                )
                .expect_err("put/2 must reserve the generic holder"),
        )
    }

    let bifs = BifTable::new();
    let module = minimal_module(vec![Instruction::Return]);
    let proof = dreamvm_term::execution_word_proof();
    let key = proof.small(47).unwrap();
    let new = proof.small(59).unwrap();
    let destination = proof.small(61).unwrap();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_owner, lease) = runtime
        .claim_term_domain_owner()
        .expect("one test term-domain owner");
    let mut heap =
        dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).expect("one test process heap");

    let mut replacement = make_process();
    seed_dictionary(&mut replacement, &mut heap, &lease, 47, 53);
    replacement.x_regs[4] = destination;
    let request = reserve_put(&mut replacement, &module, &bifs, key, new);
    let target = replacement
        .prepare_resident_stateless_bif(&request)
        .expect("replacement holder validates");
    let before_roots = (0..replacement.pdict.used_slots())
        .map(|index| replacement.pdict.bucket_root(index))
        .collect::<Vec<_>>();
    let before = (
        replacement.pdict.used_slots(),
        replacement.pdict.len(),
        replacement.x_regs[4],
        replacement.ip,
        replacement.fcalls,
    );
    heap.with_term_scope(|mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        for _ in 0..2 {
            let prepared = replacement
                .prepare_resident_process_dictionary(target, &terms)
                .expect("existing-key preparation needs no dictionary growth");
            assert_eq!(
                prepared.target.matched.map(|(_, position)| position),
                Some(0)
            );
            assert!(prepared.target.candidate.is_none());
        }
    });
    assert_eq!(
        (
            replacement.pdict.used_slots(),
            replacement.pdict.len(),
            replacement.x_regs[4],
            replacement.ip,
            replacement.fcalls,
        ),
        before,
    );
    assert_eq!(
        (0..replacement.pdict.used_slots())
            .map(|index| replacement.pdict.bucket_root(index))
            .collect::<Vec<_>>(),
        before_roots,
    );

    let mut insertion = make_process();
    let mut insertion_heap =
        dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).expect("one insertion heap");
    seed_dictionary(&mut insertion, &mut insertion_heap, &lease, 67, 53);
    insertion.x_regs[4] = destination;
    let request = reserve_put(&mut insertion, &module, &bifs, key, new);
    let target = insertion
        .prepare_resident_stateless_bif(&request)
        .expect("insertion holder validates");
    let before_dictionary = (insertion.pdict.used_slots(), insertion.pdict.len());
    let before_roots = (0..insertion.pdict.used_slots())
        .map(|index| insertion.pdict.bucket_root(index))
        .collect::<Vec<_>>();
    let before_execution = (insertion.x_regs[4], insertion.ip, insertion.fcalls);
    insertion_heap.with_term_scope(|mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let prepared = insertion
            .prepare_resident_process_dictionary(target, &terms)
            .expect("absent-key preparation reserves before publication");
        assert_eq!(prepared.target.matched, None);
        assert!(prepared.target.candidate.is_some());
    });
    assert_eq!(
        (insertion.pdict.used_slots(), insertion.pdict.len()),
        before_dictionary
    );
    assert_eq!(
        (0..insertion.pdict.used_slots())
            .map(|index| insertion.pdict.bucket_root(index))
            .collect::<Vec<_>>(),
        before_roots,
    );
    assert_eq!(
        (insertion.x_regs[4], insertion.ip, insertion.fcalls),
        before_execution,
    );
}

#[cfg(target_pointer_width = "64")]
fn map_update_failure_test_holder(
    stage: ResidentMapUpdateStage,
    fail: Label,
    fail_ip: Option<usize>,
    source: ResidentMapUpdateOperandLocus,
    pairs: Vec<(ResidentMapUpdateOperandLocus, ResidentMapUpdateOperandLocus)>,
    activated_values: Vec<ModuleValue>,
    pair_order: Vec<usize>,
) -> (Process, MapUpdateSettlementRequest) {
    let owner = ExecutionModuleOwner::activated(minimal_module(vec![Instruction::Return]));
    let dispatch = owner.dispatch_borrow();
    let mut process = make_process();
    let destination = Register::X(0);
    let dst = process
        .reserve_operand_destination(destination)
        .expect("the focused map test reserves X0");
    let original = process.x_regs[0];
    let generation = core::num::NonZeroU64::MIN;
    let pair_count = pairs.len();
    let activated_count = activated_values.len();
    let holder_storage = try_map_holder_storage().unwrap();
    process.resident_map_update = Some(ResidentMapUpdateOwner::from_reserved(
        holder_storage,
        ResidentMapUpdateHolder {
            completion: ResidentMapUpdateCompletion::Opcode,
            generation,
            resume_ip: 0,
            next_ip: 1,
            bif_tail: false,
            owner: dispatch.shared_dispatch_borrow(),
            operation: ResidentMapUpdateOperation::Exact,
            fail,
            fail_ip,
            destination,
            dst,
            live: 0,
            y_extent: 0,
            source,
            resolved_source_role: match source {
                ResidentMapUpdateOperandLocus::Resident(role) => Some(role),
                ResidentMapUpdateOperandLocus::Activated(_) => None,
            },
            pairs: pairs.into_boxed_slice(),
            resident_coordinates: Box::new([destination]),
            activated_values: activated_values.into_boxed_slice(),
            resolved_activated_roles: vec![None; activated_count].into_boxed_slice(),
            destination_root_ordinal: 0,
            roots: Box::new([original]),
            semantic_roots: Vec::new(),
            semantic_root_prefix: 0,
            semantic_root_admission: None,
            result: process.nil_word,
            result_initialized: false,
            pair_order: pair_order.into_boxed_slice(),
            pair_scratch: vec![0; pair_count].into_boxed_slice(),
            selections: Vec::new(),
            direct_hamt_candidates: None,
            source_kind: None,
            candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
            resident_candidate_root: None,
            flat_promotion_hashes: Vec::new(),
            flat_promotion_roles: Vec::new(),
            flat_promotion_order: Vec::new(),
            current_result_semantic_ordinal: None,
            pending_point: None,
            prepared_action: None,
            stage,
        },
    ));
    let request = MapUpdateSettlementRequest {
        generation,
        resume_ip: 0,
        live: 0,
        y_extent: 0,
        owner: dispatch,
        _thread_bound: core::marker::PhantomData,
    };
    (process, request)
}

#[cfg(target_pointer_width = "64")]
fn map_query_failure_test_holder(
    kind: ResidentMapQueryKind,
    fail: Label,
    fail_ip: Option<usize>,
    key_count: usize,
    next_pair: usize,
    missing: bool,
    destinations: Vec<Register>,
) -> (Process, GetMapElementsSettlementRequest) {
    let owner = ExecutionModuleOwner::activated(minimal_module(vec![Instruction::Return]));
    let dispatch = owner.dispatch_borrow();
    let mut process = make_process();
    let mut prepared_destinations = Vec::new();
    prepared_destinations
        .try_reserve_exact(destinations.len())
        .expect("the focused map-query test reserves destination metadata");
    for destination in destinations {
        let prepared = process
            .reserve_operand_destination(destination)
            .expect("the focused map-query test reserves its destination");
        prepared_destinations.push((destination, prepared));
    }
    let generation = core::num::NonZeroU64::MIN;
    let holder_storage = try_map_holder_storage().unwrap();
    process.resident_get_map_elements = Some(ResidentGetMapElementsOwner::from_reserved(
        holder_storage,
        ResidentGetMapElementsHolder {
            generation,
            resume_ip: 0,
            owner: dispatch.shared_dispatch_borrow(),
            kind,
            fail,
            fail_ip,
            source: ResidentMapUpdateOperandLocus::Resident(0),
            keys: vec![ResidentMapUpdateOperandLocus::Resident(0); key_count].into_boxed_slice(),
            default: None,
            resident_coordinates: Box::new([Register::X(0)]),
            activated_values: Box::new([]),
            roots: Box::new([process.x_regs[0]]),
            semantic_roots: Vec::new(),
            semantic_root_admission: None,
            candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
            destinations: prepared_destinations.into_boxed_slice(),
            next_pair,
            selection: None,
            missing,
            result: process.nil_word,
            result_initialized: false,
            result_complete: false,
        },
    ));
    let request = GetMapElementsSettlementRequest {
        prepared_progress: None,
        generation,
        resume_ip: 0,
        owner: dispatch,
        _thread_bound: core::marker::PhantomData,
    };
    (process, request)
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_take_holder_refusal_keeps_the_original_query_for_retry() {
    let (mut process, request) = map_query_failure_test_holder(
        ResidentMapQueryKind::Bif {
            operation: ResidentMapQueryBifOperation::MapsTake,
            site: ResidentStatelessBifSite::CallExt,
        },
        Label::NO_FAIL,
        None,
        1,
        1,
        false,
        vec![Register::X(0)],
    );
    let holder = process.resident_get_map_elements.as_mut().unwrap();
    holder.result_initialized = true;
    let original = &**holder as *const ResidentGetMapElementsHolder;
    let result = holder.result;
    let next_generation = process.next_map_update_generation;

    resident::map::reject_next_map_holder_for_test();
    assert!(matches!(
        process.bridge_map_take_query(&request),
        Err(GetMapElementsSettlementFailure::Allocation)
    ));
    let retained = process.resident_get_map_elements.as_ref().unwrap();
    assert_eq!(&**retained as *const ResidentGetMapElementsHolder, original);
    assert_eq!(retained.result, result);
    assert!(retained.result_initialized);
    assert_eq!(process.next_map_update_generation, next_generation);
    assert!(process.resident_map_update.is_none());

    process.bridge_map_take_query(&request).unwrap();
    assert!(process.resident_get_map_elements.is_none());
    assert!(process.resident_map_update.is_some());
}

#[cfg(target_pointer_width = "64")]
fn exercise_retained_map_query_selection(stale_destination: bool) {
    use crate::resident_owner_transfer::Custody;
    use core::{convert::Infallible, num::NonZeroU64};
    use dreamvm_term::{
        ModuleLiteralActivationIdentity, ModuleLiteralInput, PreparedLexicalSemanticOperandRef,
        PreparedLexicalSemanticPurpose, PreparedLexicalSemanticResult,
        PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceProgress, atom_registry,
    };
    use erly_etf::Term as EtfTerm;

    let activation = TestCodeActivation::new(Arc::new(make_atom_table()));
    let pid = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .mint_pid(1, 0)
        .unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 32)
        .expect("the focused map-query test creates one process heap");
    let mut process = heap.with_term_scope(|scope| Process::new_in_term_scope(pid, scope));
    let proof = dreamvm_term::execution_word_proof();
    let prefix = if stale_destination {
        proof.small(41).expect("41 is an immediate")
    } else {
        // An unreachable descriptor precedes the retained source so Full GC
        // must rewrite both its register and the query's independent root.
        for (ordinal, value) in [0.5, 1.5].into_iter().enumerate() {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.float(value)?;
                builder.select_result(value)
            })
            .unwrap();
            heap.with_term_scope(|mut scope| {
                let built = scope
                    .prepare_term_build(
                        &activation.lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                        |_admission| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                    )
                    .unwrap_or_else(|_| panic!("the query source builds"))
                    .build()
                    .unwrap()
                    .into_parts()
                    .0;
                built.publish_into(&mut process.x_regs[if ordinal == 0 { 3 } else { 0 }]);
            });
        }
        process.x_regs[3] = process.nil_word;
        process.x_regs[0]
    };
    process.x_regs[0] = prefix;
    process.y_stack = vec![process.nil_word; 2];
    process.y_top = 2;

    let owner = ExecutionModuleOwner::activated(minimal_module(vec![Instruction::Return]));
    let dispatch = owner.dispatch_borrow();
    let destinations = [Register::X(0), Register::Y(0)];
    let prepared_destinations = destinations
        .into_iter()
        .map(|register| {
            let prepared = process
                .reserve_operand_destination(register)
                .expect("both original destinations are valid at admission");
            (register, prepared)
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let generation = core::num::NonZeroU64::MIN;
    let holder_storage = try_map_holder_storage().unwrap();
    process.resident_get_map_elements = Some(ResidentGetMapElementsOwner::from_reserved(
        holder_storage,
        ResidentGetMapElementsHolder {
            generation,
            resume_ip: 0,
            owner: dispatch.shared_dispatch_borrow(),
            kind: ResidentMapQueryKind::GetMapElements,
            fail: Label::NO_FAIL,
            fail_ip: None,
            source: ResidentMapUpdateOperandLocus::Resident(0),
            keys: Box::new([
                ResidentMapUpdateOperandLocus::Resident(0),
                ResidentMapUpdateOperandLocus::Resident(0),
            ]),
            default: None,
            resident_coordinates: Box::new([Register::X(0)]),
            activated_values: Box::new([]),
            roots: Box::new([prefix]),
            semantic_roots: Vec::new(),
            semantic_root_admission: None,
            candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
            destinations: prepared_destinations,
            next_pair: 1,
            selection: None,
            missing: false,
            result: process.nil_word,
            result_initialized: false,
            result_complete: false,
        },
    ));
    let request = GetMapElementsSettlementRequest {
        prepared_progress: None,
        generation,
        resume_ip: 0,
        owner: dispatch,
        _thread_bound: core::marker::PhantomData,
    };

    if !stale_destination {
        let lifecycle = InterpreterExecutionRootLifecycle::Running {
            x_extent: 1,
            y_extent: 2,
        };
        let counts = process.execution_root_counts(lifecycle, false);
        let root_count: usize = counts.counts.iter().sum();
        heap.collect_with_region_root_inventory(
            &activation.lease,
            dreamvm_term::RegionSetCollectionKind::Full,
            |admission| {
                let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
                let query_start = core::cell::Cell::new(None);
                let mut next = 0;
                let mut post = None;
                process.visit_execution_roots_mut(
                    lifecycle,
                    |role, root| {
                        admission.admit(*root).unwrap();
                        if role == InterpreterExecutionRootRole::ResidentGetMapElementsSource
                            && query_start.get().is_none()
                        {
                            query_start.set(Some(next));
                        }
                        roots.push(root);
                        next += 1;
                    },
                    |_, _, _, _, _| {},
                    |generation, roots_len, semantic_len, workspace| {
                        post = Some(
                            dreamvm_gc::ProcessRegionPostCollection::none().with_map_query(
                                generation,
                                query_start.get().unwrap(),
                                counts.get(
                                    InterpreterExecutionRootRole::ResidentGetMapElementsSource,
                                ),
                                roots_len,
                                semantic_len,
                                workspace,
                            ),
                        );
                    },
                    |_, _, _, _| {},
                    |_, _, _, _, _| {},
                    |_, _, _, _, _, _| {},
                );
                assert_eq!(next, root_count);
                Ok::<_, Infallible>((roots, post.unwrap()))
            },
        )
        .unwrap_or_else(|_| panic!("the complete query inventory collects"));
        assert_ne!(process.x_regs[0], prefix);
        assert_eq!(
            process.resident_get_map_elements.as_deref().unwrap().roots[0],
            process.x_regs[0]
        );
    }

    let literals = activation
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Map(vec![(
                EtfTerm::SmallInteger(2),
                EtfTerm::SmallInteger(99),
            )]))],
            ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .expect("the one-entry map literal is valid in the activation owner");
    let capability = literals.lexical_semantic_capability();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    workspace.try_reserve_pair_capacity(8, 4).unwrap();
    workspace
        .begin_instruction_barrier(0, PreparedLexicalSemanticPurpose::GetMapElements)
        .unwrap();
    workspace.begin_get_map_elements_selection(1).unwrap();
    workspace.begin_operand_sequence(1).unwrap();
    loop {
        let progress = heap.with_term_scope(|mut scope| {
            let key = scope.small(2).unwrap();
            let role = literals.roles().first().unwrap();
            literals
                .select_role(role)
                .unwrap()
                .with_term_ref(|map| {
                    scope.start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticPurpose::GetMapElements,
                        PreparedLexicalSemanticOperandRef::Activated(&map),
                        PreparedLexicalSemanticOperandRef::Resident(key),
                        2,
                    )
                })
                .unwrap()
        });
        match progress.unwrap() {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Membership(Some(0)),
                ..
            } => break,
            other => panic!("the actual one-pair map selection returned {other:?}"),
        }
    }
    assert!(workspace.advance_operand_sequence().unwrap());
    let selection = heap
        .with_term_scope(|mut scope| {
            let role = literals.roles().first().unwrap();
            literals
                .select_role(role)
                .unwrap()
                .with_term_ref(|map| {
                    scope.finish_get_map_elements_selection(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticOperandRef::Activated(&map),
                    )
                })
                .unwrap()
        })
        .unwrap();
    process
        .resident_get_map_elements
        .as_deref_mut()
        .expect("the actual selected map holder remains resident")
        .selection = Some(selection);
    if !stale_destination {
        let foreign = TestCodeActivation::new(Arc::new(make_atom_table()));
        let holder = process.resident_get_map_elements.take().unwrap();
        process.resident_get_map_elements = Some(heap.with_term_scope(|mut scope| {
            let (forward, inverse) = holder.prepare(&mut scope, &activation.lease).unwrap();
            let flight = holder.withdraw(forward);
            assert!(
                ResidentGetMapElementsOwner::prepare_restore(&flight, &mut scope, &foreign.lease,)
                    .is_err()
            );
            ResidentGetMapElementsOwner::validate_restore(&flight, &mut scope, &activation.lease)
                .unwrap();
            ResidentGetMapElementsOwner::restore(flight, inverse)
        }));
        let holder = process.resident_get_map_elements.take().unwrap();
        process.resident_get_map_elements = Some(heap.with_term_scope(|mut scope| {
            let (forward, _inverse) = holder.prepare(&mut scope, &activation.lease).unwrap();
            let flight = holder.withdraw(forward);
            let inverse = ResidentGetMapElementsOwner::prepare_restore(
                &flight,
                &mut scope,
                &activation.lease,
            )
            .unwrap();
            ResidentGetMapElementsOwner::validate_restore(&flight, &mut scope, &activation.lease)
                .unwrap();
            ResidentGetMapElementsOwner::restore(flight, inverse)
        }));
        let retained = process.resident_get_map_elements.as_deref().unwrap();
        assert_eq!(retained.generation, generation);
        assert_eq!(retained.resume_ip, request.resume_ip);
        assert!(retained.owner.same_dispatch_owner(&request.owner));
        assert_eq!(retained.kind, ResidentMapQueryKind::GetMapElements);
        assert!(retained.selection.is_some());
    }
    assert_eq!(
        process.y_top, 2,
        "the prepared Y coordinate is valid at take"
    );
    let selection = process
        .take_get_map_elements_selection(&request)
        .expect("the real holder selection is taken through the scheduler API");
    assert!(
        process
            .resident_get_map_elements
            .as_deref()
            .expect("selection take retains the original holder")
            .selection
            .is_none()
    );
    workspace.finish_instruction_barrier();
    let results = heap
        .with_term_scope(|mut scope| {
            scope.install_get_map_elements_selection(
                &activation.lease,
                selection,
                &capability,
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |_admission| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
        })
        .expect("the selected map value installs as one result cohort");
    assert_eq!(results.len(), 1);

    if !stale_destination {
        process
            .finish_get_map_elements_settlement(request, results)
            .unwrap();
        assert_eq!(process.y_stack[1], proof.small(99).unwrap());
        assert!(process.resident_get_map_elements.is_none());
        return;
    }

    // Simulate coordinate invalidation across a scheduler handoff after
    // result construction. Refusal leaves the accepted prefix and cursor
    // untouched while retaining the original holder.
    process.y_top = 1;
    let y_stack = process.y_stack.clone();
    let original_holder = process.resident_get_map_elements.as_deref().unwrap()
        as *const ResidentGetMapElementsHolder;
    assert!(matches!(
        process.finish_get_map_elements_settlement(request, results),
        Err(GetMapElementsSettlementFailure::StaleRequest)
    ));
    assert_eq!(process.ip, 0);
    assert_eq!(process.x_regs[0], prefix);
    assert_eq!(process.y_stack, y_stack);
    let holder = process
        .resident_get_map_elements
        .as_deref()
        .expect("refusal restores the original map holder");
    assert_eq!(
        holder as *const ResidentGetMapElementsHolder,
        original_holder
    );
    assert_eq!(holder.generation, generation);
    assert_eq!(holder.next_pair, 1);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn get_map_elements_rejects_a_stale_current_y_destination_before_result_publish() {
    exercise_retained_map_query_selection(true);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_query_roots_collect_then_selection_survives_custody_rollback() {
    exercise_retained_map_query_selection(false);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_query_missing_label_preserves_the_published_destination_prefix() {
    let (mut process, request) = map_query_failure_test_holder(
        ResidentMapQueryKind::GetMapElements,
        Label(7),
        Some(23),
        2,
        1,
        true,
        vec![Register::X(1), Register::X(2)],
    );
    let proof = dreamvm_term::execution_word_proof();
    let published = proof.small(41).expect("41 is an immediate");
    let untouched = proof.small(99).expect("99 is an immediate");
    process.x_regs[1] = published;
    process.x_regs[2] = untouched;

    assert!(matches!(
        process.settle_get_map_elements_failure(&request),
        Ok(GetMapElementsFailureSettlement::Branched)
    ));
    assert_eq!(process.ip, 23);
    assert_eq!(process.x_regs[1], published);
    assert_eq!(process.x_regs[2], untouched);
    assert!(process.resident_get_map_elements.is_none());
    assert!(
        process
            .cold
            .pending_resident_exception_materialization
            .is_none()
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_query_badmatch_retry_survives_running_root_inventory_without_replay() {
    let (mut process, request) = map_query_failure_test_holder(
        ResidentMapQueryKind::GetMapElements,
        Label::NO_FAIL,
        None,
        1,
        0,
        true,
        vec![Register::X(1)],
    );
    let first = match process.settle_get_map_elements_failure(&request).unwrap() {
        GetMapElementsFailureSettlement::Exception(request) => request,
        _ => panic!("NO_FAIL missing query must request badmatch"),
    };
    let mut query_receipt = None;
    let x_extent = process.x_regs.len();
    let y_extent = process.y_stack.len();
    process.visit_execution_roots_mut(
        InterpreterExecutionRootLifecycle::Running { x_extent, y_extent },
        |_role, _slot| {},
        |_generation, _roots, _semantic, _pending_point_roots_len, _workspace| {},
        |generation, roots, semantic, workspace| {
            assert!(workspace.is_clear());
            query_receipt = Some((generation, roots, semantic));
        },
        |_generation, _roots, _semantic, _workspace| {},
        |_generation, _source, _start, _semantic, _workspace| {},
        |_generation, _left, _right, _start, _semantic, _workspace| {},
    );
    assert_eq!(query_receipt, Some((request.generation(), 1, 0)));
    process
        .retry_get_map_elements_exception_materialization(first)
        .unwrap();
    let holder = process
        .resident_get_map_elements
        .as_deref()
        .expect("allocation retry retains the missing query holder");
    assert!(holder.missing);
    assert_eq!(holder.next_pair, 0);
    assert!(holder.candidate_semantics.is_clear());

    let second = match process.settle_get_map_elements_failure(&request).unwrap() {
        GetMapElementsFailureSettlement::Exception(request) => request,
        _ => panic!("retry must rebuild only the badmatch exception"),
    };
    let exception = ResidentExceptionInstallMetadata::opcode_badmatch()
        .finish_owner_minted_value(process.nil_word, process.nil_word);
    process
        .finish_resident_exception_materialization(second, exception)
        .unwrap();
    assert!(process.resident_get_map_elements.is_none());
    assert!(
        process
            .cold
            .pending_resident_exception_materialization
            .is_none()
    );
    assert!(process.has_resident_exception());
    assert_eq!(process.ip, 0);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn has_map_fields_all_present_completes_and_missing_branches() {
    let (mut present, request) = map_query_failure_test_holder(
        ResidentMapQueryKind::HasMapFields,
        Label(7),
        Some(23),
        2,
        2,
        false,
        Vec::new(),
    );
    present.finish_has_map_fields_settlement(request).unwrap();
    assert_eq!(present.ip, 1);
    assert!(present.resident_get_map_elements.is_none());

    let (mut missing, request) = map_query_failure_test_holder(
        ResidentMapQueryKind::HasMapFields,
        Label(7),
        Some(23),
        2,
        1,
        true,
        Vec::new(),
    );
    assert!(matches!(
        missing.settle_get_map_elements_failure(&request),
        Ok(GetMapElementsFailureSettlement::Branched)
    ));
    assert_eq!(missing.ip, 23);
    assert!(missing.resident_get_map_elements.is_none());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_query_bif_resident_default_is_retained_by_raw_identity() {
    let kind = ResidentMapQueryKind::Bif {
        operation: ResidentMapQueryBifOperation::MapsGetDefault,
        site: ResidentStatelessBifSite::Bif,
    };
    let (mut process, request) =
        map_query_failure_test_holder(kind, Label::NO_FAIL, None, 1, 0, true, vec![Register::X(1)]);
    let default = dreamvm_term::execution_word_proof()
        .small(73)
        .expect("73 is an immediate");
    let holder = process
        .resident_get_map_elements
        .as_deref_mut()
        .expect("the focused map BIF retains its holder");
    holder.default = Some(ResidentMapUpdateOperandLocus::Resident(0));
    holder.roots[0] = default;

    process
        .finish_map_query_bif_resident_default_settlement(request)
        .unwrap();
    let holder = process
        .resident_get_map_elements
        .as_deref()
        .expect("the default remains private until site replay");
    assert_eq!(holder.result, default);
    assert!(holder.result_initialized);
    assert!(holder.result_complete);
    assert_eq!(holder.next_pair, 1);
    assert_eq!(process.ip, 0);
    assert_ne!(process.x_regs[1], default);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_query_bif_find_terminals_keep_one_separate_result_root() {
    let kind = ResidentMapQueryKind::Bif {
        operation: ResidentMapQueryBifOperation::MapsFind,
        site: ResidentStatelessBifSite::CallExt,
    };
    let (mut missing, request) =
        map_query_failure_test_holder(kind, Label::NO_FAIL, None, 1, 0, true, vec![Register::X(0)]);
    let error = dreamvm_term::execution_word_proof()
        .atom(17)
        .expect("17 is a direct atom index");
    missing
        .finish_map_query_bif_missing_atom_settlement(request, error)
        .unwrap();
    let holder = missing
        .resident_get_map_elements
        .as_deref()
        .expect("the error atom remains private until site replay");
    assert_eq!(holder.result, error);
    assert!(holder.result_complete);
    assert_eq!(holder.next_pair, 1);

    let (mut found, request) = map_query_failure_test_holder(
        kind,
        Label::NO_FAIL,
        None,
        1,
        1,
        false,
        vec![Register::X(0)],
    );
    let selected = dreamvm_term::execution_word_proof()
        .small(29)
        .expect("29 is an immediate");
    let holder = found
        .resident_get_map_elements
        .as_deref_mut()
        .expect("the found value retains its holder");
    holder.result = selected;
    holder.result_initialized = true;
    assert_eq!(
        found
            .map_query_bif_find_result_root_ordinal(&request)
            .unwrap(),
        1
    );
    let mut visited = Vec::new();
    let x_extent = found.x_regs.len();
    let y_extent = found.y_stack.len();
    found.visit_execution_roots_mut(
        InterpreterExecutionRootLifecycle::Running { x_extent, y_extent },
        |role, slot| {
            if role == InterpreterExecutionRootRole::ResidentGetMapElementsSource {
                visited.push(*slot);
            }
        },
        |_generation, _roots, _semantic, _pending_point_roots_len, _workspace| {},
        |_generation, _roots, _semantic, _workspace| {},
        |_generation, _roots, _semantic, _workspace| {},
        |_generation, _source, _start, _semantic, _workspace| {},
        |_generation, _left, _right, _start, _semantic, _workspace| {},
    );
    assert_eq!(visited, vec![found.x_regs[0], selected]);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_get_badkey_retry_retains_exact_holder_bound_roots() {
    let kind = ResidentMapQueryKind::Bif {
        operation: ResidentMapQueryBifOperation::ErlangMapGet,
        site: ResidentStatelessBifSite::GcBif,
    };
    let (mut process, request) =
        map_query_failure_test_holder(kind, Label::NO_FAIL, None, 1, 0, true, vec![Register::X(0)]);
    let exception = match process.settle_get_map_elements_failure(&request).unwrap() {
        GetMapElementsFailureSettlement::Exception(exception) => exception,
        _ => panic!("map_get must request badkey"),
    };
    let roots = exception
        .roots
        .as_ref()
        .expect("badkey retains exact map BIF roots");
    assert_eq!(roots.map_query_bif_resident_roles(), Some([0].as_slice()));
    process
        .retry_get_map_elements_exception_materialization(exception)
        .unwrap();
    let holder = process
        .resident_get_map_elements
        .as_deref()
        .expect("allocation retry retains the missing map_get holder");
    assert!(holder.missing);
    assert!(!holder.result_initialized);
    assert!(!holder.result_complete);
    assert!(holder.candidate_semantics.is_clear());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_update_failure_label_restores_destination_and_retires_holder() {
    let (mut process, request) = map_update_failure_test_holder(
        ResidentMapUpdateStage::BadMap,
        Label(7),
        Some(23),
        ResidentMapUpdateOperandLocus::Resident(0),
        vec![(
            ResidentMapUpdateOperandLocus::Resident(0),
            ResidentMapUpdateOperandLocus::Resident(0),
        )],
        Vec::new(),
        vec![0],
    );
    let original = process.x_regs[0];
    assert!(matches!(
        process.settle_map_update_failure(&request),
        Ok(MapUpdateFailureSettlement::Branched)
    ));
    assert_eq!(process.ip, 23);
    assert_eq!(process.x_regs[0], original);
    assert!(process.resident_map_update.is_none());
    assert!(
        process
            .cold
            .pending_resident_exception_materialization
            .is_none()
    );
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_update_badkey_exception_retry_preserves_rightmost_resident_offender() {
    let (mut process, request) = map_update_failure_test_holder(
        ResidentMapUpdateStage::BadKey { pair_position: 0 },
        Label::NO_FAIL,
        None,
        ResidentMapUpdateOperandLocus::Resident(0),
        vec![
            (
                ResidentMapUpdateOperandLocus::Resident(0),
                ResidentMapUpdateOperandLocus::Resident(0),
            ),
            (
                ResidentMapUpdateOperandLocus::Resident(0),
                ResidentMapUpdateOperandLocus::Resident(0),
            ),
        ],
        Vec::new(),
        vec![1, 0],
    );
    let original = process.x_regs[0];
    let first = match process.settle_map_update_failure(&request).unwrap() {
        MapUpdateFailureSettlement::Exception(request) => request,
        _ => panic!("NO_FAIL badkey must request an exception"),
    };
    let roots = first
        .roots
        .as_ref()
        .expect("the request retains its selection");
    assert_eq!(
        roots.map_update_generation(),
        Some(core::num::NonZeroU64::MIN)
    );
    assert_eq!(roots.map_update_root_ordinal(), Some(0));
    assert_eq!(
        roots.map_update_failure(),
        Some(ResidentMapUpdateExceptionKind::BadKey { pair_position: 0 })
    );
    process
        .retry_map_update_exception_materialization(first)
        .unwrap();
    assert!(
        process
            .cold
            .pending_resident_exception_materialization
            .is_none()
    );
    assert!(matches!(
        process
            .resident_map_update
            .as_deref()
            .map(|holder| holder.stage),
        Some(ResidentMapUpdateStage::BadKey { pair_position: 0 })
    ));
    assert_eq!(process.x_regs[0], original);

    let second = match process.settle_map_update_failure(&request).unwrap() {
        MapUpdateFailureSettlement::Exception(request) => request,
        _ => panic!("the exact retry must rebuild only the exception"),
    };
    let exception = ResidentExceptionInstallMetadata::map_badkey()
        .finish_owner_minted_value(process.nil_word, process.nil_word);
    process
        .finish_resident_exception_materialization(second, exception)
        .unwrap();
    assert!(process.resident_map_update.is_none());
    assert!(
        process
            .cold
            .pending_resident_exception_materialization
            .is_none()
    );
    assert!(process.has_resident_exception());
    assert_eq!(process.x_regs[0], original);
    assert_eq!(process.ip, 0);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn map_update_badkey_selects_effective_activated_key_and_abort_retires_holder() {
    let (mut process, request) = map_update_failure_test_holder(
        ResidentMapUpdateStage::BadKey { pair_position: 0 },
        Label::NO_FAIL,
        None,
        ResidentMapUpdateOperandLocus::Resident(0),
        vec![
            (
                ResidentMapUpdateOperandLocus::Activated(0),
                ResidentMapUpdateOperandLocus::Resident(0),
            ),
            (
                ResidentMapUpdateOperandLocus::Activated(1),
                ResidentMapUpdateOperandLocus::Resident(0),
            ),
        ],
        vec![ModuleValue::Small(11), ModuleValue::Small(29)],
        vec![1, 0],
    );
    let original = process.x_regs[0];
    let exception = match process.settle_map_update_failure(&request).unwrap() {
        MapUpdateFailureSettlement::Exception(request) => request,
        _ => panic!("NO_FAIL badkey must request an exception"),
    };
    let roots = exception
        .roots
        .as_ref()
        .expect("the request retains its activated selection");
    match &roots.kind {
        ResidentExceptionRootSelectionKind::MapUpdateActivated { failure, value, .. } => {
            assert_eq!(
                *failure,
                ResidentMapUpdateExceptionKind::BadKey { pair_position: 0 }
            );
            assert_eq!(*value, ModuleValue::Small(29));
        }
        _ => panic!("expected activated map offender"),
    }
    process
        .abort_resident_exception_materialization(exception)
        .unwrap();
    assert!(process.resident_map_update.is_none());
    assert!(
        process
            .cold
            .pending_resident_exception_materialization
            .is_none()
    );
    assert_eq!(process.x_regs[0], original);
    assert_eq!(process.ip, 0);
}

// -----------------------------------------------------------------------
// X-register lazy allocation -- the per-process footprint lever.
//
// A freshly-spawned process allocates a small initial X bank, not the full
// logical X_REG_COUNT (1024). The register-file *contract* is unchanged: a
// read of any index in 0..X_REG_COUNT that was never written yields nil,
// and a write to any such index succeeds (growing the bank on demand).
// -----------------------------------------------------------------------

/// `ensure_x` is the grow primitive: a no-op within the current length, a
/// cap at X_REG_COUNT, and a nil-filling grow in between.
#[test]
fn ensure_x_grows_caps_and_noops() {
    let mut process = make_process();
    // No-op for an already-allocated index.
    assert!(process.ensure_x(0));
    assert_eq!(process.x_regs.len(), X_REG_INITIAL);
    // Grow to cover a higher valid index.
    assert!(process.ensure_x(100));
    assert_eq!(process.x_regs.len(), 101);
    // Cap: an index at the logical count is rejected, bank unchanged.
    assert!(!process.ensure_x(X_REG_COUNT));
    assert_eq!(process.x_regs.len(), 101);
}

// Move: literal-to-X copy

// Move: Literal to Y

// Allocate + Deallocate: stack grows and shrinks correctly

#[test]
fn allocate_reserves_y_slots_and_saved_cp_before_opening_frame() {
    let bif_table = BifTable::new();
    let module = minimal_module(vec![
        Instruction::Allocate {
            stack_need: 3,
            live: 1,
        },
        Instruction::Deallocate { n: 3 },
        Instruction::Return,
    ]);
    let mut process = make_process();

    dreamvm_gc::arm_alloc_pressure_cap(4, 0);
    let first = test_dispatcher(&mut process, &module, &bif_table, None).run();
    let requested =
        dreamvm_gc::take_young_capacity_request().map(|request| request.reserved_words());
    dreamvm_gc::clear_alloc_pressure_cap();

    assert!(matches!(
        first,
        Err(InterpError::InstructionService { resume_ip: 0 })
    ));
    assert_eq!(
        requested,
        Some(8),
        "3 Y + CP + the pinned reference's four guard words"
    );
    assert_eq!(process.y_top, 0);
    assert_eq!(process.stack_words, 0);

    dreamvm_gc::arm_alloc_pressure_cap(8, 0);
    let second = test_dispatcher(&mut process, &module, &bif_table, None).run();
    dreamvm_gc::clear_alloc_pressure_cap();

    assert!(second.is_ok());
    assert_eq!(process.y_top, 0);
    assert_eq!(process.stack_words, 0);
}

// Regression: y_stack watermark preserves Y-slots across inner-catch shrink.
//
// Scenario:
//   Outer catch at y_top=3.  Y(2) holds 42 (data, NOT the sentinel).
//   Inner catch also at y_top=3.
//   First raise fires the INNER handler; handler deallocates 2 slots
//   (y_top=1 -- below the outer catch's recorded depth of 3).
//   Second raise fires the OUTER handler; raise_exception restores y_top=3.
//   The outer handler reads Y(2) which should be 42, not NIL.
//
// Without the y_top watermark fix, Deallocate would truncate y_stack to
// length 1, discarding the data at y_stack[0] (Y(2) at depth 3).  The
// outer catch's defensive resize would then pad with NIL, and Y(2) = NIL.

// raw_raise with an invalid class atom returns the atom `badarg` as a
// VALUE, it does not raise.
//
// OTP `erts/emulator/beam/emu/instrs.tab:1253-1262`: the `raw_raise`
// opcode (which `erlang:raise/3` compiles to) calls the `raw_raise`
// helper; on a class that is not `error` / `exit` / `throw` the helper
// returns non-zero and the opcode sets `x(0) = am_badarg` and FALLS
// THROUGH to the next instruction. A live OTP 29 shell confirms
// `catch erlang:raise(foo, bar, [])` returns `badarg` -- the value, not a
// raised exception.

// IsEqExact: equal values advance IP

// IsEqExact: unequal values branch to fail label

// IsEqExact: NO_FAIL + unequal => GuardFailedNoBranch

// GcBif2: success path

// GcBif2: BIF failure with a fail label branches

// GcBif2: BIF failure with NO_FAIL raises InterpError::Exception

// SelectVal: matching case

// SelectVal: no match falls through to fail label

// Call / Return: call pushes frame and returns to correct IP

// CallOnly: tail call does not push a return frame

// IsInteger: pass

// IsInteger: a bignum is an integer. The guard delegated to an
// Int-only match before the 2026-06-11 fix and silently failed
// is_integer/1 guards for BigInt terms.

// IsMap: a >MAP_SMALL_MAP_LIMIT map (Repr::HamtMap) is a map. The
// guard matched Repr::Map only before the 2026-06-11 fix, which made
// io_ansi's 100+-key capability map fail is_map/1 and crashed
// user_drv's prompt redraw with {badmap, Map} under a real pty.

// IsInteger: fail

// IsAtom: pass

// IsAtom: fail for integer

// -----------------------------------------------------------------------
// Real-fixture tests: factorial
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Real-fixture tests: arith
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Real-fixture tests: compare
//
// Exercises the `compare` fixture: each function dispatches to a BIF
// via GcBif2/Bif2 and returns the boolean atom result.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Real-fixture tests: guards
//
// Exercises the `guards` fixture: is_int/1, is_atom_/1, classify/1.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Real-fixture tests: exceptions
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Reduction counter: factorial(5) decrements fcalls
//
// Critical #3: pins the v0.1 "decrement happens" guarantee. The absolute
// delta is not asserted against an OTP oracle (that is C2 work); we only
// assert that the counter moved in the correct direction.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// GAP-9 regression: set_args deep-copies a spawn arg (no boxed-Arc share)
//
// The triggering shape is spawn/spawn_monitor of a fun whose captured
// environment (the child's arg list) contains a Boxed::Fun inside a LIST.
// `set_args` used to `clone()` each arg into the child's registers; under
// the C4 copying collector cons Clone is a verbatim WORD COPY that does NOT
// bump the head fun's Arc, so the child's register aliased the source's
// off-heap cons cell and the two shared ONE Arc count for the fun -- the
// use-after-free GAP-9 bisected to the normal Drop path. `set_args` now
// routes args through `copy_into`, giving the child an INDEPENDENT graph.
//
// This is the integration end of the regression: it drives the real
// `set_args` and asserts the child's fun survives the source's drop intact
// (under the old alias the box could free out from under it -- the UAF).
// The refcount-level failing-first proof (clone aliases vs copy_into makes
// an independent count) lives crate-internally in
// `dreamvm-term::tagged::tests::copy_into_independently_counts_a_fun_inside_a_list_gap9`,
// where `boxed_strong_count` is reachable.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// LatencyPolicy: slot budget matches BEAM CONTEXT_REDS
// -----------------------------------------------------------------------

#[test]
fn latency_policy_slot_budget_is_4000() {
    assert_eq!(
        LatencyPolicy::SLOT_BUDGET,
        4000,
        "LatencyPolicy::SLOT_BUDGET must match BEAM CONTEXT_REDS (4000)"
    );
}

#[test]
fn latency_policy_process_initial_fcalls_matches_slot_budget() {
    let pid = test_pid();
    let process = test_process(pid);
    assert_eq!(
        process.fcalls,
        LatencyPolicy::SLOT_BUDGET,
        "Process::new must initialise fcalls to SLOT_BUDGET"
    );
}

// -----------------------------------------------------------------------
// Error variant coverage
//
// Each InterpError variant has at least one test that drives it.
// -----------------------------------------------------------------------

// InstructionPointerOutOfRange: IP points past end of instruction stream.
#[test]
fn error_instruction_pointer_out_of_range() {
    let _atom_table = make_atom_table();
    let bif_table = BifTable::new();
    // Empty module -- IP 0 is already out of range.
    let module = minimal_module(vec![]);
    let mut process = make_process();
    process.ip = 0;
    let err = run(&mut process, &module, &bif_table, None).unwrap_err();
    assert!(
        matches!(err, InterpError::InstructionPointerOutOfRange { .. }),
        "expected InstructionPointerOutOfRange, got: {err:?}"
    );
}

// InvalidLabel: Call with a label not in the module.
#[test]
fn error_invalid_label() {
    let _atom_table = make_atom_table();
    let bif_table = BifTable::new();
    // Label(999) is never defined in this module.
    let module = minimal_module(vec![Instruction::Call {
        arity: 0,
        label: Label(999),
    }]);
    let mut process = make_process();
    process.ip = 0;
    let err = run(&mut process, &module, &bif_table, None).unwrap_err();
    assert!(
        matches!(err, InterpError::InvalidLabel(_)),
        "expected InvalidLabel, got: {err:?}"
    );
}

// GuardFailedNoBranch: IsEqExact with NO_FAIL and unequal operands.
// (Already tested above as `is_eq_exact_no_fail_unequal_returns_guard_failed`;
// included here for completeness of the error-coverage matrix.)

// RegisterOutOfBounds: Move from a Y-register that was never allocated.
#[test]
fn error_register_out_of_bounds_y_read() {
    let _atom_table = make_atom_table();
    let bif_table = BifTable::new();
    // Y(999) without a preceding Allocate -- the Y stack is empty.
    let module = minimal_module(vec![Instruction::Move {
        src: Operand::Register(Register::Y(999)),
        dst: Register::X(0),
    }]);
    let mut process = make_process();
    process.ip = 0;
    let err = run(&mut process, &module, &bif_table, None).unwrap_err();
    assert!(
        matches!(err, InterpError::RegisterOutOfBounds { .. }),
        "expected RegisterOutOfBounds, got: {err:?}"
    );
}

// RegisterOutOfBounds: Move to an X-register beyond the 1024 allocation.

// FunctionNotFound: call_function with a name not in the module.

// Exception: already tested via exceptions_raise_error_surfaces_as_interp_error_exception.

// -----------------------------------------------------------------------
// CallExt: BIF dispatch returns inline; IP advances to next instruction.
//
// Substantive #6: verifies CallExt does NOT push a return frame (BIF
// returns inline via Result) and that the result lands in X[0].
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// ProcessImpl field / method unit tests
// -----------------------------------------------------------------------

#[test]
fn ordinary_argument_prefix_publication_clears_the_saved_x_fun() {
    let mut process = make_process();
    process.record_saved_otp_argument_registers(0, Some(5));
    assert_eq!(process.saved_otp_argument_register_count(), Some(0));
    assert_eq!(process.saved_otp_additional_x_register(), Some(5));

    process.record_saved_otp_argument_register_count(2);
    assert_eq!(process.saved_otp_argument_register_count(), Some(2));
    assert_eq!(process.saved_otp_additional_x_register(), None);
}

/// `charge_reductions` does not wrap into positive territory under a
/// charge wider than the signed slot counter.
///
/// `LatencyPolicy::SLOT_BUDGET` is 4000. Charging more than the budget
/// must leave `fcalls <= 0`, not wrap to a large positive value.
#[test]
fn charge_reductions_saturates_at_zero() {
    let mut process = make_process();
    // Set a known fcalls value well below the overcharge.
    process.fcalls = 10;
    // A direct `as i32` conversion would turn this into -1 and increase
    // the budget. The charge must clamp before signed subtraction.
    process.charge_reductions(u32::MAX);
    assert!(
        process.fcalls <= 0,
        "charge_reductions must saturate: fcalls={} after overcharge",
        process.fcalls
    );
}

#[test]
fn virtual_send_debits_preserve_ordinary_work_at_every_slot_floor() {
    for saved_calls in [None, Some(8)] {
        for (before, after, correction) in [(10, 6, 4), (2, 0, 2), (0, 0, 0), (-23, 0, -23)] {
            let mut process = make_process();
            process.save_calls_depth = saved_calls;
            process.fcalls = before;
            let ordinary = process.current_slot_reductions();
            process.charge_virtual_reductions(dreamvm_bif_erlang::SEND_COST);
            assert_eq!(process.fcalls, after);
            assert_eq!(process.virtual_reduction_adjustment, correction);
            assert_eq!(process.current_slot_reductions(), ordinary);
            // Subsequent ordinary work remains visible, including overshoot.
            process.charge_reductions(7);
            assert_eq!(process.current_slot_reductions(), ordinary + 7);
            process.reset_slot_reductions();
            assert_eq!(process.fcalls, LatencyPolicy::SLOT_BUDGET);
            assert_eq!(process.virtual_reduction_adjustment, 0);
            assert_eq!(process.current_slot_reductions(), 0);
        }
    }
}

#[test]
fn bump_leave_reductions_clamps_budget_and_preserves_ordinary_work() {
    let mut process = make_process();
    process.fcalls = 1000;
    let ordinary = process.current_slot_reductions();
    process.bump_leave_reductions(5);
    assert_eq!(process.fcalls, 5);
    assert_eq!(process.virtual_reduction_adjustment, 995);
    assert_eq!(process.current_slot_reductions(), ordinary);

    // If already <= leave_reds, does not modify fcalls or adjustment
    process.bump_leave_reductions(5);
    assert_eq!(process.fcalls, 5);
    assert_eq!(process.virtual_reduction_adjustment, 995);

    // Clamping to 0
    process.bump_leave_reductions(0);
    assert_eq!(process.fcalls, 0);
    assert_eq!(process.virtual_reduction_adjustment, 1000);
    assert_eq!(process.current_slot_reductions(), ordinary);

    // Resetting slot reductions clears virtual adjustment
    process.reset_slot_reductions();
    assert_eq!(process.fcalls, LatencyPolicy::SLOT_BUDGET);
    assert_eq!(process.virtual_reduction_adjustment, 0);
    assert_eq!(process.current_slot_reductions(), 0);
}

#[test]
fn same_pid_task_handoff_moves_the_original_ordinary_and_virtual_allowance() {
    let mut caller = make_process();
    caller.reset_slot_reductions();
    caller.charge_reductions(37);
    caller.bump_leave_reductions(23);
    let mut child = make_process();
    child.reset_slot_reductions();

    caller.swap_slot_reductions(&mut child);
    assert_eq!(child.fcalls, 23);
    assert_eq!(child.current_slot_reductions(), 37);
    assert_eq!(caller.current_slot_reductions(), 0);
    child.charge_reductions(7);
    child.swap_slot_reductions(&mut caller);
    assert_eq!(caller.fcalls, 16);
    assert_eq!(caller.current_slot_reductions(), 44);
    assert_eq!(child.current_slot_reductions(), 0);
}

#[test]
fn detach_exhaustion_renews_the_same_pid_allowance_without_otp_debit() {
    let mut caller = make_process();
    caller.reset_slot_reductions();
    caller.charge_reductions(37);
    let ordinary = caller.current_slot_reductions();
    let allowance = caller.resident_detach_work_allowance();
    caller.charge_resident_detach_work(allowance);
    assert!(caller.resident_detach_needs_schedule_out());
    assert_eq!(caller.current_slot_reductions(), ordinary);
    let mut child = make_process();
    child.reset_slot_reductions();
    caller.swap_slot_reductions(&mut child);
    assert!(child.resident_detach_needs_schedule_out());
    assert!(!caller.resident_detach_needs_schedule_out());
    child.reset_slot_reductions();
    assert!(!child.resident_detach_needs_schedule_out());
    assert!(child.resident_detach_work_allowance() > 0);
    child.charge_reductions(u32::try_from(child.fcalls).unwrap());
    assert_eq!(child.resident_detach_work_allowance(), 0);
    assert!(child.resident_detach_needs_schedule_out());
    child.reset_slot_reductions();
    assert!(child.resident_detach_work_allowance() > 0);
}

#[test]
fn lexical_semantic_work_spends_only_physical_budget() {
    for before in [100, 1, 0, -23, i32::MIN + 2] {
        let mut process = make_process();
        process.fcalls = before;
        let ordinary = process.current_slot_reductions();
        super::resident::lexical::charge_lexical_semantic_work(
            &mut process.fcalls,
            &mut process.virtual_reduction_adjustment,
            7,
        );
        assert_eq!(process.fcalls, before.saturating_sub(7));
        assert_eq!(process.current_slot_reductions(), ordinary);
        let before_ordinary_debit = process.fcalls;
        process.charge_reductions(3);
        let ordinary_debit = i64::from(before_ordinary_debit) - i64::from(process.fcalls);
        assert_eq!(
            process.current_slot_reductions(),
            ordinary + ordinary_debit as u64
        );
    }
}

// -----------------------------------------------------------------------
// dispatch_loop -> ProcessBifTable fallback: erlang:self/0
//
// Validates the full fallback chain end-to-end:
//   CallExt(erlang:self/0)
//   -> BifTable miss
//   -> ProcessBifTable lookup
//   -> bif_self_0
//   -> returns caller Pid as Term
//
// self/0 is the ideal test case: no allocations, never raises, and the
// returned value (the caller Pid) can be compared exactly.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// D.7: backtrace depth cap.
//
// build_stacktrace_term caps the number of emitted frames. OTP's default
// backtrace depth (erts_backtrace_depth, initialised to DEFAULT_BACKTRACE_SIZE
// in erl_init.c:805) is 8 -- error.h:207 `#define DEFAULT_BACKTRACE_SIZE 8`.
// Empirically confirmed against the mise-pinned OTP 28.3: a deep `error`
// raise yields exactly 8 stacktrace frames, and
// `erlang:system_flag(backtrace_depth, _)` reports a previous value of 8.
//
// The task brief suggested OTP's default is 7; OTP source and a live OTP
// run both say 8, so DREAM keeps 8 to preserve BEAM-compat (a cap of 7
// would *introduce* a divergence). This test pins the OTP-matched cap.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// erlang:error/2 (#66-F): the Args argument replaces the arity of the
// top stacktrace frame.
//
// OTP `build_stacktrace` (beam_common.c:1247-1252) calls
// `get_args_from_exc` when `EXF_ARGLIST` is set, so the innermost frame
// becomes `{M, F, ArgsList, Loc}` instead of `{M, F, Arity, Loc}`.
// `save_stacktrace` (beam_common.c:477-494) splits the `{Reason, Args}`
// fvalue: Reason stays the caught value, Args becomes the top frame's
// arglist. Deeper frames keep their arity.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// EEP-54: error_info map in the top stacktrace frame.
//
// OTP `build_stacktrace` (beam_common.c:1253,1285) feeds the error_info
// map captured by `save_stacktrace` (beam_common.c:1030-1051) as the
// `loc` argument for the top frame only, via `erts_build_mfa_item`.
// The top frame's Extra (4th element) becomes `[{error_info, Map}]`
// instead of `[]`.  Deeper frames always receive `[]`.
//
// References: EEP-54 (OTP 24+); bif.c:1452-1492 (error_3);
// error.h:126 (EXC_ERROR_3); beam_common.c:1030-1051, 1253, 1285.
// -----------------------------------------------------------------------

/// `bif_format_module` mirrors OTP `save_stacktrace`'s per-module switch
/// (`beam_common.c:937-988`) exactly: the three error-info modules and the
/// `None` default arm for everything outside the switch.
#[test]
fn bif_format_module_matches_otp_save_stacktrace_switch() {
    // Erts -> erl_erts_errors.
    for m in [
        "atomics",
        "counters",
        "erlang",
        "erts_internal",
        "persistent_term",
    ] {
        assert_eq!(bif_format_module(m), Some("erl_erts_errors"), "{m}");
    }
    // Kernel -> erl_kernel_errors.
    for m in ["code", "os"] {
        assert_eq!(bif_format_module(m), Some("erl_kernel_errors"), "{m}");
    }
    // STDLIB -> erl_stdlib_errors.
    for m in ["binary", "ets", "lists", "maps", "math", "re", "unicode"] {
        assert_eq!(bif_format_module(m), Some("erl_stdlib_errors"), "{m}");
    }
    // Outside the switch -> OTP `default:` arm, no error_info.
    for m in ["crypto", "prim_inet", "io", "gen_server", ""] {
        assert_eq!(bif_format_module(m), None, "{m}");
    }
}

// -----------------------------------------------------------------------
// A.9: erlang:process_info(self(), Key) -- execution-state keys served
// from the running call stack by the interpreter intercept.
//
// The generic process-BIF cannot reach the call stack (it lives in
// ProcessImpl, layer 7), so the self() case is intercepted in the CallExt
// dispatch where `process.call_stack` and `cur_module`/`cur_ip` are live.
// These tests build a module with an identifiable calling function and
// assert the three keys derive their values from that frame.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// process_info(self(), {dictionary, Key}) -- interp intercept
//
// Verifies that the interpreter-level self-intercept reads the live pdict
// for the `{dictionary, Key}` tuple-key form (ERTS_PI_IX_DICTIONARY_LOOKUP).
// This is the path :dbg uses to check its active trace session.
// OTP source: erl_bif_info.c:2284 ERTS_PI_IX_DICTIONARY_LOOKUP;
//             pi_arg2ix default arm (line 997).
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// BifProcess::apply_fun stub: Process
//
// Verifies that the A1c real `apply_fun` implementation raises a typed
// exception when called with a non-fun term.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// v0.4 A1c follow-up: `apply` opcode raises catchable error:undef rather
// than the non-catchable InterpError::FunctionNotFound, and rejects
// cross-module dispatch with the same error per BEAM Principle 4.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// v0.4 A1a: constructed-IR unit tests for the 14 structural opcodes
// -----------------------------------------------------------------------

// Jump: unconditional branch skips fall-through

// CaseEnd: raises error:{case_clause, V}

// CaseEnd inside a catch frame must be caught, not escape to the scheduler.
// OTP routes case_clause through handle_error / the catch stack like any
// other in-loop exception (beam_emu.c handle_error). A case_clause raised
// inside try/catch is therefore catchable.

// GetHd: extracts head from a cons cell

// GetTl: extracts tail from a cons cell

// GetList: splits cons into head and tail

// IsMap: branches to fail on non-map

// IsTuple: branches to fail on non-tuple

// is_reference/1 returns true for NIF resources. In OTP a resource is a
// magic reference (carries _TAG_HEADER_REF), so is_ref() -- and the
// is_reference guard -- accept it. OTP ref: erl_term.h:1001-1002,1024.

// SelectTupleArity: dispatches on tuple arity

// Trim: shrinks Y-register frame by words slots

// Trim must nil the slots it drops -- the shrink-side mirror of Allocate's
// grow-side clear. The default copying collector roots the ENTIRE live
// y_stack extent (C6 UAF-avoidance), so a dropped-but-uncleared slot keeps
// its heap term pinned as a GC root for the rest of the frame -- an O(big)
// space leak vs C BEAM, whose `i_trim N` (`E += N`) physically releases the
// words. A heap-bearing tuple in the dropped slot makes a stale root real.

// GetMapElements: extracts values by key

// GetMapElements publishes each pair in order. A later miss preserves the
// earlier writes, and a destination that aliases the source cannot change
// the original map used for later lookups.

// PutMapAssoc: inserts/updates key in map

// UpdateRecord: produces a new tuple with selected fields updated

// Fixture-level tests: load real .beam files and run them

// OTP compiles `test(a) -> hit_a; test(b) -> hit_b.` to `select_val` with
// default label pointing to `func_info`. Reaching `func_info` with a
// non-matching argument raises `function_clause` (not `case_clause`);
// `case_clause` is reserved for a `case X of ... end` expression with no
// matching arm. C BEAM confirms: `test(c)` raises
// `{function_clause, [{function_clause_test, test, [c], [...]}]}`.
//
// OTP source: `erts/emulator/beam/beam_emu.c` `OpCase(func_info)`.

// -----------------------------------------------------------------------
// v0.4 A1b: constructed-IR unit tests for 7 try/catch + guard opcodes
// -----------------------------------------------------------------------

// IsNonemptyList: falls through on Cons; branches to fail on non-Cons

// BadRecord: raises error:{badrecord, Src} via catch frame; the exception
// is routed to the catch handler if one is installed.

// Catch + CatchEnd: normal path (no exception) just pops frame; X[0] unchanged.

// CatchEnd exception path: throw class -> X[0] = thrown value (X[1]).

// Try + TryEnd: normal path (no exception) pops frame; X[0] unchanged.

// Try + TryCase: on exception path, TryCase sets X[0] = X[3] (class atom).

// -----------------------------------------------------------------------
// try_catch_test.beam fixture tests -- exercises all 5 try/catch opcodes
// from real compiled Erlang code.
// -----------------------------------------------------------------------

// catch_throw/1: `catch throw(V)` returns V directly (throw class).
// Exercises: catch / catch_end on the throw path (X[0] = X[1]).

// try_error/1: `try erlang:error(R) catch error:R -> {caught,R} end`
// returns {caught, Reason}.
// Exercises: try / try_case on the error path; X[0]=X[3] (class atom).

// safe_divide/2 normal path: returns {ok, Q}.
// Exercises: try / try_end on the non-exception path.

// safe_divide/2 divide-by-zero path: returns {error, badarith}.
// Exercises: try / try_case when gc_bif raises error:badarith.

// crash_capture_stack/0: `try error(boom) catch C:R:S -> {C,R,S} end`
// returns {error, boom, [{Mod, Fun, Arity, Loc} | _]}. Exercises the
// `build_stacktrace` opcode (OTP #153): the runtime materialises a raw
// stacktrace handle in X[2], the compiler emits `move x(2) -> x(0)` then
// `build_stacktrace`, and the opcode body materialises the list.
//
// The boot_executor integration test catches the v0.4 `x_regs[0] = Nil`
// placeholder at end-to-end level; this is the dedicated unit test that
// pins the opcode's contract to the simplest possible fixture so a
// regression fails one assertion instead of a multi-process boot.

// -----------------------------------------------------------------------
// Stacktrace fidelity: {file, line} location slots + raise/3 verbatim
// -----------------------------------------------------------------------

// catch_local_error/0: `try boom() catch C:R:S -> {C,R,S} end` where
// `boom() -> error(deliberate)`.  Asserts each frame's Loc slot carries
// `[{file, "stacktrace_fidelity.erl"}, {line, N}]` with the line numbers
// the OTP 29.0.5 oracle reports for the same source: boom/0 raises at
// line 32, catch_local_error/0 calls boom at line 27.  This pins the
// loader Line chunk -> IR LineMap -> StackFrame location wiring.
//
// OTP oracle (run against the same .beam under erl):
//   {error, deliberate,
//     [{stacktrace_fidelity, boom, 0,
//         [{file, "stacktrace_fidelity.erl"}, {line, 32}]},
//      {stacktrace_fidelity, catch_local_error, 0,
//         [{file, "stacktrace_fidelity.erl"}, {line, 27}]} | _]}
// (DREAM runs the compiled code directly, so it lacks OTP's erl_eval
// frames; the two stacktrace_fidelity frames are byte-identical.)

// catch_function_clause/0: `try fc_target(nope) catch C:R:S -> {C,R,S} end`
// where `fc_target(matches) -> ok.` -- the non-matching arg falls through
// to `func_info`, raising `function_clause`.
//
// OTP emits a SINGLE top frame combining the failing function's args AND
// its source location:
//   {stacktrace_fidelity, fc_target, [nope],
//       [{file, "stacktrace_fidelity.erl"}, {line, 46}]}
// (OTP oracle, same .beam under erl. OTP's `func_info` sets
// `c_p->current = ip - 3` for the location and fills the args slot from
// the saved arglist -- one `erts_build_mfa_item` call, one frame.)
//
// DREAM previously split this into two frames -- `{..., fc_target, [nope],
// []}` (args, no location) followed by `{..., fc_target, 1, [{file,
// line}]}` (arity, located) -- because `op_func_info` attached the args
// via a separate `synthetic_top_frame` while the raise-site frame still
// emitted the arity. The fix routes the args through `top_frame_args` so
// the single raise-site frame (resolved by `function_at_ip`'s FuncInfo
// fast path) carries both. This test pins the single-frame shape.
//
// OTP source: erts/emulator/beam/beam_emu.c OpCase(func_info).

// raise_with_custom_trace/0: catches an exception then re-raises it via
// `erlang:raise(error, my_reason, CustomTrace)`, where CustomTrace names
// a frame (`my_mod:my_fun/2`) that is NOT on the live call stack.  The
// caught `{C, R, S}` must round-trip the SUPPLIED trace verbatim, not a
// freshly-built one from the live stack.  Compared against the value the
// fixture itself returns from `raise_passthrough/0` so the oracle is the
// .beam, not a hand-built Rust term.
//
// OTP `raise_3` (bif.c:1634) stores the supplied trace as `c_p->ftrace`
// unchanged when it fits in `erts_backtrace_depth`; `try ... catch C:R:S`
// returns it.  This pins DREAM's `provided_stacktrace` round-trip.

// undef_capture_stack/0: `try apply(nonexistent, missing_fn, [arg])
// catch C:R:S -> {C,R,S} end` -- exercises undef raised from a missing
// dispatch. OTP synthesises a top frame `{nonexistent, missing_fn,
// [arg], _}` so callers like `logger_server:call_h` can pattern-match
// `[{Module, Function, Args, _} | _]` against the undef stack to
// detect "undefined callback" vs "callback genuinely crashed".
//
// This test pins DREAM's BEAM-compat on that synthesised top frame.

// -----------------------------------------------------------------------
// v0.4 A1c -- fun_call_test fixture exercises
// -----------------------------------------------------------------------

// make_fun/0: `F = fun() -> 42 end, F()` returns 42.
// Exercises: make_fun3 (0 free vars) + call_fun arity 0.

// make_fun_env/1: `F = fun() -> X + 1 end, F()` returns X+1.
// Exercises: make_fun3 with 1 captured free variable + call_fun arity 0.

// call_local_fun/1: `F = fun(X) -> X * X end, F(N)` returns N*N.
// Exercises: make_fun3 (1-arg closure, 0 free vars) + call_fun arity 1.

// compose/2: `F(V)` applies a fun to a value.
// Exercises: call_fun2 via higher-order function argument.
// We construct an anonymous fun that doubles the argument by passing
// in a fun that doubles: compose(fun(X) -> X * 2 end, 5) = 10.
// Since we can't easily pass funs from Rust test code, we test
// compose by calling make_fun_env to build a closure and then
// verifying call_fun2 dispatches correctly through compose.
// For simplicity: run make_fun/0 result cannot be passed cross-test;
// instead test that compose raises badfun when passed a non-fun.

// apply_local/2: erlang:apply(Fun, Args) invokes Fun with Args.
// Exercises: erlang:apply/2 BIF path.
//
// At v0.4, erlang:apply/2 is not in the BIF table (it dispatches as
// call_ext_only / call_ext_last, which are unsupported external calls for
// user-code modules). This test verifies the call fails gracefully
// rather than silently producing a wrong result.
// The apply opcode (i_apply in OTP) handles M:F/A; the erlang:apply/2 BIF
// is a separate entry point that compiles to call_ext for erlang:apply/2.
// Full erlang:apply/2 support lands when the BIF table gains an apply/2 entry.

// -----------------------------------------------------------------------
// v0.4 A1d -- recv_marker_test fixture exercises
// -----------------------------------------------------------------------

// recv_with_timeout/0 loads and executes through the recv_marker opcode
// sequence. The mailbox is empty, so reserve returns the `undefined`
// sentinel and the receive falls through to the timeout arm.

// Verify all four recv_marker_* opcodes lower without error.
// This exercises recv_marker_bind, recv_marker_use, and recv_marker_clear
// in addition to reserve -- they all appear in recv_marker_test.beam.
// We confirm at the IR level that the module lowers cleanly.
#[test]
fn fixture_recv_marker_test_lowers_all_four_opcodes() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("recv_marker_test");
    let bif_table = BifTable::new();
    // If any recv_marker_* opcode were unsupported the load would panic
    // or return an error.  A clean load proves all four opcodes lower.
    let _module = lower_test_module(bytes, &bif_table);
    // Reaching here without panic = all four recv_marker_* opcodes handled.
}

// badfun_raises/0: `try NotAFun() catch error:{badfun,_} -> badfun_caught end`
// returns the atom `badfun_caught` after catching the error.
// Exercises: call_fun raising badfun caught by try/catch.

// -----------------------------------------------------------------------
// B.8: erlang:apply/2 interpreter intercept
//
// `erlang:apply(Fun, Args)` expands the proper-list Args into registers
// and dispatches the fun -- the runtime-arg-list form of call_fun. These
// constructed-IR tests pin the happy path and the OTP error contracts:
//   - non-proper-list Args -> error:badarg
//   - first arg not a fun  -> error:badfun
//   - fun arity mismatch   -> error:badarity
//
// OTP source: erts/emulator/beam/bif.c apply_2; beam_common.c apply /
// call_fun handling.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// B.4 follow-up: `Name ! Msg` (Instruction::Send) by registered name
//
// The raw send operator compiles to Instruction::Send. When the target is
// an atom, OTP resolves it through the local name registry (do_send /
// erts_whereis_name_to_id). A registered name delivers; an unregistered
// local name is error:badarg (bif.c do_send returns SEND_BADARG, bif.c:2526).
// -----------------------------------------------------------------------

/// The pre-filter admits the shared monitoring modules and all socket
/// owner-handover routes, while ordinary modules skip the ordered chain.
#[test]
fn module_may_intercept_covers_the_chains_modules() {
    assert!(
        Dispatcher::module_may_intercept("dreamvm_on_load_coordinator"),
        "the hidden on-load completion intercept must pass the pre-filter"
    );
    assert!(Dispatcher::module_may_intercept("code_server"));
    for module in ["gen_tcp", "gen_udp", "gen_sctp"] {
        assert!(Dispatcher::module_may_intercept(module));
    }
    for module in dreamvm_bif_os_mon::OS_MON_MODULES.iter() {
        assert!(
            Dispatcher::module_may_intercept(module),
            "{module} has an intercept arm but the pre-filter excludes it"
        );
    }
    // The other half of the filter's value: ordinary library modules must
    // stay excluded, so the funnel keeps skipping the chain for them. A
    // filter widened until it admits everything costs nothing to notice
    // here and about a tenth of an `ets:lookup` in production.
    for module in ["lists", "ets", "maps", "io_lib", "binary"] {
        assert!(
            !Dispatcher::module_may_intercept(module),
            "{module} has no intercept arm but the pre-filter admits it"
        );
    }
}

// -----------------------------------------------------------------------
// Consolidated exit-signal composition matrix (#65)
//
// `drain_signals` composes four independently-authored concerns:
//   - `link_exit`   -- direct `exit/2` (false, `op == ERTS_SIG_Q_OP_EXIT`)
//                       vs link/DOP_EXIT propagation (true, `EXIT_LINKED`).
//   - `normal_kills` -- the `exit(self(), normal)` self-exit quirk
//                       (`ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS`).
//   - `reason.is_kill()` + `reason.term_clone()` -- the kill->killed rewrite
//                       guarded by `op == EXIT` only.
//   - `trap_exit`   -- the conversion-to-message guard.
//
// Each cell asserts the OTP-faithful outcome so a future edit to ANY one
// branch cannot silently regress another. OTP reference:
// `erl_proc_sig_queue.c` `handle_exit_signal` lines 4738-4769:
//
//   if ((op != EXIT || reason != kill) && trap_exit)  -> message
//   else if (reason == normal && !NORMAL_KILLS)        -> ignore
//   else { terminate; if (op == EXIT && reason == kill) reason = killed }
//
// and `bif.c` `send_exit_signal_bif` (`exit2_suicide` sets NORMAL_KILLS for
// a self-directed `exit/2` when `reason == kill || !trap_exit`).
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// A4 -- wait_timeout timeout-value classification.
//
// OTP `wait.src` (`emu/msg_instrs.tab`): with an empty mailbox,
//   - `infinity`        -> park forever (no timer): WaitingForMessage;
//   - integer `N > 0`   -> arm a receive-after timer: WaitingForTimeout;
//   - integer `0`       -> fall through to the `timeout` opcode (no park);
//   - other             -> error:timeout_value (EXC_TIMEOUT_VALUE).
// -----------------------------------------------------------------------

#[test]
#[allow(
    clippy::result_large_err,
    reason = "the boundary law observes the original move-only dispatch terminal without boxing"
)]
fn accepted_wait_releases_x_and_retains_the_original_timeout() {
    use dreamvm_bif_erlang::ProcessBifTable;
    use dreamvm_process::{ProcessTable, SpawnOpts};

    for finite in [false, true] {
        let atoms = Arc::new(make_atom_table());
        let bifs = BifTable::new();
        let providers = ProcessBifTable::new();
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let mut heap =
            dreamvm_gc::ProcessHeap::new_in_term_domain(table.term_domain_lease()).unwrap();
        let mut admission = table.reserve_direct_process(SpawnOpts::default()).unwrap();
        let pid = admission.pid().clone();
        let mut process = admission
            .with_initial_term_scope(|scope| Process::new_in_term_scope(pid.clone(), scope));
        admission.publish(&mut table);
        let module = minimal_module(vec![
            Instruction::Label { n: 1 },
            Instruction::WaitTimeout {
                start: Label(1),
                timeout: Operand::Register(Register::X(1)),
            },
            Instruction::Timeout,
            Instruction::Return,
        ]);
        let proof = dreamvm_term::execution_word_proof();
        let retained_y = proof.small(37).unwrap();
        process.y_stack.push(retained_y);
        process.y_top = 1;
        process.stack_words = 1;
        process.x_regs[0] = retained_y;
        process.x_regs[1] = if finite {
            proof.small(60_000).unwrap()
        } else {
            proof
                .atom(atoms.intern("infinity").unwrap().index())
                .unwrap()
        };
        process.x_regs[2] = retained_y;

        let first = heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            dispatch_loop(&mut process, &module, &bifs, Some(&mut context), false)
        });
        if finite {
            assert!(matches!(
                first,
                Err(InterpError::WaitingForTimeout {
                    resume_ip: 0,
                    timeout_ip: 2,
                    timeout_ms: 60_000,
                })
            ));
            table.arm_receive_timer(&pid, 60_000, 2);
        } else {
            assert!(matches!(
                first,
                Err(InterpError::WaitingForMessage { resume_ip: 0 })
            ));
        }
        assert!(process.x_regs.iter().all(|word| *word == process.nil_word));
        assert_eq!(process.y_stack, [retained_y]);
        let timer = table.get(&pid).unwrap().receive_timer.clone();
        assert_eq!(timer.is_some(), finite);
        assert!(table.get(&pid).unwrap().flags.receive_timeout_started);

        // An unrelated wake reenters the original wait with the original
        // timeout X slot already nil. It must not classify it or arm again.
        process.ip = 0;
        let repeated = heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            dispatch_loop(&mut process, &module, &bifs, Some(&mut context), false)
        });
        assert!(matches!(
            repeated,
            Err(InterpError::WaitingForMessage { resume_ip: 0 })
        ));
        assert_eq!(table.get(&pid).unwrap().receive_timer, timer);
        assert_eq!(process.y_stack, [retained_y]);

        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            assert!(context.resident_ops.reset_receive_save(&pid));
            assert!(context.resident_ops.receive_timeout_started(&pid));
            if let Some(timer) = &timer {
                assert!(context.resident_ops.fire_receive_timeout(&pid, timer));
                assert!(context.resident_ops.receive_timeout_started(&pid));
            }
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            let image = dispatcher.cur_module.owner().dispatch_borrow();
            dispatcher.op_timeout(&image).unwrap();
            assert!(
                !dispatcher
                    .proc_ctx
                    .as_ref()
                    .unwrap()
                    .resident_ops
                    .receive_timeout_started(&pid)
            );

            // A new zero timeout falls through without discarding its X input
            // or accepting another timed receive.
            dispatcher.process.x_regs[1] = proof.small(0).unwrap();
            let step = dispatcher
                .op_wait_timeout(&Label(1), &Operand::Register(Register::X(1)), &image)
                .unwrap();
            assert!(matches!(step, DispatchStep::Continue));
            assert_eq!(dispatcher.process.x_regs[1], proof.small(0).unwrap());
            assert!(
                !dispatcher
                    .proc_ctx
                    .as_ref()
                    .unwrap()
                    .resident_ops
                    .receive_timeout_started(&pid)
            );

            let bad = proof
                .atom(atoms.intern("bad_timeout").unwrap().index())
                .unwrap();
            dispatcher.process.x_regs[1] = bad;
            assert!(
                dispatcher
                    .op_wait_timeout(&Label(1), &Operand::Register(Register::X(1)), &image,)
                    .is_err()
            );
            assert_eq!(dispatcher.process.x_regs[1], bad);
            assert!(
                !dispatcher
                    .proc_ctx
                    .as_ref()
                    .unwrap()
                    .resident_ops
                    .receive_timeout_started(&pid)
            );
        });
        // The common matching-removal terminal also ends infinity acceptance
        // without inventing a timer reference.
        let resident = table.get_mut(&pid).unwrap();
        resident.flags.receive_timeout_started = true;
        assert!(resident.take_armed_receive_timer().is_none());
        assert!(!resident.flags.receive_timeout_started);
    }
}

// -----------------------------------------------------------------------
// Float-arithmetic family (v0.5 A3): fconv / fmove / fadd / fsub / fmul /
// fdiv / fnegate + the per-op finite-check badarith model.
//
// The float_arith fixture's arity-taking functions defeat constant folding
// (their operands come from registers), so these tests drive the real
// float-opcode sequence and the float-register bank. See
// sources/float_arith.erl and the float_arith oracle block.
// -----------------------------------------------------------------------

/// Assert a float-fixture function raises `error:badarith`.
#[test]
fn float_register_bank_grows_on_demand() {
    // A fresh process has an empty float-register bank; writing FR2 grows
    // it to 3 slots, zero-filling FR0/FR1.
    let mut process = test_process(test_pid());
    assert!(process.fr_regs.is_empty());
    write_freg(&mut process, FReg(2), 3.5);
    assert_eq!(process.fr_regs.len(), 3);
    assert_eq!(read_freg(&process, FReg(0)), 0.0);
    assert_eq!(read_freg(&process, FReg(2)), 3.5);
}

// -----------------------------------------------------------------------
// K3: per-BIF reduction cost charging
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// H1b: bs_set_position bounds guard
//
// `bs_set_position` must reject any saved-position value that exceeds the
// total bit length of the match context.  Without the guard, an
// out-of-bounds position silently corrupts `bits_remaining()` (usize
// subtraction underflow in release builds; panic in debug builds).
//
// The test drives the real dispatch loop: a 4-byte binary (32 bits) is
// converted to a match context in X[0]; X[1] holds the out-of-bounds
// position 64.  `BsSetPosition` must produce `InterpError::UnsupportedInstruction`.
//
// Negative-position case: a position of -1 encodes as `i64` and must
// also be rejected before the cast to `usize`.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// bs_init_writable returns X(0) as an empty binary whose active
// writable allocation retains either the exact OTP i60 hint or OTP's
// 1024-byte fallback. The retained capacity is observable and lets the
// following private append continue the same descriptor.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// bs_skip_bits2 -- legacy skip-bits opcode. Advances the match context
// by Sz*Unit bits; shortfalls branch to fail without mutating the
// context register.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// bs_get_binary2 -- legacy fixed-size / all-remaining binary extract.
//
// The opcode reads the match context from `ms`, optionally branches to
// `fail` on a shortfall, and lands the extracted sub-binary in `dst`.
// We pin both shapes: a fixed-size read that succeeds (advances the
// context, populates dst) and a shortfall that branches without
// mutating the source register.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// bs_get_utf8 -- one UTF-8 code point per call; bad sequences and
// truncated buffers branch to fail without committing.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// bs_get_utf16 -- one UTF-16 code point per call; surrogate pairs join,
// malformed lead and truncated buffers branch to fail. Endianness is
// selected by the BsFieldFlags `little` bit.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// bs_get_utf32 -- single 32-bit codepoint read + validate fold. The
// shape mirrors bs_get_utf16 (with Flags); commit-on-success means a
// non-codepoint value leaves the context unchanged.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Chain T: large-map HAMT representation + bounded iteration fixtures.
// Real .beam fixtures compiled against OTP 29.0.5.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// `erlang:length/1` as a YIELDING `gc_bif` opcode.
//
// `length/1` is the only guard BIF that is not constant-time, so OTP
// slices it (`erts_trapping_length_1` + the `i_length` opcode pair). DREAM
// slices it through the process-owned continuation seam, which until now
// only served `call_ext` call sites: a `call_ext` return lands in `X[0]`
// and raises, where a `bif` / `gc_bif` opcode names its own destination
// register and may carry a fail label to branch to instead.
//
// The fixture covers the shapes the compiler actually emits; the
// constructed module covers the `Y` destination, which the compiler does
// not emit for `length/1` but which the opcode's `dst: Register` operand
// permits and the widened completion path must honour.
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// Task #43: trace-flag PCB fast-path
//
// Verify that Process initialises trace_flags to 0 so the no-trace
// fast-path guard (`process.trace_flags != 0`) is inactive on a fresh
// process.  Also verify that writing the field works correctly -- the
// scheduler syncs it from Process.flags.trace_flags at slot entry; these
// tests exercise the field in isolation.
//
// OTP design rationale: trace flags live directly on the PCB so the
// no-trace check at every call site is a single field load with no table
// indirection.  DREAM mirrors this via a slot-entry sync from the
// authoritative Process.flags.
// -----------------------------------------------------------------------

/// A freshly-created `Process` has trace_flags == 0.
///
/// This is the invariant the fast-path guard relies on: a new process is
/// never traced until `erts_internal:trace` explicitly sets the flag on
/// its `Process.flags.trace_flags` and the next slot sync propagates it.
#[test]
fn process_impl_trace_flags_initialised_to_zero() {
    let proc = test_process(test_pid());
    assert_eq!(
        proc.trace_flags, 0,
        "Process::new must initialise trace_flags to 0; \
         otherwise the no-trace fast-path guard misfires"
    );
}

/// trace_flags can be updated (simulating the slot-entry scheduler sync).
///
/// The scheduler writes `task.interp.trace_flags = Process.flags.trace_flags`
/// at each slot entry.  This test exercises the write path so any accidental
/// typing change (e.g. the field becoming private) produces a compile error
/// rather than a silent behavioural break.
#[test]
fn process_impl_trace_flags_writable() {
    use dreamvm_trace::flags::TRACE_CALLS;

    let mut proc = test_process(test_pid());
    assert_eq!(proc.trace_flags, 0, "starts at zero");

    // Simulate slot-entry sync: the scheduler reads Process.flags.trace_flags
    // and copies it here.
    proc.trace_flags = TRACE_CALLS;
    assert_ne!(proc.trace_flags, 0, "after sync, fast-path guard fires");

    // Clearing mirrors the transition back to no-trace.
    proc.trace_flags = 0;
    assert_eq!(
        proc.trace_flags, 0,
        "after clear, fast-path guard is inactive"
    );
}

// -----------------------------------------------------------------------
// #sr-1 -- Selective receive reduction charge
//
// OTP reference: `erts/emulator/beam/emu/msg_instrs.tab::loop_rec_end` --
//   `FCALLS--` before jumping back to `loop_rec__`. Each non-matching
//   message scan charges exactly 1 reduction.
//
// DREAM mirrors this via `charge_reductions(1)` in `op_loop_rec_end` (the
// cost model sets both `LoopRec` and `LoopRecEnd` to 0 so the only charge
// is this explicit one, matching OTP's 1-per-scan count).
//
// Test layout (selective receive module matching only the atom `go`):
//
//   ip=0  Label(1)                               -- loop top
//   ip=1  LoopRec { fail: Label(3), dst: X(0) }  -- peek msg; goto L3 if empty
//   ip=2  IsEqExact { fail: Label(2), a: X(0), b: go }  -- match guard
//   ip=3  RemoveMessage                           -- consume matched message
//   ip=4  Return                                  -- return X(0) (== go)
//   ip=5  Label(2)                                -- loop_rec_end target
//   ip=6  LoopRecEnd { start: Label(1) }          -- advance + charge 1 red.
//   ip=7  Label(3)                                -- wait label
//   ip=8  Wait { start: Label(1) }                -- park
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// #sr-2 -- Selective receive installs the MATCHED message's seq_trace token
//
// Gate-1 correctness regression test for the seq_trace token desync bug.
//
// OTP reference: `remove_message` peeks the matched message at the save
// pointer (`msgp = erts_msgq_peek_msg(c_p)` == `*c_p->sig_qs.save`,
// `erl_proc_sig_queue.h:2302-2306`) and installs THAT message's token
// (`SEQ_TRACE_TOKEN(c_p) = ERL_MESSAGE_TOKEN(msgp)`, `emu/msg_instrs.tab:179`).
// The token comes from the message at the save pointer, NEVER the queue head.
//
// The bug: `op_remove_message` consumed the matched message at the save
// pointer (`consume_current`, index K after skipping K non-matching
// messages) but popped the token from the FRONT of the parallel token queue
// (`pop_mailbox_token` == index 0). For a selective receive that skips
// K >= 1 messages this installs message 0's token onto the receiver instead
// of the matched message K's -- a real, BEAM-observable desync via seq_trace.
//
// Repro: pre-load the mailbox with K non-matching integers (each carrying a
// DISTINCT seq_trace token) followed by the atom `go` (carrying its own
// distinct token). Run the `selective_receive_go_module` selective receive,
// which skips the K integers and matches `go`. After `RemoveMessage` the
// receiver's installed token MUST carry `go`'s label, not message 0's.
//
// The label survives `apply_inbound_seq_trace_token` unchanged (only the
// serial counters are rewritten), so the label is an unambiguous witness for
// WHICH message's token was installed.

// -----------------------------------------------------------------------
// code_module_status / all_loaded / module_status -- BL-STDLIB-10
//
// Tests for the `code:all_loaded/0`, `code:module_status/0`, and
// `code:module_status/1` BIFs landed in BL-STDLIB-10.
//
// Strategy: test the `code_module_status` helper directly (no dispatch
// machinery needed -- it is a pure function over `CodeServer` +
// `CodePath`). This exercises the core status logic (not_loaded, loaded,
// removed, modified) without the overhead of a full `ProcessBifCtx`.
//
// OTP source: `lib/kernel/src/code.erl:2093-2119` (module_status/2).
// -----------------------------------------------------------------------

/// Build a minimal executable + loaded-info pair for testing.
#[cfg(target_pointer_width = "64")]
fn make_code_module(
    name: &str,
    md5: [u8; 16],
) -> (
    std::sync::Arc<dreamvm_ir::DreamModule>,
    dreamvm_loader::LoadedModuleInfo,
) {
    use dreamvm_ir::{DreamModule, FunctionIr, Label};
    use dreamvm_loader::LoadedModuleInfo;
    use erly_symbols::Atom;
    use std::sync::Arc;

    let eatom = Atom::from_utf8(name.as_bytes()).expect("ascii atom");
    let (atom_image, [module_name]) = portable_test_atoms([eatom.clone()]);
    let dm = Arc::new(DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: module_name,
            arity: 0,
            entry: Label(1),
        }],
        vec![],
        dreamvm_ir::LabelOffsets::new(),
    ));
    let info = LoadedModuleInfo {
        name: eatom,
        md5,
        on_load: None,
    };
    (dm, info)
}

// code_module_status: module not in registry -> `not_loaded`
//
// OTP rule: `is_loaded(M) == false -> not_loaded`
// (code.erl:2094).
/// A panic under the VM-wide code-server lock must stay with the panicking
/// process: later calls and fun applications on every scheduler still
/// resolve through the same server.
#[cfg(target_pointer_width = "64")]
#[test]
fn call_resolution_survives_a_poisoned_code_server() {
    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let caller = Arc::new(portable_empty_module(
        erly_symbols::Atom::known("poison_caller"),
        vec![],
        dreamvm_ir::LabelOffsets::new(),
    ));
    let info = caller.loaded_info();
    let caller = ExecutionModuleOwner::activated(activation.publish(caller, info, None));
    let server = Arc::clone(&activation.server);
    let poisoned = std::thread::spawn(move || {
        let _guard = server.lock().expect("fresh lock");
        panic!("simulated panic under the code-server guard");
    })
    .join();
    assert!(poisoned.is_err());
    assert!(activation.server.is_poisoned());

    let module = atoms.intern("never_loaded").expect("atom");
    assert!(acquire_external_fun_generation(&module, Some(&activation.server), &caller).is_none());
}

#[test]
fn init_started_gate_survives_a_panicking_notification_callback() {
    let gate = InitStartedGate::new();
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<Option<()>, _> =
            gate.prepare_notification(None, |_| panic!("callback panics under the gate lock"));
    }));
    assert!(unwound.is_err());

    assert!(!gate.uses_relay_notifications());
    assert!(gate.mark_started().is_empty());
}

/// Open snapshot and semantic-pair work pins its roots: releasing or
/// consuming one would leave the next collection's root visit with a
/// vacant slot.
#[test]
fn yielding_roots_named_by_open_work_cannot_be_released_or_taken() {
    let proof = dreamvm_term::execution_word_proof();
    let wrapper_generation = core::num::NonZeroU64::new(7).unwrap();
    let root = |slot| {
        dreamvm_error::YieldingRootId::from_resident_parts(
            wrapper_generation,
            slot,
            core::num::NonZeroU64::MIN,
        )
    };
    let slot = |value: i64| {
        ResidentYieldingRootSlot::new(
            core::num::NonZeroU64::MIN,
            Some(proof.small(value).unwrap()),
        )
    };
    let mut process = make_process();
    process.yielding_bif = Some(ResidentYieldingBif::new_boxed(
        crate::resident::yielding::ResidentYieldingBifInner {
            encode_fence: None,
            continuation: None,
            roots: ResidentYieldingRootSlab::from_slots(
                wrapper_generation,
                vec![slot(1), slot(2), slot(3), slot(4)],
            )
            .unwrap(),
            origin: None,
            trace_origin: None,
            match_spec_origin: None,
            match_spec_diagnostic_origin: None,
            map_snapshots: ResidentYieldingMapSnapshotSlab {
                wrapper_generation,
                slots: vec![ResidentYieldingMapSnapshotSlot {
                    generation: core::num::NonZeroU64::MIN,
                    map: Some(root(0)),
                    direction: dreamvm_error::YieldingMapSnapshotDirection::Forward,
                    role: dreamvm_error::YieldingMapSnapshotRole::Association,
                    position: 0,
                    order: dreamvm_term::PreparedResidentMapSnapshotOrder::ExactKey,
                    semantic_roots: Vec::new(),
                    semantic_root_admission: None,
                    semantics: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace::new(),
                    ready_entry: None,
                    ready_has_more: None,
                    postcollection_source_category_ordinal: None,
                }],
            },
            semantic_pair: ResidentYieldingSemanticPair {
                identity: Some((
                    root(1),
                    root(2),
                    dreamvm_error::YieldingSemanticPurpose::ExactEquality,
                )),
                ..ResidentYieldingSemanticPair::new()
            },
            portable_hash: ResidentYieldingPortableHash::new(),
            trace_change: None,
            trace_admission: None,
            trace_admission_retry: None,
            parked_purpose: None,
            _thread_bound: core::marker::PhantomData,
        },
    ));

    for pinned in [root(0), root(1), root(2)] {
        assert_eq!(
            process.release_resident_yielding_root(pinned),
            Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
            "{pinned:?} is named by open work"
        );
    }
    assert_eq!(process.release_resident_yielding_root(root(3)), Ok(()));
}

#[cfg(target_pointer_width = "64")]
#[test]
fn code_module_status_not_loaded_for_unknown_module() {
    let atoms = Arc::new(make_atom_table());
    let activation = TestCodeActivation::new(atoms);
    let cp = dreamvm_code_server::CodePath::new();
    let name = erly_symbols::Atom::from_utf8(b"does_not_exist").unwrap();
    assert_eq!(
        code_module_status(
            &name,
            &activation.server.lock().expect("test code server lock"),
            &cp,
        ),
        "not_loaded",
        "module not in registry must report not_loaded"
    );
}

#[test]
fn code_api_read_boundary_normalizes_source_errors_but_keeps_bad_beam_bytes() {
    let name = erly_symbols::Atom::from_utf8(b"boundary_mod").unwrap();
    let root = "/__dream_code_api_broken_archive__";
    let mut broken =
        dreamvm_code_server::CodePath::from_dirs([std::path::Path::new(root).join("app/ebin")]);
    broken.add_embedded_archive(dreamvm_code_server::EmbeddedArchive::from_zip_bytes(
        b"not a zip".to_vec(),
        root,
    ));

    assert!(
        read_module_for_code_api(None, &broken, &name).is_none(),
        "OTP-facing code operations normalize an unreadable source to nofile/error"
    );

    let dir = tempfile::tempdir().unwrap();
    let filename = dir.path().join("boundary_mod.beam");
    std::fs::write(&filename, b"readable but not a BEAM").unwrap();
    let path = dreamvm_code_server::CodePath::from_dirs([dir.path().to_path_buf()]);
    let resolved = read_module_for_code_api(None, &path, &name)
        .expect("readable bytes reach the caller's BEAM parser");
    assert_eq!(resolved.filename, filename);
    assert_eq!(resolved.bytes, b"readable but not a BEAM");
}

// code_module_status: loaded module with no source_path (preloaded) -> `loaded`
//
// OTP rule: `{file, preloaded} -> loaded`
// (code.erl:2096). No source_path recorded = treated as preloaded.
#[cfg(target_pointer_width = "64")]
#[test]
fn code_module_status_loaded_for_preloaded_module() {
    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(atoms);
    let cp = dreamvm_code_server::CodePath::new();
    let md5 = [1u8; 16];
    let (dm, repr) = make_code_module("myapp", md5);
    activation.publish(dm, repr, None);
    // No source_path set -- module was "preloaded" or via load_binary with no path.
    let name = erly_symbols::Atom::from_utf8(b"myapp").unwrap();
    assert_eq!(
        code_module_status(
            &name,
            &activation.server.lock().expect("test code server lock"),
            &cp,
        ),
        "loaded",
        "loaded module with no source_path must report loaded (preloaded semantics)"
    );
}

// code_module_status: loaded module with source_path, not on code path -> `removed`
//
// OTP rule: `which(M, PathFiles) == non_existing -> removed`
// (code.erl:2107-2108). Module has a recorded path but the .beam file
// no longer appears on the current code path.
#[cfg(target_pointer_width = "64")]
#[test]
fn code_module_status_removed_when_beam_not_on_path() {
    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(atoms);
    let cp = dreamvm_code_server::CodePath::new(); // empty path -- no .beam anywhere
    let md5 = [2u8; 16];
    let (dm, repr) = make_code_module("orphan", md5);
    activation.publish(dm, repr, None);
    // Record a non-existent source_path so the status check enters the
    // "has a path" branch (rule 4 in code.erl).
    let name = erly_symbols::Atom::from_utf8(b"orphan").unwrap();
    let mut server = activation.server.lock().expect("test code server lock");
    server
        .set_source_path(&name, std::path::PathBuf::from("/no/such/dir/orphan.beam"))
        .expect("the selected module source path publishes");
    assert_eq!(
        code_module_status(&name, &server, &cp),
        "removed",
        "loaded module whose .beam is not on the current code path must report removed"
    );
}

// code_module_status: loaded module, file present and MD5 matches -> `loaded`
// code_module_status: loaded module, file present but MD5 differs  -> `modified`
//
// OTP rules (code.erl:2109-2119):
//   - `module_changed_on_disk/2` compares `erlang:get_module_info(M, md5)` vs
//     `beam_file_md5/2`; DREAM compares `LoadedModuleInfo::md5` with the
//     parsed on-disk file's MD5.
//
// We use the real `factorial.beam` fixture as the on-disk file -- its MD5
// is computed by `parse_beam` and compared against what the registry holds.
// Loading the same bytes into the registry gives `loaded`; using a different
// MD5 (all-zeros) gives `modified`.
#[cfg(target_pointer_width = "64")]
#[test]
fn code_module_status_loaded_and_modified_against_real_fixture() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let repr_from_disk = dreamvm_loader::parse_beam(bytes).expect("parse_beam");
    let disk_md5 = repr_from_disk.md5;

    // `fixture_path` returns the full path including `.beam`; we need the
    // parent directory so CodePath::which can locate the file.
    let beam_path = dreamvm_test_fixtures::fixture_path("factorial");
    let fixture_dir = beam_path.parent().expect("fixture dir");

    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(atoms);
    let mut cp = dreamvm_code_server::CodePath::new();
    cp.add_pathz(fixture_dir.to_path_buf());

    // Case 1: registry holds the same MD5 as the disk file -> `loaded`.
    {
        let (dm, repr_same) = make_code_module("factorial", disk_md5);
        activation.publish(dm, repr_same, None);
        let name = erly_symbols::Atom::from_utf8(b"factorial").unwrap();
        let mut server = activation.server.lock().expect("test code server lock");
        server
            .set_source_path(&name, beam_path.clone())
            .expect("the selected module source path publishes");
        assert_eq!(
            code_module_status(&name, &server, &cp),
            "loaded",
            "matching MD5 must report loaded"
        );
    }

    // Case 2: stale generation -- registry MD5 differs from disk -> `modified`.
    // Soft-purge the old slot (case 1 produced curr), then load with
    // a zeroed MD5 to simulate a stale in-memory copy.
    {
        let stale_md5 = [0u8; 16];
        let (dm2, repr2) = make_code_module("factorial", stale_md5);
        let name = erly_symbols::Atom::from_utf8(b"factorial").unwrap();
        // After case 1 there is only one generation (curr). Load again
        // to promote it to old, then purge old before loading the stale.
        let (dm_tmp, repr_tmp) = make_code_module("factorial", disk_md5);
        activation.publish(dm_tmp, repr_tmp, None);
        complete_old_callable_purge_for_test(
            &mut activation.server.lock().expect("test code server lock"),
            &name,
        );
        activation.publish(dm2, repr2, None);
        let mut server = activation.server.lock().expect("test code server lock");
        server
            .set_source_path(&name, beam_path.clone())
            .expect("the selected module source path publishes");
        assert_eq!(
            code_module_status(&name, &server, &cp),
            "modified",
            "differing MD5 must report modified"
        );
    }
}

#[cfg(all(unix, target_pointer_width = "64"))]
#[test]
fn code_module_status_existing_but_unreadable_beam_is_modified() {
    use std::os::unix::fs::PermissionsExt;

    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let disk_repr = dreamvm_loader::parse_beam(bytes).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let beam = dir.path().join("factorial.beam");
    std::fs::write(&beam, bytes).unwrap();

    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(atoms);
    let (module, repr) = make_code_module("factorial", disk_repr.md5);
    activation.publish(module, repr, None);
    let name = erly_symbols::Atom::from_utf8(b"factorial").unwrap();
    let mut server = activation.server.lock().expect("test code server lock");
    server
        .set_source_path(&name, beam.clone())
        .expect("the selected module source path publishes");
    let path = dreamvm_code_server::CodePath::from_dirs([dir.path().to_path_buf()]);

    std::fs::set_permissions(&beam, std::fs::Permissions::from_mode(0o0)).unwrap();
    let status = code_module_status(&name, &server, &path);
    std::fs::set_permissions(&beam, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(status, "modified");

    std::fs::write(&beam, b"readable but corrupt BEAM").unwrap();
    assert_eq!(code_module_status(&name, &server, &path), "modified");
}

#[cfg(target_pointer_width = "64")]
#[test]
fn code_module_status_unreadable_archive_without_an_entry_probe_is_removed() {
    let name = erly_symbols::Atom::from_utf8(b"archived_mod").unwrap();
    let (module, repr) = make_code_module("archived_mod", [3; 16]);
    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(atoms);
    activation.publish(module, repr, None);
    let mut server = activation.server.lock().expect("test code server lock");
    server
        .set_source_path(
            &name,
            std::path::PathBuf::from("/__dream_broken_status__/app/ebin/archived_mod.beam"),
        )
        .expect("the selected module source path publishes");

    let root = "/__dream_broken_status__";
    let mut path =
        dreamvm_code_server::CodePath::from_dirs([std::path::Path::new(root).join("app/ebin")]);
    path.add_embedded_archive(dreamvm_code_server::EmbeddedArchive::from_zip_bytes(
        b"not a zip".to_vec(),
        root,
    ));
    assert_eq!(code_module_status(&name, &server, &path), "removed");
}

// -----------------------------------------------------------------------
// code:objfile_extension/0 -- CT startup unblock (B3).
//
// Verifies that `dispatch_code_bif` intercepts `objfile_extension/0` and
// returns the charlist `".beam"`.  The charlist is what
// `test_server:init_target_info/0` pattern-matches on:
//   `[$.|Emu] = code:objfile_extension()`
// so the first character must be `$.` (46) and the rest is `"beam"`.
//
// OTP source: `erts/preloaded/src/init.erl:1843-1845`
//   `objfile_extension() -> ".beam".`
// `lib/kernel/src/code.erl:541-542` delegates to `init:objfile_extension/0`.
// -----------------------------------------------------------------------

// code:add_patha/2, OTP 26 cache flag form.
//
// Elixir `Code.prepend_path(path, cache: true)` calls this arity when it
// exists. Mix uses that path for builtin apps and dependency load paths, so
// the cache form must mutate DREAM's scheduler-owned code path just like
// `code:add_patha/1`.
//
// OTP source: lib/kernel/src/code.erl:add_patha/2.

// code:which/1 of a loaded module consults is_loaded FIRST.
//
// OTP `which(M)` (`code.erl:1782`) checks `is_loaded(M)`: a loaded module
// returns its recorded file (a path string, or the atom `preloaded` for an
// in-memory module); only a NOT-loaded module falls through to the code-path
// search returning `non_existing`. DREAM's old `which` skipped the loaded
// check, so a `load_binary`'d module (recorded file, never on the code path)
// wrongly reported `non_existing`. Differential-verified on OTP 29.0.5:
//   code:which(<load_binary'd Mod>) => its recorded filename.
//
// The activation-aware helper publishes a REAL OTP-compiled fixture with
// the recorded advisory filename `"fact_fake.beam"`, never placed on the
// empty code path.

// `code:load_binary/3` with an *atom* filename: which/1 + is_loaded/1 must
// return the atom verbatim, not a charlist. The `cover` tool loads
// instrumented modules via `code:load_binary(Mod, cover_compiled, Bin)`
// (`lib/tools/src/cover.erl` `?TAG = cover_compiled`) and then filters its
// module set on `code:which(Module) =:= cover_compiled`; coercing the atom to
// a string breaks `cover:modules/0` and `cover:is_compiled/1`. OTP records
// `File` verbatim in `?moddb` (`code_server.erl:55`).

#[cfg(target_pointer_width = "64")]
fn writable_phase_one_test_holder(
    leading_append: WritableConstructionLeadingAppend,
    segments: Vec<BsConstructSegment>,
    source_bits: u64,
    tail_bits: u64,
    phase_one_copied_bits: u64,
) -> (Process, WritableConstructionSettlementRequest) {
    let segment_count = segments.len();
    let module = minimal_module(vec![Instruction::BsCreateBin {
        fail: Label::NO_FAIL,
        alloc: 0,
        live: 0,
        unit: 1,
        dst: Register::X(0),
        segments,
    }]);
    let owner = ExecutionModuleOwner::activated(module);
    let mut process = make_process();
    let nil = process.nil_word;
    if process.x_regs.is_empty() {
        process.x_regs.push(nil);
    } else {
        process.x_regs[0] = nil;
    }
    let placeholder = OwnedBitstringBytes::try_from_vec(
        vec![0; usize::try_from(tail_bits).unwrap().div_ceil(8)],
        tail_bits,
    )
    .unwrap();
    process.resident_writable_construction = Some(ResidentWritableConstructionHolder::new_boxed(
        crate::resident::writable::ResidentWritableConstructionHolderInner {
            generation: core::num::NonZeroU64::MIN,
            resume_ip: 0,
            owner: owner.dispatch_borrow(),
            fail: Label::NO_FAIL,
            destination: Register::X(0),
            dst: ResidentOperandDestination::X {
                index: 0,
                required_len: 1,
            },
            live: 0,
            utf_sizing: dispatch::binary::OtpUtfSizingContext::otp_defaults(),
            destination_root_ordinal: 0,
            operands: match leading_append {
                WritableConstructionLeadingAppend::Activated { .. } => {
                    Box::new([ResidentWritableOperandLocus::Activated])
                }
                WritableConstructionLeadingAppend::Resident { .. }
                | WritableConstructionLeadingAppend::None => Box::new([]),
            },
            roots: Box::new([nil]),
            phase_one_writer: nil,
            stage: ResidentWritableConstructionStage::SizedReady {
                leading_append,
                source_bits,
                tail_bits,
                placeholder: Some(placeholder),
                builder: BinaryBuilder::try_with_bit_capacity(usize::try_from(tail_bits).unwrap())
                    .unwrap(),
                resolved_bits: vec![None; segment_count],
                next_segment: usize::from(!matches!(
                    leading_append,
                    WritableConstructionLeadingAppend::None
                )),
                next_operand: usize::from(!matches!(
                    leading_append,
                    WritableConstructionLeadingAppend::None
                )),
                phase_one_copied_bits,
            },
        },
    ));
    (
        process,
        WritableConstructionSettlementRequest {
            generation: core::num::NonZeroU64::MIN,
            resume_ip: 0,
            live: 0,
            _thread_bound: core::marker::PhantomData,
        },
    )
}

/// An inventory/allocation rejection occurs after `take` but before writer
/// publication. Restoring the payload makes the exact same request
/// takeable again, and a later commit charges its phase-one copy exactly
/// once. A duplicate commit cannot charge or publish a second time.
#[cfg(target_pointer_width = "64")]
#[test]
fn writable_phase_one_reject_restore_retry_success_charges_once() {
    let (mut process, request) = writable_phase_one_test_holder(
        WritableConstructionLeadingAppend::None,
        vec![BsConstructSegment::String {
            seg: 0,
            bytes: vec![0],
        }],
        0,
        8,
        8 * 1024,
    );
    let original_ip = process.ip;
    let original_dst = process.x_regs[0];
    let original_fcalls = process.fcalls;

    let rejected = process
        .take_writable_construction_phase_one(&request)
        .unwrap();
    assert!(matches!(
        process
            .resident_writable_construction
            .as_ref()
            .unwrap()
            .stage,
        ResidentWritableConstructionStage::SizedReady {
            placeholder: None,
            ..
        }
    ));
    process
        .restore_writable_construction_phase_one(&request, rejected)
        .unwrap();
    assert_eq!(process.ip, original_ip);
    assert_eq!(process.x_regs[0], original_dst);
    assert_eq!(process.fcalls, original_fcalls);
    assert!(matches!(
        process
            .resident_writable_construction
            .as_ref()
            .unwrap()
            .stage,
        ResidentWritableConstructionStage::SizedReady {
            placeholder: Some(_),
            ..
        }
    ));

    let mut committed = process
        .take_writable_construction_phase_one(&request)
        .unwrap();
    committed.placeholder = None;
    process
        .commit_writable_construction_phase_one(&request, committed, 8 * 1024, false)
        .unwrap();
    assert_eq!(process.fcalls, original_fcalls - 2);
    assert!(matches!(
        process
            .resident_writable_construction
            .as_ref()
            .unwrap()
            .stage,
        ResidentWritableConstructionStage::PostAppend { .. }
    ));

    let duplicate = WritableConstructionPhaseOne {
        leading_append: WritableConstructionLeadingAppend::None,
        activated_source: None,
        source_bits: 0,
        tail_bits: 8,
        placeholder: None,
        phase_one_copied_bits: 8 * 1024,
        finish: WritableConstructionFinishDisposition::FreshOrdinary,
    };
    assert_eq!(
        process.commit_writable_construction_phase_one(&request, duplicate, 8 * 1024, false,),
        Err(WritableConstructionSettlementFailure::StaleRequest)
    );
    assert_eq!(process.fcalls, original_fcalls - 2);

    // Completed puts retain a distinct scalar continuation. Refusal must
    // keep its source inventory and debit until destination publication.
    let holder = process.resident_writable_construction.as_mut().unwrap();
    holder.stage = ResidentWritableConstructionStage::FreshInline;
    let stale = WritableConstructionSettlementRequest {
        generation: core::num::NonZeroU64::new(2).unwrap(),
        resume_ip: request.resume_ip,
        live: request.live,
        _thread_bound: core::marker::PhantomData,
    };
    assert_eq!(
        process.finish_fresh_inline_writable_construction(&stale, original_dst),
        Err(WritableConstructionSettlementFailure::StaleRequest)
    );
    assert_eq!(process.ip, original_ip);
    assert_eq!(process.x_regs[0], original_dst);
    assert_eq!(process.fcalls, original_fcalls - 2);
    let lifecycle = InterpreterExecutionRootLifecycle::Running {
        x_extent: 1,
        y_extent: 0,
    };
    assert_eq!(
        process
            .execution_root_counts(lifecycle, false)
            .get(InterpreterExecutionRootRole::ResidentWritableConstruction),
        2
    );
    let rewritten = dreamvm_term::execution_word_proof().small(37).unwrap();
    let mut visits = 0;
    process.visit_execution_roots_mut(
        lifecycle,
        |role, root| {
            if role == InterpreterExecutionRootRole::ResidentWritableConstruction {
                visits += 1;
                *root = rewritten;
            }
        },
        |_, _, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _, _| {},
        |_, _, _, _, _, _| {},
    );
    assert_eq!(visits, 2);
    let holder = process.resident_writable_construction.as_ref().unwrap();
    assert_eq!(holder.roots[0], rewritten);
    assert_eq!(holder.phase_one_writer, rewritten);
    assert!(matches!(
        holder.stage,
        ResidentWritableConstructionStage::FreshInline
    ));
    process
        .finish_fresh_inline_writable_construction(&request, rewritten)
        .unwrap();
    assert!(process.resident_writable_construction.is_none());
    assert_eq!(process.ip, original_ip + 1);
    assert_eq!(process.x_regs[0], rewritten);
    assert_eq!(process.fcalls, original_fcalls - 2);
    assert_eq!(
        process.finish_fresh_inline_writable_construction(&request, original_dst),
        Err(WritableConstructionSettlementFailure::StaleRequest)
    );
}

/// Checked-zero activated append reconstructs its immutable owner recipe
/// after a prepublication import allocation failure. No payload copy,
/// writer, destination, IP, or reduction charge appears on either take.
#[cfg(target_pointer_width = "64")]
#[test]
fn activated_checked_zero_import_reject_restores_exact_recipe() {
    let append = BsConstructSegment::Append {
        seg: 0,
        value: Operand::Literal(Box::new(ModuleValue::Nil)),
        unit: 1,
        private: false,
    };
    let (mut process, request) = writable_phase_one_test_holder(
        WritableConstructionLeadingAppend::Activated {
            mode: RegionSetWritableAppendMode::Checked,
        },
        vec![append],
        8,
        0,
        0,
    );
    let original_ip = process.ip;
    let original_dst = process.x_regs[0];
    let original_fcalls = process.fcalls;
    let rejected = process
        .take_writable_construction_phase_one(&request)
        .unwrap();
    assert_eq!(rejected.tail_bits, 0);
    assert_eq!(rejected.phase_one_copied_bits, 0);
    assert_eq!(
        rejected.finish,
        WritableConstructionFinishDisposition::CheckedZeroIdentity
    );
    assert!(matches!(
        rejected
            .activated_source
            .as_ref()
            .map(|source| &source.value),
        Some(ModuleValue::Nil)
    ));
    process
        .restore_writable_construction_phase_one(&request, rejected)
        .unwrap();
    let retry = process
        .take_writable_construction_phase_one(&request)
        .unwrap();
    assert_eq!(retry.phase_one_copied_bits, 0);
    assert!(matches!(
        retry.activated_source.as_ref().map(|source| &source.value),
        Some(ModuleValue::Nil)
    ));
    assert_eq!(process.ip, original_ip);
    assert_eq!(process.x_regs[0], original_dst);
    assert_eq!(process.fcalls, original_fcalls);
    assert_eq!(
        process
            .resident_writable_construction
            .as_ref()
            .unwrap()
            .phase_one_writer,
        process.nil_word
    );
}

/// A lower resident append limit rejection becomes the exact reversible
/// leading-segment semantic failure after its tail is restored.
#[cfg(target_pointer_width = "64")]
#[test]
fn resident_append_system_limit_records_exact_preappend_cause() {
    let append = BsConstructSegment::Append {
        seg: 17,
        value: Operand::Register(Register::X(0)),
        unit: 8,
        private: false,
    };
    let (mut process, request) = writable_phase_one_test_holder(
        WritableConstructionLeadingAppend::Resident {
            source_root_ordinal: 0,
            mode: RegionSetWritableAppendMode::Checked,
        },
        vec![append],
        8,
        8,
        0,
    );
    process
        .record_writable_append_system_limit(&request)
        .unwrap();
    let ResidentWritableConstructionStage::PreAppendFailure { failure } = &process
        .resident_writable_construction
        .as_ref()
        .unwrap()
        .stage
    else {
        panic!("append limit must become a semantic preappend failure")
    };
    assert_eq!(failure.segment, 17);
    assert_eq!(failure.type_atom, "binary");
    assert_eq!(failure.error_atom, "size");
    assert!(failure.system_limit);
    assert!(matches!(
        failure.offender,
        ResidentWritableFailureOffender::Operand(0)
    ));
}

/// A retryable exception allocation clears only the pending exception
/// generation. The durable postappend failure retains its writer, dst,
/// instruction position, and one-shot reductions until the same EEP-54
/// terminal succeeds and retires the holder.
#[cfg(target_pointer_width = "64")]
#[test]
fn writable_postappend_exception_retry_preserves_holder_then_retires_once() {
    let (mut process, request) = writable_phase_one_test_holder(
        WritableConstructionLeadingAppend::None,
        vec![BsConstructSegment::String {
            seg: 9,
            bytes: vec![0],
        }],
        0,
        8,
        0,
    );
    let failure = ResidentWritableBuildFailure {
        segment: 9,
        type_atom: "float",
        error_atom: "invalid",
        offender: ResidentWritableFailureOffender::ResolvedSmall(24),
        system_limit: false,
    };
    let original_ip = process.ip;
    let original_dst = process.x_regs[0];
    let original_fcalls = process.fcalls;
    let original_writer = process
        .resident_writable_construction
        .as_ref()
        .unwrap()
        .phase_one_writer;
    process
        .resident_writable_construction
        .as_mut()
        .unwrap()
        .stage = ResidentWritableConstructionStage::PostAppendFailure { failure };

    let first = process
        .request_writable_construction_exception_materialization(&request)
        .unwrap();
    let InterpError::ResidentExceptionMaterializationRequested { request: first } = first else {
        panic!("the durable failure must request resident EEP-54 materialization")
    };
    process
        .retry_writable_exception_materialization(first)
        .unwrap();
    assert!(
        process
            .cold
            .pending_resident_exception_materialization
            .is_none()
    );
    let holder = process.resident_writable_construction.as_ref().unwrap();
    assert_eq!(holder.phase_one_writer, original_writer);
    let ResidentWritableConstructionStage::PostAppendFailure {
        failure: retained_failure,
    } = &holder.stage
    else {
        panic!("retry must retain the durable postappend failure")
    };
    assert_eq!(*retained_failure, failure);
    assert_eq!(process.ip, original_ip);
    assert_eq!(process.x_regs[0], original_dst);
    assert_eq!(process.fcalls, original_fcalls);

    let second = process
        .request_writable_construction_exception_materialization(&request)
        .unwrap();
    let InterpError::ResidentExceptionMaterializationRequested { request: second } = second else {
        panic!("the retry must rebuild only the same resident exception")
    };
    let (second, _roots, _plan, metadata) = second.into_term_build_parts();
    let nil = process.nil_word;
    let exception =
        metadata.finish_installed([nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
    process
        .finish_resident_exception_materialization(second, exception)
        .unwrap();
    assert!(process.resident_writable_construction.is_none());
    assert!(process.exception.is_some());
    assert_eq!(process.ip, original_ip);
    assert_eq!(process.x_regs[0], original_dst);
    assert_eq!(process.fcalls, original_fcalls);
}

// Valid plural loads are scheduler-owned CodeService operations. The
// fallback sees them only when service submission is unavailable and must
// never load either module synchronously.

// -----------------------------------------------------------------------
// dispatch_file_bif -- file:copy/{2,3} (v4 F2, F3, F4)
//
// F2: Pid source or dest falls through to file.beam (returns None) so
//     OTP's io:get_chars/io:put_chars io-loop can run.
// F3: Integer ByteCount is honored -- slices source bytes to
//     min(limit, file_size) before writing to dest.
// (F4 is structural: the shared helper is exercised by both /2 and /3.)
//
// OTP source: file.erl:2001-2026 (Pid io-loop), 2028-2060 (path branch).
// -----------------------------------------------------------------------

// F2: file:copy(Pid, Path) -> falls through (None) so file.beam handles it.

// F2: file:copy(Path, Pid) -> falls through (None) so file.beam handles it.

// F2: file:copy(Path, {Path, Modes}) -> falls through (None) so file.beam's
// copy_int routes the `{Name, Opts}` form through the file_server. Probed
// OTP 29.0.5: `:file.copy(Src, {Dst, [:exclusive]})` returns `{ok, N}`,
// never `{error, badarg}`. The intercept previously fed the tuple straight
// into prim_file:read_file, which yields `{error, badarg}` -- a silent
// BEAM divergence that broke Elixir's `File.cp/cp!/cp_r`.

// F2: file:copy({Path, Modes}, Path) -> falls through (None).

// F3: file:copy({Path, Modes}, {Path, Modes}, infinity) -> falls through.

// F3: file:copy(Src, Dst, ByteCount) with integer limit < file_size
//     returns {ok, ByteCount} (slices to the limit).

// F3: file:copy(Src, Dst, ByteCount) with integer limit >= file_size
//     returns {ok, file_size} (entire file copied).

// Copy-onto-self: file:copy(F, F) must match OTP 29.0.5 -- the dest is
// opened `[write]` (truncating) before the source is read, so the file is
// EMPTIED and the result is {ok, 0}. DREAM's former read-first path used to
// preserve the content + return {ok, N} (silent BEAM divergence). This is
// the failing-first differential: it fails on the pre-fix intercept and
// passes once the same-file truncate branch lands.
//
// OTP oracle (escript, OTP 29.0.5):
//   write "abcdefgh"; file:copy(F, F) -> {ok, 0}; file:read_file(F) = {ok, <<>>}

// Copy-onto-self via /3 with a byte limit: OTP still returns {ok, 0} and
// empties the file (the dest-write truncation happens regardless of the
// ByteCount). Probed OTP 29.0.5: file:copy(F, F, 3) -> {ok, 0}, file empty.

// Regression: distinct source/dest copy must STILL preserve the full
// content + byte count (the ct_logs priv-file consumer depends on this).
// The same-file truncate branch must not touch this path.

// -----------------------------------------------------------------------
// dispatch_file_bif -- path-op error-atom parity vs OTP 29.0.5.
//
// The `file:*` module intercept delegates path ops straight to the
// `prim_file:*` BIFs. These cases pin the posix error atom each op returns
// against a direct OTP 29.0.5 probe over a real temp dir, so a future
// change to the erly posix mapping (or the intercept wiring) that drifts
// off C BEAM is caught here, not in a downstream Phoenix boot.
//
// OTP oracle (escript, OTP 29.0.5, real /tmp dir):
//   file:read_file(Missing)      -> {error, enoent}
//   file:read_file(Dir)          -> {error, eisdir}
//   file:read_file_info(Missing) -> {error, enoent}
//   file:list_dir(RegularFile)   -> {error, enotdir}
//   file:make_dir(Existing)      -> {error, eexist}
//   file:make_dir("a/b/c")       -> {error, enoent}  (parent missing)
//   file:del_dir(NonEmptyDir)    -> {error, eexist}
//   file:del_dir(RegularFile)    -> {error, enotdir}
//   file:delete(Missing)         -> {error, enoent}
//   file:rename(Missing, X)      -> {error, enoent}
//   file:write_file(F,B,[exclusive]) over existing -> {error, eexist}
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// dispatch_file_bif -- copy/2 + copy/3 directory + byte-cap edge cases vs
// OTP 29.0.5. The path-to-path helper opens and transfers both files in one
// dirty-I/O operation; these pin the error atoms and byte-count contract.
//
// OTP oracle (escript, OTP 29.0.5):
//   file:copy(Dir, Out)          -> {error, eisdir}  (source is a dir)
//   file:copy(File, Dir)         -> {error, eisdir}  (dest is a dir)
//   file:copy(Missing, Out)      -> {error, enoent}
//   file:copy(File, Out, 0)      -> {ok, 0}
//   file:copy(File, Out, -5)     -> {error, badarg}
// -----------------------------------------------------------------------

// -----------------------------------------------------------------------
// dispatch_erl_prim_loader -- set_primary_archive/4 (v4 F9)
//
// When ctx.code_path is None the registration would be silently discarded;
// the fix returns {error, no_code_path} instead so callers fail loudly.
//
// OTP source: erl_prim_loader.erl:363-373 (set_primary_archive/4).
// -----------------------------------------------------------------------

// PutRecord: raises error:{badrecord, Id} (opcode 189 stub).
//
// Verifies that the put_record stub surfaces an explicit `badrecord`
// exception with the record identity as the fvalue. In well-compiled
// OTP-29 code, every `put_record` is preceded by an `is_native_record`
// guard which DREAM always branches away from -- so this handler is
// unreachable in practice. The test constructs a minimal module that
// reaches put_record directly (no guard) and asserts on the exception.
//
// OTP source: `lib/compiler/src/genop.tab` opcode 189.
// See `dreamvm_ir::Instruction::PutRecord`.

// -----------------------------------------------------------------------
// gc_live_hint: BEAM `live` operand threading
//
// BEAM emits a `live` count on every opcode that may trigger GC
// (`gc_bif1/2/3`, `allocate`, `test_heap`). The interpreter records the
// value into `ProcessImpl::gc_live_hint`; the scheduler's slot-boundary
// GC trigger reads it (via `take_gc_live_hint`) to narrow the X-register
// root scan to `x_regs[0..live]`. Tracing the full 1024-slot register
// file over-conserves dead registers -- silently observable as
// `process_info(Pid, binary)` reporting a stale dead-register binary
// that OTP would have already reclaimed.
//
// The tests below pin the contract at the interpreter boundary:
//
//   1. `record_gc_live_clamps_above_x_reg_count` -- a malformed `live`
//      operand that exceeds the register file does not over-read.
//   2. `take_gc_live_hint_consumes_once` -- the slot-boundary GC reads
//      the hint at most once; a stale value cannot leak forward.
//   3. `gc_bif2_records_live_hint` / `allocate_records_live_hint` /
//      `test_heap_records_live_hint` -- every live-bearing opcode
//      writes the hint, so the scheduler sees the narrowed extent.
//
// The end-to-end correctness of the narrow path (final result matches
// OTP under real-fixture GC pressure) is covered by `oracle_gc.rs` in
// `dreamvm-sched`.
// -----------------------------------------------------------------------

#[test]
fn real_arithmetic_inline_build_fits_and_retains_exact_capacity_miss() {
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let providers = ProcessBifTable::new();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("arith"), &bifs);
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name: erly_symbols::Atom::known("arith"),
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    for fitting in [true, false] {
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 128).unwrap();
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(
                domain.mint_pid(if fitting { 1 } else { 2 }, 0).unwrap(),
                scope,
            )
        });
        process.ip = module
            .module()
            .resolve_function(&erly_symbols::Atom::known("add"), 2)
            .unwrap();
        process.seed_activated_dispatch_module(&module);
        let pending = heap.with_term_scope(|mut scope| {
            let mut prior = scope.nil();
            if fitting {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.small(29)?;
                    let tuple = builder.tuple(&[value])?;
                    builder.select_result(tuple)
                })
                .unwrap();
                scope
                    .prepare_term_build(
                        &activation.lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        |_| {
                            Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(
                                0,
                            ))
                        },
                    )
                    .unwrap_or_else(|_| panic!("original tuple admission"))
                    .build()
                    .unwrap()
                    .into_parts()
                    .0
                    .publish_into(&mut prior);
            }
            process.x_regs[3] = prior;
            // The prior tuple uses two Young words in the fitting case.
            // Leave the overflow BigInt's three physical words (header,
            // sign, limb) there; otherwise fill all 128 Young words.
            let arity = if fitting { 122 } else { 127 };
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(7)?;
                let tuple = builder.tuple(&vec![value; arity])?;
                builder.select_result(tuple)
            })
            .unwrap();
            scope
                .prepare_term_build(
                    &activation.lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        process.x_regs.len(),
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| {
                        let mut roots = dreamvm_gc::Rootset::with_capacity(process.x_regs.len());
                        for root in &mut process.x_regs {
                            roots.push(root);
                        }
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap_or_else(|_| panic!("original Young word reserve admission"))
                .build()
                .unwrap()
                .into_parts()
                .0
                .publish_into(&mut process.x_regs[4]);
            process.x_regs[0] = scope.small(dreamvm_term::fixnum::FIXNUM_MAX).unwrap();
            process.x_regs[1] = process.x_regs[0];
            prior = process.x_regs[3];
            let before = process.x_regs[3];
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut ctx = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            ctx.term_context = Some(&terms);
            let result = run(&mut process, &module, &bifs, Some(&mut ctx));
            assert_eq!(process.x_regs[3], before);
            if fitting {
                let result = result.expect("overflow add fits without leaving dispatcher");
                let mut number = None;
                terms
                    .with_term_ref(result, &mut |value| number = Some(value.as_number()))
                    .unwrap();
                let expected = num_bigint::BigInt::from(dreamvm_term::fixnum::FIXNUM_MAX)
                    * num_bigint::BigInt::from(2);
                assert!(matches!(
                    number.unwrap().unwrap(),
                    Some(dreamvm_term::RegionSetNumber::BigInt(value)) if value == expected
                ));
                let mut arity = None;
                terms
                    .with_term_ref(prior, &mut |value| arity = Some(value.tuple_arity()))
                    .unwrap();
                assert_eq!(arity.unwrap().unwrap(), Some(1));
                None
            } else {
                let Err(InterpError::StatelessBifSettlementReady {
                    request,
                    invocation,
                }) = result
                else {
                    panic!("full original Young word capacity retains the arithmetic cursor miss");
                };
                let request = request.restore();
                assert!(process.prepare_resident_stateless_bif(&request).is_ok());
                assert!(matches!(
                    &invocation,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnYoungCursor(_),
                        ..
                    }
                ));
                Some(invocation)
            }
        });
        if let Some(invocation) = pending {
            heap.with_term_scope(|mut scope| {
                use crate::resident_owner_transfer::Custody;
                // An unsettled cursor remains bound to its active thread.
                assert!(matches!(
                    invocation.prepare(&mut scope, &activation.lease),
                    Err(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::ThreadBound)
                ));
                let ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnYoungCursor(writer),
                    retained_pins,
                } = invocation
                else {
                    panic!("the arithmetic miss retains its cursor writer");
                };
                let dreamvm_bif_traits::NativeYoungCursorFallback::Build(plan) =
                    writer.into_fallback()
                else {
                    panic!("the arithmetic cursor retains its build fallback");
                };
                let invocation = ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnBuild {
                        arguments: ResidentBuildArgumentSelection::Explicit(Box::new([])),
                        pins: Box::new([]),
                        plan,
                    },
                    retained_pins,
                };
                // The original source-free fallback can cross custody.
                let (forward, inverse) = invocation.prepare(&mut scope, &activation.lease).unwrap();
                let flight = invocation.withdraw(forward);
                ResidentStatelessBifInvocation::validate_restore(
                    &flight,
                    &mut scope,
                    &activation.lease,
                )
                .unwrap();
                let restored = ResidentStatelessBifInvocation::restore(flight, inverse);
                assert!(matches!(
                    restored,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnBuild { .. },
                        ..
                    }
                ));
            });
        }
    }
}

/// The committed target boundary distinguishes invocations even when an
/// external recursive tail call returns to the exact same owner and IP.
#[test]
fn committed_beam_entry_consumes_same_coordinate_paid_source() {
    let module = minimal_module(vec![Instruction::Return]);
    let bifs = BifTable::new();
    let mut process = make_process();
    process.seed_activated_dispatch_module(&module);
    process.fcalls = 17;
    let mut dispatcher =
        test_dispatcher(&mut process, &module, &bifs, None).with_preemptible(false);
    let original_ip = dispatcher.process.ip;
    *dispatcher.process.gates.paid_call_source_mut() = Some(PaidCallSource {
        owner: Arc::clone(&dispatcher.cur_module.owner().record),
        ip: original_ip,
    });
    assert!(matches!(
        dispatcher.finish_resolved_beam_entry(0, original_ip, None),
        Ok(DispatchStep::Continue)
    ));
    assert_eq!(dispatcher.process.ip, original_ip);
    assert_eq!(dispatcher.process.fcalls, 17);
    assert!(dispatcher.process.gates.paid_call_source().is_none());
    assert_eq!(
        dispatcher.process.gates.bits() & dispatch_gates::PAID_CALL_SOURCE,
        0,
        "committing the target retires its paid-source obligation"
    );
}

#[test]
fn real_recursive_external_entry_charges_each_invocation_once() {
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let vm =
        Arc::new(dreamvm_bif_erlang::VmRegistries::new().expect("the real call's VM registry"));
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let module = activate_test_module(
        lower_test_module(
            dreamvm_test_fixtures::fixture_bytes("debugger_inspection_probe"),
            &bifs,
        ),
        &atoms,
    );
    let entry = module
        .module()
        .resolve_function(&Atom::known("recursive_external"), 0)
        .expect("the committed remote recursive entry");
    let mut process = make_process();
    process.ip = entry;
    process.seed_activated_dispatch_module(&module);
    process.module_table = Some(Arc::new(
        ModuleDispatchTable::default()
            .try_insert_modules(&[(
                atoms.intern("debugger_inspection_probe").unwrap(),
                Arc::clone(&module),
            )])
            .expect("the original remote export is admitted in the dispatch table"),
    ));
    let mut table = ProcessTable::new(Arc::clone(&atoms));
    let providers = ProcessBifTable::new();
    let bif_services = crate::resident::lexical::TestBifServices::new();
    let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
    context.vm_registries = Some(&vm);
    let module_table = process.module_table.clone();
    context.module_table = module_table.as_ref();
    for _ in 0..3 {
        process.fcalls = 1;
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
        let result = dispatcher
            .run_slot(false)
            .map_err(|DispatchStop| dispatcher.take_stop_error());
        assert!(
            matches!(result, Err(InterpError::Yielded { resume_ip }) if resume_ip == entry),
            "each invocation admits the same actual target: {result:?}"
        );
        assert_eq!(
            process.fcalls, 0,
            "one original remote-call debit per invocation"
        );
        assert!(process.gates.paid_call_source().is_none());
        let pending = process
            .gates
            .admitted_beam_call_entry()
            .as_ref()
            .expect("the original callee's remaining entry hooks");
        assert_eq!(pending.ip, entry);
        assert_eq!(pending.arity, 0);
    }
}

#[test]
fn real_call_ext_original_argument_completion_invokes_once_and_charges_once() {
    check_real_call_ext_original_argument_completion(false, 100);
}

#[test]
fn real_paid_call_ext_original_argument_completion_invokes_once_and_charges_once() {
    check_real_call_ext_original_argument_completion(true, 100);
}

#[test]
fn real_call_ext_implementation_stops_preserve_last_or_exhausted_allowance() {
    for budget in [1, 0, -1] {
        for prepaid in [false, true] {
            check_real_call_ext_original_argument_completion(prepaid, budget);
        }
    }
}

#[test]
fn real_send_quantum_stop_keeps_its_debit_when_pressure_and_step_cap_coincide() {
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let module = activate_test_module(
        lower_test_module(
            dreamvm_test_fixtures::fixture_bytes("dream_reduction_model_probe"),
            &bifs,
        ),
        &atoms,
    );
    let ip = module
        .module()
        .instructions
        .iter()
        .position(|instruction| matches!(instruction, Instruction::Send))
        .expect("the real measurement fixture sends its child result");
    for before in [1, 0, -1] {
        let mut process = make_process();
        process.ip = ip;
        process.fcalls = before;
        dreamvm_gc::arm_alloc_pressure_cap(1, 0);
        let stopped = test_dispatcher(&mut process, &module, &bifs, None)
            .with_slot_steps(SLOT_STEP_CAP)
            .run();
        dreamvm_gc::clear_alloc_pressure_cap();
        assert!(matches!(
            stopped,
            Err(InterpError::Yielded { resume_ip }) if resume_ip == ip
        ));
        assert_eq!(process.fcalls, before - 1, "retain the true quantum debit");
        assert!(process.gates.paid_call_source().is_none());
    }
}

fn check_real_call_ext_original_argument_completion(prepaid: bool, initial_budget: i32) {
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("call_ext_append_probe"),
        &bifs,
    );
    let name = portable.module_name().clone();
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let providers = ProcessBifTable::new();
    let mut heap =
        dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 128).unwrap();
    let mut process = heap
        .with_term_scope(|scope| Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope));
    process.ip = module
        .module()
        .resolve_function(&erly_symbols::Atom::known("append"), 2)
        .unwrap();
    process.seed_activated_dispatch_module(&module);
    process.fcalls = initial_budget;
    let proof = dreamvm_term::execution_word_proof();
    let right = proof
        .atom(atoms.intern("not_a_list").unwrap().index())
        .unwrap();
    process.x_regs[0] = process.nil_word;
    process.x_regs[1] = right;
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            domain,
        )
        .expect("qualified test VM registry in the fixture identity domain"),
    );
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));

    let (final_fcalls, inline_invocations, direct_completions) =
        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let expected = right;
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            let mut ip = process.ip;
            for pressure in [true, false] {
                // A physical terminal saves the active owner into Process.
                // The next Dispatcher restores that same owner and gates.
                let mut dispatcher =
                    test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
                if pressure {
                    // Reach the real charged instruction without running its
                    // body on the first slice.
                    let image = dispatcher.cur_module.owner().dispatch_borrow();
                    let mut fcalls = dispatcher.process.fcalls;
                    while !matches!(&image.instructions[ip], Instruction::CallExt { .. }) {
                        assert!(matches!(
                            &image.instructions[ip],
                            Instruction::Allocate { .. }
                                | Instruction::Line { .. }
                                | Instruction::Label { .. }
                        ));
                        assert!(
                            dispatcher
                                .dispatch_instr(
                                    &image.instructions[ip],
                                    &image,
                                    fcalls,
                                    &mut ip,
                                    &mut fcalls,
                                )
                                .is_ok()
                        );
                    }
                    dispatcher.process.ip = ip;
                    if prepaid {
                        dispatcher.process.fcalls = fcalls - 1;
                        *dispatcher.process.gates.paid_call_source_mut() = Some(PaidCallSource {
                            owner: Arc::clone(&dispatcher.cur_module.owner().record),
                            ip,
                        });
                    }
                }
                let before = dispatcher.process.fcalls;
                if pressure {
                    dreamvm_gc::arm_alloc_pressure_cap(1, 0);
                }
                dispatcher.slot_steps = if pressure { 0 } else { SLOT_STEP_CAP };
                let stopped = dispatcher
                    .run_slot(false)
                    .map_err(|DispatchStop| dispatcher.take_stop_error());
                dreamvm_gc::clear_alloc_pressure_cap();
                assert!(matches!(
                    stopped,
                    Err(InterpError::InstructionService { resume_ip }) if resume_ip == ip
                ));
                assert_eq!(dispatcher.process.ip, ip);
                assert_eq!(dispatcher.process.fcalls, before, "no unexecuted debit");
                assert_eq!(
                    dispatcher.process.gates.paid_call_source().is_some(),
                    prepaid
                );
                assert_eq!(dispatcher.test_inline_stateless_bif_invocations, 0);
            }
            if initial_budget <= 1 {
                for attempt in 0..2 {
                    let before = process.fcalls;
                    let mut dispatcher =
                        test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
                    let stopped = dispatcher
                        .run_slot(false)
                        .map_err(|DispatchStop| dispatcher.take_stop_error());
                    assert!(matches!(
                        stopped, Err(InterpError::Yielded { resume_ip }) if resume_ip == ip
                    ));
                    assert_eq!(
                        dispatcher.process.fcalls,
                        before - i32::from(attempt == 0 && !prepaid),
                        "real admission pays once; an exhausted prebody never invokes"
                    );
                    assert_eq!(dispatcher.test_inline_stateless_bif_invocations, 0);
                    let owner = dispatcher.process.dispatch_module.as_ref().unwrap();
                    assert!(
                        dispatcher
                            .process
                            .gates
                            .paid_call_source()
                            .as_ref()
                            .is_some_and(|source| source.matches(owner, ip))
                    );
                    assert_eq!(
                        &dispatcher.process.x_regs[..2],
                        &[dispatcher.process.nil_word, right]
                    );
                    assert!(
                        dispatcher.process.gates.resident_stateless_bif().is_none(),
                        "the erlang call preflight retains its paid source before body admission"
                    );
                }
            }
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
                .with_preemptible(false);
            let result = dispatcher
                .run_slot(false)
                .expect("the real CallExt fixture returns normally");
            assert_eq!(result, expected);
            assert!(dispatcher.process.gates.paid_call_source().is_none());
            (
                dispatcher.process.fcalls,
                dispatcher.test_inline_stateless_bif_invocations,
                dispatcher.test_inline_stateless_bif_direct_completions,
            )
        });

    assert_eq!(inline_invocations, 1, "the selected BIF body runs once");
    assert_eq!(
        direct_completions, 1,
        "the original-argument CallExt takes the direct completion branch"
    );
    assert_eq!(
        initial_budget - final_fcalls,
        3,
        "CallExt, lowered CallOnly, and identity Return debit once; ++/2 owns continuation cost"
    );
}

/// A real file wrapper must park its accepted embedded recipe in the
/// original cohort, rather than expose an unadmitted paid source.
#[test]
fn real_embedded_file_call_retains_its_original_prebody_cohort() {
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("file_bif_test"), &bifs);
    let name = portable.module_name().clone();
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            domain.clone(),
        )
        .unwrap(),
    );
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));
    let providers = ProcessBifTable::new();
    let mut heap =
        dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 128).unwrap();
    let mut process = heap
        .with_term_scope(|scope| Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope));
    process.ip = module
        .module()
        .resolve_function(&Atom::known("wrapper_list"), 1)
        .unwrap();
    process.seed_activated_dispatch_module(&module);
    process.fcalls = 1;
    process.x_regs[0] = dreamvm_term::execution_word_proof()
        .atom(atoms.intern("/__dream_prebody__/missing").unwrap().index())
        .unwrap();
    let bank = process.x_regs.clone();
    let mut path = dreamvm_code_server::CodePath::new();
    // Valid empty ZIP: the missing path is owned by the real virtual root.
    let mut archive = vec![0; 22];
    archive[..4].copy_from_slice(b"PK\x05\x06");
    path.add_embedded_archive(dreamvm_code_server::EmbeddedArchive::from_zip_bytes(
        archive,
        "/__dream_prebody__",
    ));
    let path = Arc::new(RwLock::new(path));
    heap.with_term_scope(|mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
        context.term_context = Some(&terms);
        context.vm_registries = Some(&vm);
        context.code_path = Some(&path);
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
            .with_preemptible(true);
        let stopped = dispatcher
            .run_slot(false)
            .map_err(|DispatchStop| dispatcher.take_stop_error());
        assert!(matches!(stopped, Err(InterpError::Yielded { .. })));
        assert_eq!(
            dispatcher.process.fcalls, 0,
            "the sole source entry is paid"
        );
        assert_eq!(
            dispatcher.process.x_regs, bank,
            "complete original bank stays rooted"
        );
        assert!(
            dispatcher.process.gates.paid_call_source().is_none(),
            "the cohort owns its receipt"
        );
        assert_eq!(dispatcher.test_inline_stateless_bif_invocations, 0);
        let holder = dispatcher
            .process
            .gates
            .resident_stateless_bif()
            .as_ref()
            .unwrap();
        assert_eq!(holder.target, ResidentBifTarget::CompatibilityBuild);
        assert_eq!(holder.resume_ip, dispatcher.process.ip);
        assert!(
            holder
                .owner
                .same_owner(dispatcher.process.dispatch_module.as_ref().unwrap())
        );
        assert!(holder.opcode_paid);
        assert!(holder.prebody_request.is_some());
        assert!(
            holder.terminal.is_none(),
            "no process value is published before the stop"
        );
        assert!(matches!(
            holder.compatibility_build,
            Some(ResidentCompatibilityBuildAnswer::Directory { names: None, .. })
        ));
    });
}

#[test]
fn real_call_ext_promoted_build_rewrites_operands_before_replay() {
    fn publish_plan(
        heap: &mut dreamvm_gc::ProcessHeap,
        lease: &dreamvm_term::SchedulerTermLease,
        process: &mut Process,
        plan: PreparedTermBuildPlan,
        destination: usize,
    ) {
        let root_count = process.x_regs.len();
        let built = heap.with_term_scope(|mut scope| {
            let root_map = dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                root_count,
                Box::new([]),
            )
            .unwrap();
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| {
                        let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
                        for root in &mut process.x_regs {
                            roots.push(root);
                        }
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .expect("fixture input fits its initial process heap")
                .build()
                .expect("fixture input publishes into the process heap")
                .into_parts()
                .0
        });
        built.publish_into(&mut process.x_regs[destination]);
    }

    const FILLER_ARITY: usize = 2_100;
    const INPUT_LENGTH: usize = 900;

    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("list_to_tuple_selected"),
        &bifs,
    );
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name: erly_symbols::Atom::known("list_to_tuple_selected"),
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let providers = ProcessBifTable::new();
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let mut heap =
        dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 4_096).unwrap();
    let mut process = heap
        .with_term_scope(|scope| Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope));
    process.ip = module
        .module()
        .resolve_function(&erly_symbols::Atom::known("convert"), 1)
        .unwrap();
    process.seed_activated_dispatch_module(&module);
    process.fcalls = 100;
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }
    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            domain.clone(),
        )
        .expect("qualified test VM registry in the fixture identity domain"),
    );
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));

    let filler = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut values = Vec::with_capacity(FILLER_ARITY);
        for index in 0..FILLER_ARITY {
            values.push(builder.small((index % 100) as i64)?);
        }
        let tuple = builder.tuple(&values)?;
        builder.select_result(tuple)
    })
    .unwrap();
    publish_plan(&mut heap, &activation.lease, &mut process, filler, 3);
    process.x_regs[3] = process.nil_word;

    let input = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut tail = builder.nil()?;
        for value in (0..INPUT_LENGTH).rev() {
            let value = builder.small(value as i64)?;
            tail = builder.cons(value, tail)?;
        }
        builder.select_result(tail)
    })
    .unwrap();
    publish_plan(&mut heap, &activation.lease, &mut process, input, 0);
    let original_input = process.x_regs[0];

    let (request, invocation, inline_invocations, direct_completions) =
        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
                .with_preemptible(false);
            let Err(InterpError::StatelessBifSettlementReady {
                request,
                invocation,
            }) = dispatcher
                .run_slot(false)
                .map_err(|DispatchStop| dispatcher.take_stop_error())
            else {
                panic!("the real list_to_tuple CallExt retains its prepared build miss")
            };
            (
                request,
                invocation,
                dispatcher.test_inline_stateless_bif_invocations,
                dispatcher.test_inline_stateless_bif_direct_completions,
            )
        });

    let request = request.restore();
    assert_eq!(inline_invocations, 1, "the actual BIF callback ran once");
    assert_eq!(
        direct_completions, 0,
        "the rooted build promotes to its holder"
    );
    assert_eq!(process.x_regs[0], original_input);
    let before_holder_input = process
        .gates
        .resident_stateless_bif()
        .as_ref()
        .unwrap()
        .arguments[0];
    assert_eq!(before_holder_input, original_input);
    let target = process
        .prepare_resident_stateless_bif(&request)
        .expect("the exact promoted request still owns its CallExt holder");

    let (pending, retained_pins) = match invocation {
        ResidentStatelessBifInvocation::Synchronous {
            terminal: ResidentStatelessBifStagedTerminal::ReturnPreparedBuild(pending),
            retained_pins,
        } => (pending, retained_pins),
        _ => panic!("list_to_tuple retains the original prepared tail miss"),
    };
    assert!(
        retained_pins.iter().all(Option::is_none),
        "the prepared tail receipt owns every selected element pin"
    );

    let lifecycle = InterpreterExecutionRootLifecycle::Running {
        x_extent: process.x_regs.len(),
        y_extent: process.y_stack.len(),
    };
    let counts = process.execution_root_counts(lifecycle, false);
    assert_eq!(
        counts.get(InterpreterExecutionRootRole::ResidentStatelessBif),
        2,
        "the complete interpreter inventory includes the holder argument and result"
    );
    let root_count = counts.counts.iter().sum();
    // This isolated interpreter process has no scheduler-owned message
    // roots. The owner replacement below uses the complete interpreter
    // visitor, including the published BIF holder. It proves root movement
    // before terminal installation, without claiming a GC collection.
    let built = heap.with_term_scope(|mut scope| {
        let prepared = scope
            .prepare_term_tail_build_with_inventory(&activation.lease, pending, |admission| {
                let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
                process.visit_execution_roots_mut(
                    lifecycle,
                    |_, root| {
                        admission
                            .admit(*root)
                            .expect("each interpreter root belongs to this owner");
                        roots.push(root);
                    },
                    |_, _, _, _, _| {},
                    |_, _, _, _| {},
                    |_, _, _, _| {},
                    |_, _, _, _, _| {},
                    |_, _, _, _, _, _| {},
                );
                Ok::<_, core::convert::Infallible>(roots)
            })
            .unwrap_or_else(|_| {
                panic!("the original pending recipe rebinds to the complete root prefix")
            });
        prepared
            .build()
            .expect("owner replacement rewrites roots before publishing the tuple")
            .into_parts()
            .0
    });
    let moved_holder_input = process
        .gates
        .resident_stateless_bif()
        .as_ref()
        .unwrap()
        .arguments[0];
    assert_ne!(process.x_regs[0], original_input, "the source list moved");
    assert_ne!(
        moved_holder_input, before_holder_input,
        "the holder operand moved"
    );
    assert_eq!(process.x_regs[0], moved_holder_input);

    let (final_word, replay_invocations, final_fcalls) = heap.with_term_scope(|mut scope| {
        process
            .finish_resident_stateless_bif_return_build(target, built)
            .expect("the collected result installs into the original holder");
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
        context.term_context = Some(&terms);
        context.vm_registries = Some(&vm);
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
            .with_preemptible(false);
        let result = dispatcher
            .run_slot(false)
            .expect("canonical CallExt replay consumes the already-produced terminal");
        (
            result,
            dispatcher.test_inline_stateless_bif_invocations,
            dispatcher.process.fcalls,
        )
    });
    assert_eq!(
        replay_invocations, 0,
        "same-IP settlement does not replay the BIF body"
    );
    // OTP charges a direct call of an ordinary light BIF once, at the call
    // instruction: `list_to_tuple/1` costs one reduction more than the loop
    // around it (measured on the pinned OTP with `process_info(reductions)`
    // over 400k calls). The authored `CallExt` owns that entry, and the BIF's
    // declared cost excludes it (`BifTable::external_call_body_cost`), so the
    // list_to_tuple body adds nothing and the settled call debits `CallExt`
    // and `Return` only. The assertion read 3 while the entry baseline was
    // charged twice.
    assert_eq!(
        100 - final_fcalls,
        2,
        "CallExt and Return debit once; the BIF entry is the CallExt's"
    );
    let (outer_arity, tuple_arity, first, last) = heap.with_term_scope(|mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let mut observed = None;
        terms
            .with_term_ref(final_word, &mut |outer| {
                let outer_arity = outer.tuple_arity().unwrap().expect("outer result tuple");
                let tuple_arity = outer
                    .with_tuple_element(1, |tuple| {
                        tuple.tuple_arity().unwrap().expect("list tuple")
                    })
                    .unwrap()
                    .expect("result tuple exists");
                let first = outer
                    .with_tuple_element(1, |tuple| {
                        tuple
                            .with_tuple_element(0, |value| {
                                value.as_small().expect("first tuple element is small")
                            })
                            .unwrap()
                            .expect("first tuple element exists")
                    })
                    .unwrap()
                    .expect("result tuple exists");
                let last = outer
                    .with_tuple_element(1, |tuple| {
                        tuple
                            .with_tuple_element(INPUT_LENGTH - 1, |value| {
                                value.as_small().expect("last tuple element is small")
                            })
                            .unwrap()
                            .expect("last tuple element exists")
                    })
                    .unwrap()
                    .expect("result tuple exists");
                observed = Some((outer_arity, tuple_arity, first, last));
            })
            .unwrap();
        observed.unwrap()
    });
    assert_eq!(outer_arity, 2);
    assert_eq!(tuple_arity, INPUT_LENGTH);
    assert_eq!(first, 0);
    assert_eq!(last, (INPUT_LENGTH - 1) as i64);
}

#[test]
fn real_bitwise_and_arithmetic_context_invocations_preserve_original_outcomes() {
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let providers = ProcessBifTable::new();
    for (left, right, immediate) in [
        (7, 5, true),
        (
            dreamvm_term::fixnum::FIXNUM_MAX,
            dreamvm_term::fixnum::FIXNUM_MAX,
            false,
        ),
    ] {
        let portable = lower_test_module(
            dreamvm_test_fixtures::fixture_bytes(if immediate {
                "jit_slot_callee"
            } else {
                "arith"
            }),
            &bifs,
        );
        let name = portable.module_name().clone();
        let module = activation.publish(
            Arc::new(portable),
            dreamvm_loader::LoadedModuleInfo {
                name,
                md5: [0; 16],
                on_load: None,
            },
            None,
        );
        let pid = domain.mint_pid(if immediate { 1 } else { 2 }, 0).unwrap();
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 128).unwrap();
        let mut process = heap.with_term_scope(|scope| Process::new_in_term_scope(pid, scope));
        process.ip = module
            .module()
            .resolve_function(
                &erly_symbols::Atom::known(if immediate { "mix" } else { "add" }),
                2,
            )
            .unwrap();
        process.seed_activated_dispatch_module(&module);
        heap.with_term_scope(|scope| {
            process.x_regs[0] = scope.small(left).unwrap();
            process.x_regs[1] = scope.small(right).unwrap();
        });
        let mut request = heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut ctx = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            ctx.term_context = Some(&terms);
            let mut workspace = PreparedLexicalSemanticWorkspace::new();
            workspace
                .begin_instruction_barrier(0, PreparedLexicalSemanticPurpose::ExactEquality)
                .unwrap();
            let mut read_used = false;
            let mut zero_charge = 0;
            ctx.with_lexical_semantics(&mut workspace, &mut read_used, &mut zero_charge, |ctx| {
                let mut dispatcher =
                    Dispatcher::new(&mut process, module.as_ref(), &bifs, Some(ctx));
                let image = dispatcher.cur_module.owner().dispatch_borrow();
                let mut ip = dispatcher.process.ip;
                let mut fcalls = dispatcher.process.fcalls;
                loop {
                    match dispatcher.dispatch_instr(
                        &image.instructions[ip],
                        &image,
                        fcalls,
                        &mut ip,
                        &mut fcalls,
                    ) {
                        Ok(DispatchStep::Continue) => {}
                        Err(InterpError::StatelessBifDispatchRequested { request }) => {
                            break request;
                        }
                        Err(error) => {
                            panic!("unexpected original arithmetic dispatch: {error:?}")
                        }
                        Ok(_) => {
                            panic!("arithmetic must request its original BIF before return")
                        }
                    }
                }
            })
        });
        heap.with_term_scope(|mut scope| {
            let context = dreamvm_process::ProcessTermContext::new(&mut scope);
            let (target, invocation, _prepared_fixed_atom) = process
                .invoke_resident_stateless_bif_in_context(&mut request, &context, &bifs, &atoms)
                .unwrap()
                .unwrap();
            if immediate {
                let ResidentStatelessBifInvocation::Synchronous {
                    terminal: ResidentStatelessBifStagedTerminal::ReturnSmall(value),
                    retained_pins,
                } = invocation
                else {
                    panic!("original band returns an immediate");
                };
                assert_eq!(value, 7);
                assert!(retained_pins.is_empty());
                let word = context.small_word(value).unwrap();
                process
                    .finish_resident_stateless_bif_return_immediate(target, word)
                    .unwrap();
                assert!(process.prepare_resident_stateless_bif(&request).is_err());
            } else {
                process
                    .publish_resident_stateless_bif_inline_admission(&mut request)
                    .unwrap();
                let completion = InterpError::StatelessBifSettlementReady {
                    request: PublishedStatelessBifRequest::retain(request),
                    invocation,
                };
                let InterpError::StatelessBifSettlementReady {
                    request,
                    invocation,
                } = completion
                else {
                    unreachable!();
                };
                let request = request.restore();
                assert!(process.prepare_resident_stateless_bif(&request).is_ok());
                assert!(matches!(
                    invocation,
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnBuild { .. },
                        ..
                    }
                ));
                assert!(
                    process
                        .gates
                        .resident_stateless_bif()
                        .as_ref()
                        .unwrap()
                        .terminal
                        .is_none()
                );
            }
        });
        if immediate {
            // The real multi-BIF body settles its immediate and fitting
            // build terminals under the same dispatcher owner.
            let mut replay = heap.with_term_scope(|scope| {
                Process::new_in_term_scope(domain.mint_pid(3, 0).unwrap(), scope)
            });
            replay.ip = module
                .module()
                .resolve_function(&erly_symbols::Atom::known("mix"), 2)
                .unwrap();
            replay.seed_activated_dispatch_module(&module);
            heap.with_term_scope(|mut scope| {
                replay.x_regs[0] = scope.small(left).unwrap();
                replay.x_regs[1] = scope.small(right).unwrap();
                let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
                let bif_services = crate::resident::lexical::TestBifServices::new();
                let mut ctx =
                    ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
                ctx.term_context = Some(&terms);
                let result = run(&mut replay, &module, &bifs, Some(&mut ctx));
                let word = result.expect("original arithmetic build fits inline");
                assert_eq!(terms.small_word(9).unwrap(), word);
            });
        }
    }
}

#[test]
fn canonical_trim_rebases_survivors_and_retires_discarded_root_slots() {
    let proof = dreamvm_term::execution_word_proof();
    let retained = [proof.small(31).unwrap(), proof.small(32).unwrap()];
    let dead = [proof.small(41).unwrap(), proof.small(42).unwrap()];
    let mut process = make_process();
    process.y_stack = vec![retained[1], retained[0], dead[1], dead[0]];
    process.y_top = 4;
    process.stack_words = 4;
    let bifs = BifTable::new();
    let module = minimal_module(vec![
        Instruction::Trim {
            words: 2,
            remaining: 2,
        },
        Instruction::Return,
    ]);
    test_dispatcher(&mut process, &module, &bifs, None)
        .op_trim(&2, module.module())
        .unwrap();
    assert_eq!(process.ip, 1);
    assert_eq!(process.y_top, 2);
    assert_eq!(process.stack_words, 2);
    assert_eq!(&process.y_stack[..2], &[retained[1], retained[0]]);
    assert_eq!(&process.y_stack[2..], &[proof.nil(), proof.nil()]);
    let mut roots = Vec::new();
    process.visit_execution_roots_mut(
        InterpreterExecutionRootLifecycle::Running {
            x_extent: 0,
            y_extent: process.y_top,
        },
        |_, root| roots.push(*root),
        |_, _, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _| {},
        |_, _, _, _, _| {},
        |_, _, _, _, _, _| {},
    );
    for word in retained {
        assert_eq!(roots.iter().filter(|root| **root == word).count(), 1);
    }
    for word in dead {
        assert!(!roots.contains(&word));
    }
}

#[test]
fn record_gc_live_clamps_above_x_reg_count() {
    let mut process = make_process();
    // A bogus live value well above 1024 must clamp; the GC must never
    // try to read past the end of `x_regs`.
    process.record_gc_live(99_999);
    let hint = process.take_gc_live_hint().expect("hint must be set");
    assert_eq!(hint as usize, X_REG_COUNT);
}

#[test]
fn take_gc_live_hint_consumes_once() {
    let mut process = make_process();
    process.record_gc_live(5);
    assert_eq!(process.take_gc_live_hint(), Some(5));
    // Second take must return None: the scheduler-side narrow consumes
    // the value, so a slot that runs no live-bearing op falls back to
    // the conservative full-register scan.
    assert_eq!(process.take_gc_live_hint(), None);
}

#[test]
fn allocate_records_live_hint() {
    let bif_table = BifTable::new();

    let module = minimal_module(vec![
        Instruction::Allocate {
            stack_need: 1,
            live: 7,
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ]);
    let mut process = make_process();
    process.ip = 0;
    let _ = run(&mut process, &module, &bif_table, None).unwrap();
    assert_eq!(
        process.take_gc_live_hint(),
        Some(7),
        "allocate must record its `live` operand"
    );
}

#[test]
fn allocate_heap_shortfall_yields_before_opening_frame_and_retries_once() {
    let bif_table = BifTable::new();
    let module = minimal_module(vec![
        Instruction::AllocateHeap {
            stack_need: 1,
            heap_need: 4,
            live: 2,
        },
        Instruction::Return,
    ]);
    let mut process = make_process();

    dreamvm_gc::arm_alloc_pressure_cap(5, 0);
    let first = test_dispatcher(&mut process, &module, &bif_table, None).run();
    let requested =
        dreamvm_gc::take_young_capacity_request().map(|request| request.reserved_words());
    dreamvm_gc::clear_alloc_pressure_cap();

    assert!(matches!(
        first,
        Err(InterpError::InstructionService { resume_ip: 0 })
    ));
    // 1 Y + CP + 4 heap + the pinned reference's four guard words.
    assert_eq!(requested, Some(10));
    assert_eq!(process.ip, 0, "the reservation instruction must retry");
    assert_eq!(process.y_top, 0, "the Y frame must remain closed");
    assert_eq!(
        process.take_gc_live_hint(),
        Some(2),
        "the scheduler still needs the instruction's narrow root extent"
    );

    // Model the scheduler's post-collection cap: the retried reservation
    // now fits, so the instruction opens exactly one frame and completes.
    dreamvm_gc::arm_alloc_pressure_cap(10, 0);
    let second = test_dispatcher(&mut process, &module, &bif_table, None).run();
    dreamvm_gc::clear_alloc_pressure_cap();

    assert!(second.is_ok());
    assert_eq!(process.y_top, 1, "the retried instruction opens one frame");
}

#[test]
fn test_heap_records_live_hint() {
    let bif_table = BifTable::new();

    let module = minimal_module(vec![
        Instruction::TestHeap {
            heap_need: 4,
            live: 2,
        },
        Instruction::Return,
    ]);
    let mut process = make_process();
    process.ip = 0;
    let _ = run(&mut process, &module, &bif_table, None).unwrap();
    assert_eq!(
        process.take_gc_live_hint(),
        Some(2),
        "test_heap must record its `live` operand"
    );
}

// -----------------------------------------------------------------------
// resume_live_x_extent: the precise exact-rootset bound from the resume op
//
// This helper records the OTP `p->arity` operand model for each op shape.
// The production slot-boundary collector does not narrow roots to this
// hint: suspension can retain live X registers outside the next op's
// apparent bound, so it traces the full allocated register bank.
// -----------------------------------------------------------------------

#[test]
fn resume_live_x_extent_call_is_arity() {
    // At a `call`, the live X set is exactly the args X[0..arity) -- OTP's
    // `p->arity`. Anything the caller needs across the call is in a Y-slot.
    assert_eq!(
        resume_live_x_extent(&Instruction::Call {
            arity: 2,
            label: Label::NO_FAIL,
        }),
        Some(2)
    );
    assert_eq!(
        resume_live_x_extent(&Instruction::CallOnly {
            arity: 3,
            label: Label::NO_FAIL,
        }),
        Some(3)
    );
}

#[test]
fn resume_live_x_extent_call_fun_includes_the_fun_register() {
    // call_fun carries the fun term in X[arity], so the live bound is
    // arity+1 -- dropping X[arity] would reclaim the fun under the trace.
    assert_eq!(
        resume_live_x_extent(&Instruction::CallFun { arity: 2 }),
        Some(3)
    );
}

#[test]
fn resume_live_x_extent_call_fun2_covers_args_and_fun_reg() {
    // The args are X[0..arity); the fun register is named explicitly and can
    // sit above arity, so the bound must cover whichever is higher.
    assert_eq!(
        resume_live_x_extent(&Instruction::CallFun2 {
            arity: 1,
            fun_reg: Register::X(4),
        }),
        Some(5)
    );
    // A fun register below arity does not shrink the args bound (X[0..3)).
    assert_eq!(
        resume_live_x_extent(&Instruction::CallFun2 {
            arity: 3,
            fun_reg: Register::X(0),
        }),
        Some(3)
    );
}

#[test]
fn resume_live_x_extent_apply_includes_module_and_function() {
    // apply: args X[0..arity), M in X[arity], F in X[arity+1] -> arity+2.
    assert_eq!(
        resume_live_x_extent(&Instruction::Apply { arity: 2 }),
        Some(4)
    );
    assert_eq!(
        resume_live_x_extent(&Instruction::ApplyLast {
            arity: 1,
            dealloc: 2,
        }),
        Some(3)
    );
}

#[test]
fn resume_live_x_extent_unknown_op_is_none() {
    // An op with no compiler-guaranteed live bound falls back to the
    // conservative full-register scan (None). `Return` is the canonical
    // case: its live X set (X[0]) is implicit, not operand-carried.
    assert_eq!(resume_live_x_extent(&Instruction::Return), None);
    assert_eq!(
        resume_live_x_extent(&Instruction::Deallocate { n: 1 }),
        None
    );
}

#[test]
fn resume_live_x_extent_clamps_to_register_file() {
    // A bound that exceeds the register file clamps so the GC never reads
    // past the end of x_regs (mirrors `record_gc_live`).
    assert_eq!(
        resume_live_x_extent(&Instruction::Apply { arity: 2000 }),
        Some(X_REG_COUNT)
    );
}

// -----------------------------------------------------------------------
// code:is_loaded/1 -- preloaded ERTS modules (item 2)
//
// OTP contract (`code_server.erl:75-80`):
//   `code:is_loaded(erlang)` => `{file, preloaded}`
//   `code:is_loaded(init)`   => `{file, preloaded}`
//
// DREAM gap before fix: the 22 ERTS preloaded modules (`erlang`, `init`,
// `prim_file`, `prim_inet`, etc.) are intercepted natively without being
// registered in the code-server, so `code:is_loaded(erlang)` returned
// `false`. After fix: `CodeServer::register_preloaded` marks them; the
// `is_loaded` dispatch returns `{file, preloaded}`.
//
// OTP reference (verified against OTP 29.0.5):
//   `code:is_loaded(erlang)` => `{file, preloaded}`
//   `code:all_loaded/0` includes `{erlang, preloaded}`.
// -----------------------------------------------------------------------

// code:is_loaded on a register_preloaded module returns {file, preloaded}.

// A malformed argument to the guarded `code:*` intercepts raises
// `function_clause`, not `badarg`.
//
// OTP's `code.erl` head-guards every module-taking function on
// `is_atom(Mod)` (`load_file/1`, `ensure_loaded/1`, `delete/1`,
// `is_loaded/1`, `which/1`), so a non-atom argument matches no clause and
// raises `function_clause`. `ensure_modules_loaded/1` head-guards
// `is_list(Modules)` and `prepare_ensure/2` requires atom elements; the
// filename/dir functions guard `is_list` (`where_is_file/1`) or
// `is_list ; is_atom` (`load_abs/1`, `del_path/1`); and `module_status/1`
// reaches `function_clause` via its unguarded scalar clause delegating to
// `is_loaded/1`. All of these raise `function_clause` on a malformed
// argument. Differential-verified on OTP 29.0.5:
//   code:which(123)                  => function_clause
//   code:ensure_loaded(123)          => function_clause
//   code:ensure_modules_loaded(123)  => function_clause
//   code:ensure_modules_loaded([123])=> function_clause
// DREAM's intercepts previously returned `badarg` for these, a BEAM-compat
// divergence on the error CLASS (a `catch error:function_clause` consumer
// would miss it).

// code:all_loaded/0 includes register_preloaded modules as {M, preloaded}.
//
// OTP: `code:all_loaded/0` includes `{erlang, preloaded}` in its result.
// DREAM gap: only modules with a `curr` code-server entry appeared; ERTS
// preloaded modules (no `.beam` loaded) were omitted.

// code:module_status/1 accepts a LIST of modules as well as a single atom.
//
// OTP 29.0.5 `lib/kernel/src/code.erl`:
//   module_status(Modules) when is_list(Modules) ->
//       PathFiles = path_files(),
//       [{M, module_status(M, PathFiles)} || M <- Modules];
//   module_status(Module) -> module_status(Module, code:get_path()).
// The list form preserves order + duplicates, returns `[]` for the empty
// list, raises `function_clause` on a non-atom element (via `is_loaded/1`'s
// `is_atom` guard), and raises `{bad_generator, Tail}` on an improper tail.
// The scalar form (regression-guarded here) is unchanged.

// -----------------------------------------------------------------------
// code:is_sticky/1 -- OTP lib-dir startup stickiness (item 1)
//
// OTP contract: all modules in OTP lib dirs (kernel, stdlib, erts, ...)
// are flagged sticky at startup. After a module from a sticky dir is
// loaded, `code:is_sticky(M)` => true.
//
// DREAM gap before fix: `configure_code_path` added OTP lib ebins to the
// code path but never called `stick_dir` on them. So even after `lists`
// is auto-loaded, `code:is_sticky(lists)` returned `false`.
//
// This unit test validates the ERTS preloaded path: registering `erlang`
// must make `is_sticky(erlang)` true without a separate stick operation.
// -----------------------------------------------------------------------

// This exercises both halves of the startup registration: preloaded_set
// counts as loaded and register_preloaded installs the sticky flag.

#[cfg(target_pointer_width = "64")]
#[test]
#[allow(
    clippy::result_large_err,
    reason = "exercise the original move-only point failure without replacing its custody"
)]
fn populated_map_point_preserves_custody_and_rewrites_its_pending_roots() {
    use crate::resident_owner_transfer::Custody;
    use core::convert::Infallible;

    fn allocation(point: &mut dreamvm_gc::PreparedProcessRegionMapUpdatePoint) -> usize {
        let mut address = None;
        point.visit_roots_mut(|root| {
            address.get_or_insert(root as *mut ProcessWord as usize);
        });
        address.expect("the actual point owns its complete local root cohort")
    }

    let atoms = Arc::new(make_atom_table());
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("map_ops_test"), &bifs);
    let name = portable.module_name().clone();
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let lease = &activation.lease;
    let pid = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .mint_pid(1, 0)
        .unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(lease, 0).unwrap();
    let mut process = heap.with_term_scope(|scope| Process::new_in_term_scope(pid, scope));
    process.seed_activated_dispatch_module(&module);
    process.fcalls = 10000;

    // A real unreachable descriptor precedes the map, so full collection
    // must rewrite the map's cold coordinate rather than merely its base.
    let dead = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.float(0.5)?;
        builder.select_result(value)
    })
    .unwrap();
    let map = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(1)?;
        let pairs: Vec<_> = (0..32)
            .map(|index| {
                (
                    erly_symbols::Atom::from_utf8(format!("point_key_{index:02}").as_bytes())
                        .unwrap(),
                    value,
                )
            })
            .collect();
        let map = builder.ordered_atom_map(&pairs)?;
        builder.select_result(map)
    })
    .unwrap();
    for (ordinal, plan) in [dead, map].into_iter().enumerate() {
        heap.with_term_scope(|mut scope| {
            let built = scope
                .prepare_term_build(
                    lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        ordinal,
                        Box::new([]),
                    )
                    .unwrap(),
                    |atom: erly_symbols::Atom| {
                        Ok::<_, Infallible>(atoms.intern(atom.as_str()).unwrap())
                    },
                    |admission| {
                        let mut roots = dreamvm_gc::Rootset::with_capacity(ordinal);
                        if ordinal == 1 {
                            admission.admit(process.x_regs[3]).unwrap();
                            roots.push(&mut process.x_regs[3]);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap_or_else(|_| panic!("original map input builds"))
                .build()
                .unwrap()
                .into_parts()
                .0;
            built.publish_into(&mut process.x_regs[if ordinal == 0 { 3 } else { 0 }]);
        });
    }
    heap.with_term_scope(|scope| {
        process.x_regs[3] = scope.nil();
        process.x_regs[1] = scope
            .atom(&atoms.intern("zz_new_point_key").unwrap())
            .unwrap();
        process.x_regs[2] = scope.small(2).unwrap();
    });
    let start = module
        .module()
        .resolve_function(&erly_symbols::Atom::known("assoc_key"), 3)
        .unwrap();
    process.ip = start
        + module.module().instructions[start..]
            .iter()
            .position(|instruction| matches!(instruction, Instruction::PutMapAssoc { .. }))
            .unwrap();
    let request = {
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, None);
        let mut ip = dispatcher.process.ip;
        let mut fcalls = dispatcher.process.fcalls;
        let image = dispatcher.cur_module.owner().dispatch_borrow();
        match dispatcher.dispatch_instr(
            &image.instructions[ip],
            &image,
            fcalls,
            &mut ip,
            &mut fcalls,
        ) {
            Err(InterpError::MapUpdateSettlementRequested { request }) => request,
            _ => panic!("the committed fixture admits its original associative opcode"),
        }
    };
    let mut ready = None;
    for _ in 0..2048 {
        let action = heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            process
                .start_or_resume_map_update_settlement(&request, &terms, lease)
                .unwrap()
        });
        match action {
            MapUpdateSettlementAction::Service {
                allocation_retry: false,
            } => {}
            MapUpdateSettlementAction::NeedResidentSemanticRoot { mut admission } => {
                heap.with_term_scope(|scope| {
                    process
                        .with_resident_map_update_semantic_root_slots(
                            &request,
                            &mut admission,
                            |generation, source_role, need, source, target| {
                                scope.fulfill_nonmoving_map_update_resident_semantic_root(
                                    lease,
                                    source,
                                    generation,
                                    source_role,
                                    need,
                                    target,
                                )
                            },
                        )
                        .unwrap()
                        .unwrap();
                });
                process
                    .finish_map_update_semantic_root_admission(admission)
                    .unwrap();
            }
            action @ MapUpdateSettlementAction::NeedPointInstall { .. } => {
                ready = Some(action);
                break;
            }
            _ => panic!("the actual atom-key point has no literal or exceptional escape"),
        }
    }
    let MapUpdateSettlementAction::NeedPointInstall {
        selection,
        current_map_role,
        key_role,
        value_role,
        hash,
        route,
        promotion,
    } = ready.expect("original bounded semantic slices reach a point")
    else {
        unreachable!()
    };
    assert!(matches!(
        route,
        PreparedMapUpdatePointRoute::FlatPromote { pair_count: 32, .. }
    ));
    let pending = heap.with_term_scope(|mut scope| {
        let attempt = process
            .with_map_update_point_install_slots(
                &request,
                selection,
                current_map_role,
                key_role,
                value_role,
                hash,
                route,
                |current, key, value| {
                    scope.try_install_nonmoving_map_update_point(
                        lease,
                        request.update_generation(),
                        current,
                        key,
                        value,
                        hash,
                        route,
                        promotion,
                    )
                },
            )
            .unwrap()
            .unwrap_or_else(|_| panic!("the original point prepares"));
        match attempt {
            dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(pending) => pending,
            _ => panic!("the actual promotion exceeds the original cold slots"),
        }
    });
    let holder = process.resident_map_update.as_deref_mut().unwrap();
    holder.pending_point = Some(pending);
    holder.prepared_action = Some(Ok(MapUpdateSettlementProgress::Action(
        MapUpdateSettlementAction::NeedPointInstall {
            selection,
            current_map_role,
            key_role,
            value_role,
            hash,
            route,
            promotion: None,
        },
    )));
    let original_allocation = allocation(holder.pending_point.as_mut().unwrap());
    let before = (process.ip, process.fcalls);
    let holder = process.resident_map_update.take().unwrap();
    process.resident_map_update = Some(heap.with_term_scope(|mut scope| {
        let (forward, inverse) = holder.prepare(&mut scope, lease).unwrap();
        let flight = holder.withdraw(forward);
        ResidentMapUpdateOwner::validate_restore(&flight, &mut scope, lease).unwrap();
        ResidentMapUpdateOwner::restore(flight, inverse)
    }));
    assert_eq!(
        allocation(
            process
                .resident_map_update
                .as_deref_mut()
                .unwrap()
                .pending_point
                .as_mut()
                .unwrap()
        ),
        original_allocation
    );
    let original_map = process.x_regs[0];
    let lifecycle = InterpreterExecutionRootLifecycle::Running {
        x_extent: 3,
        y_extent: 0,
    };
    let counts = process.execution_root_counts(lifecycle, false);
    let root_count: usize = counts.counts.iter().sum();
    heap.collect_with_region_root_inventory(lease, dreamvm_term::RegionSetCollectionKind::Full,
        |admission| {
            let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
            let map_start = core::cell::Cell::new(None);
            let mut next = 0;
            let mut post = None;
            process.visit_execution_roots_mut(lifecycle, |role, root| {
                admission.admit(*root).unwrap();
                if role == InterpreterExecutionRootRole::ResidentMapUpdate && map_start.get().is_none() {
                    map_start.set(Some(next));
                }
                roots.push(root);
                next += 1;
            }, |generation, roots_len, semantic_len, pending_len, workspace| {
                assert_eq!(pending_len, 3);
                post = Some(dreamvm_gc::ProcessRegionPostCollection::map_update_with_pending_point_roots(
                    generation, map_start.get().unwrap(), counts.get(InterpreterExecutionRootRole::ResidentMapUpdate),
                    roots_len, semantic_len, pending_len, workspace,
                ));
            }, |_, _, _, _| {}, |_, _, _, _| {}, |_, _, _, _, _| {}, |_, _, _, _, _, _| {});
            assert_eq!(next, root_count);
            Ok::<_, Infallible>((roots, post.unwrap()))
        }).unwrap_or_else(|_| panic!("the actual complete inventory collects"));
    assert_ne!(
        process.x_regs[0], original_map,
        "collection removes the unreachable leading descriptor"
    );
    let point = process
        .resident_map_update
        .as_deref_mut()
        .unwrap()
        .pending_point
        .as_mut()
        .unwrap();
    assert_eq!(allocation(point), original_allocation);
    let mut point_map = None;
    point.visit_roots_mut(|root| {
        point_map.get_or_insert(*root);
    });
    assert_eq!(point_map, Some(process.x_regs[0]));
    assert_eq!((process.ip, process.fcalls), before);
    assert!(matches!(
        process.take_prepared_map_update_action(&request).unwrap(),
        Some(Ok(MapUpdateSettlementProgress::Action(
            MapUpdateSettlementAction::NeedPointInstall { .. }
        )))
    ));
    let mut point = process
        .take_prepared_map_update_point(&request)
        .unwrap()
        .unwrap();
    heap.with_term_scope(|scope| assert!(!point.matches_publication(&scope, lease)));
    let promotion = point
        .take_flat_promotion()
        .expect("the stale receipt retains its original promotion");
    process
        .restore_map_update_flat_promotion(&request, selection, promotion)
        .unwrap();
    let holder = process.resident_map_update.as_deref().unwrap();
    assert_eq!(holder.flat_promotion_hashes.len(), 32);
    assert_eq!(holder.flat_promotion_order.len(), 33);
    assert!(
        matches!(holder.stage, ResidentMapUpdateStage::PointReady { selection: actual, route: actual_route } if actual == selection && actual_route == route)
    );
    assert_eq!((process.ip, process.fcalls), before);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn real_stateless_yielding_whole_owner_transfer_preserves_seed_and_source_rollback() {
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }

    // Comparisons now complete synchronously. Use the real append provider
    // to exercise transfer of an original continuation seed instead.
    fn resume_original_seed(
        process: &mut Process,
        module: &Arc<ActivatedExecutionModule>,
        bifs: &BifTable,
    ) {
        let mut dispatcher = test_dispatcher(process, module, bifs, None);
        let mut ip = dispatcher.process.ip;
        let mut fcalls = dispatcher.process.fcalls;
        let image = dispatcher.cur_module.owner().dispatch_borrow();
        assert!(matches!(
            dispatcher.dispatch_instr(
                &image.instructions[ip],
                &image,
                fcalls,
                &mut ip,
                &mut fcalls,
            ),
            Err(InterpError::ResidentYieldingBifReady)
        ));
        assert!(dispatcher.process.has_resident_yielding_bif());
        assert!(dispatcher.process.gates.resident_stateless_bif().is_none());
    }
    for target_accepts in [false, true] {
        let atoms = Arc::new(make_atom_table());
        let bifs = Arc::new(BifTable::new());
        let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
        let domain = activation
            .server
            .lock()
            .unwrap()
            .vm_identity_domain()
            .clone();
        let vm = Arc::new(
            dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
                Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
                Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
                domain.clone(),
            )
            .expect("the real append call's VM registry"),
        );
        let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
        dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));
        let portable = lower_test_module(
            dreamvm_test_fixtures::fixture_bytes("call_ext_append_probe"),
            &bifs,
        );
        let name = portable.module_name().clone();
        let module = activation.publish(
            Arc::new(portable),
            dreamvm_loader::LoadedModuleInfo {
                name,
                md5: [0; 16],
                on_load: None,
            },
            None,
        );
        let source_lease = &activation.lease;
        let target_lease = activation._term_owner.acquire_scheduler_lease().unwrap();
        let pid = domain.mint_pid(1, 0).unwrap();
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(source_lease, 1024).unwrap();
        let mut process = heap.with_term_scope(|scope| Process::new_in_term_scope(pid, scope));
        process.ip = module
            .module()
            .resolve_function(&erly_symbols::Atom::known("append"), 2)
            .unwrap();
        process.seed_activated_dispatch_module(&module);
        for argument in 0..2 {
            heap.with_term_scope(|mut scope| {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.small(1)?;
                    let mut list = builder.nil()?;
                    for _ in 0..if argument == 0 { 8193 } else { 1 } {
                        list = builder.cons(value, list)?;
                    }
                    builder.select_result(list)
                })
                .unwrap();
                let prepared = scope
                    .prepare_term_build(
                        source_lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        |_| {
                            let mut roots = dreamvm_gc::Rootset::with_capacity(argument);
                            for root in &mut process.x_regs[..argument] {
                                roots.push(root);
                            }
                            Ok::<_, core::convert::Infallible>(roots)
                        },
                    )
                    .unwrap_or_else(|_| panic!("canonical append argument builds"));
                prepared
                    .build()
                    .unwrap()
                    .into_parts()
                    .0
                    .publish_into(&mut process.x_regs[argument]);
            });
        }
        // Retire an original plain cohort against its exact code lender.
        // Keep its empty allocation custody apart while the real yielding
        // call is admitted, so this law exercises both original fields.
        let vacant_request = match process.reserve_resident_stateless_bif(
            ResidentBifTarget::Stateless(bifs.lookup("erlang", "length", 1).unwrap()),
            ResidentStatelessBifSite::Bif,
            Register::X(0),
            Label::NO_FAIL,
            false,
            process.dispatch_module.as_ref().unwrap().dispatch_borrow(),
            vec![process.x_regs[0]],
            Vec::new(),
            Vec::new(),
            None,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => request,
            _ => panic!("original plain cohort admits its retirement storage"),
        };
        process
            .prepare_resident_stateless_bif(&vacant_request)
            .unwrap();
        drop(vacant_request);
        let vacant = process
            .gates
            .resident_stateless_bif_mut()
            .take()
            .unwrap()
            .try_retire_nonfinal(process.dispatch_module.as_ref().unwrap())
            .unwrap_or_else(|_| panic!("exact lender retires the plain cohort"));
        let vacant_identity = vacant.allocation_identity();
        let vacant_capacities = vacant.capacities();
        let mut request = {
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, None);
            let mut ip = dispatcher.process.ip;
            let mut fcalls = 1;
            let mut request = None;
            for _ in 0..16 {
                let image = dispatcher.cur_module.owner().dispatch_borrow();
                match dispatcher.dispatch_instr(
                    &image.instructions[ip],
                    &image,
                    fcalls,
                    &mut ip,
                    &mut fcalls,
                ) {
                    Ok(DispatchStep::Continue) => {}
                    Err(InterpError::StatelessBifDispatchRequested { request: admitted }) => {
                        request = Some(admitted);
                        break;
                    }
                    Err(error) => {
                        panic!("unexpected real append stop: {error:?}")
                    }
                    Ok(_) => {
                        panic!("real append must admit its stateless call before returning")
                    }
                }
            }
            dispatcher.process.ip = ip;
            dispatcher.process.fcalls = fcalls;
            dispatcher.save_dispatch_module();
            request.expect("real append admits its original stateless call")
        };
        // CallExt first lends its unpublished cohort to the inline consumer.
        // Follow the dispatcher fallback's original publication boundary.
        process
            .publish_resident_stateless_bif_inline_admission(&mut request)
            .unwrap();
        let target = process.prepare_resident_stateless_bif(&request).unwrap();
        let invocation = heap.with_term_scope(|mut scope| {
            process
                .invoke_resident_stateless_bif(target, &mut scope, &bifs, None)
                .unwrap()
        });
        let ResidentStatelessBifInvocation::Yielding(start) = invocation else {
            panic!("real append selects its yielding seed");
        };
        process
            .finish_resident_stateless_bif_yielding(target, start)
            .unwrap();
        process.stateless_vacant = Some(vacant);
        let identity = process
            .gates
            .resident_stateless_bif()
            .as_ref()
            .unwrap()
            .generation;
        assert!(matches!(
            process
                .gates
                .resident_stateless_bif()
                .as_ref()
                .unwrap()
                .terminal,
            Some(ResidentStatelessBifTerminal::Yielding(_))
        ));
        let original_ip = process.ip;
        let original_fcalls = process.fcalls;
        let original_roots = process
            .gates
            .resident_stateless_bif()
            .as_ref()
            .unwrap()
            .arguments
            .clone();
        let original_next = process.next_resident_stateless_bif_generation;
        let original_x_storage = process.x_regs.as_ptr() as usize;
        let lifecycle = InterpreterExecutionRootLifecycle::Running {
            x_extent: 2,
            y_extent: 0,
        };
        let original_counts = process.execution_root_counts(lifecycle, false);
        let preparation = heap.with_term_scope(|mut scope| {
            process
                .prepare_owner_transfer_storage(&mut scope, source_lease)
                .unwrap()
        });
        let heap_transfer = heap
            .prepare_owner_transfer(source_lease, |admission| {
                let mut rejection = None;
                process.visit_execution_roots_mut(
                    lifecycle,
                    |_, word| {
                        if rejection.is_none() {
                            rejection = admission.admit(*word).err();
                        }
                    },
                    |_, _, _, _, _| {},
                    |_, _, _, _| {},
                    |_, _, _, _| {},
                    |_, _, _, _, _| {},
                    |_, _, _, _, _, _| {},
                );
                rejection.map_or(Ok(()), Err)
            })
            .unwrap_or_else(|_| panic!("complete actual interpreter inventory admits"));
        let (transfer, rollback) = process.into_prepared_owner_transfer(preparation);
        let target_module = Arc::clone(&module);
        let target_bifs = Arc::clone(&bifs);
        let returned = std::thread::spawn(move || {
            let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
            dreamvm_bif_erlang::set_current_vm(vm);
            let (mut heap, receipt) = heap_transfer
                .install(&target_lease)
                .unwrap_or_else(|_| panic!("original heap installs on target"));
            if target_accepts {
                let mut process = heap.with_term_scope(|mut scope| {
                    transfer
                        .restore_owner_transfer(&mut scope, &target_lease, receipt)
                        .unwrap_or_else(|_| panic!("complete original interpreter restores"))
                });
                assert_eq!(
                    process.stateless_vacant.as_ref().unwrap().capacities(),
                    vacant_capacities
                );
                assert_eq!(process.ip, original_ip);
                assert_eq!(process.fcalls, original_fcalls);
                assert_eq!(
                    process
                        .gates
                        .resident_stateless_bif()
                        .as_ref()
                        .unwrap()
                        .generation,
                    identity
                );
                assert_eq!(
                    process
                        .gates
                        .resident_stateless_bif()
                        .as_ref()
                        .unwrap()
                        .arguments,
                    original_roots
                );
                assert_eq!(
                    process.next_resident_stateless_bif_generation,
                    original_next
                );
                assert_eq!(process.x_regs.as_ptr() as usize, original_x_storage);
                assert_eq!(
                    process.execution_root_counts(lifecycle, false),
                    original_counts
                );
                assert!(matches!(
                    process
                        .gates
                        .resident_stateless_bif()
                        .as_ref()
                        .unwrap()
                        .terminal,
                    Some(ResidentStatelessBifTerminal::Yielding(_))
                ));
                resume_original_seed(&mut process, &target_module, &target_bifs);
                None
            } else {
                let mut sibling =
                    dreamvm_gc::ProcessHeap::new_in_term_domain(&target_lease).unwrap();
                let (_, transfer, receipt) = sibling.with_term_scope(|mut scope| {
                    match transfer.restore_owner_transfer(&mut scope, &target_lease, receipt) {
                        Err(refusal) => refusal,
                        Ok(_) => {
                            panic!("foreign same-VM publication must preserve whole flight")
                        }
                    }
                });
                let heap_transfer = receipt
                    .undo_install(heap, &target_lease)
                    .unwrap_or_else(|_| panic!("refused target restores exact heap flight"));
                Some((transfer, heap_transfer, original_roots, original_counts))
            }
        })
        .join()
        .unwrap();
        if let Some((transfer, heap_transfer, original_roots, original_counts)) = returned {
            let (mut heap, receipt) = heap_transfer
                .install(source_lease)
                .unwrap_or_else(|_| panic!("original heap reseats on source"));
            let mut process = heap.with_term_scope(|mut scope| {
                transfer
                    .restore_owner_transfer_to_source(&mut scope, source_lease, receipt, rollback)
                    .unwrap_or_else(|_| {
                        panic!("original local inverse restores without new allocation")
                    })
            });
            let vacant = process.stateless_vacant.as_ref().unwrap();
            assert_eq!(vacant.allocation_identity(), vacant_identity);
            assert_eq!(vacant.capacities(), vacant_capacities);
            assert_eq!(process.ip, original_ip);
            assert_eq!(process.fcalls, original_fcalls);
            assert_eq!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .generation,
                identity
            );
            assert_eq!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .arguments,
                original_roots
            );
            assert_eq!(
                process.next_resident_stateless_bif_generation,
                original_next
            );
            assert_eq!(process.x_regs.as_ptr() as usize, original_x_storage);
            assert_eq!(
                process.execution_root_counts(lifecycle, false),
                original_counts
            );
            assert!(matches!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .terminal,
                Some(ResidentStatelessBifTerminal::Yielding(_))
            ));
            resume_original_seed(&mut process, &module, &bifs);
        } else {
            drop(rollback);
        }
    }
}

#[test]
fn parse_resident_ets_create_options_respects_otp_decentralized_counters_rules() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime
        .claim_term_domain_owner()
        .expect("one test term-domain owner");
    let registry = ResidentEtsRegistry::new(domain);
    let atoms = make_atom_table();

    let atom = |name: &'static str| erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap();

    let parse = |plan: PreparedTermBuildPlan| {
        let mut heap = dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&lease, 256)
            .expect("one test process heap");
        heap.with_term_scope(|mut scope| {
            let mut word = dreamvm_term::execution_word_proof().nil();
            let prepared = scope
                .prepare_term_build(
                    &lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |a: erly_symbols::Atom| atoms.intern(a.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .expect("canonical ETS options plan prepares");
            prepared
                .build()
                .expect("canonical ETS options plan builds")
                .into_parts()
                .0
                .publish_into(&mut word);
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            crate::resident::ets::parse_resident_ets_create_options(&terms, &registry, word)
                .expect("valid ETS options list")
                .options
        })
    };

    // 1. [ordered_set] -> decentralized_counters = true
    let opts1 = parse(
        PreparedTermBuildPlan::build(0, |b, _| {
            let os = b.atom(atom("ordered_set"))?;
            let nil = b.nil()?;
            let list = b.cons(os, nil)?;
            b.select_result(list)
        })
        .unwrap(),
    );
    assert_eq!(opts1.table_type, dreamvm_ets::TableType::OrderedSet);
    assert!(opts1.decentralized_counters);

    // 2. [{write_concurrency, auto}] -> decentralized_counters = true
    let opts2 = parse(
        PreparedTermBuildPlan::build(0, |b, _| {
            let tag = b.atom(atom("write_concurrency"))?;
            let auto = b.atom(atom("auto"))?;
            let tuple = b.tuple(&[tag, auto])?;
            let nil = b.nil()?;
            let list = b.cons(tuple, nil)?;
            b.select_result(list)
        })
        .unwrap(),
    );
    assert_eq!(opts2.write_concurrency, dreamvm_ets::WriteConcurrency::Auto);
    assert!(opts2.decentralized_counters);

    // 3. [{write_concurrency, true}, ordered_set] -> decentralized_counters = true
    let opts3 = parse(
        PreparedTermBuildPlan::build(0, |b, _| {
            let tag = b.atom(atom("write_concurrency"))?;
            let t = b.atom(atom("true"))?;
            let tuple = b.tuple(&[tag, t])?;
            let os = b.atom(atom("ordered_set"))?;
            let nil = b.nil()?;
            let tail = b.cons(os, nil)?;
            let list = b.cons(tuple, tail)?;
            b.select_result(list)
        })
        .unwrap(),
    );
    assert_eq!(opts3.table_type, dreamvm_ets::TableType::OrderedSet);
    assert_eq!(opts3.write_concurrency, dreamvm_ets::WriteConcurrency::On);
    assert!(opts3.decentralized_counters);

    // 4. [ordered_set, {write_concurrency, true}] -> decentralized_counters = true
    let opts4 = parse(
        PreparedTermBuildPlan::build(0, |b, _| {
            let os = b.atom(atom("ordered_set"))?;
            let tag = b.atom(atom("write_concurrency"))?;
            let t = b.atom(atom("true"))?;
            let tuple = b.tuple(&[tag, t])?;
            let nil = b.nil()?;
            let tail = b.cons(tuple, nil)?;
            let list = b.cons(os, tail)?;
            b.select_result(list)
        })
        .unwrap(),
    );
    assert_eq!(opts4.table_type, dreamvm_ets::TableType::OrderedSet);
    assert_eq!(opts4.write_concurrency, dreamvm_ets::WriteConcurrency::On);
    assert!(opts4.decentralized_counters);

    // 5. [{write_concurrency, true}] on default set -> decentralized_counters = false
    let opts5 = parse(
        PreparedTermBuildPlan::build(0, |b, _| {
            let tag = b.atom(atom("write_concurrency"))?;
            let t = b.atom(atom("true"))?;
            let tuple = b.tuple(&[tag, t])?;
            let nil = b.nil()?;
            let list = b.cons(tuple, nil)?;
            b.select_result(list)
        })
        .unwrap(),
    );
    assert_eq!(opts5.table_type, dreamvm_ets::TableType::Set);
    assert_eq!(opts5.write_concurrency, dreamvm_ets::WriteConcurrency::On);
    assert!(!opts5.decentralized_counters);

    // 6. [ordered_set, {decentralized_counters, false}] -> decentralized_counters = false
    let opts6 = parse(
        PreparedTermBuildPlan::build(0, |b, _| {
            let os = b.atom(atom("ordered_set"))?;
            let tag = b.atom(atom("decentralized_counters"))?;
            let f = b.atom(atom("false"))?;
            let tuple = b.tuple(&[tag, f])?;
            let nil = b.nil()?;
            let tail = b.cons(tuple, nil)?;
            let list = b.cons(os, tail)?;
            b.select_result(list)
        })
        .unwrap(),
    );
    assert_eq!(opts6.table_type, dreamvm_ets::TableType::OrderedSet);
    assert!(!opts6.decentralized_counters);

    // 7. [{decentralized_counters, false}, ordered_set] -> decentralized_counters = false (override at end)
    let opts7 = parse(
        PreparedTermBuildPlan::build(0, |b, _| {
            let tag = b.atom(atom("decentralized_counters"))?;
            let f = b.atom(atom("false"))?;
            let tuple = b.tuple(&[tag, f])?;
            let os = b.atom(atom("ordered_set"))?;
            let nil = b.nil()?;
            let tail = b.cons(os, nil)?;
            let list = b.cons(tuple, tail)?;
            b.select_result(list)
        })
        .unwrap(),
    );
    assert_eq!(opts7.table_type, dreamvm_ets::TableType::OrderedSet);
    assert!(!opts7.decentralized_counters);
}

#[test]
fn module_is_sticky_recovers_from_poisoned_code_server_mutex() {
    use dreamvm_process::ProcessTable;
    let atoms = Arc::new(make_atom_table());
    let mut table = ProcessTable::new(Arc::clone(&atoms));
    let providers = ProcessBifTable::new();
    let bif_services = crate::resident::lexical::TestBifServices::new();
    let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);

    let code_server = Arc::new(Mutex::new(dreamvm_code_server::CodeServer::new(
        dreamvm_term::VmIdentityDomain::new(),
        Arc::clone(&atoms),
    )));
    let cs_clone = Arc::clone(&code_server);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = cs_clone.lock().unwrap();
        panic!("simulated panic holding CodeServer lock to poison the mutex");
    }));
    assert!(code_server.is_poisoned());

    context.code_server = Some(&code_server);
    let mod_atom = erly_symbols::Atom::known("lists");
    assert!(!module_is_sticky(&context, &mod_atom));
}

#[test]
fn debugger_inspection_apply_bif_prebody() {
    let bifs = BifTable::new();
    let process_bifs = ProcessBifTable::new();
    let bif = bifs.lookup("erlang", "atom_to_list", 1).unwrap();
    let module = minimal_module(vec![Instruction::Return]);
    let mut process = make_process();
    process.bif_table = Some(std::sync::Arc::new(bifs));
    process.seed_activated_dispatch_module(&module);
    let proof = dreamvm_term::execution_word_proof();
    let value = proof.small(42).unwrap();
    process.x_regs[0] = value;
    let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
    let request = match process.prepare_resident_stateless_bif_x_prefix(
        bif,
        ResidentStatelessBifSite::CallExt,
        Register::X(0),
        Label::NO_FAIL,
        false,
        owner,
        1,
    ) {
        Err(InterpError::StatelessBifDispatchRequested { request }) => request,
        other => panic!("expected StatelessBifDispatchRequested, got {other:?}"),
    };
    process.fcalls = 0;
    process.park_stateless_bif_prebody(request).unwrap();

    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 1);

    let domain = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| {
        let mut pins = Vec::new();
        let _plan_count = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XCount,
                true,
                &mut pins,
            )
            .unwrap();
        assert!(pins.is_empty());

        let _plan_reg0 = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XRegister {
                    index: 0,
                    maximum_words: 1024,
                },
                true,
                &mut pins,
            )
            .unwrap();
        assert_eq!(pins.len(), 1);

        let _plan_reg_oob = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XRegister {
                    index: 1,
                    maximum_words: 1024,
                },
                true,
                &mut pins,
            )
            .unwrap();
        assert_eq!(pins.len(), 1);
    });
}

#[test]
fn heavy_tail_return_receipt_requires_authored_heavy_call() {
    let table = ProcessBifTable::new();
    let index = table
        .lookup("erlang", "process_info", 1)
        .and_then(|index| table.selected_index(index))
        .unwrap();
    let module = minimal_module(vec![Instruction::Return]);
    let mut process = make_process();
    process.seed_activated_dispatch_module(&module);
    let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
    let mut call = process
        .prepare_direct_process_bif_call(
            index,
            ResidentStatelessBifSite::CallExtOnly,
            Register::X(0),
            Label::NO_FAIL,
            true,
            owner,
            1,
        )
        .unwrap();
    assert_eq!(call.heavy_tail_return_reductions(&table), 1);
    call.tail = false;
    assert_eq!(call.heavy_tail_return_reductions(&table), 0);
    call.tail = true;
    for site in [
        ResidentStatelessBifSite::CallExt,
        ResidentStatelessBifSite::TailApply,
        ResidentStatelessBifSite::Bif,
        ResidentStatelessBifSite::GcBif,
        ResidentStatelessBifSite::NifStartBifIntercept,
    ] {
        call.site = site;
        assert_eq!(call.heavy_tail_return_reductions(&table), 0);
    }
    call.site = ResidentStatelessBifSite::CallExtOnly;
    call.bif = table
        .lookup("erlang", "is_process_alive", 1)
        .and_then(|index| table.selected_index(index))
        .unwrap();
    assert_eq!(call.heavy_tail_return_reductions(&table), 0);
}

#[test]
fn debugger_inspection_awaiting_process_bif_trap() {
    let process_bifs = ProcessBifTable::new();
    let index = process_bifs
        .lookup("erlang", "is_process_alive", 1)
        .and_then(|idx| process_bifs.selected_index(idx))
        .unwrap();
    let module = minimal_module(vec![Instruction::Return]);
    let mut process = make_process();
    process.seed_activated_dispatch_module(&module);
    let proof = dreamvm_term::execution_word_proof();
    let target = proof.small(99).unwrap();
    process.x_regs[0] = target;

    let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
    let call = process
        .prepare_direct_process_bif_call(
            index,
            ResidentStatelessBifSite::CallExt,
            Register::X(0),
            Label::NO_FAIL,
            false,
            owner,
            1,
        )
        .unwrap();

    process.cold.ensure_mut().parked_direct_process_bif_trap = Some(
        ParkedResidentProcessBifTrap::new_boxed(crate::ParkedResidentProcessBifTrapInner {
            call,
            stage: ParkedResidentProcessBifTrapStage::Awaiting,
            fallback: None,
        }),
    );

    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 1);

    let domain = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| {
        let mut pins = Vec::new();
        let _plan_count = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XCount,
                true,
                &mut pins,
            )
            .unwrap();

        let _plan_reg = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XRegister {
                    index: 0,
                    maximum_words: 1024,
                },
                true,
                &mut pins,
            )
            .unwrap();
        assert_eq!(pins.len(), 1);
    });
}

#[test]
fn debugger_inspection_yielding_bif() {
    let bifs = BifTable::new();
    let process_bifs = ProcessBifTable::new();
    let proof = dreamvm_term::execution_word_proof();
    let wrapper_generation = core::num::NonZeroU64::new(7).unwrap();
    let root = |slot| {
        dreamvm_error::YieldingRootId::from_resident_parts(
            wrapper_generation,
            slot,
            core::num::NonZeroU64::MIN,
        )
    };
    let slot = |value: i64| {
        ResidentYieldingRootSlot::new(
            core::num::NonZeroU64::MIN,
            Some(proof.small(value).unwrap()),
        )
    };
    let bif = bifs.lookup("erlang", "length", 1).unwrap();

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = activated_portable_test_module(
        [
            erly_symbols::Atom::from_utf8(b"yielding_test_mod").unwrap(),
            erly_symbols::Atom::from_utf8(b"worker").unwrap(),
        ],
        0,
        &[(1, 2, Label(1))],
        |loci| {
            vec![
                Instruction::Label { n: 1 },
                Instruction::FuncInfo {
                    module: loci[0],
                    function: loci[1],
                    arity: 2,
                },
                Instruction::CallExt {
                    arity: 2,
                    dest: dreamvm_ir::ExtFunc::new(loci[0], loci[1], 2),
                },
                Instruction::Return,
            ]
        },
        label_offsets,
    );

    let mut process = make_process();
    process.seed_activated_dispatch_module(&module);
    process.ip = 3;

    process.yielding_bif = Some(ResidentYieldingBif::new_boxed(
        crate::resident::yielding::ResidentYieldingBifInner {
            encode_fence: None,
            continuation: None,
            roots: ResidentYieldingRootSlab::from_slots(
                wrapper_generation,
                vec![slot(10), slot(20)],
            )
            .unwrap(),
            origin: Some(ResidentYieldingBifOrigin {
                bif,
                site: ResidentStatelessBifSite::CallExt,
                trap_arity: None,
                trapped: false,
                arguments: Box::new([root(0), root(1)]),
            }),
            trace_origin: None,
            match_spec_origin: None,
            match_spec_diagnostic_origin: None,
            map_snapshots: ResidentYieldingMapSnapshotSlab {
                wrapper_generation,
                slots: Vec::new(),
            },
            semantic_pair: ResidentYieldingSemanticPair::new(),
            portable_hash: ResidentYieldingPortableHash::new(),
            trace_change: None,
            trace_admission: None,
            trace_admission_retry: None,
            parked_purpose: None,
            _thread_bound: core::marker::PhantomData,
        },
    ));

    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 2);

    let domain = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| {
        let mut pins = Vec::new();
        let _plan_count = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XCount,
                true,
                &mut pins,
            )
            .unwrap();

        let _plan_reg0 = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XRegister {
                    index: 0,
                    maximum_words: 1024,
                },
                true,
                &mut pins,
            )
            .unwrap();
        assert_eq!(pins.len(), 1);

        let _plan_reg1 = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XRegister {
                    index: 1,
                    maximum_words: 1024,
                },
                true,
                &mut pins,
            )
            .unwrap();
        assert_eq!(pins.len(), 2);

        let _plan_frames = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::StackFrames {
                    maximum_words: 1024,
                },
                true,
                &mut pins,
            )
            .unwrap();
    });
}

#[test]
fn debugger_inspection_post_body_settlement() {
    let bifs = BifTable::new();
    let process_bifs = ProcessBifTable::new();
    let proof = dreamvm_term::execution_word_proof();
    let bif = bifs.lookup("erlang", "atom_to_list", 1).unwrap();
    let module = minimal_module(vec![Instruction::Return]);

    // Part A: gates.resident_stateless_bif with holder.terminal
    {
        let mut process = make_process();
        process.bif_table = Some(Arc::new(bifs.clone()));
        process.seed_activated_dispatch_module(&module);
        let value = proof.small(123).unwrap();
        process.x_regs[0] = value;
        let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
        let mut request = match process.prepare_resident_stateless_bif_x_prefix(
            bif,
            ResidentStatelessBifSite::CallExt,
            Register::X(0),
            Label::NO_FAIL,
            false,
            owner,
            1,
        ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => request,
            other => panic!("expected StatelessBifDispatchRequested, got {other:?}"),
        };
        assert!(process.resident_stateless_bif_needs_call_allowance(&request));
        process
            .publish_resident_stateless_bif_inline_admission(&mut request)
            .unwrap();
        let target = process.prepare_resident_stateless_bif(&request).unwrap();
        process
            .finish_resident_stateless_bif_return_argument(target, 0)
            .unwrap();
        assert!(!process.resident_stateless_bif_needs_call_allowance(&request));

        process.x_regs[0] = process.nil_word;
        assert_eq!(
            process.inspected_stateless_bif_call().unwrap().unwrap().1,
            &[value]
        );
        assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 1);

        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
        heap.with_term_scope(|mut scope| {
            let parsed = process
                .parse_selected_introspect_request(
                    &mut scope,
                    &dreamvm_resources::IntrospectItems::CurrentFunction,
                )
                .unwrap();
            let snapshot = process
                .selected_introspect_execution_snapshot(
                    &process_bifs,
                    &mut scope,
                    &parsed,
                    &mut Vec::new(),
                    false,
                    0,
                    true,
                )
                .unwrap();
            assert_eq!(
                snapshot.current,
                Some((Atom::known("erlang"), Atom::known("atom_to_list"), 1)),
                "the ready external return retains its actual call until settlement commits"
            );
            let mut pins = Vec::new();
            let _plan_reg = process
                .prepare_debugger_inspection(
                    &process_bifs,
                    &mut scope,
                    dreamvm_resources::DebuggerInspection::XRegister {
                        index: 0,
                        maximum_words: 1024,
                    },
                    true,
                    &mut pins,
                )
                .unwrap();
            assert_eq!(pins.len(), 1);
        });
    }

    // Part B: pending_process_bif_completion
    {
        let index = process_bifs
            .lookup("erlang", "is_process_alive", 1)
            .and_then(|idx| process_bifs.selected_index(idx))
            .unwrap();
        let mut process = make_process();
        process.seed_activated_dispatch_module(&module);
        let target = proof.small(77).unwrap();
        process.x_regs[0] = target;

        let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
        let call = process
            .prepare_direct_process_bif_call(
                index,
                ResidentStatelessBifSite::CallExt,
                Register::X(0),
                Label::NO_FAIL,
                false,
                owner,
                1,
            )
            .unwrap();

        process.cold.ensure_mut().pending_process_bif_completion = Some(
            crate::ResidentProcessBifCompletionOwner::new_boxed(ResidentProcessBifCompletion {
                call,
                invocation: ResidentStatelessBifInvocation::NotHandled,
                effect: None,
            }),
        );

        assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 1);

        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
        heap.with_term_scope(|mut scope| {
            let mut pins = Vec::new();
            let _plan_reg = process
                .prepare_debugger_inspection(
                    &process_bifs,
                    &mut scope,
                    dreamvm_resources::DebuggerInspection::XRegister {
                        index: 0,
                        maximum_words: 1024,
                    },
                    true,
                    &mut pins,
                )
                .unwrap();
            assert_eq!(pins.len(), 1);
        });
    }

    // Part C: post-body returns and completed returns (Slice AF)
    {
        let mut process = make_process();
        process.seed_activated_dispatch_module(&module);
        let ret_val = proof.small(99).unwrap();
        process.x_regs[0] = ret_val;
        process.direct_tail_return_pending = true;

        assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 1);

        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
        heap.with_term_scope(|mut scope| {
            let mut pins = Vec::new();
            let _plan = process
                .prepare_debugger_inspection(
                    &process_bifs,
                    &mut scope,
                    dreamvm_resources::DebuggerInspection::XRegister {
                        index: 0,
                        maximum_words: 1024,
                    },
                    true,
                    &mut pins,
                )
                .unwrap();
            assert_eq!(pins.len(), 1);
        });

        // completed_return
        let mut process2 = make_process();
        process2.seed_activated_dispatch_module(&module);
        let ret_val2 = proof.small(88).unwrap();
        process2.cold.ensure_mut().completed_return = Some(
            crate::resident::port::ResidentCompletedReturnOwner::new_boxed(
                crate::ResidentCompletedReturnHolder {
                    root: ret_val2,
                    detach: None,
                    source: None,
                },
            ),
        );
        assert_eq!(process2.debugger_x_count(&process_bifs).unwrap(), 1);
        heap.with_term_scope(|mut scope| {
            let mut pins = Vec::new();
            let _plan = process2
                .prepare_debugger_inspection(
                    &process_bifs,
                    &mut scope,
                    dreamvm_resources::DebuggerInspection::XRegister {
                        index: 0,
                        maximum_words: 1024,
                    },
                    true,
                    &mut pins,
                )
                .unwrap();
            assert_eq!(pins.len(), 1);
        });
    }

    // Part D: active native local-call bank fallback (Slice AF)
    {
        let mut process = make_process();
        process.seed_activated_dispatch_module(&module);
        let val0 = proof.small(42).unwrap();
        let val1 = proof.small(43).unwrap();
        let mut bank = crate::selected_native_entry::NativeIntegerBank::try_new(
            4,
            proof.nil(),
            proof.non_value(),
        )
        .unwrap();
        bank.x[0] = val0;
        bank.x[1] = val1;
        bank.live_x = 0b0011;
        bank.frozen = true;
        let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
        process.native_local_call.active = Some(
            crate::selected_native_entry::NativeLocalCallState::new_for_debugger_test(owner, 2),
        );
        process.native_local_call.bank = Some(bank);

        assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 2);

        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
        heap.with_term_scope(|mut scope| {
            let mut pins = Vec::new();
            let _plan0 = process
                .prepare_debugger_inspection(
                    &process_bifs,
                    &mut scope,
                    dreamvm_resources::DebuggerInspection::XRegister {
                        index: 0,
                        maximum_words: 1024,
                    },
                    true,
                    &mut pins,
                )
                .unwrap();
            assert_eq!(pins.len(), 1);
            let _plan1 = process
                .prepare_debugger_inspection(
                    &process_bifs,
                    &mut scope,
                    dreamvm_resources::DebuggerInspection::XRegister {
                        index: 1,
                        maximum_words: 1024,
                    },
                    true,
                    &mut pins,
                )
                .unwrap();
            assert_eq!(pins.len(), 2);
        });
    }

    // Part E: resident direct BIF trap stage Declined and RustlerReady (Slice AF)
    {
        let index = process_bifs
            .lookup("erlang", "is_process_alive", 1)
            .and_then(|idx| process_bifs.selected_index(idx))
            .unwrap();
        let mut process = make_process();
        process.seed_activated_dispatch_module(&module);
        let target = proof.small(55).unwrap();
        process.x_regs[0] = target;

        let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
        let call = process
            .prepare_direct_process_bif_call(
                index,
                ResidentStatelessBifSite::CallExt,
                Register::X(0),
                Label::NO_FAIL,
                false,
                owner,
                1,
            )
            .unwrap();

        process.cold.ensure_mut().parked_direct_process_bif_trap =
            Some(crate::ParkedResidentProcessBifTrap::new_boxed(
                crate::ParkedResidentProcessBifTrapInner {
                    call,
                    stage: crate::ParkedResidentProcessBifTrapStage::Declined,
                    fallback: None,
                },
            ));

        assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 1);
        let prebody = process
            .inspected_process_bif_prebody(&process_bifs)
            .unwrap();
        assert!(prebody.is_some());
        assert_eq!(prebody.unwrap().1.len(), 1);
    }
}

#[test]
fn debugger_inspection_frozen_native_masks_use_register_extent() {
    let process_bifs = ProcessBifTable::new();
    let proof = dreamvm_term::execution_word_proof();
    let module = minimal_module(vec![Instruction::Return]);
    let mut process = make_process();
    process.seed_activated_dispatch_module(&module);
    process.x_regs[0] = proof.small(17).unwrap();
    let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
    process.native_local_call.active =
        Some(crate::selected_native_entry::NativeLocalCallState::new_for_debugger_test(owner, 2));
    process.native_local_call.bank = Some(
        crate::selected_native_entry::NativeIntegerBank::try_new(4, proof.nil(), proof.non_value())
            .unwrap(),
    );
    let domain = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    for (mask, extent) in [(0b0011, 2), (0b0101, 3), (0b1000, 4), (0b1111, 4), (0, 0)] {
        let bank = process.native_local_call.bank.as_mut().unwrap();
        bank.frozen = true;
        bank.live_x = mask;
        for (index, word) in bank.x.iter_mut().enumerate() {
            *word = if mask & (1 << index) != 0 {
                proof.small(40 + index as i64).unwrap()
            } else {
                proof.nil()
            };
        }
        assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), extent);
        heap.with_term_scope(|mut scope| {
            let mut pins = Vec::new();
            for index in 0..=extent {
                let plan = process
                    .prepare_debugger_inspection(
                        &process_bifs,
                        &mut scope,
                        dreamvm_resources::DebuggerInspection::XRegister {
                            index,
                            maximum_words: 1024,
                        },
                        true,
                        &mut pins,
                    )
                    .unwrap();
                assert_eq!(pins.len(), (index + 1).min(extent));
                drop(plan);
            }
        });
    }
    let bank = process.native_local_call.bank.as_mut().unwrap();
    bank.live_x = 0b1_0000;
    assert!(matches!(
        process.debugger_x_count(&process_bifs),
        Err(ResidentStatelessBifFailure::Dispatch)
    ));

    // An allocated, unfrozen bank is not the published register authority.
    let bank = process.native_local_call.bank.as_mut().unwrap();
    bank.frozen = false;
    bank.live_x = 0b1111;
    bank.x[0] = proof.non_value();
    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 1);
    heap.with_term_scope(|mut scope| {
        let mut pins = Vec::new();
        let plan = process
            .prepare_debugger_inspection(
                &process_bifs,
                &mut scope,
                dreamvm_resources::DebuggerInspection::XRegister {
                    index: 0,
                    maximum_words: 1024,
                },
                true,
                &mut pins,
            )
            .expect("the ordinary X0 is used instead of an unpublished bank word");
        assert_eq!(pins.len(), 1);
        drop(plan);
    });
}

#[test]
fn debugger_inspection_instruction_and_midblock_resolution() {
    let process_bifs = ProcessBifTable::new();
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = activated_portable_test_module(
        [
            erly_symbols::Atom::from_utf8(b"debugger_resolution_test").unwrap(),
            erly_symbols::Atom::from_utf8(b"func").unwrap(),
        ],
        0,
        &[(1, 2, Label(1))],
        |loci| {
            vec![
                Instruction::Label { n: 1 },
                Instruction::FuncInfo {
                    module: loci[0],
                    function: loci[1],
                    arity: 2,
                },
                Instruction::DebugLine { index: 0, live: 4 },
                Instruction::GcBif1 {
                    fail: Label::NO_FAIL,
                    live: 3,
                    bif: dreamvm_term::BifRef(1),
                    a: Operand::Register(Register::X(0)),
                    dst: Register::X(0),
                },
                Instruction::Move {
                    src: Operand::Register(Register::X(0)),
                    dst: Register::X(1),
                },
                Instruction::Return,
            ]
        },
        label_offsets,
    );

    let mut process = make_process();
    process.seed_activated_dispatch_module(&module);

    // 1. ip = 2: DebugLine { live: 4 }
    process.ip = 2;
    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 4);

    // 2. ip = 3: GcBif1 { live: 3 }
    process.ip = 3;
    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 3);

    // 3. ip = 4: Move with gc_live_hint = Some(5)
    process.ip = 4;
    process.gc_live_hint = Some(5);
    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 5);

    // 4. ip = 4: Move with gc_live_hint = None -> backward scan finds GcBif1 { live: 3 }
    process.gc_live_hint = None;
    assert_eq!(process.debugger_x_count(&process_bifs).unwrap(), 3);

    // 5. Fallback to function arity when no live opcode precedes:
    let mut label_offsets_no_live = dreamvm_ir::LabelOffsets::new();
    label_offsets_no_live.insert(Label(1), 0);
    let module_no_live = activated_portable_test_module(
        [
            erly_symbols::Atom::from_utf8(b"debugger_no_live_test").unwrap(),
            erly_symbols::Atom::from_utf8(b"plain").unwrap(),
        ],
        0,
        &[(1, 2, Label(1))],
        |loci| {
            vec![
                Instruction::Label { n: 1 },
                Instruction::FuncInfo {
                    module: loci[0],
                    function: loci[1],
                    arity: 2,
                },
                Instruction::Move {
                    src: Operand::Register(Register::X(0)),
                    dst: Register::X(1),
                },
                Instruction::Return,
            ]
        },
        label_offsets_no_live,
    );
    let mut process2 = make_process();
    process2.seed_activated_dispatch_module(&module_no_live);
    process2.ip = 2;
    process2.gc_live_hint = None;
    assert_eq!(process2.debugger_x_count(&process_bifs).unwrap(), 2);
}

#[test]
fn deep_recursion_call_stack_counters_and_scrub_o1() {
    let mut process = make_process();
    assert_eq!(process.native_local_call.retained_stack_caller_banks, 0);
    assert_eq!(process.native_local_call.native_return_trace_frames, 0);
    assert!(!process.has_retained_native_callers());

    let depth = 50_000;
    for i in 0..depth {
        process.push_return_frame(ReturnFrame {
            return_ip: i,
            return_module: None,
            caller_y_top: 0,
            caller_stack_words: 0,
            return_attachment: None,
            retained_y_ceiling: 0,
            native_caller: None,
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_caller: false,
        });
    }
    assert_eq!(process.call_stack.len(), depth);
    assert_eq!(process.native_local_call.retained_stack_caller_banks, 0);
    assert_eq!(process.native_local_call.native_return_trace_frames, 0);
    assert!(!process.has_retained_native_callers());
    assert_eq!(
        process.dispatch_obligations() & dispatch_gates::NATIVE_RETURN_TRACE,
        0
    );

    // Call scrub_unrestorable_y_tail at full depth - must be O(1) predecessor check, not O(N) fold
    process.scrub_unrestorable_y_tail();

    // Pop all frames - ensure counters stay 0 and no quadratic blowup
    for _ in 0..depth {
        assert!(process.pop_return_frame().is_some());
    }
    assert_eq!(process.call_stack.len(), 0);
    assert_eq!(process.native_local_call.retained_stack_caller_banks, 0);
    assert_eq!(process.native_local_call.native_return_trace_frames, 0);
    assert!(!process.has_retained_native_callers());
}

#[test]
fn native_caller_and_trace_counters_sync() {
    let mut process = make_process();
    assert_eq!(process.native_local_call.retained_stack_caller_banks, 0);
    assert_eq!(process.native_local_call.native_return_trace_frames, 0);
    assert!(!process.has_retained_native_callers());

    // 1. Attachment with bank: None leaves retained_stack_caller_banks == 0 and has_retained_native_callers == false
    let attachment_no_bank =
        crate::selected_native_entry::NativeExternalCallerAttachmentBox::try_new(None).unwrap();
    assert!(attachment_no_bank.bank.is_none());

    process.push_return_frame(ReturnFrame {
        return_ip: 0,
        return_module: None,
        caller_y_top: 0,
        caller_stack_words: 0,
        return_attachment: None,
        retained_y_ceiling: 0,
        native_caller: Some(attachment_no_bank),
        #[cfg(feature = "scoped-transaction-jit")]
        transaction_caller: false,
    });

    assert_eq!(process.native_local_call.retained_stack_caller_banks, 0);
    assert!(!process.has_retained_native_callers());

    let popped = process.pop_return_frame().unwrap();
    assert!(popped.native_caller.is_some());
    assert_eq!(process.native_local_call.retained_stack_caller_banks, 0);
    assert!(!process.has_retained_native_callers());

    // 2. Attachment with bank: Some(...) increments retained_stack_caller_banks to 1 and sets has_retained_native_callers == true
    let proof = dreamvm_term::execution_word_proof();
    let bank =
        crate::selected_native_entry::NativeIntegerBank::try_new(4, proof.nil(), proof.non_value())
            .unwrap();
    let mut attachment_with_bank =
        crate::selected_native_entry::NativeExternalCallerAttachmentBox::try_new(None).unwrap();
    attachment_with_bank.bank = Some(bank);

    process.push_return_frame(ReturnFrame {
        return_ip: 0,
        return_module: None,
        caller_y_top: 0,
        caller_stack_words: 0,
        return_attachment: None,
        retained_y_ceiling: 0,
        native_caller: Some(attachment_with_bank),
        #[cfg(feature = "scoped-transaction-jit")]
        transaction_caller: false,
    });

    assert_eq!(process.native_local_call.retained_stack_caller_banks, 1);
    assert!(process.has_retained_native_callers());

    let popped = process.pop_return_frame().unwrap();
    assert!(popped.native_caller.is_some());
    assert_eq!(process.native_local_call.retained_stack_caller_banks, 0);
    assert!(!process.has_retained_native_callers());

    // 3. Exercise native_return_trace_frames with ReturnTraceMark whose native_origin.is_some()
    let module = activated_empty_test_module(
        "counter_trace_test",
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let owner = ExecutionModuleOwner::activated(module);
    let trace_mark = ReturnAttachmentBox::traced(ReturnTraceMark::new_for_native_trace_test(
        owner.catch_owner(),
    ));

    process.push_return_frame(ReturnFrame {
        return_ip: 0,
        return_module: None,
        caller_y_top: 0,
        caller_stack_words: 0,
        return_attachment: Some(trace_mark),
        retained_y_ceiling: 0,
        native_caller: None,
        #[cfg(feature = "scoped-transaction-jit")]
        transaction_caller: false,
    });

    assert_eq!(process.native_local_call.native_return_trace_frames, 1);
    assert_ne!(
        process.dispatch_obligations() & dispatch_gates::NATIVE_RETURN_TRACE,
        0
    );

    let popped = process.pop_return_frame().unwrap();
    assert!(popped.return_attachment.is_some());
    assert_eq!(process.native_local_call.native_return_trace_frames, 0);
    assert_eq!(
        process.dispatch_obligations() & dispatch_gates::NATIVE_RETURN_TRACE,
        0
    );
}

#[test]
fn await_return_attachment_pays_only_the_committed_return() {
    for reductions in [0, 1] {
        let mut process = make_process();
        process.fcalls = 100;
        let frame = || ReturnFrame {
            return_ip: APPLY_FUN_RETURN_SENTINEL,
            return_module: None,
            caller_y_top: 0,
            caller_stack_words: 0,
            retained_y_ceiling: 0,
            return_attachment: Some(ReturnAttachmentBox::try_await_result(reductions).unwrap()),
            native_caller: None,
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_caller: false,
        };
        process.push_return_frame(frame());
        assert_eq!(process.native_local_call.native_return_trace_frames, 0);
        process.truncate_return_frames(0);
        assert_eq!(process.fcalls, 100, "unwind abandons the wrapper");
        assert!(process.resident_receive_candidate.is_none());

        process.push_return_frame(frame());
        let module = activated_empty_test_module(
            "await_return_attachment",
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        );
        let bifs = BifTable::new();
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, None);
        assert!(matches!(dispatcher.op_return(), Ok(DispatchStep::Halt)));
        assert_eq!(dispatcher.process.fcalls, 100 - reductions as i32);
        assert!(matches!(
            dispatcher.process.resident_receive_candidate,
            Some(ResidentReceiveCandidateHolder::Current)
        ));
        assert!(dispatcher.process.call_stack.is_empty());
        assert_eq!(
            dispatcher
                .process
                .native_local_call
                .native_return_trace_frames,
            0
        );
    }
}

#[test]
fn light_tail_return_receipt_requires_authored_call_ext_only() {
    let table = Arc::new(BifTable::new());
    let bif = table
        .resolve_bif(&Atom::known("erlang"), &Atom::known("monotonic_time"), 0)
        .unwrap();
    let mut process = make_process();
    process.bif_table = Some(table);
    for (site, expected) in [
        (ResidentStatelessBifSite::CallExtOnly, 1),
        (ResidentStatelessBifSite::NifStartBifIntercept, 1),
        (ResidentStatelessBifSite::TailApply, 0),
        (ResidentStatelessBifSite::CallExt, 0),
    ] {
        process.fcalls = 100;
        process.charge_resident_stateless_tail_return(bif, site);
        assert_eq!(process.fcalls, 100 - expected, "{site:?}");
    }
    for site in [
        DispatchSite::ApplyLast,
        DispatchSite::CallFunLast,
        DispatchSite::Apply2 { is_tail: true },
        DispatchSite::Apply3 { is_tail: true },
    ] {
        assert_eq!(
            site.resident_bif_site(),
            ResidentStatelessBifSite::TailApply
        );
    }
    assert_eq!(
        DispatchSite::CallExtOnly.resident_bif_site(),
        ResidentStatelessBifSite::CallExtOnly,
    );
}

/// The real Start holder keeps its active source through an inventory refusal
/// and publishes the same pinned lease after the moving fallback.
#[test]
fn binary_match_start_holder_retries_moving_install_without_early_pin() {
    use core::convert::Infallible;
    use dreamvm_gc::ProcessRegionTermTailBuildAttempt;
    use dreamvm_term::{OwnedBitstringBytes, PreparedTermBuildPlan, TermBuildRootMap};

    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let providers = ProcessBifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let module = activation.publish(
        Arc::new(lower_test_module(
            dreamvm_test_fixtures::fixture_bytes("bs_match_field_size"),
            &bifs,
        )),
        dreamvm_loader::LoadedModuleInfo {
            name: erly_symbols::Atom::known("bs_match_field_size"),
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let mut heap =
        dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 4096).unwrap();
    let mut process = heap
        .with_term_scope(|scope| Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope));
    process.ip = module
        .module()
        .resolve_function(&erly_symbols::Atom::known("get_binary"), 2)
        .unwrap();
    process.seed_activated_dispatch_module(&module);
    process.fcalls = 100;
    process.x_regs[0] = dreamvm_term::execution_word_proof().small(1).unwrap();
    let writer_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let writer = builder.active_writable_binary(256)?;
        builder.select_result(writer)
    })
    .unwrap();
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &activation.lease,
                writer_plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut process.x_regs[1]);
    });
    let original_writer = process.x_regs[1];
    let original_binary = heap.with_term_scope(|scope| scope.collect_live_binary_process_info());
    assert_eq!(original_binary.len(), 1);
    let empty_tail = OwnedBitstringBytes::try_from_vec(Vec::new(), 0).unwrap();
    heap.with_term_scope(|mut scope| {
        scope
            .finish_active_writable_tail(original_writer, 0, &empty_tail)
            .unwrap();
    });

    // Exhaust fitting direct space without moving the rooted writer. Each
    // discarded tuple remains ordinary unreachable heap stock until GC.
    heap.with_term_scope(|mut scope| {
        let mut exhausted = false;
        for _ in 0..8192 {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let item = builder.small(7)?;
                let tuple = builder.tuple(&[item])?;
                builder.select_result(tuple)
            })
            .unwrap();
            match scope
                .try_term_tail_build(
                    &activation.lease,
                    plan,
                    Vec::new(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                )
                .unwrap_or_else(|_| panic!("tail build unexpectedly failed"))
            {
                ProcessRegionTermTailBuildAttempt::Appended(built) => drop(built),
                ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => {
                    drop(pending);
                    exhausted = true;
                    break;
                }
            }
        }
        assert!(exhausted, "fixture forces the actual nonmoving tail miss");
    });

    let request = heap.with_term_scope(|mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
        context.term_context = Some(&terms);
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
            .with_preemptible(false);
        match dispatcher
            .run_slot(false)
            .map_err(|DispatchStop| dispatcher.take_stop_error())
        {
            Err(InterpError::StatelessBifDispatchRequested { request }) => request,
            other => panic!("the real bs_start_match3 retains its holder: {other:?}"),
        }
    });
    assert_eq!(request.target(), ResidentBifTarget::BinaryMatch);
    let target = process.prepare_resident_stateless_bif(&request).unwrap();
    let before_ip = process.ip;
    let before_fcalls = process.fcalls;
    let before_holder = process
        .gates
        .resident_stateless_bif()
        .as_ref()
        .unwrap()
        .arguments
        .clone();
    assert_eq!(before_holder[0], original_writer);

    // Mirror the scheduler's selected Prefix(1) transaction. Refusing the
    // complete inventory returns the original prepared miss without pinning.
    for refuse in [true, false] {
        let (plan, pin) = heap.with_term_scope(|mut scope| {
            let invocation = process
                .invoke_resident_stateless_bif(target, &mut scope, &bifs, None)
                .unwrap();
            let ResidentStatelessBifInvocation::Synchronous {
                terminal:
                    ResidentStatelessBifStagedTerminal::ReturnBuild {
                        arguments: ResidentBuildArgumentSelection::Prefix(1),
                        pins,
                        plan,
                    },
                retained_pins,
            } = invocation
            else {
                panic!("Start retains its original one-root build")
            };
            assert!(pins.is_empty());
            assert!(retained_pins.is_empty());
            let pin = process
                .pin_resident_stateless_bif_argument(target, &mut scope, 0)
                .unwrap();
            (plan, pin)
        });
        let pending = heap.with_term_scope(|mut scope| {
            match scope
                .try_term_tail_build(
                    &activation.lease,
                    plan,
                    vec![pin],
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                )
                .unwrap_or_else(|_| panic!("tail build unexpectedly failed"))
            {
                ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => pending,
                ProcessRegionTermTailBuildAttempt::Appended(_) => panic!("the context must move"),
            }
        });
        if refuse {
            let failure = heap.with_term_scope(|mut scope| {
                match scope.prepare_term_tail_build_with_inventory(
                    &activation.lease,
                    pending,
                    |_| Err::<dreamvm_gc::Rootset<'_>, ()>(()),
                ) {
                    Err(failure) => failure,
                    Ok(_) => panic!("the selected inventory refusal must be preserved"),
                }
            });
            drop(failure);
            assert_eq!(process.ip, before_ip);
            assert_eq!(process.fcalls, before_fcalls);
            assert_eq!(process.x_regs[1], original_writer);
            assert_eq!(
                process
                    .gates
                    .resident_stateless_bif()
                    .as_ref()
                    .unwrap()
                    .arguments,
                before_holder
            );
            heap.with_term_scope(|mut scope| {
                scope
                    .finish_active_writable_tail(original_writer, 0, &empty_tail)
                    .unwrap();
            });
            continue;
        }
        let lifecycle = InterpreterExecutionRootLifecycle::Running {
            x_extent: process.x_regs.len(),
            y_extent: process.y_stack.len(),
        };
        let root_count = process
            .execution_root_counts(lifecycle, false)
            .counts
            .iter()
            .sum();
        let built = heap.with_term_scope(|mut scope| {
            let prepared = scope
                .prepare_term_tail_build_with_inventory(&activation.lease, pending, |admission| {
                    let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
                    process.visit_execution_roots_mut(
                        lifecycle,
                        |_, root| {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        },
                        |_, _, _, _, _| {},
                        |_, _, _, _| {},
                        |_, _, _, _| {},
                        |_, _, _, _, _| {},
                        |_, _, _, _, _, _| {},
                    );
                    Ok::<_, Infallible>(roots)
                })
                .unwrap_or_else(|_| panic!("the original holder admits its moving roots"));
            prepared.build().unwrap().into_parts().0
        });
        let rewritten = process.x_regs[1];
        assert_ne!(rewritten, original_writer);
        assert_eq!(
            process
                .gates
                .resident_stateless_bif()
                .as_ref()
                .unwrap()
                .arguments[0],
            rewritten
        );
        heap.with_term_scope(|mut scope| {
            process
                .finish_resident_binary_match_build(target, built, &mut scope)
                .unwrap();
            assert!(
                scope
                    .finish_active_writable_tail(rewritten, 0, &empty_tail)
                    .is_err()
            );
            let holder = process.gates.resident_stateless_bif().as_ref().unwrap();
            assert!(
                scope
                    .with_term_ref(holder.arguments[1], |term| term.is_binary_match_context())
                    .unwrap()
                    .unwrap()
            );
            let now = scope.collect_live_binary_process_info();
            assert_eq!(now.len(), 1, "context reuses the writer's original lease");
            assert_eq!(now[0].0, original_binary[0].0);
        });
        assert_eq!((process.ip, process.fcalls), (before_ip, before_fcalls));
        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
                .with_preemptible(false);
            let _ = dispatcher.run_slot(false);
            assert_eq!(
                dispatcher.test_inline_stateless_bif_invocations, 0,
                "the completed Start is not replayed"
            );
        });
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn abandoned_spawn_sources_survive_unwind_until_postlease_retirement() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct SourceDrop {
        leased: Arc<AtomicBool>,
        dropped_in_lease: Arc<AtomicBool>,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for SourceDrop {
        fn drop(&mut self) {
            if self.leased.load(Ordering::SeqCst) {
                self.dropped_in_lease.store(true, Ordering::SeqCst);
            }
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl dreamvm_term::ErasedResource for SourceDrop {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    for materialized in [false, true] {
        let atoms = Arc::new(make_atom_table());
        let bifs = BifTable::new();
        let process_bifs = ProcessBifTable::new();
        let index = process_bifs
            .lookup("erlang", "spawn_request_abandon", 1)
            .and_then(|index| process_bifs.selected_index(index))
            .unwrap();
        let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
        let domain = activation
            .server
            .lock()
            .unwrap()
            .vm_identity_domain()
            .clone();
        let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("arith"), &bifs);
        let name = portable.module_name().clone();
        let module = activation.publish(
            Arc::new(portable),
            dreamvm_loader::LoadedModuleInfo {
                name,
                md5: [0; 16],
                on_load: None,
            },
            None,
        );
        let pid = domain.mint_pid(1, 0).unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&activation.lease).unwrap();
        let mut process =
            heap.with_term_scope(|scope| Process::new_in_term_scope(pid.clone(), scope));
        process.seed_activated_dispatch_module(&module);
        let owner = process.dispatch_module.as_ref().unwrap().dispatch_borrow();
        let call = if materialized {
            let argument = process.x_regs[0];
            let request = match process.reserve_resident_stateless_bif(
                ResidentBifTarget::InlineProcessBif(index),
                ResidentStatelessBifSite::Bif,
                Register::X(0),
                Label::NO_FAIL,
                false,
                owner,
                vec![argument],
                Vec::new(),
                Vec::new(),
                None,
            ) {
                Err(InterpError::StatelessBifDispatchRequested { request }) => request,
                _ => panic!("the original operand holder is admitted"),
            };
            process.prepare_resident_stateless_bif(&request).unwrap();
            process
                .materialized_inline_process_bif_call(index, ResidentStatelessBifSite::Bif, 1)
                .unwrap()
        } else {
            process
                .prepare_direct_process_bif_call(
                    index,
                    ResidentStatelessBifSite::Bif,
                    Register::X(0),
                    Label::NO_FAIL,
                    false,
                    owner,
                    1,
                )
                .unwrap()
        };
        let leased = Arc::new(AtomicBool::new(false));
        let dropped_in_lease = Arc::new(AtomicBool::new(false));
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = dreamvm_term::ResourceRef::from_erased(
            Arc::new(SourceDrop {
                leased: Arc::clone(&leased),
                dropped_in_lease: Arc::clone(&dropped_in_lease),
                drops: Arc::clone(&drops),
            }),
            "abandoned_spawn_source",
        );
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.resource(resource)?;
            builder.select_result(value)
        })
        .unwrap();
        let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            &activation.lease,
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let mut state = dreamvm_process::ProcessTable::new_with_runtime_limits_in_term_domain(
            Arc::clone(&atoms),
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
            dreamvm_process::ProcessLimit::DEFAULT,
            domain,
            activation._term_owner.acquire_scheduler_lease().unwrap(),
        );
        let reference = state.mint_ref();
        state.queue_dist_spawn_request(dreamvm_process::PendingDistSpawnRequest {
            target_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            connection_epoch: None,
            from: pid.clone(),
            group_leader: pid.clone(),
            module: erly_symbols::Atom::known("erlang"),
            function: erly_symbols::Atom::known("apply"),
            arity: 0,
            args: source,
            request_ref: reference.clone(),
            options: OwnedTerm::portable_nil(),
            trace_token: None,
        });
        let retirement = state
            .prepare_dist_spawn_abandon_retirement(&pid, &reference)
            .unwrap();
        let retired = heap.with_term_scope(|_| {
            leased.store(true, Ordering::SeqCst);
            process
                .prepare_dist_spawn_abandon_retirement(&call)
                .unwrap();
            process.retain_dist_spawn_abandon_retirement(&call, retirement);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                process.with_dist_spawn_abandon_retirement(&call, |retirement| {
                    assert!(
                        state.withdraw_dist_spawn_abandon_requests(&pid, &reference, retirement)
                    );
                    panic!("after original source withdrawal");
                });
            }));
            assert!(result.is_err());
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            process
                .clear_materialized_process_bif_holder(&call)
                .unwrap();
            let retired = process
                .take_resident_code_mutation_retirement()
                .expect("original sources remain in postlease custody");
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            leased.store(false, Ordering::SeqCst);
            retired
        });
        retired.retire().unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!dropped_in_lease.load(Ordering::SeqCst));
    }
}

#[test]
fn rootless_return_atom_direct_completion_and_replay_via_real_beam() {
    use dreamvm_term::PreparedTermBuildPlan;

    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();

    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }

    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            domain.clone(),
        )
        .expect("qualified test VM registry"),
    );
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));

    let portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("bif_reduction_cost"),
        &bifs,
    );
    let name = portable.module_name().clone();
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let providers = ProcessBifTable::new();

    let mut run_case = |function: &str,
                        setup_args: &dyn Fn(
        &mut dreamvm_gc::ProcessHeap,
        &dreamvm_term::SchedulerTermLease,
        &mut Process,
    )| {
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 256).unwrap();
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope)
        });
        process.ip = module
            .module()
            .resolve_function(&erly_symbols::Atom::known(function), 2)
            .unwrap();
        process.seed_activated_dispatch_module(&module);
        process.fcalls = 4_000;
        setup_args(&mut heap, &activation.lease, &mut process);

        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
                .with_preemptible(false);
            let result = dispatcher
                .run_slot(false)
                .map_err(|DispatchStop| dispatcher.take_stop_error())
                .unwrap_or_else(|err| panic!("real fixture `{function}` failed: {err:?}"));
            assert!(dispatcher.process.gates.resident_stateless_bif().is_none());
            let mut observed_atom = None;
            let mut observed_tuple_tag = None;
            terms
                .with_term_ref(result, &mut |term| {
                    if let Ok(Some(atom)) = term.as_atom() {
                        observed_atom = Some(atom.as_str().to_owned());
                    } else if let Ok(Some(tag)) = term.with_tuple_element(0, |el| {
                        el.as_atom().ok().flatten().map(|a| a.as_str().to_owned())
                    }) {
                        observed_tuple_tag = tag;
                    }
                })
                .unwrap();
            (
                observed_atom,
                observed_tuple_tag,
                dispatcher.test_inline_stateless_bif_invocations,
                dispatcher.test_inline_stateless_bif_direct_completions,
                4_000 - dispatcher.process.fcalls,
            )
        })
    };

    let build_int_list = |heap: &mut dreamvm_gc::ProcessHeap,
                          lease: &dreamvm_term::SchedulerTermLease,
                          process: &mut Process,
                          key: i64,
                          len: usize| {
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let mut list = builder.nil()?;
            for i in (0..len).rev() {
                let elem = builder.small(i as i64)?;
                list = builder.cons(elem, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        heap.with_term_scope(|scope| {
            process.x_regs[0] = scope.small(key).unwrap();
        });
        let built = heap.with_term_scope(|mut scope| {
            let root_map =
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap();
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
        });
        built.publish_into(&mut process.x_regs[1]);
    };

    // Non-tail CallExt to lists:member/2 (> 32 elements so Inline::ListsMember2 declines)
    // settles ReturnAtom(true) via Direct rootless completion.
    let (atom, _, invocations, direct, spent) =
        run_case("member_catch", &|heap, lease, process| {
            build_int_list(heap, lease, process, 63, 64);
        });
    assert_eq!(atom.as_deref(), Some("unexpected_success"));
    assert_eq!(invocations, 1);
    assert_eq!(direct, 1);
    assert!(spent >= 4);

    // Tail CallExtOnly to lists:member/2 settles ReturnAtom(false) via Replay arm
    // (CallExtOnly uses the ordinary rooted cohort, not rootless inline_admission).
    let (atom, _, invocations, direct, _) = run_case("member_tail", &|heap, lease, process| {
        build_int_list(heap, lease, process, 999, 40);
    });
    assert_eq!(atom.as_deref(), Some("false"));
    assert_eq!(invocations, 0);
    assert_eq!(direct, 0);

    // Non-tail CallExt to lists:keymember/3 with lossy small_key_float settles ReturnAtom(true)
    // via Direct rootless completion.
    let (atom, _, invocations, direct, _) = run_case("keymember_catch", &|heap, lease, process| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let flt = builder.float(9_007_199_254_740_992.0)?;
            let val = builder.atom(erly_symbols::Atom::known("ok"))?;
            let tup = builder.tuple(&[flt, val])?;
            let nil = builder.nil()?;
            let list = builder.cons(tup, nil)?;
            builder.select_result(list)
        })
        .unwrap();
        heap.with_term_scope(|scope| {
            process.x_regs[0] = scope.small(9_007_199_254_740_993).unwrap();
        });
        let built = heap.with_term_scope(|mut scope| {
            let root_map =
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap();
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
        });
        built.publish_into(&mut process.x_regs[1]);
    });
    assert_eq!(atom.as_deref(), Some("unexpected_success"));
    assert_eq!(invocations, 1);
    assert_eq!(direct, 1);

    // Tail CallExtOnly to lists:keysearch/3 returns {value, {1.0, found}} synchronously.
    let (_, tag, invocations, direct, _) = run_case("keysearch_tail", &|heap, lease, process| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let flt = builder.float(1.0)?;
            let val = builder.atom(erly_symbols::Atom::known("found"))?;
            let tup = builder.tuple(&[flt, val])?;
            let nil = builder.nil()?;
            let list = builder.cons(tup, nil)?;
            builder.select_result(list)
        })
        .unwrap();
        heap.with_term_scope(|scope| {
            process.x_regs[0] = scope.small(1).unwrap();
        });
        let built = heap.with_term_scope(|mut scope| {
            let root_map =
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap();
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
        });
        built.publish_into(&mut process.x_regs[1]);
    });
    assert_eq!(tag.as_deref(), Some("value"));
    assert_eq!(invocations, 0);
    assert_eq!(direct, 0);
}

#[test]
fn bounded_sync_length_and_list_search_boundaries_in_interp() {
    use dreamvm_term::PreparedTermBuildPlan;

    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();

    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            dreamvm_bif_erlang::restore_current_vm(self.0.take());
        }
    }

    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            domain.clone(),
        )
        .expect("qualified test VM registry"),
    );
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));

    let length_portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("fairness_length"),
        &bifs,
    );
    let length_name = length_portable.module_name().clone();
    let length_module = activation.publish(
        Arc::new(length_portable),
        dreamvm_loader::LoadedModuleInfo {
            name: length_name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let lists_portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("bif_reduction_cost"),
        &bifs,
    );
    let lists_name = lists_portable.module_name().clone();
    let lists_module = activation.publish(
        Arc::new(lists_portable),
        dreamvm_loader::LoadedModuleInfo {
            name: lists_name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let providers = ProcessBifTable::new();

    let publish_arg = |heap: &mut dreamvm_gc::ProcessHeap,
                       process: &mut Process,
                       plan: PreparedTermBuildPlan,
                       slot: usize| {
        let built = heap.with_term_scope(|mut scope| {
            let root_map =
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap();
            scope
                .prepare_term_build(
                    &activation.lease,
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
        });
        built.publish_into(&mut process.x_regs[slot]);
    };

    // 1. erlang:length/1 on 100-element proper list (> 63 inline cap) finishes synchronously
    //    inside bif_length_selected and charges 100 / 16 = 6 reductions.
    {
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 128).unwrap();
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope)
        });
        process.ip = length_module
            .module()
            .resolve_function(&erly_symbols::Atom::known("measure"), 1)
            .unwrap();
        process.seed_activated_dispatch_module(&length_module);
        process.fcalls = 4_000;
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut list = builder.nil()?;
            for i in (0..100).rev() {
                let elem = builder.small(i)?;
                list = builder.cons(elem, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        publish_arg(&mut heap, &mut process, plan, 0);

        let result = heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            let mut dispatcher =
                test_dispatcher(&mut process, &length_module, &bifs, Some(&mut context))
                    .with_preemptible(false);
            let word = dispatcher
                .run_slot(false)
                .expect("100-element length/1 completes synchronously");
            assert!(!dispatcher.process.has_resident_yielding_bif());
            let mut observed = None;
            terms
                .with_term_ref(word, &mut |t| observed = t.as_small())
                .unwrap();
            (observed, 4_000 - dispatcher.process.fcalls)
        });
        assert_eq!(result.0, Some(100));
        assert_eq!(result.1, 7); // 6 length reductions + Return
    }

    // 2. erlang:length/1 on improper list falls back to YieldingBifStart with trap_arity = 3.
    {
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 128).unwrap();
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(2, 0).unwrap(), scope)
        });
        process.ip = length_module
            .module()
            .resolve_function(&erly_symbols::Atom::known("improper"), 1)
            .unwrap();
        process.seed_activated_dispatch_module(&length_module);
        process.fcalls = 4_000;
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut list = builder.atom(erly_symbols::Atom::known("tail"))?;
            for i in (0..70).rev() {
                let elem = builder.small(i)?;
                list = builder.cons(elem, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        publish_arg(&mut heap, &mut process, plan, 0);

        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            let mut dispatcher =
                test_dispatcher(&mut process, &length_module, &bifs, Some(&mut context))
                    .with_preemptible(false);
            let err = dispatcher
                .run_slot(false)
                .map_err(|DispatchStop| dispatcher.take_stop_error())
                .expect_err("improper length/1 must yield to erlang:length/3 continuation");
            assert!(
                matches!(err, InterpError::ResidentYieldingBifReady),
                "expected ResidentYieldingBifReady for `improper`, got {err:?}"
            );
            let yielding = dispatcher
                .process
                .yielding_bif
                .as_ref()
                .expect("yielding length continuation installed");
            let origin = yielding
                .origin
                .as_ref()
                .expect("length continuation retains origin");
            let entry = bifs
                .entry_view(origin.bif)
                .expect("registered length entry");
            assert_eq!(entry.function, "length");
            assert_eq!(origin.trap_arity, Some(3));
        });
    }

    // 3. > 1,024-cell lists fall back to ResidentYieldingBifReady for length/1, member/2, keyfind/3.
    for (func, is_length) in [
        ("measure", true),
        ("member_tail", false),
        ("keyfind_tail", false),
    ] {
        let target_module = if is_length {
            &length_module
        } else {
            &lists_module
        };
        let arity = if is_length { 1 } else { 2 };
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 256).unwrap();
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(3, 0).unwrap(), scope)
        });
        process.ip = target_module
            .module()
            .resolve_function(&erly_symbols::Atom::known(func), arity)
            .unwrap();
        process.seed_activated_dispatch_module(target_module);
        process.fcalls = 4_000;
        let is_keyfind = func == "keyfind_tail";
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let mut list = builder.nil()?;
            for i in (0..1_025).rev() {
                let elem = if is_keyfind {
                    let k = builder.small(i)?;
                    builder.tuple(&[k])?
                } else {
                    builder.small(i)?
                };
                list = builder.cons(elem, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        if is_length {
            publish_arg(&mut heap, &mut process, plan, 0);
        } else {
            heap.with_term_scope(|scope| {
                process.x_regs[0] = scope.small(2_000).unwrap();
            });
            publish_arg(&mut heap, &mut process, plan, 1);
        }

        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            let mut dispatcher =
                test_dispatcher(&mut process, target_module, &bifs, Some(&mut context))
                    .with_preemptible(false);
            let err = dispatcher
                .run_slot(false)
                .map_err(|DispatchStop| dispatcher.take_stop_error())
                .expect_err("over-1024 list must fall back to yielding continuation");
            assert!(
                matches!(err, InterpError::ResidentYieldingBifReady),
                "expected ResidentYieldingBifReady for `improper`, got {err:?}"
            );
            assert!(dispatcher.process.has_resident_yielding_bif());
        });
    }
}

#[test]
fn test_tail_called_erlang_send_in_turn_completion() {
    struct TestFittingEffects;

    impl dreamvm_process::FittingOwnerLocalEffects<dreamvm_process::ProcessTable>
        for TestFittingEffects
    {
        fn consume(
            &mut self,
            _context: &mut dreamvm_process::ProcessTable,
            _current: &mut dreamvm_process::Process,
            _source: &mut dreamvm_gc::ProcessTermScope<'_>,
            _sender: &dreamvm_term::Pid,
            effect: dreamvm_process::FittingOwnerLocalEffect<'_>,
        ) -> dreamvm_process::FittingOwnerLocalEffectResult {
            if let dreamvm_process::FittingOwnerLocalEffect::Send { copy_debit, .. } = effect {
                *copy_debit = Some(0);
            }
            dreamvm_process::FittingOwnerLocalEffectResult::Published
        }

        fn native_quiet_has_pending(&self) -> bool {
            false
        }
    }

    let atoms = Arc::new(make_atom_table());
    let _ = atoms.intern("ok").unwrap();
    let _ = atoms.intern("noconnect").unwrap();
    let bifs = BifTable::new();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut table = ProcessTable::new_in_domain(Arc::clone(&atoms), domain.clone());
    let lease = table.term_domain_lease();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).expect("same VM heap");

    let mut admission_sender = table
        .reserve_direct_process(dreamvm_process::SpawnOpts::default())
        .expect("sender admission");
    let sender_pid = admission_sender.pid().clone();
    let mut process = admission_sender
        .with_initial_term_scope(|scope| Process::new_in_term_scope(sender_pid.clone(), scope));
    admission_sender.publish(&mut table);

    let mut admission_receiver = table
        .reserve_direct_process(dreamvm_process::SpawnOpts::default())
        .expect("receiver admission");
    let receiver_pid = admission_receiver.pid().clone();
    let _receiver_proc = admission_receiver
        .with_initial_term_scope(|scope| Process::new_in_term_scope(receiver_pid.clone(), scope));
    admission_receiver.publish(&mut table);

    let sender_key = table.local_pid_key(&sender_pid).unwrap();
    let mut resident_proc = dreamvm_process::Process::new_in_term_domain(
        domain.clone(),
        sender_pid.clone(),
        dreamvm_process::SpawnOpts::default(),
        table.term_domain_lease(),
    )
    .expect("test resident process")
    .into_process();
    let callbacks = dreamvm_process::ProcessTable::resident_callbacks_for_test();

    let vm = Arc::new(dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock"));
    let providers = ProcessBifTable::new();
    let module = minimal_module(vec![Instruction::Return]);

    // Test 1: tail-called erlang:send/2 completing in-turn with exact reductions and return value
    heap.with_term_scope(|mut scope| {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let pid_val = builder.pid(receiver_pid.clone())?;
            builder.select_result(pid_val)
        })
        .unwrap();
        let commit = scope
            .prepare_term_build(
                table.term_domain_lease(),
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |atom: erly_symbols::Atom| {
                    Ok::<_, core::convert::Infallible>(atoms.intern(atom.as_str()).unwrap())
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        commit.into_parts().0.publish_into(&mut process.x_regs[0]);
        let msg_word = scope.small(42).unwrap();
        process.x_regs[1] = msg_word;

        process.push_return_frame(ReturnFrame {
            return_ip: 77,
            return_module: None,
            caller_y_top: 0,
            caller_stack_words: 0,
            return_attachment: None,
            retained_y_ceiling: 0,
            native_caller: None,
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_caller: false,
        });

        process.fcalls = 4_000;
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let mut consumer = TestFittingEffects;
        let services = table.process_services();
        let current = dreamvm_process::CurrentResident::new(
            &sender_pid,
            &sender_key,
            table.identity_domain(),
            &mut resident_proc,
        );
        let mut backend = dreamvm_process::ResidentCallbackBackend::with_fitting_effects(
            &mut table,
            &callbacks,
            &mut consumer,
        );
        let resident_ops =
            dreamvm_process::ResidentOps::bind_callbacks_fitting(&mut backend, current, &terms);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut ctx = ProcessBifCtx::for_test_with_resident_ops(
            resident_ops,
            &providers,
            &atoms,
            &bif_services,
            services,
            Some(&terms),
        );
        ctx.vm_registries = Some(&vm);
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut ctx));

        let res =
            dispatcher.try_intercept_send("erlang", "send", 2, 2, true, DispatchSite::CallExtOnly);
        assert!(matches!(res, Some(Ok(DispatchStep::Continue))));
        assert_eq!(dispatcher.process.ip, 77);
        assert_eq!(dispatcher.process.x_regs[0], msg_word);
        assert!(!dispatcher.process.direct_tail_return_pending);
    });

    // Test 2: tail-called erlang:send/3 ([noconnect]) completing in-turn with ok return value
    heap.with_term_scope(|mut scope| {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let pid_val = builder.pid(receiver_pid.clone())?;
            builder.select_result(pid_val)
        })
        .unwrap();
        let commit = scope
            .prepare_term_build(
                table.term_domain_lease(),
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |atom: erly_symbols::Atom| {
                    Ok::<_, core::convert::Infallible>(atoms.intern(atom.as_str()).unwrap())
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        commit.into_parts().0.publish_into(&mut process.x_regs[0]);
        let msg_word = scope.small(99).unwrap();
        process.x_regs[1] = msg_word;

        // X2: [noconnect]
        let opt_plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let opt = builder.atom(erly_symbols::Atom::known("noconnect"))?;
            let tail = builder.nil()?;
            let list = builder.cons(opt, tail)?;
            builder.select_result(list)
        })
        .unwrap();
        let commit_opt = scope
            .prepare_term_build(
                table.term_domain_lease(),
                opt_plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |atom: erly_symbols::Atom| {
                    Ok::<_, core::convert::Infallible>(atoms.intern(atom.as_str()).unwrap())
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        commit_opt
            .into_parts()
            .0
            .publish_into(&mut process.x_regs[2]);

        process.push_return_frame(ReturnFrame {
            return_ip: 88,
            return_module: None,
            caller_y_top: 0,
            caller_stack_words: 0,
            return_attachment: None,
            retained_y_ceiling: 0,
            native_caller: None,
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_caller: false,
        });

        process.fcalls = 4_000;
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let mut consumer = TestFittingEffects;
        let services = table.process_services();
        let current = dreamvm_process::CurrentResident::new(
            &sender_pid,
            &sender_key,
            table.identity_domain(),
            &mut resident_proc,
        );
        let mut backend = dreamvm_process::ResidentCallbackBackend::with_fitting_effects(
            &mut table,
            &callbacks,
            &mut consumer,
        );
        let resident_ops =
            dreamvm_process::ResidentOps::bind_callbacks_fitting(&mut backend, current, &terms);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut ctx = ProcessBifCtx::for_test_with_resident_ops(
            resident_ops,
            &providers,
            &atoms,
            &bif_services,
            services,
            Some(&terms),
        );
        ctx.vm_registries = Some(&vm);
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut ctx));

        let res =
            dispatcher.try_intercept_send("erlang", "send", 3, 3, true, DispatchSite::CallExtOnly);
        assert!(matches!(res, Some(Ok(DispatchStep::Continue))));
        assert_eq!(dispatcher.process.ip, 88);
        let ok_atom = atoms.existing("ok").unwrap();
        let ok_word = terms.atom_word(&ok_atom).unwrap();
        assert_eq!(dispatcher.process.x_regs[0], ok_word);
        assert!(!dispatcher.process.direct_tail_return_pending);
    });

    // Test 3: tail-called erlang:send/2 with APPLY_FUN_RETURN_SENTINEL (top-level closure return) -> Halt
    heap.with_term_scope(|mut scope| {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let pid_val = builder.pid(receiver_pid.clone())?;
            builder.select_result(pid_val)
        })
        .unwrap();
        let commit = scope
            .prepare_term_build(
                table.term_domain_lease(),
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |atom: erly_symbols::Atom| {
                    Ok::<_, core::convert::Infallible>(atoms.intern(atom.as_str()).unwrap())
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        commit.into_parts().0.publish_into(&mut process.x_regs[0]);
        let msg_word = scope.small(12345).unwrap();
        process.x_regs[1] = msg_word;

        process.push_return_frame(ReturnFrame {
            return_ip: APPLY_FUN_RETURN_SENTINEL,
            return_module: None,
            caller_y_top: 0,
            caller_stack_words: 0,
            return_attachment: None,
            retained_y_ceiling: 0,
            native_caller: None,
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_caller: false,
        });

        process.fcalls = 4_000;
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let mut consumer = TestFittingEffects;
        let services = table.process_services();
        let current = dreamvm_process::CurrentResident::new(
            &sender_pid,
            &sender_key,
            table.identity_domain(),
            &mut resident_proc,
        );
        let mut backend = dreamvm_process::ResidentCallbackBackend::with_fitting_effects(
            &mut table,
            &callbacks,
            &mut consumer,
        );
        let resident_ops =
            dreamvm_process::ResidentOps::bind_callbacks_fitting(&mut backend, current, &terms);
        let bif_services = crate::resident::lexical::TestBifServices::new();
        let mut ctx = ProcessBifCtx::for_test_with_resident_ops(
            resident_ops,
            &providers,
            &atoms,
            &bif_services,
            services,
            Some(&terms),
        );
        ctx.vm_registries = Some(&vm);
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut ctx));

        let res =
            dispatcher.try_intercept_send("erlang", "send", 2, 2, true, DispatchSite::CallExtOnly);
        assert!(matches!(res, Some(Ok(DispatchStep::Halt))));
        assert_eq!(dispatcher.process.x_regs[0], msg_word);
        assert!(!dispatcher.process.direct_tail_return_pending);
    });
}

#[test]
fn inline_lists_reverse_2_handles_single_pass_bounds_and_fallbacks() {
    struct RegistryRestore(Option<Arc<dreamvm_bif_erlang::VmRegistries>>);
    impl Drop for RegistryRestore {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                dreamvm_bif_erlang::set_current_vm(prev);
            }
        }
    }

    let _restore = RegistryRestore(dreamvm_bif_erlang::snapshot_current_vm());
    let atoms = Arc::new(make_atom_table());
    let bifs = BifTable::new();
    let bif_ref = bifs.lookup("lists", "reverse", 2).expect("lists:reverse/2");
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let vm = Arc::new(
        dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
            Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
            domain.clone(),
        )
        .expect("qualified test VM registry"),
    );
    dreamvm_bif_erlang::set_current_vm(Arc::clone(&vm));

    let portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("bif_reduction_cost"),
        &bifs,
    );
    let name = portable.module_name().clone();
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name,
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let providers = ProcessBifTable::new();

    let mut run_reverse = |elements: &[i64],
                           source_improper_tail: Option<i64>,
                           raw_non_list: Option<i64>,
                           tail_small: i64|
     -> (Option<DispatchStep>, Vec<i64>, Option<i64>) {
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 512).unwrap();
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope)
        });
        process.seed_activated_dispatch_module(&module);
        process.fcalls = 4_000;
        process.push_return_frame(ReturnFrame {
            return_ip: 77,
            return_module: None,
            caller_y_top: 0,
            caller_stack_words: 0,
            return_attachment: None,
            retained_y_ceiling: 0,
            native_caller: None,
            #[cfg(feature = "scoped-transaction-jit")]
            transaction_caller: false,
        });

        let list_word = if let Some(raw) = raw_non_list {
            heap.with_term_scope(|scope| scope.small(raw).unwrap())
        } else {
            let elems = elements.to_vec();
            let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
                let mut list = match source_improper_tail {
                    Some(tail) => builder.small(tail)?,
                    None => builder.nil()?,
                };
                for value in elems.into_iter().rev() {
                    let head = builder.small(value)?;
                    list = builder.cons(head, list)?;
                }
                builder.select_result(list)
            })
            .unwrap();
            let mut out = process.nil_word;
            heap.with_term_scope(|mut scope| {
                let built = scope
                    .prepare_term_build(
                        &activation.lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |atom: erly_symbols::Atom| {
                            Ok::<_, core::convert::Infallible>(atoms.intern(atom.as_str()).unwrap())
                        },
                        |_| {
                            Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(
                                0,
                            ))
                        },
                    )
                    .unwrap()
                    .build()
                    .unwrap()
                    .into_parts()
                    .0;
                built.publish_into(&mut out);
            });
            out
        };
        process.x_regs[0] = list_word;
        process.x_regs[1] = heap.with_term_scope(|scope| scope.small(tail_small).unwrap());
        let lifecycle = InterpreterExecutionRootLifecycle::Running {
            x_extent: 2,
            y_extent: process.y_stack.len(),
        };
        let root_count: usize = process
            .execution_root_counts(lifecycle, false)
            .counts
            .iter()
            .sum();
        heap.collect_with_region_root_inventory(
            &activation.lease,
            dreamvm_term::RegionSetCollectionKind::Full,
            |admission| {
                let mut roots = dreamvm_gc::Rootset::with_capacity(root_count);
                process.visit_execution_roots_mut(
                    lifecycle,
                    |_, root| {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    },
                    |_, _, _, _, _| unreachable!(),
                    |_, _, _, _| unreachable!(),
                    |_, _, _, _| unreachable!(),
                    |_, _, _, _, _| unreachable!(),
                    |_, _, _, _, _, _| unreachable!(),
                );
                Ok::<_, core::convert::Infallible>((
                    roots,
                    dreamvm_gc::ProcessRegionPostCollection::none(),
                ))
            },
        )
        .unwrap();

        heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let bif_services = crate::resident::lexical::TestBifServices::new();
            let mut context =
                ProcessBifCtx::for_test(&mut table, &providers, &atoms, &bif_services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context))
                .with_preemptible(false);
            let step = dispatcher
                .try_dispatch_inline_static_bif_call(
                    bif_ref,
                    dreamvm_bif_erlang::SelectedInlineStatelessBif::ListsReverse2,
                    2,
                    ResidentStatelessBifSite::CallExtOnly,
                    true,
                )
                .expect("inline lists:reverse/2 should not trap error");

            let mut out_elems = Vec::new();
            let mut out_tail = None;
            if step.is_some() {
                let mut cursor = dispatcher.process.x_regs[0];
                loop {
                    let mut done = None;
                    terms
                        .with_term_ref(cursor, &mut |term| {
                            if term.is_nil() {
                                done = Some(None);
                            } else if let Some(small) = term.as_small() {
                                done = Some(Some(small));
                            }
                        })
                        .unwrap();
                    if let Some(maybe_tail) = done {
                        out_tail = maybe_tail;
                        break;
                    }
                    let mut head_slot = dispatcher.process.nil_word;
                    match terms
                        .project_list_cell_into(&mut cursor, &mut head_slot)
                        .unwrap()
                    {
                        dreamvm_term::RegionSetResidentListCell::Cons => {
                            terms
                                .with_term_ref(head_slot, &mut |h| {
                                    out_elems.push(h.as_small().unwrap());
                                })
                                .unwrap();
                        }
                        dreamvm_term::RegionSetResidentListCell::Nil
                        | dreamvm_term::RegionSetResidentListCell::Improper => break,
                    }
                }
            }
            (step, out_elems, out_tail)
        })
    };

    // Empty list returns tail directly.
    let (step, elems, tail) = run_reverse(&[], None, None, 99);
    assert!(matches!(step, Some(DispatchStep::Continue)));
    assert!(elems.is_empty());
    assert_eq!(tail, Some(99));

    // Short proper list with non-nil tail.
    let (step, elems, tail) = run_reverse(&[1, 2, 3], None, None, 99);
    assert!(matches!(step, Some(DispatchStep::Continue)));
    assert_eq!(elems, vec![3, 2, 1]);
    assert_eq!(tail, Some(99));

    // Boundary: 39 cells executes synchronously via inline path.
    let bound39: Vec<i64> = (0..39).collect();
    let (step, elems, tail) = run_reverse(&bound39, None, None, 777);
    assert!(matches!(step, Some(DispatchStep::Continue)));
    assert_eq!(elems, (0..39).rev().collect::<Vec<_>>());
    assert_eq!(tail, Some(777));

    // Fallback: 40 cells declines cleanly to standard yielding BIF dispatch.
    let over40: Vec<i64> = (0..40).collect();
    let (step, _, _) = run_reverse(&over40, None, None, 777);
    assert!(step.is_none());

    // Fallback: improper list declines cleanly so standard BIF raises badarg.
    let (step, _, _) = run_reverse(&[1, 2], Some(3), None, 777);
    assert!(step.is_none());

    // Fallback: non-list declines cleanly so standard BIF raises badarg.
    let (step, _, _) = run_reverse(&[], None, Some(42), 777);
    assert!(step.is_none());
}

#[cfg(target_pointer_width = "64")]
fn warm_young_cursor_test_heap(
    heap: &mut dreamvm_gc::ProcessHeap,
    lease: &dreamvm_term::SchedulerTermLease,
) {
    heap.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let nil = builder.nil()?;
            let mut list = nil;
            for _ in 0..128 {
                list = builder.cons(nil, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        drop(
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap(),
        );
    });
    heap.collect_with_region_root_inventory(
        lease,
        dreamvm_term::RegionSetCollectionKind::Full,
        |_| {
            Ok::<_, core::convert::Infallible>((
                dreamvm_gc::Rootset::with_capacity(0),
                dreamvm_gc::ProcessRegionPostCollection::none(),
            ))
        },
    )
    .unwrap();
}

struct DirectProcessCursorProbe {
    cells: usize,
}

#[cfg(target_pointer_width = "64")]
#[test]
fn private_nif_young_cursor_replays_fits_and_retains_refusals() {
    use dreamvm_bif_traits::{
        BifCostMetadata, BifCostModel, BifRegistration, BifVisibility, NativeOutcome,
    };

    fn probe<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
        assert!(call.supports_young_cursor());
        match args
            .with_term_ref(0, |term| term.as_small())
            .unwrap()
            .unwrap()
        {
            0 => call.return_binary(args, vec![0x12; 128]).unwrap(),
            1 => call
                .return_binary_pair(args, vec![0x12; 128], vec![0x34; 9])
                .unwrap(),
            _ => NativeOutcome::NotHandled,
        }
    }

    // Reuse a real compiler-emitted nif_start with a stub body behind it.
    let name = "Elixir.PortedNif.Native";
    let mut bifs = BifTable::new();
    bifs.extend_entries([BifRegistration {
        module: name,
        function: "enabled",
        arity: 3,
        cost_model: BifCostModel::Constant(3),
        func: probe,
        cost_metadata: BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::PrivateNif,
        native_impl: "dreamvm-interp",
        origin: module_path!(),
    }]);
    let atoms = Arc::new(make_atom_table());
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes(name), &bifs);
    let (ip, bif) = portable
        .instructions
        .iter()
        .enumerate()
        .find_map(|(ip, instruction)| match instruction {
            Instruction::NifStartBifIntercept { bif, arity: 3 } => Some((ip, *bif)),
            _ => None,
        })
        .expect("the private registration lowers the real marker");
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name: Atom::known(name),
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let providers = ProcessBifTable::new();
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let services = crate::resident::lexical::TestBifServices::new();
    for (mode, fit) in [(0, true), (1, true), (0, false), (1, false), (2, true)] {
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&activation.lease).unwrap();
        if fit {
            warm_young_cursor_test_heap(&mut heap, &activation.lease);
        }
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope)
        });
        heap.with_term_scope(|mut scope| {
            process.ip = ip;
            process.fcalls = 100;
            process.push_plain_return_frame(0, None);
            let arg = dreamvm_term::execution_word_proof().small(mode).unwrap();
            process.x_regs[0] = arg;
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &services);
            context.term_context = Some(&terms);
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            let Err(InterpError::StatelessBifDispatchRequested { mut request }) =
                dispatcher.op_nif_start_bif_intercept(bif, 3)
            else {
                panic!("nif_start must prepare a stateless request");
            };
            let settlement = dispatcher
                .try_inline_stateless_bif_request(&mut request, true)
                .unwrap();
            assert_eq!(dispatcher.process.fcalls, 97);
            assert_eq!(dispatcher.process.ip, ip);
            assert_eq!(dispatcher.process.x_regs[0], arg);
            match settlement {
                InlineStatelessBifSettlement::Replay if fit && mode < 2 => {
                    assert!(matches!(
                        dispatcher.op_nif_start_bif_intercept(bif, 3),
                        Ok(DispatchStep::Continue)
                    ));
                    assert_eq!(dispatcher.process.ip, 0);
                    terms
                        .with_term_ref(dispatcher.process.x_regs[0], &mut |result| {
                            if mode == 0 {
                                assert_eq!(
                                    result.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                                    vec![0x12; 128]
                                );
                            } else {
                                assert_eq!(result.tuple_arity().unwrap(), Some(2));
                                for (index, expected) in
                                    [vec![0x12; 128], vec![0x34; 9]].into_iter().enumerate()
                                {
                                    result
                                        .with_tuple_element(index, |value| {
                                            assert_eq!(
                                                value
                                                    .copy_aligned_bitstring_bytes()
                                                    .unwrap()
                                                    .unwrap(),
                                                expected
                                            );
                                        })
                                        .unwrap()
                                        .unwrap();
                                }
                            }
                        })
                        .unwrap();
                }
                InlineStatelessBifSettlement::Pending(
                    ResidentStatelessBifInvocation::Synchronous {
                        terminal: ResidentStatelessBifStagedTerminal::ReturnYoungCursor(writer),
                        retained_pins,
                    },
                ) if !fit => {
                    assert!(retained_pins.is_empty());
                    assert!(matches!(
                        writer.into_fallback(),
                        dreamvm_bif_traits::NativeYoungCursorFallback::Build(_)
                    ));
                    assert_eq!(dispatcher.process.call_stack.len(), 1);
                }
                InlineStatelessBifSettlement::Pending(
                    ResidentStatelessBifInvocation::NotHandled,
                ) if mode == 2 => {
                    dispatcher.save_dispatch_module();
                    dispatcher
                        .process
                        .finish_resident_stateless_local_fallback(&request)
                        .unwrap();
                    assert_eq!(dispatcher.process.ip, ip + 1);
                    assert_eq!(dispatcher.process.call_stack.len(), 1);
                    assert_eq!(dispatcher.process.x_regs[0], arg);
                }
                _ => panic!("unexpected private NIF settlement for mode {mode}, fit {fit}"),
            }
        });
    }
}

impl dreamvm_bif_traits::NativeYoungCursorWriter for DirectProcessCursorProbe {
    fn capacity_hint(&self) -> (usize, usize) {
        (self.cells * 2, 0)
    }
    fn write(
        &mut self,
        context: &mut dreamvm_bif_traits::NativeYoungCursorContext<'_, '_>,
    ) -> Result<dreamvm_bif_traits::NativeYoungCursorOutcome, dreamvm_term::YoungAllocError> {
        let mut word = context.nil;
        for _ in 0..self.cells {
            word = context.cursor.alloc_cons(context.args[0], word)?;
        }
        Ok(dreamvm_bif_traits::NativeYoungCursorOutcome::Return {
            word,
            extra_reductions: if self.cells == 8 { 7 } else { 0 },
        })
    }
    fn into_fallback(self: Box<Self>) -> dreamvm_bif_traits::NativeYoungCursorFallback {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(self.cells as i64)?;
            let mut list = builder.nil()?;
            for _ in 0..self.cells {
                list = builder.cons(value, list)?;
            }
            builder.select_result(list)
        })
        .unwrap();
        dreamvm_bif_traits::NativeYoungCursorFallback::Build(plan)
    }
}

#[cfg(test)]
#[dreamvm_bif_macro::bif(
    module = "direct_cursor_probe",
    name = "list",
    arity = 1,
    cost = 3,
    wants_process = true
)]
fn direct_process_cursor_probe<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    assert!(
        call.supports_young_cursor(),
        "the direct process binding enables cursor results"
    );
    let cells = args
        .with_term_ref(0, |value| value.as_small())
        .unwrap()
        .unwrap() as usize;
    call.try_return_young_cursor(args, || Box::new(DirectProcessCursorProbe { cells }))
        .unwrap()
        .expect("the vacant direct backend accepts its writer")
}

#[cfg(target_pointer_width = "64")]
#[test]
fn direct_process_bif_young_cursor_fits_and_retains_build_after_capacity_miss() {
    let atoms = Arc::new(make_atom_table());
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("arith"), &bifs);
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name: Atom::known("arith"),
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let providers = ProcessBifTable::new();
    let index = providers
        .selected_index(providers.lookup("direct_cursor_probe", "list", 1).unwrap())
        .unwrap();
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    for (cells, tail) in [(8, false), (8, true), (600, false), (600, true)] {
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 512).unwrap();
        warm_young_cursor_test_heap(&mut heap, &activation.lease);
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope)
        });
        process.x_regs[0] = dreamvm_term::execution_word_proof().small(cells).unwrap();
        process.fcalls = 100;
        if tail {
            process.push_plain_return_frame(73, None);
        }
        let completion = heap.with_term_scope(|mut scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let services = crate::resident::lexical::TestBifServices::new();
            let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &services);
            context.term_context = Some(&terms);
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            let call = dispatcher
                .process
                .prepare_direct_process_bif_call(
                    index,
                    if tail {
                        ResidentStatelessBifSite::CallExtOnly
                    } else {
                        ResidentStatelessBifSite::CallExt
                    },
                    Register::X(0),
                    Label::NO_FAIL,
                    tail,
                    dispatcher.cur_module.owner().dispatch_borrow(),
                    1,
                )
                .unwrap();
            let result =
                dispatcher.dispatch_direct_process_bif_retaining_call(&mut Some(call), false, None);
            if cells == 8 {
                assert!(
                    matches!(result, Ok(DispatchStep::Continue)),
                    "direct result: {result:?}"
                );
                assert_eq!(dispatcher.process.ip, if tail { 73 } else { 1 });
                assert!(!dispatcher.process.direct_tail_return_pending);
                assert_eq!(dispatcher.process.fcalls, 90);
                assert!(dispatcher.process.take_process_bif_completion().is_none());
                dispatcher.save_dispatch_module();
                None
            } else {
                assert!(matches!(
                    result,
                    Err(InterpError::ProcessBifSettlementReady)
                ));
                dispatcher.save_dispatch_module();
                Some(dispatcher.process.take_process_bif_completion().unwrap())
            }
        });
        if let Some(completion) = completion {
            let ResidentStatelessBifInvocation::Synchronous {
                terminal:
                    ResidentStatelessBifStagedTerminal::ReturnBuild {
                        plan,
                        arguments,
                        pins,
                    },
                retained_pins,
            } = completion.invocation
            else {
                panic!("a capacity miss retains the original build recipe")
            };
            assert!(arguments.is_empty() && pins.is_empty() && retained_pins.is_empty());
            heap.collect_with_region_root_inventory(
                &activation.lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                |admission| {
                    let mut roots = dreamvm_gc::Rootset::with_capacity(1);
                    admission.admit(process.x_regs[0]).unwrap();
                    roots.push(&mut process.x_regs[0]);
                    Ok::<_, core::convert::Infallible>((
                        roots,
                        dreamvm_gc::ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap();
            heap.with_term_scope(|mut scope| {
                let built = scope
                    .prepare_term_build(
                        &activation.lease,
                        plan,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        |_| {
                            Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(
                                0,
                            ))
                        },
                    )
                    .unwrap()
                    .build()
                    .unwrap()
                    .into_parts()
                    .0;
                process
                    .finish_direct_process_bif_return_build(completion.call, built)
                    .unwrap();
            });
        }
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(process.x_regs[0], |value| {
                    assert_eq!(value.bounded_structural_len(1000).unwrap(), cells as u32);
                })
                .unwrap();
        });
    }
}

/// Real BEAM lowering supplies source provenance; refusal must leave the
/// original deallocation source and complete frame for canonical dispatch.
#[cfg(all(target_pointer_width = "64", not(feature = "scoped-transaction-jit")))]
#[test]
fn packed_call_last_and_call_ext_last_commit_frames_only_after_admission() {
    use dreamvm_code_server::PackedOpcode;
    let atoms = Arc::new(make_atom_table());
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let mut publish = |fixture: &str| {
        let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes(fixture), &bifs);
        let info = dreamvm_loader::LoadedModuleInfo {
            name: portable.module_name().clone(),
            md5: [0; 16],
            on_load: None,
        };
        activation.publish(Arc::new(portable), info, None)
    };
    let local = publish("bif_reduction_cost");
    let external = publish("convergence_hosted_application");
    let target = publish("convergence_mixed_target");
    let providers = ProcessBifTable::new();
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let vm = dreamvm_bif_erlang::VmRegistries::new().unwrap();
    for (module, opcode) in [
        (&local, PackedOpcode::CallLast),
        (&external, PackedOpcode::CallExtLast),
    ] {
        let (site, arity, dealloc, destination) = module
            .bytecode()
            .instructions()
            .iter()
            .enumerate()
            .filter(|(_, insn)| insn.opcode() == opcode)
            .find_map(|(site, insn)| {
                let (arity, dealloc, destination) = module.bytecode().call_last(insn.source())?;
                if dealloc != 2 || site == 0 {
                    return None;
                }
                if opcode == PackedOpcode::CallLast {
                    if module.bytecode().instructions()[site - 1].opcode() != PackedOpcode::MoveYX {
                        return None;
                    }
                } else {
                    let import = module.call_import_by_index(destination as usize)?;
                    let dest = import.import_target();
                    if module.atom(dest.module)?.atom().as_str() != "convergence_mixed_target"
                        || module.atom(dest.function)?.atom().as_str() != "nested_error_inner"
                    {
                        return None;
                    }
                }
                Some((site, arity, dealloc, destination))
            })
            .expect("the committed fixture contains the source-atomic tail pair");
        assert!(
            module
                .module()
                .is_source_atomic_tail_call_deallocation(site)
        );
        assert_eq!(
            module.bytecode().instructions()[site + 1].opcode(),
            if opcode == PackedOpcode::CallLast {
                PackedOpcode::CallOnly
            } else {
                PackedOpcode::CallExtOnly
            }
        );
        for admitted in [false, true] {
            let mut process = test_process(domain.mint_pid(1, 0).unwrap());
            let marker = dreamvm_term::execution_word_proof().small(71).unwrap();
            process.y_stack = vec![marker; usize::from(dealloc) + 2];
            process.y_top = process.y_stack.len();
            process.stack_words = usize::from(dealloc) + 4;
            process.x_regs[0] = marker;
            process.ip = site - 1;
            process.push_return_frame(ReturnFrame {
                return_ip: 73,
                return_module: None,
                caller_y_top: 2,
                caller_stack_words: 3,
                retained_y_ceiling: 2,
                return_attachment: None,
                native_caller: None,
                #[cfg(feature = "scoped-transaction-jit")]
                transaction_caller: false,
            });
            if opcode == PackedOpcode::CallLast && !admitted {
                process.save_calls_depth = Some(1);
            }
            if opcode == PackedOpcode::CallExtLast {
                let import = module.call_import_by_index(destination as usize).unwrap();
                import.record_route(if admitted { 1 } else { 0 });
            }
            let services = crate::resident::lexical::TestBifServices::new();
            let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &services);
            context.vm_registries = Some(&vm);
            context.code_server = Some(&activation.server);
            let mut dispatcher = test_dispatcher(&mut process, module, &bifs, Some(&mut context));
            if opcode == PackedOpcode::CallExtLast {
                module
                    .call_import_by_index(destination as usize)
                    .unwrap()
                    .record_native_resolution(dispatcher.process.code_load_epoch().load());
            }
            let mut borrow = dispatcher.cur_module.owner().dispatch_borrow();
            let mut ip = site - 1;
            let mut fcalls = 100;
            let mut steps = SLOT_STEP_CAP - 4;
            assert!(
                dispatcher
                    .run_turn(&mut borrow, &mut ip, &mut fcalls, &mut steps)
                    .unwrap()
            );
            if admitted {
                assert_eq!(
                    fcalls, 99,
                    "one call debit covers both original IR coordinates"
                );
                assert_eq!(steps, SLOT_STEP_CAP - 1);
                assert_eq!(dispatcher.process.y_top, 2);
                assert_eq!(dispatcher.process.stack_words, 3);
                assert_eq!(&dispatcher.process.y_stack[..2], &[marker, marker]);
                assert!(
                    dispatcher.process.y_stack[2..]
                        .iter()
                        .all(|word| *word == dispatcher.process.nil_word)
                );
                assert_eq!(dispatcher.process.call_stack.len(), 1);
                assert_eq!(dispatcher.process.call_stack[0].caller_y_top, 2);
                assert_eq!(dispatcher.process.call_stack[0].caller_stack_words, 3);
                if opcode == PackedOpcode::CallLast {
                    assert_eq!(ip, destination as usize);
                } else {
                    assert!(
                        dispatcher
                            .cur_module
                            .owner()
                            .activated_module()
                            .module()
                            .module_name()
                            == target.module().module_name()
                    );
                    assert_eq!(
                        ip,
                        target
                            .module()
                            .resolve_function(&Atom::known("nested_error_inner"), u32::from(arity))
                            .unwrap()
                    );
                }
            } else {
                assert_eq!(ip, site, "canonical execution resumes at Deallocate");
                assert_eq!(fcalls, 100);
                assert_eq!(dispatcher.process.y_top, usize::from(dealloc) + 2);
                assert_eq!(dispatcher.process.stack_words, usize::from(dealloc) + 4);
                assert!(
                    dispatcher
                        .process
                        .y_stack
                        .iter()
                        .all(|word| *word == marker)
                );
            }
        }
    }
}

#[cfg(all(target_pointer_width = "64", not(feature = "scoped-transaction-jit")))]
#[test]
fn packed_lists_reverse_real_import_preserves_reductions_and_fallback_source() {
    use dreamvm_code_server::PackedOpcode;
    let atoms = Arc::new(make_atom_table());
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let providers = ProcessBifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(
        dreamvm_test_fixtures::otp_fixture_bytes("lists").unwrap(),
        &bifs,
    );
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name: Atom::known("lists"),
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let (site, import, bif) = module
        .module()
        .instructions
        .iter()
        .enumerate()
        .find_map(|(site, instr)| {
            let Instruction::CallExtOnly { arity: 2, dest } = instr else {
                return None;
            };
            if module.module().atom(dest.function)?.as_str() != "reverse" {
                return None;
            }
            Some((site, module.call_import(dest)?, dest.bif_ref()?))
        })
        .unwrap();
    assert_eq!(
        module.bytecode().instructions()[site].opcode(),
        PackedOpcode::CallExtOnly
    );
    import.record_route(import_route::ImportRoute::Static(bif).encode());
    let vm = dreamvm_bif_erlang::VmRegistries::new().unwrap();
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    for (cells, improper) in [(0, false), (8, false), (39, false), (40, false), (8, true)] {
        let mut heap =
            dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 8192).unwrap();
        warm_young_cursor_test_heap(&mut heap, &activation.lease);
        let mut process = heap.with_term_scope(|scope| {
            Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope)
        });
        heap.with_term_scope(|mut scope| {
            let tail = scope.small(99).unwrap();
            let mut original = scope.nil();
            scope
                .with_young_built_term(cells * 2, 0, |cursor| {
                    let mut list = if improper { tail } else { process.nil_word };
                    for value in (0..cells).rev() {
                        let head = cursor.small(value as i64)?;
                        list = cursor.alloc_cons(head, list)?;
                    }
                    Ok(list)
                })
                .unwrap()
                .unwrap()
                .publish_into(&mut original);
            process.x_regs[0] = original;
            process.x_regs[1] = tail;
            process.ip = site - 1;
            process.push_plain_return_frame(73, None);
            let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
            let services = crate::resident::lexical::TestBifServices::new();
            let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &services);
            context.term_context = Some(&terms);
            context.vm_registries = Some(&vm);
            context.code_server = Some(&activation.server);
            let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
            let mut borrow = dispatcher.cur_module.owner().dispatch_borrow();
            let mut ip = site - 1;
            let mut fcalls = 100;
            let mut steps = SLOT_STEP_CAP - 3;
            assert!(
                dispatcher
                    .run_turn(&mut borrow, &mut ip, &mut fcalls, &mut steps)
                    .unwrap()
            );
            if cells == 40 || improper {
                assert_eq!(ip, site);
                assert_eq!(fcalls, 100);
                assert_eq!(dispatcher.process.x_regs[0], original);
                assert_eq!(dispatcher.process.call_stack.len(), 1);
            } else {
                assert_eq!(ip, 73);
                assert_eq!(
                    fcalls, 98,
                    "entry and light-BIF return each cost one reduction"
                );
                assert!(dispatcher.process.call_stack.is_empty());
                let mut list = dispatcher.process.x_regs[0];
                for expected in (0..cells).rev() {
                    let mut head = dispatcher.process.nil_word;
                    assert!(matches!(
                        terms.project_list_cell_into(&mut list, &mut head).unwrap(),
                        dreamvm_term::RegionSetResidentListCell::Cons
                    ));
                    terms
                        .with_term_ref(head, &mut |value| {
                            assert_eq!(value.as_small(), Some(expected as i64))
                        })
                        .unwrap();
                }
                assert_eq!(list, tail);
            }
        });
    }
}

#[cfg(all(target_pointer_width = "64", not(feature = "scoped-transaction-jit")))]
#[test]
fn packed_phash2_real_import_matches_pinned_otp() {
    use dreamvm_code_server::PackedOpcode;
    let atoms = Arc::new(make_atom_table());
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let providers = ProcessBifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(
        dreamvm_test_fixtures::fixture_bytes("bif_reduction_cost"),
        &bifs,
    );
    let info = dreamvm_loader::LoadedModuleInfo {
        name: portable.module_name().clone(),
        md5: [0; 16],
        on_load: None,
    };
    let module = activation.publish(Arc::new(portable), info, None);
    let (site, import, bif) = module
        .module()
        .instructions
        .iter()
        .enumerate()
        .find_map(|(site, instruction)| {
            let Instruction::CallExt { arity: 1, dest } = instruction else {
                return None;
            };
            if module.module().atom(dest.function)?.as_str() != "phash2" {
                return None;
            }
            Some((site, module.call_import(dest)?, dest.bif_ref()?))
        })
        .unwrap();
    assert_eq!(
        module.bytecode().instructions()[site].opcode(),
        PackedOpcode::CallExt
    );
    import.record_route(import_route::ImportRoute::Static(bif).encode());
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let vm = dreamvm_bif_erlang::VmRegistries::new().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&activation.lease).unwrap();
    warm_young_cursor_test_heap(&mut heap, &activation.lease);
    let mut process = heap
        .with_term_scope(|scope| Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope));
    process.x_regs[0] = dreamvm_term::execution_word_proof().small(42).unwrap();
    process.ip = site - 1;
    heap.with_term_scope(|mut scope| {
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let services = crate::resident::lexical::TestBifServices::new();
        let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &services);
        context.term_context = Some(&terms);
        context.vm_registries = Some(&vm);
        context.code_server = Some(&activation.server);
        let mut dispatcher = test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
        let mut borrow = dispatcher.cur_module.owner().dispatch_borrow();
        let mut ip = site - 1;
        let mut fcalls = 100;
        let mut steps = SLOT_STEP_CAP - 3;
        assert!(
            dispatcher
                .run_turn(&mut borrow, &mut ip, &mut fcalls, &mut steps)
                .unwrap()
        );
        assert_eq!(ip, site + 1);
        assert_eq!(fcalls, 99);
        // OTP 29.0.5: erlang:phash2(42).
        terms
            .with_term_ref(dispatcher.process.x_regs[0], &mut |value| {
                assert_eq!(value.as_small(), Some(30_328_728))
            })
            .unwrap();
    });
}

#[test]
fn packed_register_map_bifs_use_resident_hamt_and_preserve_fault_source() {
    use dreamvm_bif_erlang::{SelectedPackedBif2Kind, SelectedPackedInlineBif as Inline};
    use dreamvm_code_server::PackedOpcode;
    let atoms = Arc::new(make_atom_table());
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let providers = ProcessBifTable::new();
    let mut activation = TestCodeActivation::new(Arc::clone(&atoms));
    let domain = activation
        .server
        .lock()
        .unwrap()
        .vm_identity_domain()
        .clone();
    let portable = lower_test_module(dreamvm_test_fixtures::fixture_bytes("map_ops_test"), &bifs);
    let module = activation.publish(
        Arc::new(portable),
        dreamvm_loader::LoadedModuleInfo {
            name: Atom::known("map_ops_test"),
            md5: [0; 16],
            on_load: None,
        },
        None,
    );
    let mut table = ProcessTable::new_with_runtime_limits_in_term_domain(
        Arc::clone(&atoms),
        Arc::new(dreamvm_process::SpawnDefaultsStore::new()),
        Arc::new(dreamvm_process::PendingWorkDefaultsStore::new()),
        dreamvm_process::ProcessLimit::DEFAULT,
        domain.clone(),
        activation._term_owner.acquire_scheduler_lease().unwrap(),
    );
    let vm = dreamvm_bif_erlang::VmRegistries::new().unwrap();
    let mut heap =
        dreamvm_gc::ProcessHeap::with_capacity_in_term_domain(&activation.lease, 8192).unwrap();
    warm_young_cursor_test_heap(&mut heap, &activation.lease);
    let mut process = heap
        .with_term_scope(|scope| Process::new_in_term_scope(domain.mint_pid(1, 0).unwrap(), scope));
    let mut saw_compact = [false; 2];
    let mut saw_guard = [false; 2];
    heap.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut pairs = Vec::new();
            for key in 0..64 {
                pairs.push((builder.small(key)?, builder.small(key + 100)?));
            }
            let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
            builder.select_result(map)
        })
        .unwrap();
        let mut map_word = scope.nil();
        scope
            .prepare_term_build(
                &activation.lease,
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut map_word);
        let terms = dreamvm_process::ProcessTermContext::new(&mut scope);
        let services = crate::resident::lexical::TestBifServices::new();
        let mut context = ProcessBifCtx::for_test(&mut table, &providers, &atoms, &services);
        context.term_context = Some(&terms);
        context.vm_registries = Some(&vm);
        let proof = dreamvm_term::execution_word_proof();
        for (site, instruction) in module.module().instructions.iter().enumerate() {
            let Instruction::Bif2 {
                bif,
                a: Operand::Register(Register::X(key_reg)),
                b: Operand::Register(Register::X(map_reg)),
                dst: Register::X(dst),
                fail,
            } = instruction
            else {
                continue;
            };
            let Some(SelectedPackedBif2Kind::Inline(kind @ (Inline::IsMapKey2 | Inline::MapGet2))) =
                bifs.selected_packed_bif2_kind(*bif)
            else {
                continue;
            };
            let which = usize::from(kind == Inline::MapGet2);
            let guard = *fail != Label::NO_FAIL;
            let opcode = module.bytecode().instructions()[site].opcode();
            if guard {
                assert_eq!(opcode, PackedOpcode::Bif2);
                saw_guard[which] = true;
            } else {
                assert_eq!(opcode, PackedOpcode::Arithmetic2);
                saw_compact[which] = true;
            }
            for (key, nonmap) in [(31, false), (99, false), (31, true)] {
                let key_word = proof.small(key).unwrap();
                process.x_regs.resize(8, proof.nil());
                process.x_regs.fill(proof.nil());
                process.x_regs[usize::from(*key_reg)] = key_word;
                process.x_regs[usize::from(*map_reg)] = if nonmap {
                    proof.small(7).unwrap()
                } else {
                    map_word
                };
                process.ip = site;
                let original = process.x_regs.clone();
                let mut dispatcher =
                    test_dispatcher(&mut process, &module, &bifs, Some(&mut context));
                let mut borrow = dispatcher.cur_module.owner().dispatch_borrow();
                let mut ip = site;
                let mut fcalls = 100;
                let mut steps = SLOT_STEP_CAP - 2;
                let ran = dispatcher
                    .run_turn(&mut borrow, &mut ip, &mut fcalls, &mut steps)
                    .unwrap();
                if nonmap || (!guard && which == 1 && key == 99) {
                    // Canonical dispatch must still raise badmap/badkey at the
                    // original BIF, with both source arguments untouched.
                    assert!(!ran);
                    assert_eq!(ip, site);
                    assert_eq!(dispatcher.process.x_regs, original);
                    assert_eq!(fcalls, 100);
                } else {
                    assert!(ran, "register-key HAMT query must stay in the packed burst");
                    if guard && key == 99 && which == 1 {
                        assert_eq!(ip, *module.module().label_offsets.get(fail).unwrap());
                    } else {
                        assert_eq!(ip, site + 1);
                        let expected = if which == 1 {
                            proof.small(131).unwrap()
                        } else {
                            terms
                                .atom_word(
                                    &atoms
                                        .intern(if key == 31 { "true" } else { "false" })
                                        .unwrap(),
                                )
                                .unwrap()
                        };
                        assert_eq!(dispatcher.process.x_regs[usize::from(*dst)], expected);
                    }
                }
            }
        }
    });
    assert_eq!(saw_compact, [true; 2]);
    assert_eq!(saw_guard, [true; 2]);
}
