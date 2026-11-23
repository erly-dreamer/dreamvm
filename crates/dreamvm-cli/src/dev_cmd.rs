#![forbid(unsafe_code)]

//! Holistic polyglot development loop and foolproof hot-reload (`dreamvm dev`, `ADR 0066`).
//!
//! Supports both:
//! - **Topology A (BEAM-Outer):** `mix.exs` (Elixir / Phoenix), `gleam.toml` (Gleam 1.19+),
//!   `rebar.config` (Erlang), or `dream.build.toml`, running a persistent in-process `CoreVm`
//!   with zero-config `:erlang.load_nif/2` Rustler `cdylib` interception, `.ex`/`.heex`/`.erl`/`.gleam`
//!   recompilation, 3-rung `config/*.exs` sandbox diffing, and live `deps` hot-mounting.
//! - **Topology B (Rust-Outer):** Cargo binary crates (`src/main.rs`) embedding `dreamvm-native`,
//!   running background `cargo build` while Generation `N` keeps serving and transferring open
//!   `TcpListener` descriptors to Generation `N + 1` via POSIX `SCM_RIGHTS` with zero `ECONNREFUSED`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use clap::Args;
use dreamvm::CoreVm;
use dreamvm_core_code::RuntimeBundle;
use dreamvm_core_word::RawWord;
use dreamvm_dev_reload::{
    DevCompileDiagnostic, DevCrateReloadReport, DevReloadRegistry, ForeignNifClassification,
    PrecompiledNifDiagnostic, ResourceReloadAction, ServiceReloadAction, build_dev_leaf_cdylib,
    classify_nif_artifact, discover_leaf_rust_crates, infer_package_from_nif_path,
};

use crate::{EXIT_SUCCESS, EXIT_USAGE, daemon_cmd};

static DEV_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static FORCE_BUILD_PRECOMPILED: AtomicBool = AtomicBool::new(false);
static SHOW_WARNINGS: AtomicBool = AtomicBool::new(false);

/// Command-line options for `dreamvm dev`.
#[derive(Clone, Debug, Args)]
pub struct DevArgs {
    /// Project directory to develop (defaults to current working directory).
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Override `PORT` environment variable for the running web/application server.
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,

    /// Disable the loopback Polyglot Dev Error Overlay server.
    #[arg(long)]
    pub no_overlay: bool,

    /// Explicit loopback port for the Polyglot Dev Error Overlay HTTP/SSE server (`0` = ephemeral).
    #[arg(long, default_value_t = 0)]
    pub overlay_port: u16,

    /// Open the application URL in the system browser once ready.
    #[arg(long)]
    pub open: bool,

    /// Automatically force source builds for `RustlerPrecompiled` dependencies.
    #[arg(long)]
    pub force_build: bool,

    /// Validate topology, prebuild leaf Rust crates, verify dev hooks once, and exit cleanly.
    #[arg(long)]
    pub once: bool,

    /// Extra arguments forwarded to the outer runner (such as `phx.server` or binary flags).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
    pub runner_args: Vec<String>,
}

/// BEAM build tool driving a Topology A project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeamBuildTool {
    /// Elixir Mix (`mix.exs`), with `is_phoenix = true` when Phoenix is present.
    Mix {
        /// Whether `mix.exs` declares `:phoenix` or `lib/*_web` exists.
        is_phoenix: bool,
    },
    /// Gleam (`gleam.toml`).
    Gleam,
    /// Erlang rebar3 (`rebar.config`).
    Rebar3,
    /// Standalone `dream.build.toml`.
    DreamManifest,
}

/// Auto-detected project topology for `dreamvm dev`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevTopology {
    /// BEAM owns the outer entrypoint (`mix.exs`, `gleam.toml`, `rebar.config`, `dream.build.toml`).
    BeamOuter {
        /// Project root directory.
        root: PathBuf,
        /// Detected BEAM build system.
        tool: BeamBuildTool,
    },
    /// Rust Cargo binary owns `fn main()` and embeds DREAM (`Cargo.toml` + `src/main.rs` or `[[bin]]`).
    RustOuter {
        /// Cargo project or workspace root directory.
        root: PathBuf,
        /// Cargo binary package name.
        package_name: String,
        /// Selected binary target name.
        bin_name: String,
    },
}

/// Inspects `project_dir` and classifies it into Topology A (`BeamOuter`) or Topology B (`RustOuter`).
///
/// # Errors
///
/// Returns a human-readable error if no Mix, Gleam, rebar3, `dream.build.toml`, or Cargo binary
/// project is found in `project_dir`.
pub fn detect_project_topology(project_dir: &Path) -> Result<DevTopology, String> {
    let root = project_dir
        .canonicalize()
        .unwrap_or_else(|_| project_dir.to_path_buf());

    // Check Rust-outer binary first if `Cargo.toml` defines a binary target and `mix.exs` is absent.
    let cargo_toml = root.join("Cargo.toml");
    let mix_exs = root.join("mix.exs");
    let gleam_toml = root.join("gleam.toml");
    let rebar_cfg = root.join("rebar.config");
    let dream_manifest = root.join("dream.build.toml");

    if mix_exs.is_file() {
        let src = std::fs::read_to_string(&mix_exs).unwrap_or_default();
        let is_phoenix = src.contains(":phoenix") || has_phoenix_web_dir(&root.join("lib"));
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::Mix { is_phoenix },
        });
    }
    if gleam_toml.is_file() {
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::Gleam,
        });
    }
    if rebar_cfg.is_file() {
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::Rebar3,
        });
    }
    if cargo_toml.is_file()
        && let Some((pkg, bin)) = detect_cargo_bin_target(&root, &cargo_toml)
    {
        return Ok(DevTopology::RustOuter {
            root,
            package_name: pkg,
            bin_name: bin,
        });
    }
    if dream_manifest.is_file() {
        return Ok(DevTopology::BeamOuter {
            root,
            tool: BeamBuildTool::DreamManifest,
        });
    }

    Err(format!(
        "no `mix.exs`, `gleam.toml`, `rebar.config`, `dream.build.toml`, or Rust binary `Cargo.toml` found in {}",
        root.display()
    ))
}

fn has_phoenix_web_dir(lib_dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(lib_dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| e.path().is_dir() && e.file_name().to_str().is_some_and(|n| n.ends_with("_web")))
}

fn detect_cargo_bin_target(root: &Path, cargo_toml: &Path) -> Option<(String, String)> {
    let src = std::fs::read_to_string(cargo_toml).ok()?;
    let doc: toml::Value = toml::from_str(&src).ok()?;
    let pkg_name = doc
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(toml::Value::as_str)?
        .to_owned();
    if let Some(bins) = doc.get("bin").and_then(toml::Value::as_array)
        && let Some(first_bin) = bins
            .first()
            .and_then(|b| b.get("name"))
            .and_then(toml::Value::as_str)
    {
        return Some((pkg_name, first_bin.to_owned()));
    }
    if root.join("src/main.rs").is_file() {
        return Some((pkg_name.clone(), pkg_name));
    }
    None
}

// ============================================================================
// Process-wide Dev Session State & Zero-Config `:erlang.load_nif/2` Hook
// ============================================================================

struct GlobalDevSession {
    project_root: PathBuf,
    dream_crates_dir: PathBuf,
    work_dir: PathBuf,
    cargo_target_dir: PathBuf,
    registry: Arc<DevReloadRegistry>,
    watched_rust_dirs: Mutex<BTreeSet<PathBuf>>,
    last_verdict: Mutex<String>,
}

