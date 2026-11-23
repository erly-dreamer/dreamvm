#![forbid(unsafe_code)]

//! CLI runtime execution adapter over [`CoreVm`] (`ADR 0048` single runtime authority).

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use dreamvm::{
    CoreExecOutcome, CoreJitBackend, CoreVm, CoreVmConfig, CoreVmError, PrevalidatedBootImage,
};
use std::sync::OnceLock;

static ACTIVE_BOOT_SNAPSHOT: OnceLock<&'static PrevalidatedBootImage> = OnceLock::new();

pub(crate) fn register_static_boot_snapshot(snapshot: &'static PrevalidatedBootImage) {
    let _ = ACTIVE_BOOT_SNAPSHOT.set(snapshot);
}
use dreamvm_core_actor::{CoreSubsystemHooks, PidSlotDirectory};
use dreamvm_core_code::{CodePath, CodeServer, RuntimeBundle};
use dreamvm_core_heap::etf_wire::VmIdentity;
use dreamvm_host_runtime::{AttachedVm, NativeChildAttachment, VmNativeChildren};
use dreamvm_node::{BootNode, NodeBringup, NodeVmHooks, NodeVmIdentity, NodeVmParts, PreparedNode};

use crate::daemon_cmd::DistBringup;
use crate::{
    EXIT_EXCEPTION, EXIT_INTERNAL, EXIT_LOAD_ERROR, EXIT_SUCCESS, EXIT_USAGE, RunTarget, daemon_cmd,
};

/// Execution tier selected for [`CoreVm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreEngineMode {
    /// Bytecode interpreter over `dreamvm-core-exec`.
    Interp,
    /// Tiered Cranelift W^X native JIT over `dreamvm-core-jit` + `dreamvm-core-exec`.
    Jit,
}

/// Returns the canonical execution tier for this target architecture.
pub(crate) const fn default_engine_mode() -> CoreEngineMode {
    if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        CoreEngineMode::Jit
    } else {
        CoreEngineMode::Interp
    }
}

struct CraneliftCoreJitBackend {
    engine: dreamvm_core_jit::SharedJitEngine,
}

impl CraneliftCoreJitBackend {
    fn new() -> Result<Self, String> {
        let engine = dreamvm_core_jit::SharedJitEngine::new(false).map_err(|e| e.to_string())?;
        Ok(Self { engine })
    }
}

impl CoreJitBackend for CraneliftCoreJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.engine
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(self
            .engine
            .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.engine.custom_beam_factory(reduction_budget))
    }
}

/// Capacity limits selected by `erl +P` and `+t`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CoreVmLimits {
    pub process: dreamvm_core_actor::ProcessLimit,
    pub atom: dreamvm_core_word::AtomLimit,
}

pub(crate) fn build_core_vm_configured(
    mode: CoreEngineMode,
    schedulers_total: usize,
    schedulers_online: usize,
    limits: CoreVmLimits,
    environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
) -> Result<CoreVm, String> {
    let total = schedulers_total.clamp(1, 1024);
    let online = schedulers_online.clamp(1, total);
    let cfg = CoreVmConfig {
        schedulers: total,
        multi_threaded: total > 1,
        max_turns: usize::MAX,
        unicode_stdio: dreamvm::host_locale_is_utf8(),
        seed: 0xC0DE_2905_2026,
        process_limit: limits.process,
        atom_limit: limits.atom,
        environment,
    };
    let mut vm = if let Some(&snapshot) = ACTIVE_BOOT_SNAPSHOT.get() {
        CoreVm::from_snapshot_with_config(snapshot, cfg)
            .map_err(|e| format!("failed to restore compiled boot snapshot: {e}"))?
    } else {
        CoreVm::with_config(cfg)
    };
    // The CLI's VM is the only one in its process, so it owns the OS signals.
    vm.claim_os_signals(daemon_cmd::undelivered_os_signal)
        .map_err(|e| format!("failed to claim OS signals: {e}"))?;
    // `dreamvm:spawn_native/2,3`; `install_core_vm_subsystems` attaches its Rust host.
    if vm
        .atoms()
        .lookup("dreamvm")
        .and_then(|a| vm.code_server().active_id_of(a))
        .is_none()
    {
        vm.load_bytes(dreamvm_host_runtime::DREAMVM_MODULE_BEAM, "dreamvm.beam")
            .map_err(|e| format!("failed to load the dreamvm support module: {e}"))?;
    }
    // `dreamvm_native:get_state/1,2`.
    for (mod_name, bytes, file_label) in [
        (
            "dreamvm_native",
            dreamvm_host_runtime::DREAMVM_NATIVE_MODULE_BEAM,
            "dreamvm_native.beam",
        ),
        (
            "dreamvm_debug",
            dreamvm_host_runtime::DREAMVM_DEBUG_MODULE_BEAM,
            "dreamvm_debug.beam",
        ),
        (
            "dreamvm_sim",
            dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM,
            "dreamvm_sim.beam",
        ),
    ] {
        if vm
            .atoms()
            .lookup(mod_name)
            .and_then(|a| vm.code_server().active_id_of(a))
            .is_none()
        {
            vm.load_bytes(bytes, file_label)
                .map_err(|e| format!("failed to load the {mod_name} support module: {e}"))?;
        }
    }
    vm.set_online_schedulers(online);
    vm.enable_real_time_clock();
    if crate::dev_cmd::is_dev_mode_active() {
        crate::dev_cmd::install_dev_hooks_on_core_vm(&vm);
    }
    if mode == CoreEngineMode::Jit {
        let backend = CraneliftCoreJitBackend::new()
            .map_err(|e| format!("failed to initialize Cranelift JIT backend: {e}"))?;
        vm.set_jit_backend(Some(Box::new(backend)));
    }
    Ok(vm)
}

