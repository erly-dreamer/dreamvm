//! Code path assembly and OTP source discovery.

use super::*;

/// Assemble the runtime code search path (D1b) and install it on the scheduler.
///
/// The precedence BEAM uses (`code_server.erl::add_loader_path/2`, ADR
/// 0010) is `-pa` ++ `ERL_LIBS`(`*/ebin`) ++ `dream.toml [code] paths` ++
/// `-pz`. `-pa`/`-pz` come from the forward-compat OTP flags + `--vm-args`
/// file; `ERL_LIBS` from the environment; the file-level `[code] paths` from
/// the resolved `VmConfig`. With the path set, a cross-module call into a
/// not-yet-loaded module resolves its `.beam` on disk via the auto-load hook
/// (`error_handler:undefined_function/3` -> `code:ensure_loaded/1`).
pub(super) fn configure_code_path(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    config: &VmConfig,
    effective_vm_args: Option<&Path>,
    bundle: &dreamvm_code_server::RuntimeBundle,
    env_tuples: &[EnvTuple],
) -> Result<(), DaemonError> {
    use dreamvm_code_server::{CodePath, CodePathSources, vm_args_code_dirs};

    // -pa / -pz from a --vm-args file and/or inline forward-compat flags
    // Later inline -pa groups precede file groups; -pz stays in source order.
    // `effective_vm_args` is `args.vm_args` (CLI) or the release-discovered
    // vm.args (fallback), computed in `run_node`.
    let mut pa: Vec<PathBuf> = Vec::new();
    let mut pz: Vec<PathBuf> = Vec::new();

    let parsed_file = if let Some(loaded) = &args.loaded_vm_args {
        Some(loaded.clone())
    } else if let Some(path) = effective_vm_args {
        Some(read_vm_args(path)?)
    } else {
        None
    };
    if let Some(parsed) = &parsed_file {
        let dirs = vm_args_code_dirs(parsed);
        pa.extend(dirs.pa);
        pz.extend(dirs.pz);
    }
    if let Some(parsed) = &args.parsed_erl_flags {
        let mut dirs = vm_args_code_dirs(parsed);
        dirs.pa.append(&mut pa);
        pa = dirs.pa;
        pz.extend(dirs.pz);
    } else if !args.erl_flags.is_empty() {
        let parsed = erl_flags_to_vm_args(&args.erl_flags);
        let mut dirs = vm_args_code_dirs(&parsed);
        dirs.pa.append(&mut pa);
        pa = dirs.pa;
        pz.extend(dirs.pz);
    }

    let sources = CodePathSources {
        pa,
        // `-pz` is held out of the source assembly and appended strictly last
        // below, AFTER the discovered/embedded OTP kernel/stdlib ebins and `.`.
        // OTP's `code_server:add_pa_pz/3` (`lib/kernel/src/code_server.erl`
        // 608-616) appends `-pz` onto the tail of the fully-built path, so a
        // `-pz` dir can never shadow a kernel/stdlib module. Feeding `-pz`
        // through `from_sources` here would place it ahead of the OTP ebins
        // that are pushed onto `entries` further down -- letting a `-pz`
        // `global.beam` stub shadow the real `kernel` `global` and wedge
        // kernel boot (`undef` on `global:start_link/0`).
        pz: Vec::new(),
        library_dirs: Vec::new(),
        erl_libs: std::env::var_os("ERL_LIBS"),
        dream_toml_paths: config.code_paths.clone(),
        // Boot-script `{path,...}` dirs are applied at boot by
        // `BootExecutor::apply_path_directives` (which expands `$ROOT`/`$<Var>`
        // via erly's `resolve_path`), matching OTP's `init.erl::eval_script`
        // ordering; they are not pre-seeded here.
        boot_paths: Vec::new(),
    };
    let mut path = CodePath::from_sources(&sources);
    bundle.applications().append_code_paths(&mut path);
    let mut entries: Vec<PathBuf> = path.get_path().to_vec();

    // Interactive-shell mode boots the real OTP user_drv/group/shell
    // stack, so kernel + stdlib must be loadable. A named `-boot` (CB-0:
    // e.g. the `erlc` launcher's `-boot no_dot_erlang`) likewise needs the
    // OTP stdlib/compiler ebins -- the boot script primLoads kernel/stdlib
    // and `erl_compile`/`compile` resolve on-demand from the same tree.
    // When no configured source put an OTP tree on the path, discover one
    // (DREAM_OTP_ROOT, else query the `erl` on PATH for code:root_dir()) so
    // `dreamvm erl` / `erlc` work without -pa plumbing. Discovered OTP ebins
    // go AFTER user-supplied dirs, matching erl's "-pa prepends to the
    // standard path" semantics.
    // The Elixir launchers (`elixir`/`iex`, CB-3) inject `-boot no_dot_erlang`
    // so the `application_controller` is up before
    // `application:ensure_all_started(elixir)` runs; that boot also satisfies
    // `needs_otp_libs` here, so kernel/stdlib join the path. Elixir's sibling
    // app ebins (eex/iex/logger/mix/...) are then added by `elixir:start/2` via
    // `code:add_pathsa/2` once `-elixir_root` is honoured (init:get_argument).
    //
    // `!erl_flags.is_empty()` widens the gate to cover `dreamvm erl -noshell
    // -eval '...'` with no `-pa`/`-boot`: such a run is shell=false yet still
    // needs kernel/stdlib so `io:format`/`-eval` resolve. (Empirically: without
    // this, `-noshell -eval 'io:format(...)'` resolved no `io` module and
    // printed nothing.) A bare daemon admits only the mandatory I/O stdlib
    // in addition to configured paths, rather than the full OTP library tree.
    // Resolve the runtime's OTP source independently from whether its ordinary
    // library dirs need appending to this invocation's code path. ERTS
    // preloaded modules are current before any BEAM admission even for a
    // headless daemon, and a caller-provided kernel ebin must not suppress that
    // boot publication.
    let mut embedded_otp: Option<dreamvm_code_server::EmbeddedArchive> = None;
    let mut otp_lib_ebins: Option<Vec<PathBuf>> = None;
    // An assembled application needs the selected OTP archive even when the
    // daemon has no shell, explicit boot script, or forwarded Erlang flags.
    // Its application metadata can name kernel/stdlib dependencies, and the
    // synthetic application-controller boot reads `kernel.app` from this path.
    // Explicit kernel synchronization also admits that application, even when
    // no shell, boot script or application bundle requested OTP library paths.
    // A minimal application bundle still carries no OTP paths.
    let needs_otp_libs = args.shell
        || args.boot.is_some()
        || !args.erl_flags.is_empty()
        || dreamvm_config::kernel_env_value(env_tuples, "sync_nodes_timeout").is_some()
        || (bundle.has_otp() && !bundle.applications().is_empty());
    let explicit_root = args.otp_root.as_deref().or_else(|| {
        extract_root_from_args(args)
            .filter(|r| Path::new(r).join("bin").is_dir() || Path::new(r).join("lib").is_dir())
    });
    let configured_otp_source =
        explicit_root.is_some() || std::env::var_os("DREAM_OTP_ROOT").is_some() || bundle.has_otp();
    let otp_source = if configured_otp_source {
        Some(resolve_otp_source(args, bundle)?)
    } else if let Some(root) = entries
        .iter()
        .find(|path| is_app_ebin(path, "kernel"))
        .and_then(|path| path.parent())
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
    {
        Some(OtpSource::OnDisk(root))
    } else if needs_otp_libs {
        Some(resolve_otp_source(args, bundle)?)
    } else {
        // A minimal native-only bundle does not select an OTP runtime.
        None
    };
    if let Some(otp_source) = otp_source {
        let ebins = match otp_source {
            OtpSource::OnDisk(root) => {
                let ebins = otp_lib_ebins_on_disk(&root).ok_or_else(|| {
                    DaemonError::usage(format!(
                        "OTP root {} has no lib/*/ebin dirs",
                        root.display()
                    ))
                })?;
                // Tracing keeps the REPL tty / `-noshell -eval` stdout clean;
                // `DREAM_LOG=info` recovers it.
                tracing::info!(root = %root.display(), "using OTP libs from on-disk install");
                ebins
            }
            OtpSource::Embedded(embedded) => {
                let ebins = embedded.lib_ebin_dirs();
                tracing::info!(
                    blob_bytes = embedded.blob_len(),
                    app_ebins = ebins.len(),
                    "using embedded OTP set (no on-disk install)"
                );
                embedded_otp = Some(embedded);
                ebins
            }
        };
        otp_lib_ebins = Some(ebins);
    }

    if needs_otp_libs && !entries.iter().any(|p| is_app_ebin(p, "kernel")) {
        let ebins = otp_lib_ebins
            .as_ref()
            .ok_or_else(|| DaemonError::usage("the selected OTP source has no lib/*/ebin dirs"))?;
        for ebin in ebins {
            if !entries.contains(ebin) {
                entries.push(ebin.clone());
            }
        }
    }

    // Selected OTP I/O uses pure BEAM stdlib, including headless daemons.
    // Keep configured precedence and leave optional application paths alone.
    if let Some(ebins) = &otp_lib_ebins {
        let stdlib = ebins
            .iter()
            .find(|path| is_app_ebin(path, "stdlib"))
            .ok_or_else(|| DaemonError::usage("the selected OTP source has no stdlib ebin"))?;
        if !entries.contains(stdlib) {
            entries.push(stdlib.clone());
        }
    }

    // An Elixir runtime profile makes the language's applications available to
    // every entry point, including `dreamvm erl`. Elixir modules compiled into
    // an assembled application may call `Application`, `Enum`, or another
    // standard Elixir module even when the executable was not invoked through
    // the `elixir` launcher. The launcher adds the same paths through `-pa`, but
    // relying on that would leave ordinary Erlang-style entry points unable to
    // autoload the embedded Elixir modules.
    append_embedded_elixir_paths(&mut entries, bundle);

    // The current working directory `"."` is the final entry of OTP's default
    // code path: `code_server.erl:111` seeds `UserLibPaths ++ Paths ++ ["."]`.
    // It is what lets an `erl`/`escript`/`erlc` invocation load a `.beam` that
    // sits next to the script (or in the launch directory) on first reference,
    // *including the dynamic `apply(Mod, Fun, Args)` / `Mod:Fun(...)` paths*
    // that auto-load through the code server. Without it `code:which/1` returns
    // `non_existing` for a cwd module and the call raises `undef` -- a Gate-1
    // divergence from C BEAM (surfaced by a megaco MG<->MGC session whose user
    // callback module lives in the launch dir). It is the relative string `"."`
    // verbatim (so `code:which/1` yields `"./mod.beam"`, matching OTP); it is
    // resolved against the live cwd at lookup time, never canonicalized.
    if !entries.iter().any(|p| p.as_os_str() == ".") {
        entries.push(PathBuf::from("."));
    }

    // `-pz` is appended strictly LAST, after every boot/lib ebin and `.`,
    // matching OTP's `code_server:add_pa_pz/3` (`lib/kernel/src/code_server.erl`
    // 608-616): `get_path()` == `[-pa] ++ [kernel/stdlib ebins, lib ebins, "."]
    // ++ [-pz]`. A dir already present (e.g. also given via `-pa`) keeps its
    // earlier, higher-precedence position -- OTP's `do_add(last, ...)`
    // (code_server.erl 758-767) leaves an existing entry in place.
    for dir in pz {
        if !entries.contains(&dir) {
            entries.push(dir);
        }
    }

    let initial_otp_code_path_ebins = otp_lib_ebins
        .as_ref()
        .map(|ebins| {
            ebins
                .iter()
                .filter(|ebin| entries.contains(ebin))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    if !entries.is_empty() {
        scheduler.code_path_mut().set_path(entries);
        daemon_note!(
            "dreamvm daemon: code path = {} ebin dir(s) (on-demand loading enabled)",
            scheduler.code_path().get_path().len()
        );
    }

    // The runtime bundle is the sole implicit archive authority. Register its
    // selected application/runtime archives after path precedence is complete.
    bundle.register_archives(&mut scheduler.code_path_mut());

    // Sticky-dir and preloaded-module initialisation for OTP lib dirs.
    //
    // Retain DREAM's existing startup policy that flags ordinary modules in
    // the selected initial OTP source dirs. This keeps `code:is_sticky(lists)`
    // true after `lists` loads from that source. OTP 29 applies a narrower
    // interactive policy in `code.erl::maybe_stick_dirs/1`; changing DREAM's
    // established ordinary-module policy is outside this preload cut.
    //
    // The erts ebin (`erts-*/ebin`) is the source for ERTS preloaded modules
    // (`erlang`, `init`, `prim_file`, `prim_inet`, ...). OTP makes their
    // executable wrapper bodies current before the code server starts. DREAM
    // lowers and publishes the same complete cohort here, before any BEAM
    // admission, while native BIF and intercept precedence remains unchanged.
    //
    // OTP source: `lib/kernel/src/code_server.erl::init/3` (preloaded sticky
    // classification) + `erts/preloaded/src/` (the installed cohort).
    if let Some(otp_lib_ebins) = otp_lib_ebins {
        init_otp_sticky_and_preloaded(
            scheduler,
            &otp_lib_ebins,
            &initial_otp_code_path_ebins,
            embedded_otp.as_ref(),
        )?;
    }

    Ok(())
}

pub(super) fn append_embedded_elixir_paths(
    entries: &mut Vec<PathBuf>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) {
    let Some(elixir) = bundle.elixir_archive() else {
        return;
    };
    for ebin in elixir.lib_ebin_dirs() {
        if !entries.contains(&ebin) {
            entries.push(ebin);
        }
    }
}

/// Mark initial-path OTP modules sticky and activate the `erts-*` ERTS
/// preloaded cohort before BEAM admission.
///
/// Called from `configure_code_path` whenever the runtime selects an OTP
/// source. `otp_lib_ebins` identifies that source independently of code-path
/// population, so the ERTS cohort is also activated for headless invocations.
/// `initial_otp_code_path_ebins` is the subset actually installed on this
/// invocation's initial path; only its ordinary modules retain DREAM's
/// existing startup sticky policy. OTP's `primLoad` establishes the executable
/// preloaded cohort at boot and `code_server.erl::init/3` records those names
/// sticky.
///
/// OTP source: `lib/kernel/src/code_server.erl::init/3` (preloaded sticky
/// classification) + `erts/preloaded/src/` (preloaded module sources, OTP 29).
pub(super) fn init_otp_sticky_and_preloaded(
    scheduler: &mut dreamvm_sched::Scheduler,
    otp_lib_ebins: &[PathBuf],
    initial_otp_code_path_ebins: &[PathBuf],
    embedded: Option<&dreamvm_code_server::EmbeddedArchive>,
) -> Result<(), DaemonError> {
    let mut preloaded = Vec::new();
    let mut ordinary_sticky = Vec::new();
    let mut saw_erts_ebin = false;
    for ebin_dir in otp_lib_ebins {
        // Identify the erts ebin by its parent directory name (`erts-<vsn>`).
        let is_erts = ebin_dir
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with("erts-"))
            .unwrap_or(false);
        saw_erts_ebin |= is_erts;
        if !is_erts && !initial_otp_code_path_ebins.contains(ebin_dir) {
            continue;
        }

        // Enumerate module stems from the embedded blob for a virtual embedded
        // dir, else from the on-disk directory.
        let mut stems: Vec<String> = match embedded {
            Some(e) if e.owns(ebin_dir) => e.module_stems_in_dir(ebin_dir),
            _ => match std::fs::read_dir(ebin_dir) {
                Ok(dir_entries) => {
                    let mut stems = Vec::new();
                    for entry in dir_entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(error) if is_erts => {
                                return Err(DaemonError::load(format!(
                                    "failed to enumerate ERTS preloaded directory {}: {error}",
                                    ebin_dir.display()
                                )));
                            }
                            Err(_) => continue,
                        };
                        let path = entry.path();
                        if path.extension().and_then(|s| s.to_str()) != Some("beam") {
                            continue;
                        }
                        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                            if is_erts {
                                return Err(DaemonError::load(format!(
                                    "ERTS preloaded path {} has no UTF-8 module stem",
                                    path.display()
                                )));
                            }
                            continue;
                        };
                        stems.push(stem.to_owned());
                    }
                    stems
                }
                Err(error) if is_erts => {
                    return Err(DaemonError::load(format!(
                        "failed to read ERTS preloaded directory {}: {error}",
                        ebin_dir.display()
                    )));
                }
                Err(_) => continue,
            },
        };
        stems.sort_unstable();

        for stem in stems {
            let atom = match erly_symbols::Atom::from_utf8(stem.as_bytes()) {
                Ok(atom) => atom,
                Err(_) if is_erts => {
                    return Err(DaemonError::load(format!(
                        "ERTS preloaded file {stem}.beam has an invalid module atom"
                    )));
                }
                Err(_) => continue,
            };
            if is_erts {
                let bytes = match embedded {
                    Some(archive) if archive.owns(ebin_dir) => {
                        archive.read_module_bytes(ebin_dir, &stem).ok_or_else(|| {
                            DaemonError::load(format!(
                                "embedded OTP is missing preloaded module {stem}.beam"
                            ))
                        })?
                    }
                    _ => {
                        let path = ebin_dir.join(format!("{stem}.beam"));
                        std::fs::read(&path).map_err(|error| {
                            DaemonError::load(format!(
                                "failed to read preloaded module {}: {error}",
                                path.display()
                            ))
                        })?
                    }
                };
                let module = dreamvm_loader::parse_beam(&bytes).map_err(|error| {
                    DaemonError::load(format!(
                        "failed to parse preloaded module {stem}.beam: {error}"
                    ))
                })?;
                if module.name != atom {
                    return Err(DaemonError::load(format!(
                        "preloaded file {stem}.beam declares module {}",
                        module.name.as_str()
                    )));
                }
                if module.loaded_info().on_load.is_some() {
                    return Err(DaemonError::load(format!(
                        "ERTS preloaded module {stem} unexpectedly declares on_load"
                    )));
                }
                preloaded.push(module);
            } else if initial_otp_code_path_ebins.contains(ebin_dir) {
                // Every ordinary module in an OTP lib dir is sticky. ERTS
                // modules receive the same flag from preloaded registration
                // after the complete source cohort has lowered successfully.
                ordinary_sticky.push(atom);
            }
        }
    }

    if !saw_erts_ebin {
        return Err(DaemonError::load(
            "OTP library path has no erts-*/ebin preloaded-module source",
        ));
    }
    if preloaded.is_empty() {
        return Err(DaemonError::load(
            "OTP erts ebin contains no preloaded .beam modules",
        ));
    }
    preloaded.sort_by(|left, right| left.name.as_str().cmp(right.name.as_str()));
    if let Some(duplicate) = preloaded
        .windows(2)
        .find(|pair| pair[0].name == pair[1].name)
        .map(|pair| pair[0].name.clone())
    {
        return Err(DaemonError::load(format!(
            "ERTS preloaded cohort repeats module {duplicate}"
        )));
    }
    scheduler
        .activate_preloaded_module_batch(preloaded)
        .map_err(|error| match error {
            dreamvm_sched::PreloadedModuleBatchActivationError::Registration { module, retry } => {
                DaemonError::preloaded_activation(module, retry)
            }
            error => {
                DaemonError::load(format!("failed to activate ERTS preloaded cohort: {error}"))
            }
        })?;
    for module in ordinary_sticky {
        if let Err(retry) = scheduler.code_server().stick_module(module.clone()) {
            return Err(DaemonError::preloaded_activation(module, retry));
        }
    }
    Ok(())
}