static GLOBAL_DEV_SESSION: LazyLock<Mutex<Option<Arc<GlobalDevSession>>>> =
    LazyLock::new(|| Mutex::new(None));

/// Returns `true` when `dreamvm dev`, `DREAMVM_DEV=1`, or Mix `dreamvm iex` dev mode is active.
#[must_use]
pub fn is_dev_mode_active() -> bool {
    if !DevReloadRegistry::is_dlopen_available() {
        return false;
    }
    DEV_MODE_ACTIVE.load(Ordering::Acquire)
        || std::env::var_os("DREAMVM_DEV").is_some_and(|v| v == "1" || v == "true")
}

/// Enables zero-config Mix + Rustler dev interception when running `dreamvm iex` in a Mix project.
pub fn activate_implicit_mix_iex_dev_mode() {
    if !DevReloadRegistry::is_dlopen_available() {
        return;
    }
    DEV_MODE_ACTIVE.store(true, Ordering::Release);
    if let Ok(cwd) = std::env::current_dir() {
        let _ = ensure_global_dev_session(&cwd);
    }
}

fn resolve_cargo_target_dir(project_root: &Path) -> PathBuf {
    if let Ok(dir) = std::env::var("CARGO_TARGET_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    project_root.join("_build/dream-dev-target")
}

fn resolve_dream_crates_dir(work_dir: &Path) -> Result<PathBuf, String> {
    if let Ok(explicit) = std::env::var("DREAMVM_DEV_CRATES_DIR")
        && !explicit.trim().is_empty()
    {
        let p = PathBuf::from(explicit);
        if p.join("dreamvm-rustler-shim/Cargo.toml").is_file() {
            return Ok(p);
        }
    }
    let compile_time_manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let Some(crates_dir) = compile_time_manifest.parent()
        && crates_dir.join("dreamvm-rustler-shim/Cargo.toml").is_file()
    {
        return Ok(crates_dir.to_path_buf());
    }
    let extracted_root = work_dir.join("runtime-source");
    let crates_dir = extracted_root.join(".dreamvm/source/dreamvm/crates");
    if !crates_dir.join("dreamvm-rustler-shim/Cargo.toml").is_file() {
        std::fs::create_dir_all(&extracted_root)
            .map_err(|e| format!("failed to create runtime source dir: {e}"))?;
        crate::build_cmd::materialize_runtime_source(&extracted_root)?;
    }
    Ok(crates_dir)
}

fn ensure_global_dev_session(project_root: &Path) -> Result<Arc<GlobalDevSession>, String> {
    let mut guard = GLOBAL_DEV_SESSION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = guard.as_ref() {
        return Ok(Arc::clone(existing));
    }
    let cargo_target_dir = resolve_cargo_target_dir(project_root);
    let work_dir = cargo_target_dir.join("dream-dev-rustler");
    std::fs::create_dir_all(&work_dir)
        .map_err(|e| format!("failed to create {}: {e}", work_dir.display()))?;
    let dream_crates_dir = resolve_dream_crates_dir(&work_dir)?;
    let generations_dir = work_dir.join("generations");
    let registry = Arc::new(DevReloadRegistry::new(&generations_dir));
    registry.set_rustler_host_hooks(
        dreamvm_rustler_shim::__private::host_dispatch_boxed_core_nif as *const () as usize,
        dreamvm_rustler_shim::__private::register_dev_rustler_module_init as *const () as usize,
        dreamvm_rustler_shim::__private::register_dev_rustler_resource_init as *const () as usize,
    );
    let session = Arc::new(GlobalDevSession {
        project_root: project_root.to_path_buf(),
        dream_crates_dir,
        work_dir,
        cargo_target_dir,
        registry,
        watched_rust_dirs: Mutex::new(BTreeSet::new()),
        last_verdict: Mutex::new("initial boot ready".to_owned()),
    });
    *guard = Some(Arc::clone(&session));
    Ok(session)
}

fn alloc_load_nif_error_tuple(
    owner: &mut dreamvm_core_heap::region::RegionOwner,
    atoms: &dreamvm_core_word::AtomTable,
    reason: &str,
    text: &str,
) -> RawWord {
    let reason_atom = RawWord::atom(atoms.intern(reason));
    let Some((err_tup, ov)) = owner.with_heap_mut(|hm| {
        let mut list = RawWord::nil();
        for &b in text.as_bytes().iter().rev() {
            list = hm.alloc_cons(RawWord::small(i64::from(b)), list);
        }
        let inner = hm.alloc_tuple2(reason_atom, list);
        hm.alloc_tuple2(RawWord::atom(dreamvm_core_word::ATOM_ERROR), inner)
    }) else {
        return RawWord::atom(atoms.intern("load_failed"));
    };
    let mut root = err_tup;
    if let Some(scratch) = ov {
        owner.collect_minor(core::slice::from_mut(&mut root), Some(&scratch));
    }
    root
}

/// Attaches `set_dev_reload_enabled(true)` and the zero-config `:erlang.load_nif/2` builder hook
/// onto `vm`.
pub fn install_dev_hooks_on_core_vm(vm: &CoreVm) {
    let cs = vm.code_server();
    cs.set_dev_reload_enabled(true);

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let Ok(session) = ensure_global_dev_session(&cwd) else {
        return;
    };
    let rustler_lease = vm.rustler_lease();
    let cs_weak = Arc::downgrade(&cs);
    let atoms_arc = Arc::clone(vm.atoms());

    cs.set_dev_nif_loader(Some(Arc::new(
        move |mod_name: &str,
              nif_path: &str,
              calling_pid: RawWord,
              heap: &mut dreamvm_core_heap::region::RegionOwner,
              load_info_word: RawWord,
              predecessor_has_nif: bool|
              -> Option<Result<(), RawWord>> {
            // 1. Check whether `nif_path` points to a downloaded `RustlerPrecompiled` or raw C `.so`.
            match classify_nif_artifact(Path::new(nif_path)) {
                ForeignNifClassification::RustlerPrecompiled { package } => {
                    if !FORCE_BUILD_PRECOMPILED.load(Ordering::Acquire) {
                        let diag = PrecompiledNifDiagnostic::new(&package, nif_path);
                        eprintln!("\n{diag}");
                        let msg = format!(
                            "precompiled C-ABI NIF `{package}` requires source build (`{}`)",
                            diag.config_snippet
                        );
                        return Some(Err(alloc_load_nif_error_tuple(
                            heap,
                            &atoms_arc,
                            "load_failed",
                            &msg,
                        )));
                    }
                }
                ForeignNifClassification::ForeignCNif { .. }
                | ForeignNifClassification::DreamDevCdylib
                | ForeignNifClassification::NotFoundOrUnrecognized => {}
            }

            // 2. Discover `native/*/Cargo.toml` in project & `deps/*`!
            let mut leaves = discover_leaf_rust_crates(&session.project_root);
            let deps_dir = session.project_root.join("deps");
            if let Ok(entries) = std::fs::read_dir(&deps_dir) {
                for entry in entries.flatten() {
                    if entry.path().is_dir() {
                        leaves.extend(discover_leaf_rust_crates(&entry.path()));
                    }
                }
            }
            let target_pkg = infer_package_from_nif_path(nif_path);
            let matched = leaves.into_iter().find(|leaf| {
                let pkg_norm = leaf.package_name.replace('-', "_");
                let target_norm = target_pkg.replace('-', "_");
                pkg_norm == target_norm
                    || nif_path.contains(&leaf.package_name)
                    || nif_path.contains(&pkg_norm)
                    || mod_name
                        .to_ascii_lowercase()
                        .contains(&pkg_norm.to_ascii_lowercase())
            });

            let Some(leaf) = matched else {
                // Not a user Rustler / native crate; fall back to standard load_nif behavior.
                return None;
            };

            eprintln!(
                "[dreamvm dev] compiling Rust crate `{}` for `{mod_name}`...",
                leaf.package_name
            );
            match build_dev_leaf_cdylib(
                &leaf,
                &session.dream_crates_dir,
                &session.work_dir,
                &session.cargo_target_dir,
            ) {
                Ok(cdylib_path) => {
                    match session
                        .registry
                        .load_crate_generation(&leaf.package_name, &cdylib_path)
                    {
                        Ok(report) => {
                            if let Some(cs_live) = cs_weak.upgrade() {
                                session
                                    .registry
                                    .notify_code_server(&cs_live, &atoms_arc, &report);
                            }
                            session
                                .watched_rust_dirs
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(leaf.crate_dir.join("src"));
                            let verdict = format_reload_report_banner(&report);
                            eprintln!("{verdict}");
                            *session
                                .last_verdict
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner) = verdict;
                            if let Some(lease) = rustler_lease.as_ref()
                                && let Some(res) = lease.on_module_load(
                                    mod_name,
                                    calling_pid,
                                    heap,
                                    load_info_word,
                                    predecessor_has_nif,
                                )
                            {
                                Some(res)
                            } else {
                                Some(Ok(()))
                            }
                        }
                        Err(err) => {
                            eprintln!(
                                "[dreamvm dev] reload refused for `{}`: {err}",
                                leaf.package_name
                            );
                            Some(Err(alloc_load_nif_error_tuple(
                                heap,
                                &atoms_arc,
                                "load_failed",
                                &err.to_string(),
                            )))
                        }
                    }
                }
                Err(diags) => {
                    for d in &diags {
                        eprintln!(
                            "[dreamvm dev] compile error at {}:{}:{}: {}",
                            d.file, d.line, d.column, d.message
                        );
                    }
                    let summary = diags
                        .first()
                        .map_or_else(|| "cargo build failed".to_owned(), |d| d.message.clone());
                    Some(Err(alloc_load_nif_error_tuple(
                        heap,
                        &atoms_arc,
                        "load_failed",
                        &summary,
                    )))
                }
            }
        },
    )));
}