fn parse_schedulers_from_tokens_and_env(tokens: &[String], default_single: bool) -> (usize, usize) {
    let mut s_spec: Option<String> = None;
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "-extra" || tok == "--" {
            break;
        }
        if tok == "+S" {
            if let Some(val) = tokens.get(i + 1) {
                s_spec = Some(val.clone());
                i += 2;
                continue;
            }
        } else if let Some(rest) = tok.strip_prefix("+S")
            && !rest.is_empty()
            && rest.as_bytes()[0].is_ascii_digit()
        {
            s_spec = Some(rest.to_owned());
        }
        i += 1;
    }
    if s_spec.is_none() {
        for var in ["DREAM_SCHEDULERS", "SCHEDULERS"] {
            if let Ok(v) = std::env::var(var)
                && !v.trim().is_empty()
            {
                s_spec = Some(v.trim().to_owned());
                break;
            }
        }
    }
    if let Some(spec) = s_spec {
        if let Some((tot_s, on_s)) = spec.split_once(':') {
            let tot = tot_s.parse::<usize>().unwrap_or(1).clamp(1, 1024);
            let on = on_s.parse::<usize>().unwrap_or(tot).clamp(1, tot);
            return (tot, on);
        }
        if let Ok(n) = spec.parse::<usize>() {
            let tot = n.clamp(1, 1024);
            return (tot, tot);
        }
    }
    if default_single {
        (1, 1)
    } else {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 1024));
        (cpus, cpus)
    }
}

/// How the installed hooks reach a distribution node.
pub(crate) enum CoreDistAttachment {
    /// Not distributed, and `net_kernel:start/1,2` cannot start a node (`dreamvm run`).
    Unavailable,
    /// A `-sname`/`-name` boot node, fixed for the VM's lifetime. Kernel's
    /// `net_kernel` binds and registers it; until then the VM is `nonode@nohost`.
    Boot {
        prepared: PreparedNode,
        longnames: bool,
        bringup: Arc<DistBringup>,
    },
    /// Not distributed yet; `net_kernel:start/1,2` starts a node from this configuration.
    OnDemand(Arc<DistBringup>),
}

/// The subsystems installed on the CLI's VM, kept for the VM's lifetime.
pub(crate) struct CoreVmSubsystems {
    /// Distribution.
    pub(crate) node: Arc<NodeVmHooks>,
    /// The `dreamvm:spawn_native/2,3` host of the native `os_mon` workers.
    _native_children: NativeChildAttachment,
}

/// The CLI VM's identity: its pid directory's node atom and its code server's
/// wire identity, changed together.
struct CoreVmNodeIdentity {
    dir: Arc<PidSlotDirectory>,
    code_server: Arc<CodeServer>,
}

impl NodeVmIdentity for CoreVmNodeIdentity {
    fn current(&self) -> VmIdentity {
        self.code_server.local_vm_identity()
    }

    fn adopt(&self, identity: VmIdentity) {
        self.dir.set_local_node_atom(identity.node_atom_id);
        self.code_server.set_local_vm_identity(identity);
    }
}