/// True when `path` is an ebin dir of the named OTP application, i.e.
/// `.../<app>-<vsn>/ebin` or `.../<app>/ebin`.
pub(super) fn is_app_ebin(path: &Path, app: &str) -> bool {
    if path.file_name() != Some(std::ffi::OsStr::new("ebin")) {
        return false;
    }
    let Some(dir) = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    else {
        return false;
    };
    dir == app
        || dir
            .strip_prefix(app)
            .is_some_and(|rest| rest.starts_with('-'))
}

/// Where the runtime sources OTP from: an on-disk install or the
/// build-time-embedded set.
///
/// Resolution precedence (see [`resolve_otp_source`]):
///
/// | `--otp-root` / env / config | bundle OTP | source               |
/// |-----------------------------|------------|----------------------|
/// | a path                      | (either)   | `OnDisk(path)`       |
/// | `auto`                      | (either)   | `OnDisk(discovered)` |
/// | unset, `DREAM_OTP_ROOT` set | (either)   | `OnDisk(env path)`   |
/// | unset                       | present    | `Embedded`           |
/// | unset                       | absent     | resolution fails     |
#[derive(Clone)]
pub(super) enum OtpSource {
    /// An on-disk OTP install root (today's behaviour): an explicit
    /// `--otp-root <path>` / `DREAM_OTP_ROOT`, or the `auto` discovery result.
    OnDisk(PathBuf),
    /// The build-time-embedded OTP set. Served from the in-memory blob; the
    /// virtual root is [`dreamvm_code_server::EMBEDDED_OTP_ROOT`].
    Embedded(dreamvm_code_server::EmbeddedArchive),
}

