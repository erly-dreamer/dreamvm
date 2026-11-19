#![forbid(unsafe_code)]

//! CLI adapter for the generational `dreamvm-core-*` runtime (`DREAMVM_ENGINE`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dreamvm::{CoreExecOutcome, CoreJitBackend, CoreVm, CoreVmError};
use dreamvm_code_server::{CodePath, CodePathSources, RuntimeBundle};

use crate::{
    EXIT_EXCEPTION, EXIT_INTERNAL, EXIT_LOAD_ERROR, EXIT_SUCCESS, RunTarget, daemon_cmd,
    direct_mix_cli_args, discover_elixir_root, elixir_erl_options_env, elixir_root_lib,
    parse_elixir_launcher_args,
};

/// Selected execution mode for `dreamvm-core-*` when `DREAMVM_ENGINE` opts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreEngineMode {
    /// Bytecode interpreter over `dreamvm-core-exec`.
    Interp,
    /// Tiered Cranelift W^X native JIT over `dreamvm-core-jit` + `dreamvm-core-exec`.
    Jit,
}

/// Inspects `DREAMVM_ENGINE` to determine whether this CLI invocation runs on [`CoreVm`].
///
/// Unset or `"legacy"` / `"v1"` keeps the existing scheduler path active until the Wave 6 cutover.
pub(crate) fn selected_mode() -> Option<CoreEngineMode> {
    let raw = std::env::var("DREAMVM_ENGINE").ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" | "core-jit" | "jit" => Some(CoreEngineMode::Jit),
        "core-interp" | "interp" => Some(CoreEngineMode::Interp),
        _ => None,
    }
}

struct CraneliftCoreJitBackend {
    engine: dreamvm_core_jit::JitEngine,
}

impl CraneliftCoreJitBackend {
    fn new() -> Result<Self, String> {
        let engine = dreamvm_core_jit::JitEngine::new(false).map_err(|e| e.to_string())?;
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
}

fn build_core_vm(mode: CoreEngineMode) -> Result<CoreVm, ExitCode> {
    let mut vm = CoreVm::new();
    if mode == CoreEngineMode::Jit {
        match CraneliftCoreJitBackend::new() {
            Ok(backend) => vm.set_jit_backend(Some(Box::new(backend))),
            Err(err) => {
                eprintln!("error: failed to initialize Cranelift JIT backend: {err}");
                return Err(ExitCode::from(EXIT_INTERNAL));
            }
        }
    }
    Ok(vm)
}

/// Executes `dreamvm run` on [`CoreVm`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_cmd_on_core_vm(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    mut code_path: CodePath,
    bundle: &RuntimeBundle,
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

    let mut vm = match build_core_vm(mode) {
        Ok(v) => v,
        Err(code) => return code,
    };
    vm.configure_code_path(code_path.clone());

