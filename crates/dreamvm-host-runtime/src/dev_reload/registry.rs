#![deny(unsafe_code)]

//! Generational dev `cdylib` registry (`DevReloadRegistry`), layout-hash diffing, and
//! `< 200 µs` reload outcomes (`ADR 0066`).

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
use core::ffi::c_void;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
use std::time::Instant;

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
use dreamvm_core_bif::CoreBifRegistration;
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
use dreamvm_core_bif::registry::CoreBifRegistry;
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
use dreamvm_resources::record_dynamic_beam_import;
pub use dreamvm_resources::{LoadedDevCrateInfo, ResourceReloadAction, ServiceReloadAction};
use dreamvm_resources::{record_dev_crate_info, register_dev_resource_layout_shaped};

use crate::dev_reload::abi::AbiStamp;
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
use crate::dev_reload::abi::{DEV_HOST_VTABLE_VERSION, DevStaticStr, DreamDevHostVtable};

/// Summary of one successfully loaded `dreamvm dev` `cdylib` generation.
#[derive(Clone, Debug)]
pub struct DevCrateReloadReport {
    /// Crate name.
    pub crate_name: String,
    /// Assigned monotonic `dylib_gen` (`1..=N`).
    pub dylib_gen: u32,
    /// Immutable generation-pinned artifact path on disk.
    pub pinned_path: PathBuf,
    /// Size of the pinned shared library on disk in bytes.
    pub artifact_bytes: u64,
    /// Updated `(module, function, arity)` BIF/NIF entries.
    pub updated_bifs: Vec<(String, String, u32)>,
    /// Per-resource layout survival / quarantine decisions.
    pub resource_actions: Vec<ResourceReloadAction>,
    /// Per-service layout survival / migration / restart decisions.
    pub service_actions: Vec<ServiceReloadAction>,
    /// Declared `#[beam_module]` imports `(module, function, arity)`.
    pub beam_imports: Vec<(String, String, u32)>,
    /// Updated `LiveView` `(view_name, template_fingerprint)` entries whose static HTML changed.
    pub changed_liveviews: Vec<(String, u64)>,
    /// Wall-clock duration of registration + verification.
    pub swap_elapsed: Duration,
}

/// Failure during `DevReloadRegistry::load_crate_generation`.
#[derive(Debug)]
pub enum DevReloadError {
    /// Dynamic loading is compiled out of this binary (`--release` build without `force-dev-reload`).
    DlopenDisabledInRelease,
    /// Copying the built artifact to its immutable generation path failed.
    Io(std::io::Error),
    /// `.dreamvm_abi_stamp` mismatch or `dlopen`/`dlsym` failure.
    Loader(String),
}

impl fmt::Display for DevReloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DlopenDisabledInRelease => write!(
                f,
                "in-process dlopen reload is disabled in production `--release` artifacts (ADR 0066)"
            ),
            Self::Io(e) => write!(f, "failed to stage generation cdylib: {e}"),
            Self::Loader(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DevReloadError {}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
#[derive(Default)]
struct StagedCollector {
    bifs: Vec<(&'static str, &'static CoreBifRegistration)>,
    resources: Vec<(&'static str, &'static str, u64, usize, usize)>,
    services: Vec<(&'static str, &'static str, u64, bool)>,
    imports: Vec<(&'static str, &'static str, u32)>,
    liveviews: Vec<(&'static str, u64)>,
    #[cfg(all(feature = "runtime-base", feature = "beam-core"))]
    native_children: Vec<&'static crate::CompiledNativeChildRegistration>,
}

struct CrateHistory {
    current_gen: u32,
    retained_generations: u32,
    total_pinned_bytes: u64,
    modules: Vec<String>,
    resource_hashes: HashMap<String, (u64, u32)>,
    service_hashes: HashMap<String, (u64, u32)>,
    #[cfg_attr(
        not(all(
            unix,
            feature = "dev-reload",
            any(debug_assertions, feature = "force-dev-reload")
        )),
        allow(dead_code)
    )]
    liveview_fingerprints: HashMap<String, u64>,
}