/// Installs [`NodeVmHooks`] (distribution) and the
/// `dreamvm:spawn_native/2,3` host for registered Rust children and native `os_mon`
/// workers onto `vm`.
pub(crate) fn install_core_vm_subsystems(
    vm: &CoreVm,
    attachment: CoreDistAttachment,
    tokio_handle: Option<tokio::runtime::Handle>,
) -> CoreVmSubsystems {
    let (boot, bringup) = match attachment {
        CoreDistAttachment::Unavailable => (None, None),
        CoreDistAttachment::Boot {
            prepared,
            longnames,
            bringup,
        } => (
            Some(BootNode::Prepared {
                prepared,
                longnames,
            }),
            Some(bringup),
        ),
        CoreDistAttachment::OnDemand(bringup) => (None, Some(bringup)),
    };
    // The VM is not distributed until `net_kernel` names it.
    let (node_name, creation) = ("nonode@nohost".to_owned(), 0);
    let nodes = Arc::clone(&vm.code_server().nodes);
    let node = Arc::new(NodeVmHooks::new(
        NodeVmParts {
            dir: Arc::clone(vm.dir()),
            atoms: Arc::clone(vm.atoms()),
            nodes: Arc::clone(&nodes),
            identity: Arc::new(CoreVmNodeIdentity {
                dir: Arc::clone(vm.dir()),
                code_server: vm.code_server(),
            }),
        },
        boot,
        bringup.map(|b| b as Arc<dyn NodeBringup>),
        tokio_handle,
    ));

    // The name and creation come from `CoreDreamNode`, so attaching cannot fail.
    let native_children = NativeChildAttachment::attach(
        AttachedVm {
            node_name,
            creation,
            dir: Arc::clone(vm.dir()),
            atoms: Arc::clone(vm.atoms()),
            nodes,
            resources: vm.code_server().resources.clone(),
            code_server_view: Some(vm.code_server_view()),
        },
        VmNativeChildren {
            types: &dreamvm::OS_MON_NATIVE_CHILD_TYPES,
            start: dreamvm::os_mon_native_child,
        },
    )
    .expect("a CoreDreamNode name is a valid node name");

    if vm
        .install_external_subsystem_hooks(Arc::clone(&node) as Arc<dyn CoreSubsystemHooks>)
        .is_err()
    {
        unreachable!("a VM's subsystem hooks are installed once, when it boots");
    }
    if crate::dev_cmd::is_dev_mode_active() {
        crate::dev_cmd::attach_live_node_to_dev_session(vm, native_children.node().clone());
    }
    let cs_arc = vm.code_server();
    crate::daemon_cmd::register_live_crashdump_vm(vm.dir(), Some(&cs_arc), vm.atoms());
    CoreVmSubsystems {
        node,
        _native_children: native_children,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_cmd_on_core_vm(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    code_path: CodePath,
    bundle: &RuntimeBundle,
    boot_args: Option<Vec<String>>,
    mode: CoreEngineMode,
) -> ExitCode {
    std::thread::scope(|s| {
        match std::thread::Builder::new()
            .name("dreamvm-core-run".into())
            .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                dreamvm_alloc::use_thread_caches();
                run_cmd_on_core_vm_inner(
                    run_target, resolved, module, function, arity, args, code_path, bundle,
                    boot_args, mode,
                )
            }) {
            Ok(h) => match h.join() {
                Ok(code) => code,
                Err(payload) => std::panic::resume_unwind(payload),
            },
            Err(err) => {
                eprintln!("error: failed to spawn scheduler thread: {err}");
                ExitCode::from(EXIT_INTERNAL)
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn run_cmd_on_core_vm_inner(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    mut code_path: CodePath,
    bundle: &RuntimeBundle,
    boot_args: Option<Vec<String>>,
    mode: CoreEngineMode,
) -> ExitCode {
    let Ok(arity_u8) = u8::try_from(arity) else {
        eprintln!("error: MFA arity {arity} exceeds maximum BEAM arity (255)");
        return ExitCode::from(EXIT_LOAD_ERROR);
    };

    let has_kernel_ebin = code_path.get_path().iter().any(|p| {
        p.parent()
            .and_then(|parent| parent.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "kernel" || n.starts_with("kernel-"))
    });
    if !has_kernel_ebin {
        let (otp_ebins, embedded_otp, _) = daemon_cmd::discover_otp_ebins_for_core_vm(None, bundle);
        if !otp_ebins.is_empty() {
            code_path.add_paths(otp_ebins);
        }
        if let Some(arch) = embedded_otp {
            code_path.add_embedded_archive(arch);
        }
    }

    let (sched_total, sched_online) = parse_schedulers_from_tokens_and_env(&[], true);
    let mut vm = match build_core_vm_configured(
        mode,
        sched_total,
        sched_online,
        CoreVmLimits::default(),
        std::sync::Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
    ) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(EXIT_INTERNAL);
        }
    };
    let _hooks = install_core_vm_subsystems(&vm, CoreDistAttachment::Unavailable, None);
    vm.configure_code_path(code_path.clone());

    let load_res = match run_target {
        RunTarget::File => vm.load_file(resolved),
        RunTarget::Module(target_mod) => {
            let mod_name = target_mod.as_str();
            if vm
                .atoms()
                .lookup(mod_name)
                .and_then(|a| vm.code_server().active_id_of(a))
                .is_some()
            {
                Ok(mod_name.to_owned())
            } else {
                match code_path.resolve_module(target_mod) {
                    Ok(Some(res_mod)) => vm.load_bytes(&res_mod.bytes, mod_name),
                    Ok(None) => {
                        eprintln!("error: bundled module {mod_name:?} disappeared during load");
                        return ExitCode::from(EXIT_LOAD_ERROR);
                    }
                    Err(err) => {
                        eprintln!("error: could not read bundled module {mod_name:?}: {err}");
                        return ExitCode::from(EXIT_LOAD_ERROR);
                    }
                }
            }
        }
    };
    if let Err(err) = load_res {
        eprintln!("error: load failed for {}: {err}", resolved.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    match vm.check_module_export(module, function, arity_u8) {
        Ok(()) => {}
        Err(false) => {
            eprintln!("error: no module named {module:?} was loaded");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
        Err(true) => {
            eprintln!("error: {module}:{function}/{arity} is not exported");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    }

    // With an OTP runtime the function runs on a booted node, where `init` runs `-run` and
    // `-eval` (`dreamvm_boot:run_entry/0`), so OTP's `code_server` and the kernel services
    // are there; without one, on the minimal stand-ins `ensure_kernel_io` starts.
    let outcome = match boot_args {
        Some(boot_args) => match vm.boot_through_init(&boot_args) {
            Ok(_) => {
                let atom = |name: &str| {
                    erly_symbols::Atom::from_utf8(name.as_bytes()).map(erly_etf::Term::Atom)
                };
                let (Ok(module_atom), Ok(function_atom)) = (atom(module), atom(function)) else {
                    eprintln!("error: {module}:{function} is not a valid atom pair");
                    return ExitCode::from(EXIT_USAGE);
                };
                let entry_args = erly_etf::Term::List {
                    elements: args.to_vec(),
                    tail: Box::new(erly_etf::Term::Nil),
                };
                vm.run_scheduled_etf(
                    "dreamvm_boot",
                    "call_entry",
                    &[module_atom, function_atom, entry_args],
                )
            }
            Err(err) => Err(err),
        },
        None => match vm.ensure_kernel_io() {
            Ok(()) => vm.run_scheduled_etf(module, function, args),
            Err(err) => {
                eprintln!("error: kernel I/O initialization failed: {err}");
                return ExitCode::from(EXIT_INTERNAL);
            }
        },
    };
    match outcome {
        Ok(CoreExecOutcome::Value(result)) => {
            if let Some(rendered) =
                crate::result_format::pretty_format_result(&mut vm, &result, bundle.otp_archive())
            {
                print!("{rendered}");
            } else {
                println!("{}", erly_dialect::Dialect::Erlang.term(&result));
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(CoreExecOutcome::Halted(code)) => {
            ExitCode::from(daemon_cmd::halt_code_for_exit(&vm, code))
        }
        Ok(CoreExecOutcome::Exception { class, reason }) => {
            eprintln!(
                "error: runtime exception: {class}:{}\n[]",
                erly_dialect::Dialect::Erlang.term(&reason),
            );
            ExitCode::from(EXIT_EXCEPTION)
        }
        Err(CoreVmError::BeamLoad { label, detail }) => {
            eprintln!("error: load error ({label}): {detail}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(other) => {
            eprintln!("error: runtime fault: {other}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}