    let load_res = match run_target {
        RunTarget::File => vm.load_file(resolved),
        RunTarget::Module(target_mod) => {
            let mod_name = target_mod.as_str();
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

    if let Err(err) = vm.ensure_kernel_io() {
        eprintln!("error: kernel I/O initialization failed: {err}");
        return ExitCode::from(EXIT_INTERNAL);
    }

    match vm.run_scheduled_etf(module, function, args) {
        Ok(CoreExecOutcome::Value(result)) => {
            match vm.format_term_pretty(&result) {
                Ok(Some(rendered)) => println!("{rendered}"),
                Ok(None) | Err(_) => {
                    println!("{}", erly_dialect::Dialect::Erlang.term(&result));
                }
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(CoreExecOutcome::Halted(code)) => ExitCode::from(daemon_cmd::halt_code_for_exit(code)),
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

/// Executes a headless scripted `erl` / `erlc` / `escript` launch plan on [`CoreVm`].
pub(crate) fn run_erl_plan_on_core_vm(
    plan: daemon_cmd::CoreErlLaunchPlan,
    mode: CoreEngineMode,
) -> ExitCode {
    daemon_cmd::mark_quiet_launcher();
    let mut vm = match build_core_vm(mode) {
        Ok(v) => v,
        Err(code) => return code,
    };
    vm.configure_code_path(plan.code_path);
    vm.set_init_args(plan.init_flags, plan.plain_args);

    match vm.run_erl_boot_actions(&plan.actions) {
        Ok(CoreExecOutcome::Halted(code)) => ExitCode::from(daemon_cmd::halt_code_for_exit(code)),
        Ok(CoreExecOutcome::Value(_)) => ExitCode::from(EXIT_SUCCESS),
        Ok(CoreExecOutcome::Exception { class, reason }) => {
            eprintln!(
                "init terminating in do_boot ({{{class},{}}})",
                erly_dialect::Dialect::Erlang.term(&reason),
            );
            ExitCode::from(EXIT_EXCEPTION)
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}

/// Attempts to execute `elixir`, `elixirc`, or `mix` on [`CoreVm`] when headless and non-distributed.
pub(crate) fn try_run_elixir_on_core_vm(
    tool: &str,
    user_args: &[String],
    bundle: &RuntimeBundle,
    mode: CoreEngineMode,
) -> Option<ExitCode> {
    if std::env::var_os("DREAM_NODE").is_some() {
        return None;
    }
    let raw_args = match tool {
        "elixir" => user_args.to_vec(),
        "elixirc" => {
            let mut v = vec!["+elixirc".to_owned()];
            v.extend_from_slice(user_args);
            v
        }
        "mix" => direct_mix_cli_args(user_args.iter().cloned()),
        _ => return None,
    };

    let parsed = parse_elixir_launcher_args(raw_args);
    if parsed.iex_mode
        || parsed
            .erl_pre
            .iter()
            .any(|f| matches!(f.as_str(), "-name" | "-sname" | "-remsh"))
        || parsed.elixir_post.iter().any(|f| f == "--remsh")
    {
        return None;
    }
    if parsed
        .elixir_post
        .first()
        .is_some_and(|tok| matches!(tok.as_str(), "-v" | "--version" | "-h" | "--help"))
    {
        return None;
    }

    daemon_cmd::mark_quiet_launcher();

    let mut erl_tokens = elixir_erl_options_env();
    erl_tokens.extend(parsed.erl_pre);
    let mut pa = Vec::new();
    let mut pz = Vec::new();
    let mut i = 0;
    while i < erl_tokens.len() {
        match erl_tokens[i].as_str() {
            "-pa" => {
                i += 1;
                while i < erl_tokens.len() && !erl_tokens[i].starts_with('-') {
                    pa.push(PathBuf::from(&erl_tokens[i]));
                    i += 1;
                }
            }
            "-pz" => {
                i += 1;
                while i < erl_tokens.len() && !erl_tokens[i].starts_with('-') {
                    pz.push(PathBuf::from(&erl_tokens[i]));
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }

    let (elixir_lib_root, elixir_ebins, embedded_elixir) =
        if let Some(root) = discover_elixir_root() {
            let lib = elixir_root_lib(&root);
            let mut ebins = vec![lib.join("elixir").join("ebin")];
            if let Ok(rd) = std::fs::read_dir(root.join("lib")) {
                let mut sibs: Vec<PathBuf> = rd
                    .filter_map(Result::ok)
                    .map(|e| e.path().join("ebin"))
                    .filter(|p| p.is_dir())
                    .collect();
                sibs.sort();
                for s in sibs {
                    if !ebins.contains(&s) {
                        ebins.push(s);
                    }
                }
            }
            (lib, ebins, None)
        } else if let Some(arch) = bundle.elixir_archive().cloned() {
            let lib = Path::new(dreamvm_code_server::EMBEDDED_ELIXIR_ROOT).join("lib");
            let ebins = arch.lib_ebin_dirs();
            (lib, ebins, Some(arch))
        } else {
            eprintln!(
                "dreamvm: no Elixir installation found (DREAM_ELIXIR_ROOT is unset, no \
             `elixir`/`iex`/`mix` with a lib/elixir/ebin is on PATH, and this build \
             carries no embedded Elixir). Set DREAM_ELIXIR_ROOT to an Elixir install \
             root."
            );
            return Some(ExitCode::FAILURE);
        };

    pa.extend(elixir_ebins);
    let sources = CodePathSources {
        pa,
        erl_libs: std::env::var_os("ERL_LIBS"),
        ..Default::default()
    };
    let mut code_path = CodePath::from_sources(&sources);
    bundle.applications().append_code_paths(&mut code_path);
    let mut entries: Vec<PathBuf> = code_path.get_path().to_vec();

    let (otp_ebins, embedded_otp, _) = daemon_cmd::discover_otp_ebins_for_core_vm(None, bundle);
    for ebin in otp_ebins {
        if !entries.contains(&ebin) {
            entries.push(ebin);
        }
    }
    if !entries.iter().any(|p| p.as_os_str() == ".") {
        entries.push(PathBuf::from("."));
    }
    for dir in pz {
        if !entries.contains(&dir) {
            entries.push(dir);
        }
    }
    code_path.set_path(entries);
    if let Some(arch) = embedded_elixir {
        code_path.add_embedded_archive(arch);
    }
    if let Some(arch) = embedded_otp {
        code_path.add_embedded_archive(arch);
    }
    bundle.register_archives(&mut code_path);

    let mut vm = match build_core_vm(mode) {
        Ok(v) => v,
        Err(code) => return Some(code),
    };
    vm.configure_code_path(code_path);
    let ex_lib_str = elixir_lib_root.to_string_lossy().into_owned();

    let code = match vm.run_elixir_cli(&parsed.elixir_post, Some(&ex_lib_str)) {
        Ok(CoreExecOutcome::Halted(status)) => {
            ExitCode::from(daemon_cmd::halt_code_for_exit(status))
        }
        Ok(CoreExecOutcome::Value(_)) => ExitCode::from(EXIT_SUCCESS),
        Ok(CoreExecOutcome::Exception { class, reason }) => {
            eprintln!(
                "init terminating in do_boot ({{{class},{}}})",
                erly_dialect::Dialect::Erlang.term(&reason),
            );
            ExitCode::from(EXIT_EXCEPTION)
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(EXIT_INTERNAL)
        }
    };
    Some(code)
}