struct RegistryInner {
    #[cfg_attr(
        not(all(
            unix,
            feature = "dev-reload",
            any(debug_assertions, feature = "force-dev-reload")
        )),
        allow(dead_code)
    )]
    generations_dir: PathBuf,
    #[cfg_attr(
        not(all(
            unix,
            feature = "dev-reload",
            any(debug_assertions, feature = "force-dev-reload")
        )),
        allow(dead_code)
    )]
    expected_stamp: AbiStamp,
    rustler_dispatch_fn: usize,
    rustler_register_module_fn: usize,
    rustler_register_resource_fn: usize,
    rustler_current_domain_fn: usize,
    rustler_alloc_erased_fn: usize,
    crates: HashMap<String, CrateHistory>,
    dynamic_imports: Vec<(String, String, u32)>,
}

/// Process- or VM-scoped coordinator managing `RTLD_NODELETE` `cdylib` generations (`ADR 0066`).
pub struct DevReloadRegistry {
    inner: Mutex<RegistryInner>,
}

impl DevReloadRegistry {
    /// Creates a new registry staging immutable `lib<crate>_gen<N>` files inside `generations_dir`.
    #[must_use]
    pub fn new(generations_dir: impl Into<PathBuf>) -> Self {
        Self::with_expected_stamp(generations_dir, AbiStamp::HOST)
    }

    /// Creates a registry with a custom expected [`AbiStamp`] (used by mismatch unit tests).
    #[must_use]
    pub fn with_expected_stamp(
        generations_dir: impl Into<PathBuf>,
        expected_stamp: AbiStamp,
    ) -> Self {
        #[cfg(all(
            unix,
            feature = "dev-reload",
            not(feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        {
            let _ = core::hint::black_box(&crate::dev_reload::dlopen_ffi::__DREAMVM_DEV_HOST_ALLOC);
        }
        Self {
            inner: Mutex::new(RegistryInner {
                generations_dir: generations_dir.into(),
                expected_stamp,
                rustler_dispatch_fn: 0,
                rustler_register_module_fn: 0,
                rustler_register_resource_fn: 0,
                rustler_current_domain_fn: 0,
                rustler_alloc_erased_fn: 0,
                crates: HashMap::new(),
                dynamic_imports: Vec::new(),
            }),
        }
    }

    /// Attaches the host's `rustler` NIF dispatch and module/resource registration function pointers.
    ///
    /// A `dlopen`ed leaf crate calls each nonzero address through the function
    /// type its generated glue expects. `rustler::__private::dev_reload_registry`
    /// builds a registry with this build's own entry points.
    ///
    /// # Safety
    ///
    /// Each address is zero or the address of the matching `rustler::__private`
    /// host entry point of this executable: `host_dispatch_boxed_core_nif`,
    /// `register_dev_rustler_module_init`, `register_dev_rustler_resource_init`,
    /// `host_current_core_resource_domain`, and `host_alloc_erased_resource`, in
    /// that order. Those functions live for the whole process.
    #[allow(unsafe_code)]
    pub unsafe fn set_rustler_host_hooks(
        &self,
        dispatch_fn_addr: usize,
        register_module_fn_addr: usize,
        register_resource_fn_addr: usize,
        current_domain_fn_addr: usize,
        alloc_erased_fn_addr: usize,
    ) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.rustler_dispatch_fn = dispatch_fn_addr;
        guard.rustler_register_module_fn = register_module_fn_addr;
        guard.rustler_register_resource_fn = register_resource_fn_addr;
        guard.rustler_current_domain_fn = current_domain_fn_addr;
        guard.rustler_alloc_erased_fn = alloc_erased_fn_addr;
    }

    /// Whether in-process `RTLD_NODELETE` `dlopen` is compiled into this build.
    #[must_use]
    pub const fn is_dlopen_available() -> bool {
        cfg!(all(
            unix,
            feature = "dev-reload",
            any(debug_assertions, feature = "force-dev-reload")
        ))
    }

    /// Snapshots all loaded dev `cdylib` crates for `dreamvm:code_info/0,1`.
    #[must_use]
    pub fn loaded_crates(&self) -> Vec<LoadedDevCrateInfo> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<LoadedDevCrateInfo> = guard
            .crates
            .iter()
            .map(|(name, h)| LoadedDevCrateInfo {
                crate_name: name.clone(),
                current_gen: h.current_gen,
                retained_generations: h.retained_generations,
                total_pinned_bytes: h.total_pinned_bytes,
                modules: h.modules.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.crate_name.cmp(&b.crate_name));
        out
    }