/// Formats a concise, human-friendly terminal status banner for a completed [`DevCrateReloadReport`].
#[must_use]
pub fn format_reload_report_banner(report: &DevCrateReloadReport) -> String {
    let mut details = Vec::new();
    if !report.updated_bifs.is_empty() {
        details.push(format!("{} native fn(s)", report.updated_bifs.len()));
    }
    for r in &report.resource_actions {
        match r {
            ResourceReloadAction::Preserved { label, .. } => {
                details.push(format!("resource `{label}` preserved"));
            }
            ResourceReloadAction::QuarantinedStale {
                label,
                old_gen,
                new_gen,
                ..
            } => {
                details.push(format!(
                    "resource `{label}` layout changed (gen {old_gen} -> {new_gen})"
                ));
            }
        }
    }
    for s in &report.service_actions {
        match s {
            ServiceReloadAction::KeepInPlace { service_name, .. } => {
                details.push(format!("service `{service_name}` kept in place"));
            }
            ServiceReloadAction::MigrateAtTurnBoundary {
                service_name,
                old_gen,
                new_gen,
                ..
            } => {
                details.push(format!(
                    "service `{service_name}` migrating state (gen {old_gen} -> {new_gen})"
                ));
            }
            ServiceReloadAction::RestartSupervisedChild {
                service_name,
                old_gen,
                new_gen,
            } => {
                details.push(format!(
                    "service `{service_name}` layout changed -> child restart (gen {old_gen} -> {new_gen})"
                ));
            }
        }
    }
    if !report.changed_liveviews.is_empty() {
        details.push(format!(
            "{} LiveView template(s) updated",
            report.changed_liveviews.len()
        ));
    }
    let suffix = if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join(", "))
    };
    format!(
        "[dreamvm dev] loaded `{}` gen {} in {:.1} ms{}",
        report.crate_name,
        report.dylib_gen,
        report.swap_elapsed.as_secs_f64() * 1000.0,
        suffix
    )
}

// ============================================================================
// Three-Rung `config/*.exs` Sandbox Diff Engine
// ============================================================================

/// Action selected by the 3-rung `config/*.exs` reload classifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigReloadRung {
    /// Rung 1 (`< 10 ms`, zero restarts): `application:set_env/3` + `Mod:config_change(Changed, New, Removed)`.
    Rung1LiveConfigChange {
        /// OTP application name.
        app: String,
        /// Updated `(key, new_value_repr)` pairs.
        changed: Vec<(String, String)>,
        /// Newly added `(key, value_repr)` pairs.
        added: Vec<(String, String)>,
        /// Removed configuration keys.
        removed: Vec<String>,
    },
    /// Rung 2 (`< 25 ms`): targeted `application:stop(App)` -> `set_env` -> `application:ensure_all_started(App)`.
    Rung2TargetedAppBounce {
        /// OTP application name.
        app: String,
        /// Keys triggering the subtree bounce.
        keys: Vec<String>,
    },
    /// Rung 3a: recompile Elixir modules that read a changed key via `Application.compile_env`.
    Rung3CompileEnvRecompile {
        /// OTP application name.
        app: String,
        /// Keys referenced at compile time.
        keys: Vec<String>,
        /// Modules reading those keys.
        modules: Vec<String>,
    },
    /// Rung 3b: boot-only `:kernel` / VM flag changed; requires held-listener `CoreVm` swap (`[R]` / `[s]`).
    Rung3HeldListenerVmSwap {
        /// Parameter description (`app.key`).
        parameter: String,
    },
}

/// Metadata describing running OTP applications for [`compute_three_rung_config_plan`].
#[derive(Clone, Debug, Default)]
pub struct ConfigEnvMetadata {
    /// Applications whose `.app` specification implements `Mod:config_change/3` (e.g. Phoenix apps, `logger`).
    pub apps_with_config_change: BTreeSet<String>,
    /// Map of `(app, key) -> [ElixirModule]` recorded by `Config.compile_env`.
    pub compile_env_readers: HashMap<(String, String), Vec<String>>,
    /// Boot-only keys on `:kernel` or `:erts` that cannot mutate in place.
    pub boot_only_keys: BTreeSet<(String, String)>,
}