/// Extract explicit `-root <dir>` or `--otp-root <dir>` passed via arguments or flags.
pub(super) fn extract_root_from_args(args: &DaemonArgs) -> Option<&str> {
    if let Some(root) = args.otp_root.as_deref() {
        return Some(root);
    }
    if let Some(dir) = args
        .parsed_erl_flags
        .as_ref()
        .and_then(|parsed| parsed.flags.iter().rev().find(|f| f.name == "-root"))
        .and_then(|flag| flag.args.first())
    {
        return Some(dir.as_str());
    }
    if let Some(root) = extract_root_flag(&args.erl_flags) {
        return Some(root);
    }
    if let Some(dir) = args
        .loaded_vm_args
        .as_ref()
        .and_then(|parsed| parsed.flags.iter().rev().find(|f| f.name == "-root"))
        .and_then(|flag| flag.args.first())
    {
        return Some(dir.as_str());
    }
    None
}

/// Resolve which OTP the runtime should use, per the precedence in
/// [`OtpSource`]. Returns a usage error only in the no-embedded + no-root case.
///
/// `--otp-root` (a path) and `DREAM_OTP_ROOT` are on-disk overrides;
/// `--otp-root auto` opts into the legacy mise/system discovery
/// ([`discover_otp_root_auto`]); an unset root with OTP in the runtime bundle
/// uses that immutable archive; an unset root without it is a hard error.
pub(super) fn resolve_otp_source(
    args: &DaemonArgs,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    let explicit = args.otp_root.as_deref().or_else(|| {
        extract_root_from_args(args)
            .filter(|r| Path::new(r).join("bin").is_dir() || Path::new(r).join("lib").is_dir())
    });
    resolve_otp_source_opt(explicit, bundle)
}