    /// Returns all dynamically registered `#[beam_module]` imports `(module, function, arity)`.
    #[must_use]
    pub fn dynamic_beam_imports(&self) -> Vec<(String, String, u32)> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dynamic_imports
            .clone()
    }

    /// Copies `built_cdylib` to an immutable generation file, verifies its `64 B` `.dreamvm_abi_stamp`
    /// byte-for-byte, invokes `__dreamvm_dev_register`, atomically updates `CoreBifRegistry` and
    /// resource/service layout tables, and returns a [`DevCrateReloadReport`].
    ///
    /// # Errors
    ///
    /// Returns [`DevReloadError`] if staging fails, `.dreamvm_abi_stamp` mismatches, or registration
    /// returns non-zero. On any error, generation `N` remains untouched!
    pub fn load_crate_generation(
        &self,
        crate_name: &str,
        built_cdylib: &Path,
    ) -> Result<DevCrateReloadReport, DevReloadError> {
        #[cfg(not(all(
            unix,
            feature = "dev-reload",
            any(debug_assertions, feature = "force-dev-reload")
        )))]
        {
            let _ = (crate_name, built_cdylib);
            Err(DevReloadError::DlopenDisabledInRelease)
        }

        #[cfg(all(
            unix,
            feature = "dev-reload",
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        {
            let started = Instant::now();
            let (
                next_gen,
                gen_dir,
                expected_stamp,
                rustler_dispatch_fn,
                rustler_reg_mod_fn,
                rustler_reg_res_fn,
                rustler_cur_dom_fn,
                rustler_alloc_erased_fn,
            ) = {
                let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                let prev_gen = guard.crates.get(crate_name).map_or(0, |h| h.current_gen);
                (
                    prev_gen + 1,
                    guard.generations_dir.clone(),
                    guard.expected_stamp,
                    guard.rustler_dispatch_fn,
                    guard.rustler_register_module_fn,
                    guard.rustler_register_resource_fn,
                    guard.rustler_current_domain_fn,
                    guard.rustler_alloc_erased_fn,
                )
            };

            let disk_bytes = std::fs::read(built_cdylib).map_err(DevReloadError::Io)?;
            expected_stamp
                .verify_cdylib_bytes_before_dlopen(&disk_bytes)
                .map_err(|e| DevReloadError::Loader(e.to_string()))?;

            std::fs::create_dir_all(&gen_dir).map_err(DevReloadError::Io)?;
            let ext = built_cdylib.extension().and_then(|e| e.to_str()).unwrap_or(
                if cfg!(target_os = "macos") {
                    "dylib"
                } else {
                    "so"
                },
            );
            let sanitized: String = crate_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let pinned_path = gen_dir.join(format!("lib{sanitized}_gen{next_gen}.{ext}"));
            std::fs::write(&pinned_path, &disk_bytes).map_err(DevReloadError::Io)?;
            let artifact_bytes = disk_bytes.len() as u64;

            let token_anchor = next_gen as usize;
            let collector_key = core::ptr::from_ref(&token_anchor) as usize;
            let vtable = DreamDevHostVtable {
                vtable_size: core::mem::size_of::<DreamDevHostVtable>(),
                abi_version: DEV_HOST_VTABLE_VERSION,
                dylib_gen: next_gen,
                collector_ctx: collector_key as *mut c_void,
                host_alloc: crate::dev_reload::dlopen_ffi::host_alloc_cb,
                host_dealloc: crate::dev_reload::dlopen_ffi::host_dealloc_cb,
                host_alloc_zeroed: crate::dev_reload::dlopen_ffi::host_alloc_zeroed_cb,
                host_realloc: crate::dev_reload::dlopen_ffi::host_realloc_cb,
                submit_bif: submit_bif_cb,
                submit_resource_layout: submit_resource_layout_cb,
                submit_service_layout: submit_service_layout_cb,
                submit_beam_import: submit_beam_import_cb,
                submit_liveview: submit_liveview_cb,
                submit_native_child: submit_native_child_cb,
                host_rustler_dispatch_fn: rustler_dispatch_fn,
                host_rustler_register_module_fn: rustler_reg_mod_fn,
                host_rustler_register_resource_fn: rustler_reg_res_fn,
                host_rustler_current_domain_fn: rustler_cur_dom_fn,
                host_rustler_alloc_erased_fn: rustler_alloc_erased_fn,
            };

            COLLECTOR_STAGE.with(|s| *s.borrow_mut() = StagedCollector::default());
            ACTIVE_COLLECTOR.with(|c| c.set(Some(collector_key)));
            let load_res = crate::dev_reload::dlopen_ffi::load_and_register_pinned_cdylib(
                &pinned_path,
                &expected_stamp,
                &vtable,
            );
            ACTIVE_COLLECTOR.with(|c| c.set(None));
            let staged = COLLECTOR_STAGE.with(|s| core::mem::take(&mut *s.borrow_mut()));
            load_res.map_err(|e| DevReloadError::Loader(e.to_string()))?;

            let mut updated_bifs = Vec::with_capacity(staged.bifs.len());
            let mut touched_modules = Vec::new();
            // A leaf links its own copy of the runtime crates; their BIFs
            // keep the host's compiled-in slots and are not reported.
            for (pkg_name, reg) in &staged.bifs {
                if CoreBifRegistry::upsert_dev_bif(reg, pkg_name, next_gen).is_none() {
                    continue;
                }
                updated_bifs.push((reg.module.to_owned(), reg.function.to_owned(), reg.arity));
                if !touched_modules.iter().any(|m| m == reg.module) {
                    touched_modules.push(reg.module.to_owned());
                }
            }

            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let history = guard
                .crates
                .entry(crate_name.to_owned())
                .or_insert_with(|| CrateHistory {
                    current_gen: 0,
                    retained_generations: 0,
                    total_pinned_bytes: 0,
                    modules: Vec::new(),
                    resource_hashes: HashMap::new(),
                    service_hashes: HashMap::new(),
                    liveview_fingerprints: HashMap::new(),
                });
            history.current_gen = next_gen;
            history.retained_generations += 1;
            history.total_pinned_bytes = history.total_pinned_bytes.saturating_add(artifact_bytes);
            for m in touched_modules {
                if !history.modules.contains(&m) {
                    history.modules.push(m);
                }
            }

            let mut resource_actions = Vec::new();
            for &(rust_ty, label, hash, size, align) in &staged.resources {
                register_dev_resource_layout_shaped(
                    rust_ty, label, hash, next_gen, size, align, None,
                );
                let action = match history
                    .resource_hashes
                    .insert(label.to_owned(), (hash, next_gen))
                {
                    Some((old_hash, old_gen)) if old_hash != hash => {
                        ResourceReloadAction::QuarantinedStale {
                            label: label.to_owned(),
                            old_gen,
                            new_gen: next_gen,
                            old_hash,
                            new_hash: hash,
                        }
                    }
                    _ => ResourceReloadAction::Preserved {
                        label: label.to_owned(),
                        layout_hash: hash,
                        new_gen: next_gen,
                    },
                };
                resource_actions.push(action);
            }

            let mut service_actions = Vec::new();
            for &(_rust_ty, svc_name, hash, can_migrate) in &staged.services {
                let action = match history
                    .service_hashes
                    .insert(svc_name.to_owned(), (hash, next_gen))
                {
                    Some((old_hash, old_gen)) if old_hash != hash => {
                        if can_migrate {
                            ServiceReloadAction::MigrateAtTurnBoundary {
                                service_name: svc_name.to_owned(),
                                old_gen,
                                new_gen: next_gen,
                                old_hash,
                                new_hash: hash,
                            }
                        } else {
                            ServiceReloadAction::RestartSupervisedChild {
                                service_name: svc_name.to_owned(),
                                old_gen,
                                new_gen: next_gen,
                            }
                        }
                    }
                    _ => ServiceReloadAction::KeepInPlace {
                        service_name: svc_name.to_owned(),
                        layout_hash: hash,
                        new_gen: next_gen,
                    },
                };
                service_actions.push(action);
            }

            let mut changed_liveviews = Vec::new();
            for &(view_name, fp) in &staged.liveviews {
                let prev = history
                    .liveview_fingerprints
                    .insert(view_name.to_owned(), fp);
                if prev != Some(fp) {
                    changed_liveviews.push((view_name.to_owned(), fp));
                }
            }
            let published_info = LoadedDevCrateInfo {
                crate_name: crate_name.to_owned(),
                current_gen: history.current_gen,
                retained_generations: history.retained_generations,
                total_pinned_bytes: history.total_pinned_bytes,
                modules: history.modules.clone(),
            };
            record_dev_crate_info(published_info);

            #[cfg(all(feature = "runtime-base", feature = "beam-core"))]
            for registration in &staged.native_children {
                crate::native_children::register_loaded_native_child(registration);
            }

            let mut beam_imports = Vec::new();
            for &(m, f, a) in &staged.imports {
                record_dynamic_beam_import(m, f, a);
                let triple = (m.to_owned(), f.to_owned(), a);
                beam_imports.push(triple.clone());
                if !guard.dynamic_imports.contains(&triple) {
                    guard.dynamic_imports.push(triple);
                }
            }

            Ok(DevCrateReloadReport {
                crate_name: crate_name.to_owned(),
                dylib_gen: next_gen,
                pinned_path,
                artifact_bytes,
                updated_bifs,
                resource_actions,
                service_actions,
                beam_imports,
                changed_liveviews,
                swap_elapsed: started.elapsed(),
            })
        }
    }

    /// Evaluates resource and service reload transitions directly from in-memory layout descriptors
    /// (used both by unit tests and by host-side AST/macro schema diffs).
    pub fn record_layout_generation(
        &self,
        crate_name: &str,
        resources: &[(&'static str, &'static str, u64)],
        services: &[(&str, u64, bool)],
    ) -> (u32, Vec<ResourceReloadAction>, Vec<ServiceReloadAction>) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let history = guard
            .crates
            .entry(crate_name.to_owned())
            .or_insert_with(|| CrateHistory {
                current_gen: 0,
                retained_generations: 0,
                total_pinned_bytes: 0,
                modules: Vec::new(),
                resource_hashes: HashMap::new(),
                service_hashes: HashMap::new(),
                liveview_fingerprints: HashMap::new(),
            });
        let next_gen = history.current_gen + 1;
        history.current_gen = next_gen;
        history.retained_generations += 1;

        let mut res_actions = Vec::new();
        for &(rust_ty, label, hash) in resources {
            register_dev_resource_layout_shaped(rust_ty, label, hash, next_gen, 0, 0, None);
            let act = match history
                .resource_hashes
                .insert(label.to_owned(), (hash, next_gen))
            {
                Some((old_hash, old_gen)) if old_hash != hash => {
                    ResourceReloadAction::QuarantinedStale {
                        label: label.to_owned(),
                        old_gen,
                        new_gen: next_gen,
                        old_hash,
                        new_hash: hash,
                    }
                }
                _ => ResourceReloadAction::Preserved {
                    label: label.to_owned(),
                    layout_hash: hash,
                    new_gen: next_gen,
                },
            };
            res_actions.push(act);
        }

        let mut svc_actions = Vec::new();
        for &(svc_name, hash, can_migrate) in services {
            let act = match history
                .service_hashes
                .insert(svc_name.to_owned(), (hash, next_gen))
            {
                Some((old_hash, old_gen)) if old_hash != hash => {
                    if can_migrate {
                        ServiceReloadAction::MigrateAtTurnBoundary {
                            service_name: svc_name.to_owned(),
                            old_gen,
                            new_gen: next_gen,
                            old_hash,
                            new_hash: hash,
                        }
                    } else {
                        ServiceReloadAction::RestartSupervisedChild {
                            service_name: svc_name.to_owned(),
                            old_gen,
                            new_gen: next_gen,
                        }
                    }
                }
                _ => ServiceReloadAction::KeepInPlace {
                    service_name: svc_name.to_owned(),
                    layout_hash: hash,
                    new_gen: next_gen,
                },
            };
            svc_actions.push(act);
        }

        record_dev_crate_info(LoadedDevCrateInfo {
            crate_name: crate_name.to_owned(),
            current_gen: history.current_gen,
            retained_generations: history.retained_generations,
            total_pinned_bytes: history.total_pinned_bytes,
            modules: history.modules.clone(),
        });

        (next_gen, res_actions, svc_actions)
    }

    /// Bumps `CodeServer` module and dev epochs for every BEAM module touched by `report`.
    #[cfg(feature = "dev-reload-beam")]
    pub fn notify_code_server(
        &self,
        code_server: &dreamvm_core_code::CodeServer,
        atoms: &dreamvm_core_word::AtomTable,
        report: &DevCrateReloadReport,
    ) -> u64 {
        let mut latest_epoch = code_server.dev_epoch();
        let mut seen = Vec::new();
        for (m, _, _) in &report.updated_bifs {
            if !seen.contains(m) {
                seen.push(m.clone());
                latest_epoch = code_server.bump_dev_epoch_and_module(m, atoms);
            }
        }
        latest_epoch
    }
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
fn with_collector(ctx: *mut c_void, f: impl FnOnce(&mut StagedCollector)) {
    // Reconstructs `&Mutex<StagedCollector>` safely through a thread-local active slot!
    ACTIVE_COLLECTOR.with(|cell| {
        if let Some(ptr_val) = cell.get()
            && ptr_val == ctx as usize
        {
            COLLECTOR_STAGE.with(|stage| f(&mut stage.borrow_mut()));
        }
    });
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
std::thread_local! {
    static ACTIVE_COLLECTOR: core::cell::Cell<Option<usize>> = const { core::cell::Cell::new(None) };
    static COLLECTOR_STAGE: core::cell::RefCell<StagedCollector> =
        core::cell::RefCell::new(StagedCollector::default());
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_native_child_cb(ctx: *mut c_void, registration: *const c_void) {
    #[cfg(all(feature = "runtime-base", feature = "beam-core"))]
    if let Some(registration) = crate::dev_reload::dlopen_ffi::pinned_registration(
        registration.cast::<crate::CompiledNativeChildRegistration>(),
    ) {
        with_collector(ctx, |c| c.native_children.push(registration));
    }
    #[cfg(not(all(feature = "runtime-base", feature = "beam-core")))]
    let _ = (ctx, registration);
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_bif_cb(
    ctx: *mut c_void,
    crate_name: DevStaticStr,
    reg: *const CoreBifRegistration,
) {
    let Some(pkg) = crate::dev_reload::dlopen_ffi::pinned_static_str(crate_name) else {
        return;
    };
    let Some(reg_ref) = crate::dev_reload::dlopen_ffi::pinned_registration(reg) else {
        return;
    };
    with_collector(ctx, |c| c.bifs.push((pkg, reg_ref)));
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_resource_layout_cb(
    ctx: *mut c_void,
    rust_type_name: DevStaticStr,
    resource_label: DevStaticStr,
    layout_hash: u64,
    size: usize,
    align: usize,
    _live_fn: Option<extern "C" fn() -> usize>,
) {
    let (Some(rty), Some(lbl)) = (
        crate::dev_reload::dlopen_ffi::pinned_static_str(rust_type_name),
        crate::dev_reload::dlopen_ffi::pinned_static_str(resource_label),
    ) else {
        return;
    };
    with_collector(ctx, |c| {
        c.resources.push((rty, lbl, layout_hash, size, align))
    });
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_service_layout_cb(
    ctx: *mut c_void,
    service_name: DevStaticStr,
    rust_type_name: DevStaticStr,
    layout_hash: u64,
    supports_state_migration: bool,
) {
    let (Some(svc), Some(rty)) = (
        crate::dev_reload::dlopen_ffi::pinned_static_str(service_name),
        crate::dev_reload::dlopen_ffi::pinned_static_str(rust_type_name),
    ) else {
        return;
    };
    with_collector(ctx, |c| {
        c.services
            .push((rty, svc, layout_hash, supports_state_migration));
    });
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_beam_import_cb(
    ctx: *mut c_void,
    module: DevStaticStr,
    function: DevStaticStr,
    arity: u32,
) {
    let (Some(m), Some(f)) = (
        crate::dev_reload::dlopen_ffi::pinned_static_str(module),
        crate::dev_reload::dlopen_ffi::pinned_static_str(function),
    ) else {
        return;
    };
    with_collector(ctx, |c| c.imports.push((m, f, arity)));
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_liveview_cb(ctx: *mut c_void, view_name: DevStaticStr, fingerprint: u64) {
    let Some(v) = crate::dev_reload::dlopen_ffi::pinned_static_str(view_name) else {
        return;
    };
    with_collector(ctx, |c| c.liveviews.push((v, fingerprint)));
}