/// Computes the deterministic 3-rung reload plan between `old_cfg` and `new_cfg`
/// (`app -> key -> canonical_term_string`).
#[must_use]
pub fn compute_three_rung_config_plan(
    old_cfg: &BTreeMap<String, BTreeMap<String, String>>,
    new_cfg: &BTreeMap<String, BTreeMap<String, String>>,
    meta: &ConfigEnvMetadata,
) -> Vec<ConfigReloadRung> {
    let mut rungs = Vec::new();
    let all_apps: BTreeSet<&String> = old_cfg.keys().chain(new_cfg.keys()).collect();

    for app in all_apps {
        let empty = BTreeMap::new();
        let prev = old_cfg.get(app).unwrap_or(&empty);
        let next = new_cfg.get(app).unwrap_or(&empty);
        if prev == next {
            continue;
        }

        let mut changed = Vec::new();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        for (k, v_new) in next {
            match prev.get(k) {
                Some(v_old) if v_old != v_new => changed.push((k.clone(), v_new.clone())),
                None => added.push((k.clone(), v_new.clone())),
                _ => {}
            }
        }
        for k in prev.keys() {
            if !next.contains_key(k) {
                removed.push(k.clone());
            }
        }

        let touched_keys: Vec<String> = changed
            .iter()
            .map(|(k, _)| k.clone())
            .chain(added.iter().map(|(k, _)| k.clone()))
            .chain(removed.iter().cloned())
            .collect();

        // Check Rung 3b (boot-only kernel / distribution parameters) first.
        let mut hit_boot_only = false;
        for k in &touched_keys {
            let is_builtin_boot = app == "kernel"
                && matches!(
                    k.as_str(),
                    "inet_dist_listen_min"
                        | "inet_dist_listen_max"
                        | "start_distribution"
                        | "prevent_overlapping_partitions"
                );
            if is_builtin_boot || meta.boot_only_keys.contains(&(app.clone(), k.clone())) {
                rungs.push(ConfigReloadRung::Rung3HeldListenerVmSwap {
                    parameter: format!("{app}.{k}"),
                });
                hit_boot_only = true;
            }
        }
        if hit_boot_only {
            continue;
        }

        // Check Rung 3a (`Application.compile_env` readers).
        let mut compile_keys = Vec::new();
        let mut compile_mods = BTreeSet::new();
        for k in &touched_keys {
            if let Some(mods) = meta.compile_env_readers.get(&(app.clone(), k.clone()))
                && !mods.is_empty()
            {
                compile_keys.push(k.clone());
                compile_mods.extend(mods.iter().cloned());
            }
        }
        if !compile_mods.is_empty() {
            rungs.push(ConfigReloadRung::Rung3CompileEnvRecompile {
                app: app.clone(),
                keys: compile_keys,
                modules: compile_mods.into_iter().collect(),
            });
        }

        // Choose Rung 1 vs Rung 2 for runtime application env updates.
        if app == "logger" || meta.apps_with_config_change.contains(app) {
            rungs.push(ConfigReloadRung::Rung1LiveConfigChange {
                app: app.clone(),
                changed,
                added,
                removed,
            });
        } else {
            rungs.push(ConfigReloadRung::Rung2TargetedAppBounce {
                app: app.clone(),
                keys: touched_keys,
            });
        }
    }

    rungs
}

/// Parses simple Elixir `config :app, key: val` / `config :app, Mod, key: val` or Erlang `.config`
/// snapshots for fast throwaway diffing when `Config.Reader` is evaluated.
///
/// # Errors
///
/// Returns an error string when config lines are malformed or brackets are unbalanced.
pub fn parse_elixir_config_snapshot(
    source: &str,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut open_delims = 0i32;
    for (line_idx, raw_line) in source.lines().enumerate() {
        let trimmed = raw_line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        for ch in trimmed.chars() {
            match ch {
                '[' | '{' | '(' => open_delims += 1,
                ']' | '}' | ')' => open_delims -= 1,
                _ => {}
            }
        }
        if let Some(rest) = trimmed.strip_prefix("config ") {
            let Some((app_tok, kv_part)) = rest.split_once(',') else {
                return Err(format!(
                    "config syntax error on line {}: expected `,` after application atom",
                    line_idx + 1
                ));
            };
            let app = app_tok.trim().trim_start_matches(':').to_owned();
            if app.is_empty() {
                return Err(format!(
                    "config syntax error on line {}: empty application name",
                    line_idx + 1
                ));
            }
            let app_map = out.entry(app).or_default();
            let kv_trimmed = kv_part.trim();
            if let Some((k, v)) = kv_trimmed.split_once(':') {
                let key = k.trim().to_owned();
                let val = v.trim().to_owned();
                if !key.is_empty() && !val.is_empty() {
                    app_map.insert(key, val);
                }
            }
        }
    }
    if open_delims != 0 {
        return Err("unbalanced brackets or parentheses in config file".to_owned());
    }
    Ok(out)
}

// ============================================================================
// Live Background `deps` Hot-Mounting Discovery
// ============================================================================

/// Discovers newly compiled `_build/<env>/lib/*/ebin` or `build/dev/erlang/*/ebin` directories
/// that are not yet mounted in `known_ebins`.
#[must_use]
pub fn discover_new_dep_ebins(
    project_root: &Path,
    known_ebins: &BTreeSet<PathBuf>,
) -> Vec<(String, PathBuf)> {
    let mut discovered = Vec::new();
    let search_bases = [
        project_root.join("_build/dev/lib"),
        project_root.join("_build/default/lib"),
        project_root.join("build/dev/erlang"),
    ];
    for base in &search_bases {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        for entry in entries.flatten() {
            let ebin = entry.path().join("ebin");
            if ebin.is_dir() && !known_ebins.contains(&ebin) {
                let app_name = entry.file_name().to_string_lossy().into_owned();
                discovered.push((app_name, ebin));
            }
        }
    }
    discovered.sort_by(|a, b| a.0.cmp(&b.0));
    discovered
}

// ============================================================================
// Dismissible Browser Polyglot Dev Error Overlay + Loopback Server
// ============================================================================

/// Current state served by the **Polyglot Dev Error Overlay** loopback server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevOverlayState {
    /// Monotonic revision incremented on every error or clean recovery.
    pub revision: u64,
    /// Language / subsystem label (`"Rust"`, `"Elixir"`, `"Gleam"`, `"Erlang"`, `"Config"`, `"ABI"`).
    pub subsystem: String,
    /// Deduplicated root-cause diagnostics (`empty` means clean / auto-clear!).
    pub diagnostics: Vec<DevCompileDiagnostic>,
}