/// [`resolve_otp_source`] over a bare `--otp-root` value rather than the whole
/// `DaemonArgs`, so the `run` subcommand -- which has no `--otp-root` flag but
/// must honour `DREAM_OTP_ROOT` + the embedded set the same way -- can reuse the
/// identical precedence instead of forking a second copy.
pub(super) fn resolve_otp_source_opt(
    otp_root: Option<&str>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<OtpSource, DaemonError> {
    // 1. Explicit `--otp-root`.
    if let Some(raw) = otp_root {
        if raw == "auto" {
            return discover_otp_root_auto()
                .map(OtpSource::OnDisk)
                .ok_or_else(|| {
                    DaemonError::usage(
                        "--otp-root auto: no OTP install discovered (no working `erl` on PATH \
                     answering code:root_dir())"
                            .to_string(),
                    )
                });
        }
        let p = PathBuf::from(raw);
        if p.is_dir() {
            return Ok(OtpSource::OnDisk(p));
        }
        return Err(DaemonError::usage(format!(
            "--otp-root {raw}: not a directory (and not the literal `auto`)"
        )));
    }

    // 2. DREAM_OTP_ROOT env (an on-disk path).
    if let Ok(root) = std::env::var("DREAM_OTP_ROOT") {
        let p = PathBuf::from(&root);
        if p.is_dir() {
            return Ok(OtpSource::OnDisk(p));
        }
        return Err(DaemonError::usage(format!(
            "DREAM_OTP_ROOT is set but is not a directory: {root}"
        )));
    }

    // 3. Unset root: prefer the embedded set if this build carries one.
    if let Some(embedded) = implicit_otp_source(bundle) {
        return Ok(OtpSource::Embedded(embedded));
    }

    // 4. Unset root, no embedded OTP: hard error with actionable guidance.
    Err(DaemonError::usage(
        "this build has no embedded OTP; set DREAM_OTP_ROOT=<path>, pass \
         --otp-root <path>, or pass --otp-root auto to discover an OTP install \
         via the `erl` on PATH"
            .to_string(),
    ))
}

pub(super) fn implicit_otp_source(
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Option<dreamvm_code_server::EmbeddedArchive> {
    bundle.otp_archive().cloned()
}

/// Locate an OTP installation's `lib/*/ebin` dirs for interactive-shell
/// mode. Returns `(root, ebins)` or `None` when no usable install is
/// found. Only consults on-disk installs (the embedded set enumerates its own
/// virtual ebin dirs via `EmbeddedArchive::lib_ebin_dirs`).
pub(super) fn otp_lib_ebins_on_disk(root: &Path) -> Option<Vec<PathBuf>> {
    let mut ebins: Vec<PathBuf> = std::fs::read_dir(root.join("lib"))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    if ebins.is_empty() {
        return None;
    }
    ebins.sort();
    Some(ebins)
}

/// Append the OTP lib `ebin` dirs (kernel, stdlib, and the rest of the set) to
/// `code_path` for the `run` subcommand's default code path, honouring the
/// `DREAM_OTP_ROOT` / embedded-OTP precedence -- the same OTP resolution the
/// daemon / `erl` paths use (minus the `--otp-root` flag, which `run` does not
/// have).
///
/// This is what lets `dreamvm run` resolve a pure-Erlang stdlib call
/// (`lists:foldl/3`, `lists:duplicate/2`, ...) through the scheduler's auto-load
/// hook without an explicit `--pa <otp>/lib/stdlib/ebin`. The native higher-order
/// BIFs (`lists:sort/2`, `usort/2`, `merge/3`, `filtermap/2`, ...) already
/// dispatch without a `.beam`; every other stdlib function needs its `.beam`
/// on the path.
///
/// Discovered ebins are appended AFTER any user-supplied `-pa` / `ERL_LIBS` /
/// `dream.toml` dirs (OTP's "`-pa` prepends to the standard path" order) and
/// de-duplicated by `add_paths`, so an explicit `--pa <stdlib>/ebin` still wins.
/// If the code path already carries an OTP tree (a user-supplied `kernel` ebin),
/// or this build has neither an embedded OTP nor a `DREAM_OTP_ROOT`, the path is
/// left untouched (the prior behaviour).
pub(crate) fn augment_run_code_path_with_otp_libs(
    code_path: &mut dreamvm_code_server::CodePath,
    bundle: &dreamvm_code_server::RuntimeBundle,
) {
    // A user-supplied OTP tree (`--pa .../kernel/ebin`) already satisfies the
    // stdlib lookup; do not double-add. Mirrors the daemon's `is_app_ebin`
    // "kernel" guard in `configure_code_path`.
    if code_path
        .get_path()
        .iter()
        .any(|p| is_app_ebin(p, "kernel"))
    {
        return;
    }
    match resolve_otp_source_opt(None, bundle) {
        Ok(OtpSource::OnDisk(root)) => {
            if let Some(ebins) = otp_lib_ebins_on_disk(&root) {
                code_path.add_paths(ebins);
            }
        }
        Ok(OtpSource::Embedded(embedded)) => {
            code_path.add_paths(embedded.lib_ebin_dirs());
            // Register the blob so the virtual `<EMBEDDED_OTP_ROOT>/lib/...`
            // entries resolve their bytes from memory (as the daemon does).
            code_path.add_embedded_archive(embedded);
        }
        // No embedded OTP and no `DREAM_OTP_ROOT`: run with only the user path,
        // exactly as `run` behaved before this discovery was wired in.
        Err(_) => {}
    }
}

/// The legacy mise/system OTP discovery: ask the `erl` on PATH for
/// `code:root_dir()`. Opt-in via `--otp-root auto` (no longer the silent
/// default -- embedded OTP is preferred when no root is given).
///
/// The PATH query handles every install method uniformly (system
/// package, kerl, mise shims) without hardcoding version-manager
/// layouts. Two guards handle `erl` resolving back to DREAM itself: skip
/// candidates whose canonical path is the current executable, and set the
/// `DREAMVM_OTP_DISCOVERY` marker so a copied or hard-linked compatibility
/// entry exits immediately instead of booting a daemon.
pub(super) fn discover_otp_root_auto() -> Option<PathBuf> {
    let me = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    for erl in path_candidates("erl") {
        if let (Ok(resolved), Some(me)) = (erl.canonicalize(), me.as_ref())
            && resolved == *me
        {
            // `erl` on PATH is this very binary. Keep
            // scanning for the real OTP install behind the compat PATH entry.
            continue;
        }

        let Ok(out) = std::process::Command::new(&erl)
            .args([
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                r#"io:format("~s", [code:root_dir()]), halt(0)."#,
            ])
            .env("DREAMVM_OTP_DISCOVERY", "1")
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let Ok(stdout) = String::from_utf8(out.stdout) else {
            continue;
        };
        let root = PathBuf::from(stdout.trim());
        if root.is_dir() {
            return Some(root);
        }
    }
    None
}

/// Minimal PATH lookup (std has no `which`): executable files named `name` in
/// PATH order.
pub(crate) fn path_candidates(name: &str) -> Vec<PathBuf> {
    let Some(path_var) = std::env::var_os("PATH") else {
        return Vec::new();
    };
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .filter(|candidate| candidate.is_file())
        .collect()
}

/// Return `true` if the flag token stream contains any scripting-mode entry
/// (`-eval`, `-run`, `-s`, or terminal `-S`) before `-extra`. Used by the CB-Gleam boot
/// injection in the OTP-tool launcher to decide whether kernel/AC is needed.
pub(super) fn erl_flags_has_eval_or_run(tokens: &[String]) -> bool {
    tokens
        .iter()
        .take_while(|t| t.as_str() != "-extra")
        .any(|t| matches!(t.as_str(), "-eval" | "-run" | "-s" | "-S" | "++S"))
}

/// True when the flag stream installs a custom `-user <Mod>` process (before
/// `-extra`; post-`-extra` tokens are plain args, not flags). OTP's `peer`
/// self-spawn re-execs the emulator with `-user peer`, and the Elixir family
/// passes `-user elixir`; a custom user replaces DREAM's default non-interactive
/// `dreamvm_user_io`. Used by the OTP-tool launcher to suppress `$HOME/.erlang`
/// evaluation on those launchers -- peer children and custom-user launchers
/// keep the historical no-erlangrc / unconditional-`started` behaviour.
pub(super) fn erl_flags_have_custom_user(tokens: &[String]) -> bool {
    tokens
        .iter()
        .take_while(|t| !matches!(t.as_str(), "-extra" | "++S"))
        .any(|t| t.as_str() == "-user")
}

/// True when the flag stream installs OTP's `peer` as the custom user process.
///
/// `peer:command_line/2` (`lib/stdlib/src/peer.erl`) is the only producer of
/// this pair: it assembles `NameArg ++ CmdOpts ++ ["-detached",
/// "-peer_detached", "-user", "peer", "-origin", Base64]` (or the shorter
/// `["-user", "peer"]` for a `standard_io` connection). `lib.rs`'s
/// `is_peer_self_spawn` recognises a peer child by the same pair.
///
/// Scanning stops at `-extra` / `++S`: past either, tokens are program
/// arguments rather than launcher flags.
pub(super) fn erl_flags_have_peer_user(tokens: &[String]) -> bool {
    let flags = &tokens[..tokens
        .iter()
        .position(|token| matches!(token.as_str(), "-extra" | "++S"))
        .unwrap_or(tokens.len())];
    flags
        .windows(2)
        .any(|pair| pair[0] == "-user" && pair[1] == PEER_USER_MODULE)
}