/// Renders a self-contained, dismissible HTML snippet for the **Polyglot Dev Error Overlay**.
///
/// When `state.diagnostics` is empty, renders an empty hidden container so an open browser
/// clears any prior error banner immediately on clean save.
#[must_use]
pub fn render_dev_error_overlay_html(state: &DevOverlayState) -> String {
    if state.diagnostics.is_empty() {
        return format!(
            "<!-- dreamvm-dev-overlay:clean rev={} --><div id=\"dreamvm-dev-overlay\" data-status=\"clean\" data-rev=\"{}\" hidden></div>",
            state.revision, state.revision
        );
    }
    let root = &state.diagnostics[0];
    let escaped_msg = html_escape(&root.message);
    let escaped_loc = html_escape(&format!("{}:{}:{}", root.file, root.line, root.column));
    let escaped_sub = html_escape(if state.subsystem.is_empty() {
        "Polyglot Build"
    } else {
        &state.subsystem
    });

    let mut secondary_html = String::new();
    if state.diagnostics.len() > 1 {
        secondary_html.push_str("<details style=\"margin-top:12px;\"><summary style=\"cursor:pointer;color:#94a3b8;\">Additional diagnostics (");
        secondary_html.push_str(&(state.diagnostics.len() - 1).to_string());
        secondary_html.push_str(")</summary><ul style=\"margin-top:8px;padding-left:18px;\">");
        for extra in &state.diagnostics[1..] {
            secondary_html.push_str(&format!(
                "<li><code>{}</code>: {}</li>",
                html_escape(&format!("{}:{}:{}", extra.file, extra.line, extra.column)),
                html_escape(&extra.message)
            ));
        }
        secondary_html.push_str("</ul></details>");
    }

    format!(
        r#"<div id="dreamvm-dev-overlay" data-status="error" data-rev="{rev}" role="alert" style="position:fixed;inset:16px;z-index:2147483647;background:rgba(15,23,42,0.97);color:#f8fafc;border:2px solid #ef4444;border-radius:12px;padding:20px;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;overflow:auto;box-shadow:0 25px 50px -12px rgba(0,0,0,0.6);">
  <div style="display:flex;justify-content:space-between;align-items:center;border-bottom:1px solid #334155;padding-bottom:12px;margin-bottom:14px;">
    <div>
      <span style="background:#ef4444;color:#fff;padding:3px 8px;border-radius:6px;font-weight:700;font-size:12px;margin-right:10px;">{sub} Error</span>
      <strong style="font-size:14px;">Generation N kept running safely — fix and save to hot-reload</strong>
    </div>
    <button type="button" aria-label="Dismiss overlay" onclick="this.closest('#dreamvm-dev-overlay').remove()" style="background:#1e293b;color:#e2e8f0;border:1px solid #475569;border-radius:6px;padding:4px 10px;cursor:pointer;">Dismiss [Esc]</button>
  </div>
  <div style="color:#fca5a5;font-size:13px;margin-bottom:8px;">Root cause at <code>{loc}</code></div>
  <pre style="background:#020617;color:#f1f5f9;padding:14px;border-radius:8px;overflow-x:auto;white-space:pre-wrap;margin:0;">{msg}</pre>
  {secondary}
</div>"#,
        rev = state.revision,
        sub = escaped_sub,
        loc = escaped_loc,
        msg = escaped_msg,
        secondary = secondary_html,
    )
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Handle to the running loopback **Polyglot Dev Error Overlay** HTTP server.
pub struct DevOverlayServer {
    addr: SocketAddr,
    state: Arc<Mutex<DevOverlayState>>,
    stop: Arc<AtomicBool>,
}

impl DevOverlayServer {
    /// Starts the loopback overlay HTTP server (`127.0.0.1:<port>`).
    ///
    /// # Errors
    ///
    /// Returns an [`std::io::Error`] if binding the loopback listener fails.
    pub fn start(port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(DevOverlayState::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let state_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("dreamvm-dev-overlay".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                            let mut req_buf = [0u8; 1024];
                            let n = stream.read(&mut req_buf).unwrap_or(0);
                            let req = String::from_utf8_lossy(&req_buf[..n]);
                            let path = req
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");
                            let snap = state_bg
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .clone();
                            let (content_type, body) = if path.starts_with("/overlay.js") {
                                (
                                    "application/javascript; charset=utf-8",
                                    render_overlay_client_js(addr),
                                )
                            } else if path.starts_with("/status.json") {
                                let status = if snap.diagnostics.is_empty() {
                                    "clean"
                                } else {
                                    "error"
                                };
                                let html_json = serde_json::to_string(
                                    &render_dev_error_overlay_html(&snap),
                                )
                                .unwrap_or_else(|_| "\"\"".to_owned());
                                (
                                    "application/json; charset=utf-8",
                                    format!(
                                        "{{\"revision\":{},\"status\":\"{}\",\"html\":{}}}",
                                        snap.revision, status, html_json
                                    ),
                                )
                            } else {
                                (
                                    "text/html; charset=utf-8",
                                    render_dev_error_overlay_html(&snap),
                                )
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(40));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self { addr, state, stop })
    }

    /// Bound loopback socket address (`127.0.0.1:<port>`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Publishes compilation/reload errors to the overlay (leaving Gen `N` alive).
    pub fn publish_errors(&self, subsystem: &str, diagnostics: Vec<DevCompileDiagnostic>) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.revision += 1;
        guard.subsystem = subsystem.to_owned();
        guard.diagnostics = diagnostics;
    }

    /// Clears all active errors on clean save/reload.
    pub fn clear(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.diagnostics.is_empty() {
            guard.revision += 1;
            guard.subsystem.clear();
            guard.diagnostics.clear();
        }
    }
}

impl Drop for DevOverlayServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn render_overlay_client_js(addr: SocketAddr) -> String {
    format!(
        r#"(() => {{
  let lastRev = 0;
  document.addEventListener('keydown', (ev) => {{
    if (ev.key === 'Escape') {{
      const el = document.getElementById('dreamvm-dev-overlay');
      if (el) el.remove();
    }}
  }});
  setInterval(async () => {{
    try {{
      const res = await fetch('http://{addr}/status.json');
      const data = await res.json();
      if (data.revision === lastRev) return;
      lastRev = data.revision;
      const prev = document.getElementById('dreamvm-dev-overlay');
      if (prev) prev.remove();
      if (data.status === 'error' && data.html) {{
        document.body.insertAdjacentHTML('beforeend', data.html);
      }}
    }} catch (_) {{}}
  }}, 400);
}})();"#
    )
}

// ============================================================================
// 1-Key Terminal Action Dispatcher
// ============================================================================

/// Interactive 1-key terminal command recognized by `dreamvm dev`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalShortcut {
    /// `[r]` — reload changed modules / restart drifted child subtree.
    ReloadChanged,
    /// `[k]` — terminate & supervisor-restart stranded `old`-code PIDs.
    KillStrandedOldPids,
    /// `[R]` — trigger zero-drop full host rebuild (`LISTEN_FDS` / `SCM_RIGHTS`).
    FullZeroDropRebuild,
    /// `[f]` — enable `:force_build` for `RustlerPrecompiled` packages in this session.
    ForceBuildPrecompiled,
    /// `[s]` — print live `dreamvm:code_info/0` status summary.
    PrintCodeInfoStatus,
    /// `[w]` — explain last reload verdict and toggle warning verbosity.
    ExplainLastVerdict,
    /// `[o]` — open root error location in `$EDITOR` (or browser URL).
    OpenInEditor,
}

/// Maps a pressed character to a [`TerminalShortcut`].
#[must_use]
pub const fn parse_terminal_shortcut(ch: char) -> Option<TerminalShortcut> {
    match ch {
        'r' => Some(TerminalShortcut::ReloadChanged),
        'k' => Some(TerminalShortcut::KillStrandedOldPids),
        'R' => Some(TerminalShortcut::FullZeroDropRebuild),
        'f' => Some(TerminalShortcut::ForceBuildPrecompiled),
        's' => Some(TerminalShortcut::PrintCodeInfoStatus),
        'w' => Some(TerminalShortcut::ExplainLastVerdict),
        'o' => Some(TerminalShortcut::OpenInEditor),
        _ => None,
    }
}

/// Formats the interactive shortcut help bar shown by `dreamvm dev`.
#[must_use]
pub const fn shortcut_status_bar() -> &'static str {
    "[dreamvm dev] keys: [r] reload  [k] clear old-code PIDs  [R] zero-drop rebuild  [f] force-build NIFs  [s] code_info  [w] verdict  [o] editor"
}

// ============================================================================
// Entry Point (`dreamvm dev`)
// ============================================================================

/// Executes the `dreamvm dev` subcommand.
pub fn run(args: DevArgs, bundle: RuntimeBundle) -> ExitCode {
    if !DevReloadRegistry::is_dlopen_available() {
        eprintln!(
            "dreamvm dev: in-process native hot-reload is compiled out of `--release` production binaries (ADR 0066); use a development build or `dreamvm daemon` for production."
        );
        return ExitCode::from(EXIT_USAGE);
    }

    let project_dir = args
        .path
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let topology = match detect_project_topology(&project_dir) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("dreamvm dev: {err}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    DEV_MODE_ACTIVE.store(true, Ordering::Release);
    if args.force_build {
        FORCE_BUILD_PRECOMPILED.store(true, Ordering::Release);
    }

    let overlay = if args.no_overlay {
        None
    } else {
        DevOverlayServer::start(args.overlay_port).ok()
    };
    if let Some(ov) = &overlay {
        eprintln!(
            "[dreamvm dev] Polyglot Dev Error Overlay listening on http://{}/overlay.js",
            ov.local_addr()
        );
    }
    eprintln!("{}", shortcut_status_bar());

    match topology {
        DevTopology::BeamOuter { root, tool } => {
            run_beam_outer(&root, tool, &args, bundle, overlay)
        }
        DevTopology::RustOuter {
            root,
            package_name,
            bin_name,
        } => run_rust_outer(&root, &package_name, &bin_name, &args, overlay),
    }
}

fn run_beam_outer(
    root: &Path,
    tool: BeamBuildTool,
    args: &DevArgs,
    bundle: RuntimeBundle,
    overlay: Option<DevOverlayServer>,
) -> ExitCode {
    let session = match ensure_global_dev_session(root) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("dreamvm dev: {err}");
            return ExitCode::FAILURE;
        }
    };

    // Pre-discover and prebuild any leaf Rust crates in `native/*/Cargo.toml`.
    let leaves = discover_leaf_rust_crates(root);
    for leaf in &leaves {
        eprintln!(
            "[dreamvm dev] prebuilding leaf Rust crate `{}`...",
            leaf.package_name
        );
        match build_dev_leaf_cdylib(
            leaf,
            &session.dream_crates_dir,
            &session.work_dir,
            &session.cargo_target_dir,
        ) {
            Ok(cdylib_path) => match session
                .registry
                .load_crate_generation(&leaf.package_name, &cdylib_path)
            {
                Ok(report) => {
                    if let Some(ov) = &overlay {
                        ov.clear();
                    }
                    eprintln!("{}", format_reload_report_banner(&report));
                }
                Err(err) => {
                    eprintln!("dreamvm dev: failed to load `{}`: {err}", leaf.package_name);
                    if args.once {
                        return ExitCode::FAILURE;
                    }
                }
            },
            Err(diags) => {
                if let Some(ov) = &overlay {
                    ov.publish_errors("Rust", diags.clone());
                }
                for d in &diags {
                    eprintln!("  {}:{}:{}: {}", d.file, d.line, d.column, d.message);
                }
                if args.once {
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    if args.once {
        eprintln!(
            "[dreamvm dev] verified {:?} topology at {} ({} leaf Rust crate(s))",
            tool,
            root.display(),
            leaves.len()
        );
        return ExitCode::from(EXIT_SUCCESS);
    }

    // Start background file watcher for Rust leaf crates, `config/*.exs`, and `deps` manifests.
    let stop_watcher = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_watcher);
    let root_bg = root.to_path_buf();
    let session_bg = Arc::clone(&session);
    let overlay_arc = overlay.map(Arc::new);
    let overlay_bg = overlay_arc.clone();

    let _watcher = std::thread::Builder::new()
        .name("dreamvm-dev-watcher".into())
        .spawn(move || {
            beam_outer_watch_loop(&root_bg, tool, &session_bg, overlay_bg.as_deref(), &stop_bg);
        });

    let prev_cwd = std::env::current_dir().ok();
    let _ = std::env::set_current_dir(root);

    let exit = match tool {
        BeamBuildTool::Mix { is_phoenix } => {
            let mut mix_args = if !args.runner_args.is_empty() {
                args.runner_args.clone()
            } else if is_phoenix {
                vec!["-S".to_owned(), "mix".to_owned(), "phx.server".to_owned()]
            } else {
                vec!["-S".to_owned(), "mix".to_owned()]
            };
            let flags = crate::iex_erl_flags_for_bundle(std::mem::take(&mut mix_args), &bundle);
            daemon_cmd::run_as_erl_tool_with_bundle("iex", flags, bundle, false)
        }
        BeamBuildTool::Gleam => {
            match run_external_producer_tool("gleam", root, "run", &args.runner_args) {
                Ok(true) => ExitCode::from(EXIT_SUCCESS),
                Ok(false) => ExitCode::FAILURE,
                Err(e) => {
                    eprintln!("dreamvm dev: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        BeamBuildTool::Rebar3 => {
            match run_external_producer_tool("rebar3", root, "shell", &args.runner_args) {
                Ok(true) => ExitCode::from(EXIT_SUCCESS),
                Ok(false) => ExitCode::FAILURE,
                Err(e) => {
                    eprintln!("dreamvm dev: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        BeamBuildTool::DreamManifest => {
            daemon_cmd::run_as_erl_tool_with_bundle("erl", args.runner_args.clone(), bundle, false)
        }
    };

    stop_watcher.store(true, Ordering::Release);
    if let Some(prev) = prev_cwd {
        let _ = std::env::set_current_dir(prev);
    }
    exit
}

fn beam_outer_watch_loop(
    root: &Path,
    tool: BeamBuildTool,
    session: &Arc<GlobalDevSession>,
    overlay: Option<&DevOverlayServer>,
    stop: &AtomicBool,
) {
    let mut rust_stamps = snapshot_tree_mtimes(&root.join("native"), &["rs", "toml"]);
    let mut config_stamps = snapshot_tree_mtimes(&root.join("config"), &["exs", "config"]);
    let mut config_values = read_all_configs(&root.join("config")).unwrap_or_default();
    let mut dep_manifest_stamp = snapshot_files_mtimes(&[
        root.join("mix.exs"),
        root.join("mix.lock"),
        root.join("gleam.toml"),
        root.join("rebar.config"),
    ]);
    let mut known_ebins: BTreeSet<PathBuf> = discover_new_dep_ebins(root, &BTreeSet::new())
        .into_iter()
        .map(|(_, p)| p)
        .collect();

    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(200));

        // 1. Watch `native/` Rust leaf crates -> incremental `build_dev_leaf_cdylib` + `RTLD_NODELETE` swap!
        let next_rust = snapshot_tree_mtimes(&root.join("native"), &["rs", "toml"]);
        if next_rust != rust_stamps {
            rust_stamps = next_rust;
            for leaf in discover_leaf_rust_crates(root) {
                match build_dev_leaf_cdylib(
                    &leaf,
                    &session.dream_crates_dir,
                    &session.work_dir,
                    &session.cargo_target_dir,
                ) {
                    Ok(cdylib_path) => {
                        if let Ok(report) = session
                            .registry
                            .load_crate_generation(&leaf.package_name, &cdylib_path)
                        {
                            if let Some(ov) = overlay {
                                ov.clear();
                            }
                            let banner = format_reload_report_banner(&report);
                            eprintln!("{banner}");
                            *session
                                .last_verdict
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner) = banner;
                        }
                    }
                    Err(diags) => {
                        if let Some(ov) = overlay {
                            ov.publish_errors("Rust", diags.clone());
                        }
                        if let Some(first) = diags.first() {
                            eprintln!(
                                "[dreamvm dev] Rust compile error ({}:{}:{}): {} — keeping previous generation active",
                                first.file, first.line, first.column, first.message
                            );
                        }
                    }
                }
            }
        }

        // 2. Watch `config/*.exs` -> 3-Rung sandbox diff!
        let next_cfg_stamps = snapshot_tree_mtimes(&root.join("config"), &["exs", "config"]);
        if next_cfg_stamps != config_stamps {
            config_stamps = next_cfg_stamps;
            match read_all_configs(&root.join("config")) {
                Ok(next_vals) => {
                    if let Some(ov) = overlay {
                        ov.clear();
                    }
                    let plan = compute_three_rung_config_plan(
                        &config_values,
                        &next_vals,
                        &ConfigEnvMetadata::default(),
                    );
                    config_values = next_vals;
                    for step in &plan {
                        eprintln!("[dreamvm dev] config reload: {step:?}");
                    }
                }
                Err(err) => {
                    let diag = DevCompileDiagnostic {
                        file: root.join("config").display().to_string(),
                        line: 1,
                        column: 1,
                        message: err.clone(),
                        rendered: err,
                    };
                    if let Some(ov) = overlay {
                        ov.publish_errors("Config", vec![diag]);
                    }
                }
            }
        }

        // 3. Watch `mix.exs` / `gleam.toml` / `rebar.config` -> background `deps` build & ebin discovery!
        let next_deps = snapshot_files_mtimes(&[
            root.join("mix.exs"),
            root.join("mix.lock"),
            root.join("gleam.toml"),
            root.join("rebar.config"),
        ]);
        if next_deps != dep_manifest_stamp {
            dep_manifest_stamp = next_deps;
            eprintln!(
                "[dreamvm dev] dependency manifest changed; building new dependencies in background..."
            );
            let ok = match tool {
                BeamBuildTool::Mix { .. } => {
                    run_dream_mix_subcommand(root, &["deps.get"])
                        && run_dream_mix_subcommand(root, &["deps.compile"])
                }
                BeamBuildTool::Gleam => {
                    run_external_producer_tool("gleam", root, "build", &[]).unwrap_or(false)
                }
                BeamBuildTool::Rebar3 => {
                    run_external_producer_tool("rebar3", root, "compile", &[]).unwrap_or(false)
                }
                BeamBuildTool::DreamManifest => true,
            };
            if ok {
                for (app, ebin) in discover_new_dep_ebins(root, &known_ebins) {
                    eprintln!(
                        "[dreamvm dev] hot-mounted dependency `{app}` ({})",
                        ebin.display()
                    );
                    known_ebins.insert(ebin);
                }
            }
        }
    }
}

fn read_all_configs(
    config_dir: &Path,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut merged: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(config_dir) else {
        return Ok(merged);
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "exs"))
        .collect();
    paths.sort();
    for path in paths {
        let src = std::fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let parsed = parse_elixir_config_snapshot(&src)?;
        for (app, kv) in parsed {
            merged.entry(app).or_default().extend(kv);
        }
    }
    Ok(merged)
}

// ============================================================================
// Topology B: Rust-Outer Supervisor (`SCM_RIGHTS` Zero-`ECONNREFUSED` Handoff)
// ============================================================================

fn run_rust_outer(
    root: &Path,
    package_name: &str,
    bin_name: &str,
    args: &DevArgs,
    overlay: Option<DevOverlayServer>,
) -> ExitCode {
    let target_dir = resolve_cargo_target_dir(root);
    eprintln!(
        "[dreamvm dev] building outer Rust binary `{bin_name}` (package `{package_name}`)..."
    );
    let bin_path = match cargo_build_outer_bin(root, package_name, bin_name, &target_dir) {
        Ok(p) => p,
        Err(diags) => {
            if let Some(ov) = &overlay {
                ov.publish_errors("Rust", diags.clone());
            }
            for d in &diags {
                eprintln!("  {}:{}:{}: {}", d.file, d.line, d.column, d.message);
            }
            return ExitCode::FAILURE;
        }
    };

    if args.once {
        eprintln!(
            "[dreamvm dev] verified RustOuter binary `{bin_name}` at {}",
            bin_path.display()
        );
        return ExitCode::from(EXIT_SUCCESS);
    }

    #[cfg(unix)]
    {
        run_rust_outer_unix_supervisor(
            root,
            package_name,
            bin_name,
            &target_dir,
            bin_path,
            args,
            overlay,
        )
    }
    #[cfg(not(unix))]
    {
        let status = Command::new(&bin_path)
            .args(&args.runner_args)
            .current_dir(root)
            .env("DREAMVM_DEV", "1")
            .status();
        match status {
            Ok(s) if s.success() => ExitCode::from(EXIT_SUCCESS),
            _ => ExitCode::FAILURE,
        }
    }
}

#[cfg(unix)]
fn run_rust_outer_unix_supervisor(
    root: &Path,
    package_name: &str,
    bin_name: &str,
    target_dir: &Path,
    initial_bin: PathBuf,
    args: &DevArgs,
    overlay: Option<DevOverlayServer>,
) -> ExitCode {
    use std::os::unix::net::UnixListener;

    let sock_dir = match tempfile::Builder::new()
        .prefix("dreamvm-dev-handoff-")
        .tempdir()
    {
        Ok(d) => d,
        Err(e) => {
            eprintln!("dreamvm dev: failed to create socket dir: {e}");
            return ExitCode::FAILURE;
        }
    };
    let register_sock_path = sock_dir.path().join("register.sock");
    let handoff_sock_path = sock_dir.path().join("handoff.sock");
    let Ok(register_listener) = UnixListener::bind(&register_sock_path) else {
        eprintln!("dreamvm dev: failed to bind register socket");
        return ExitCode::FAILURE;
    };
    let _ = register_listener.set_nonblocking(true);
    let Ok(handoff_listener) = UnixListener::bind(&handoff_sock_path) else {
        eprintln!("dreamvm dev: failed to bind handoff socket");
        return ExitCode::FAILURE;
    };
    let _ = handoff_listener.set_nonblocking(true);

    let held_listeners: Arc<Mutex<HashMap<String, TcpListener>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let generation = AtomicU64::new(1);

    let mut current_child = match spawn_outer_generation(
        &initial_bin,
        root,
        args,
        &register_sock_path,
        None,
        generation.load(Ordering::Relaxed),
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dreamvm dev: failed to spawn `{bin_name}`: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut src_stamps = snapshot_tree_mtimes(&root.join("src"), &["rs"]);
    loop {
        // Drain newly registered listeners from active child (`ENV_REGISTER_SOCK`).
        while let Ok((stream, _)) = register_listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            if let Ok((label, tcp)) = dreamvm_dev_reload::recv_listener_scm_rights(&stream) {
                eprintln!("[dreamvm dev] holding listener `{label}` for zero-drop handoff");
                held_listeners
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(label, tcp);
            }
        }

        if let Ok(Some(status)) = current_child.try_wait() {
            return if status.success() {
                ExitCode::from(EXIT_SUCCESS)
            } else {
                ExitCode::FAILURE
            };
        }

        std::thread::sleep(Duration::from_millis(200));
        let next_stamps = snapshot_tree_mtimes(&root.join("src"), &["rs"]);
        if next_stamps == src_stamps {
            continue;
        }
        src_stamps = next_stamps;

        let next_gen = generation.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "[dreamvm dev] outer source changed; building generation {next_gen} in background while gen {} keeps serving...",
            next_gen - 1
        );
        let rebuilt_bin = match cargo_build_outer_bin(root, package_name, bin_name, target_dir) {
            Ok(p) => {
                if let Some(ov) = &overlay {
                    ov.clear();
                }
                p
            }
            Err(diags) => {
                if let Some(ov) = &overlay {
                    ov.publish_errors("Rust", diags.clone());
                }
                if let Some(first) = diags.first() {
                    eprintln!(
                        "[dreamvm dev] build failed ({}:{}:{}): {} — gen {} continues serving uninterrupted",
                        first.file,
                        first.line,
                        first.column,
                        first.message,
                        next_gen - 1
                    );
                }
                continue;
            }
        };

        let Ok(next_child) = spawn_outer_generation(
            &rebuilt_bin,
            root,
            args,
            &register_sock_path,
            Some(&handoff_sock_path),
            next_gen,
        ) else {
            continue;
        };

        // Serve `SCM_RIGHTS` listener handoff to `next_child` before draining `current_child`!
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok((stream, _)) = handoff_listener.accept() {
                let guard = held_listeners
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for (label, tcp) in guard.iter() {
                    let _ = dreamvm_dev_reload::send_listener_scm_rights(&stream, tcp, label);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        // Politely terminate previous generation now that Gen N+1 holds the listening socket!
        let old_pid = nix::unistd::Pid::from_raw(current_child.id() as i32);
        let _ = nix::sys::signal::kill(old_pid, nix::sys::signal::Signal::SIGTERM);
        let _ = current_child.wait();
        current_child = next_child;
        eprintln!(
            "[dreamvm dev] switched traffic to `{bin_name}` gen {next_gen} (0 dropped connections)"
        );
    }
}

fn spawn_outer_generation(
    bin_path: &Path,
    root: &Path,
    args: &DevArgs,
    register_sock: &Path,
    handoff_sock: Option<&Path>,
    generation: u64,
) -> std::io::Result<Child> {
    let mut cmd = Command::new(bin_path);
    cmd.args(&args.runner_args)
        .current_dir(root)
        .env("DREAMVM_DEV", "1")
        .env("DREAMVM_DEV_GENERATION", generation.to_string())
        .env(
            dreamvm_dev_reload::ENV_REGISTER_SOCK,
            register_sock.as_os_str(),
        );
    if let Some(port) = args.port {
        cmd.env("PORT", port.to_string());
    }
    if let Some(hsock) = handoff_sock {
        cmd.env(dreamvm_dev_reload::ENV_HANDOFF_SOCK, hsock.as_os_str());
    }
    cmd.spawn()
}

fn cargo_build_outer_bin(
    root: &Path,
    package_name: &str,
    bin_name: &str,
    target_dir: &Path,
) -> Result<PathBuf, Vec<DevCompileDiagnostic>> {
    let output = Command::new("cargo")
        .arg("build")
        .arg("--package")
        .arg(package_name)
        .arg("--bin")
        .arg(bin_name)
        .arg("--message-format=json")
        .current_dir(root)
        .env("CARGO_TARGET_DIR", target_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| {
            vec![DevCompileDiagnostic {
                file: root.join("Cargo.toml").display().to_string(),
                line: 1,
                column: 1,
                message: format!("failed to invoke cargo: {e}"),
                rendered: String::new(),
            }]
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut artifact: Option<PathBuf> = None;
    let mut diags = Vec::new();
    let mut seen = BTreeSet::new();

    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("reason").and_then(serde_json::Value::as_str) {
            Some("compiler-artifact") => {
                let is_bin = val
                    .get("target")
                    .and_then(|t| t.get("name"))
                    .and_then(serde_json::Value::as_str)
                    == Some(bin_name);
                if is_bin
                    && let Some(exe) = val.get("executable").and_then(serde_json::Value::as_str)
                {
                    artifact = Some(PathBuf::from(exe));
                }
            }
            Some("compiler-message") => {
                if let Some(msg_obj) = val.get("message")
                    && msg_obj.get("level").and_then(serde_json::Value::as_str) == Some("error")
                {
                    let msg_text = msg_obj
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("compile error")
                        .to_owned();
                    let rendered = msg_obj
                        .get("rendered")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let primary = msg_obj
                        .get("spans")
                        .and_then(serde_json::Value::as_array)
                        .and_then(|spans| {
                            spans
                                .iter()
                                .find(|s| {
                                    s.get("is_primary").and_then(serde_json::Value::as_bool)
                                        == Some(true)
                                })
                                .or_else(|| spans.first())
                        });
                    let (file, ln, col) = match primary {
                        Some(sp) => (
                            sp.get("file_name")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("<unknown>")
                                .to_owned(),
                            sp.get("line_start")
                                .and_then(serde_json::Value::as_u64)
                                .unwrap_or(1) as usize,
                            sp.get("column_start")
                                .and_then(serde_json::Value::as_u64)
                                .unwrap_or(1) as usize,
                        ),
                        None => ("<unknown>".to_owned(), 1usize, 1usize),
                    };
                    if seen.insert((file.clone(), ln, msg_text.clone())) {
                        diags.push(DevCompileDiagnostic {
                            file,
                            line: ln,
                            column: col,
                            message: msg_text,
                            rendered,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    if output.status.success()
        && let Some(bin) = artifact
    {
        return Ok(bin);
    }
    if diags.is_empty() {
        diags.push(DevCompileDiagnostic {
            file: root.join("Cargo.toml").display().to_string(),
            line: 1,
            column: 1,
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            rendered: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Err(diags)
}

fn snapshot_tree_mtimes(dir: &Path, extensions: &[&str]) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut map = BTreeMap::new();
    collect_mtimes(dir, extensions, &mut map);
    map
}

fn collect_mtimes(dir: &Path, extensions: &[&str], out: &mut BTreeMap<PathBuf, (u64, SystemTime)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name();
            if name == "target" || name == "_build" || name == ".git" {
                continue;
            }
            collect_mtimes(&path, extensions, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| extensions.contains(&ext))
            && let Ok(meta) = entry.metadata()
            && let Ok(mtime) = meta.modified()
        {
            out.insert(path, (meta.len(), mtime));
        }
    }
}

fn snapshot_files_mtimes(files: &[PathBuf]) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut map = BTreeMap::new();
    for path in files {
        if let Ok(meta) = std::fs::metadata(path)
            && let Ok(mtime) = meta.modified()
        {
            map.insert(path.clone(), (meta.len(), mtime));
        }
    }
    map
}

/// Toggles warning verbosity (`[w]`) and returns the new setting.
pub fn toggle_warnings_display() -> bool {
    !SHOW_WARNINGS.fetch_xor(true, Ordering::AcqRel)
}

fn run_dream_mix_subcommand(root: &Path, mix_args: &[&str]) -> bool {
    let Ok(self_exe) = std::env::current_exe() else {
        return false;
    };
    Command::new(self_exe)
        .arg("mix")
        .args(mix_args)
        .current_dir(root)
        .env("DREAMVM_DEV", "1")
        .status()
        .is_ok_and(|s| s.success())
}

fn resolve_external_producer_executable(tool_name: &str) -> Option<PathBuf> {
    let self_canon = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let path_var = std::env::var_os("PATH")?;
    let exe_name = format!("{tool_name}{}", std::env::consts::EXE_SUFFIX);
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(&exe_name);
        if candidate.is_file() {
            if let (Some(self_p), Ok(cand_p)) = (&self_canon, candidate.canonicalize())
                && &cand_p == self_p
            {
                continue;
            }
            return Some(candidate);
        }
    }
    None
}

fn run_external_producer_tool(
    tool_name: &str,
    root: &Path,
    subcmd: &str,
    extra_args: &[String],
) -> Result<bool, String> {
    let exe = resolve_external_producer_executable(tool_name)
        .ok_or_else(|| format!("`{tool_name}` executable not found on PATH"))?;
    let env_store = dreamvm_resources::env_store::EnvStore::from_host();
    let _guard = dreamvm_host_runtime::install_child_commands(
        &env_store,
        &dreamvm_host_runtime::ChildCommandPolicy::current_executable(),
        false,
    )
    .ok();
    let mut cmd = Command::new(exe);
    cmd.arg(subcmd)
        .args(extra_args)
        .current_dir(root)
        .env("DREAMVM_DEV", "1");
    if let Some(patched_path) = env_store.get("PATH") {
        cmd.env("PATH", patched_path);
    }
    cmd.status()
        .map(|s| s.success())
        .map_err(|e| format!("failed to launch `{tool_name}`: {e}"))
}
