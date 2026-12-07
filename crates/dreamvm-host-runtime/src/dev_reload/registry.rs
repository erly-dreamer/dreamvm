#![deny(unsafe_code)]

//! Generational dev `cdylib` registry ([`DevReloadRegistry`]): loads each new
//! build of a dev crate and compares its resource and service layouts with the
//! generation before it.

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
    not(feature = "beam-core"),
    any(debug_assertions, feature = "force-dev-reload")
))]
use dreamvm_core_bif::dev_abi::DevReentrantBifRegistration;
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
use dreamvm_resources::record_dev_crate_beam_imports;
pub use dreamvm_resources::{LoadedDevCrateInfo, ResourceReloadAction, ServiceReloadAction};
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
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
    /// Entries an earlier generation registered and this one omits; calls
    /// to them now reach their module's Erlang definition.
    pub retired_bifs: Vec<(String, String, u32)>,
    /// Entries this generation omits that keep their earlier code: a loaded
    /// module's function was replaced with the entry, leaving no Erlang
    /// definition to return to. They stay until the process restarts.
    pub kept_bifs: Vec<(String, String, u32)>,
    /// Per-resource layout survival / quarantine decisions.
    pub resource_actions: Vec<ResourceReloadAction>,
    /// Per-service layout survival / migration / restart decisions.
    pub service_actions: Vec<ServiceReloadAction>,
    /// Declared `#[beam_module]` imports `(module, function, arity)`.
    pub beam_imports: Vec<(String, String, u32)>,
    /// Updated `LiveView` `(view_name, template_fingerprint)` entries whose static HTML changed.
    pub changed_liveviews: Vec<(String, u64)>,
    /// Wall-clock duration of the whole load: reading, verifying, and staging
    /// the artifact, `dlopen` + `__dreamvm_dev_register`, and publishing the
    /// staged registrations.
    pub swap_elapsed: Duration,
}

/// Failure during `DevReloadRegistry::load_crate_generation`.
#[derive(Debug)]
pub enum DevReloadError {
    /// Dynamic loading is compiled out of this binary: non-Unix, the
    /// `dev-reload` feature is off, or a release build without
    /// `force-dev-reload`.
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
                "in-process dlopen reload is unavailable in this binary (it needs Unix, the \
                 `dev-reload` feature, and either debug assertions or the `force-dev-reload` \
                 feature)"
            ),
            Self::Io(e) => write!(f, "failed to stage generation cdylib: {e}"),
            Self::Loader(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DevReloadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
#[derive(Default)]
struct StagedCollector {
    bifs: Vec<(&'static str, &'static CoreBifRegistration)>,
    #[cfg(feature = "beam-core")]
    reentrant_bifs: Vec<crate::dev_reload::reentrant_bridge::StagedDevReentrantBif>,
    failures: Vec<String>,
    resources: Vec<(&'static str, &'static str, u64, usize, usize)>,
    services: Vec<(&'static str, &'static str, u64, bool)>,
    imports: Vec<(&'static str, &'static str, u32)>,
    liveviews: Vec<(&'static str, u64)>,
    liveview_providers: Vec<&'static dreamvm_core_bif::dev_abi::DevLiveViewProvider>,
    #[cfg(all(feature = "runtime-base", feature = "beam-core"))]
    native_children: Vec<&'static crate::CompiledNativeChildRegistration>,
}

#[derive(Default)]
struct CrateHistory {
    current_gen: u32,
    retained_generations: u32,
    total_pinned_bytes: u64,
    modules: Vec<String>,
    /// File name of the built library, which carries a hash of the leaf's
    /// manifest path and so stays the same across that leaf's rebuilds.
    #[cfg(all(
        unix,
        feature = "dev-reload",
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    library: std::ffi::OsString,
    #[cfg(all(
        unix,
        feature = "dev-reload",
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    resource_hashes: HashMap<String, (u64, u32)>,
    #[cfg(all(
        unix,
        feature = "dev-reload",
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    service_hashes: HashMap<String, (u64, u32)>,
    #[cfg(all(
        unix,
        feature = "dev-reload",
        any(debug_assertions, feature = "force-dev-reload")
    ))]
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
    rustler_finish_load_fn: Option<fn(bool)>,
    rustler_current_domain_fn: usize,
    rustler_alloc_erased_fn: usize,
    crates: HashMap<String, CrateHistory>,
}

/// One `cdylib` load's staged Rustler declarations: discarded when dropped
/// unless [`Self::accept`] publishes them. No function means no Rustler host.
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
struct RustlerLoadScope(Option<fn(bool)>);

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
impl RustlerLoadScope {
    fn finish(&mut self, accepted: bool) {
        if let Some(finish) = self.0.take() {
            finish(accepted);
        }
    }

    fn accept(mut self) {
        self.finish(true);
    }
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
impl Drop for RustlerLoadScope {
    fn drop(&mut self) {
        self.finish(false);
    }
}

/// Orders BIF and Rustler metadata publications across every registry in the process.
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
static PUBLICATION: Mutex<()> = Mutex::new(());

/// Process- or VM-scoped coordinator managing `RTLD_NODELETE` `cdylib` generations.
///
/// Each load stages its library as a new file under
/// `<generations_dir>/<process id>/`, so processes sharing a generations
/// directory never write a file another one has mapped. A directory left by
/// a process that has exited can be removed.
pub struct DevReloadRegistry {
    inner: Mutex<RegistryInner>,
    #[cfg(all(
        unix,
        feature = "dev-reload",
        feature = "beam-core",
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    liveview_owner: crate::dev_reload::liveview::RegistryOwner,
}

impl DevReloadRegistry {
    /// Creates a new registry staging generation files under `generations_dir`.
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
                rustler_finish_load_fn: None,
                rustler_current_domain_fn: 0,
                rustler_alloc_erased_fn: 0,
                crates: HashMap::new(),
            }),
            #[cfg(all(
                unix,
                feature = "dev-reload",
                feature = "beam-core",
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            liveview_owner: crate::dev_reload::liveview::RegistryOwner::default(),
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
    /// that order. Those functions live for the whole process. `finish_load_fn`
    /// is `rustler::__private::finish_dev_rustler_load`; it only runs in the host,
    /// so it is a typed function rather than an address.
    #[allow(unsafe_code)]
    pub unsafe fn set_rustler_host_hooks(
        &self,
        dispatch_fn_addr: usize,
        register_module_fn_addr: usize,
        register_resource_fn_addr: usize,
        finish_load_fn: Option<fn(bool)>,
        current_domain_fn_addr: usize,
        alloc_erased_fn_addr: usize,
    ) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.rustler_dispatch_fn = dispatch_fn_addr;
        guard.rustler_register_module_fn = register_module_fn_addr;
        guard.rustler_register_resource_fn = register_resource_fn_addr;
        guard.rustler_finish_load_fn = finish_load_fn;
        guard.rustler_current_domain_fn = current_domain_fn_addr;
        guard.rustler_alloc_erased_fn = alloc_erased_fn_addr;
    }

    /// Whether in-process `RTLD_NODELETE` `dlopen` is compiled into this build:
    /// Unix, the `dev-reload` feature, and either debug assertions or the
    /// `force-dev-reload` feature.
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

    /// Loads `built_cdylib` as the next generation of `crate_name` and
    /// publishes what it registers.
    ///
    /// The library is copied to a new file of its own under
    /// `<generations_dir>/<process id>/`, its `64 B` `.dreamvm_abi_stamp` is
    /// checked byte for byte, and it is mapped and its
    /// `__dreamvm_dev_register` called. Each BIF row, resource layout and
    /// service layout it submitted is then published to its own table; a
    /// row is replaced atomically, but a caller can observe some tables
    /// updated before others. Loads into one registry run one at a time.
    ///
    /// `built_cdylib` must be a wrapper that `build_dev_leaf_cdylib` built
    /// for this host: loading runs its native code, and the stamp check
    /// guards against a mismatched build, not against other libraries. Its
    /// file name identifies the leaf, so every generation must keep it.
    ///
    /// # Errors
    ///
    /// Returns [`DevReloadError`] if this registry already loaded a different
    /// crate named `crate_name`, staging fails, `.dreamvm_abi_stamp`
    /// mismatches, or registration fails. On an error the staged file is
    /// removed and the crate's current generation keeps serving; a library
    /// that was already mapped stays mapped.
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
            // Held for the whole load: the generation number chosen here is
            // the one committed below.
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let next_gen = guard.crates.get(crate_name).map_or(0, |h| h.current_gen) + 1;
            let expected_stamp = guard.expected_stamp;
            let library = built_cdylib.file_name().unwrap_or_default();
            // Each generation retires what its crate name registered before, so
            // a namesake would take this crate's functions and views away.
            if guard
                .crates
                .get(crate_name)
                .is_some_and(|loaded| loaded.library != library)
            {
                return Err(DevReloadError::Loader(format!(
                    "a different crate named `{crate_name}` is already loaded; give each Rust \
                     crate in the project its own package name"
                )));
            }

            let disk_bytes = std::fs::read(built_cdylib).map_err(DevReloadError::Io)?;
            expected_stamp
                .verify_cdylib_bytes_before_dlopen(&disk_bytes)
                .map_err(|e| DevReloadError::Loader(e.to_string()))?;
            let pinned_path = stage_generation_file(
                &guard.generations_dir,
                crate_name,
                next_gen,
                built_cdylib,
                &disk_bytes,
            )
            .map_err(DevReloadError::Io)?;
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
                #[cfg(feature = "beam-core")]
                submit_reentrant_bif: crate::dev_reload::reentrant_ffi::submit_bif,
                #[cfg(not(feature = "beam-core"))]
                submit_reentrant_bif: submit_reentrant_bif_noop_cb,
                submit_resource_layout: submit_resource_layout_cb,
                submit_service_layout: submit_service_layout_cb,
                submit_beam_import: submit_beam_import_cb,
                submit_liveview: submit_liveview_cb,
                submit_liveview_provider: submit_liveview_provider_cb,
                submit_native_child: submit_native_child_cb,
                host_rustler_dispatch_fn: guard.rustler_dispatch_fn,
                host_rustler_register_module_fn: guard.rustler_register_module_fn,
                host_rustler_register_resource_fn: guard.rustler_register_resource_fn,
                host_rustler_current_domain_fn: guard.rustler_current_domain_fn,
                host_rustler_alloc_erased_fn: guard.rustler_alloc_erased_fn,
            };

            COLLECTOR_STAGE.with(|s| *s.borrow_mut() = StagedCollector::default());
            // Rustler module and resource declarations stay staged in the
            // shim until this load is accepted; every rejection below drops it.
            let rustler_load = RustlerLoadScope(guard.rustler_finish_load_fn);
            ACTIVE_COLLECTOR.with(|c| c.set(Some(collector_key)));
            let load_res = crate::dev_reload::dlopen_ffi::load_and_register_pinned_cdylib(
                &pinned_path,
                &expected_stamp,
                &vtable,
            );
            ACTIVE_COLLECTOR.with(|c| c.set(None));
            let staged = COLLECTOR_STAGE.with(|s| core::mem::take(&mut *s.borrow_mut()));
            if let Err(e) = load_res {
                // Unlinking leaves any mapping intact, and the next attempt
                // stages a new path, which `dlopen` cannot mistake for this one.
                let _ = std::fs::remove_file(&pinned_path);
                return Err(DevReloadError::Loader(e.to_string()));
            }
            if !staged.failures.is_empty() {
                let _ = std::fs::remove_file(&pinned_path);
                return Err(DevReloadError::Loader(format!(
                    "reentrant BIF registration failed for `{crate_name}`: {}",
                    staged.failures.join("; ")
                )));
            }

            // The BIF table and the Rustler metadata are process-wide, while
            // `guard` only serializes this registry: another registry's load must
            // not interleave between this load's two publications.
            let publication = PUBLICATION.lock().unwrap_or_else(PoisonError::into_inner);
            let mut updated_bifs = Vec::with_capacity(staged.bifs.len());
            let mut touched_modules = Vec::new();
            #[cfg(feature = "beam-core")]
            match crate::dev_reload::liveview::publish(
                &self.liveview_owner,
                crate_name,
                next_gen,
                &staged.liveviews,
                &staged.liveview_providers,
            ) {
                Ok(routes) if routes.is_empty() => {}
                Ok(routes) => {
                    touched_modules.push(crate::dev_reload::liveview::MODULE.to_owned());
                    updated_bifs.extend(routes);
                }
                Err(reason) => {
                    let _ = std::fs::remove_file(&pinned_path);
                    return Err(DevReloadError::Loader(format!(
                        "cannot load LiveViews from `{crate_name}`: {reason}"
                    )));
                }
            }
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
            #[cfg(feature = "beam-core")]
            for r in staged.reentrant_bifs {
                let dev_entry_id = crate::dev_reload::reentrant_bridge::register_dev_reentrant_gen(
                    crate::dev_reload::reentrant_bridge::DevGenerationRecord {
                        crate_name: r.pkg,
                        dylib_gen: next_gen,
                        schedule: r.schedule,
                        error_info_module: r.error_info_module,
                        start_mode: r.start_mode,
                        start_fn: r.start_fn,
                        resume_fn: r.resume_fn,
                        drop_fn: r.drop_fn,
                    },
                );
                let core_reg = CoreBifRegistration {
                    module: r.module,
                    function: r.function,
                    arity: r.arity,
                    base_cost: r.base_cost,
                    capability: None,
                    is_public: r.is_public,
                    wants_process: true,
                    func: crate::reentrant_bif::unreachable_reentrant_bif_stub,
                    native_impl: r.native_impl,
                    origin: r.origin,
                    reentrant: Some(dreamvm_core_bif::ReentrantBifEntry {
                        schedule: r.schedule,
                        start: crate::dev_reload::reentrant_bridge::host_dev_reentrant_start,
                        error_info_module: r.error_info_module,
                        dev_entry_id,
                    }),
                };
                if CoreBifRegistry::upsert_dev_bif(&core_reg, r.pkg, next_gen).is_none() {
                    continue;
                }
                updated_bifs.push((r.module.to_owned(), r.function.to_owned(), r.arity));
                if !touched_modules.iter().any(|m| m == r.module) {
                    touched_modules.push(r.module.to_owned());
                }
            }

            rustler_load.accept();
            drop(publication);

            let retirement = CoreBifRegistry::retire_dev_bifs(crate_name, next_gen);
            let owned = |rows: Vec<(&str, &str, u8)>| -> Vec<(String, String, u32)> {
                rows.into_iter()
                    .map(|(m, f, a)| (m.to_owned(), f.to_owned(), u32::from(a)))
                    .collect()
            };
            let retired_bifs = owned(retirement.retired);
            let kept_bifs = owned(retirement.kept);
            for (m, _, _) in &kept_bifs {
                if !touched_modules.contains(m) {
                    touched_modules.push(m.clone());
                }
            }

            let history = guard.crates.entry(crate_name.to_owned()).or_default();
            history.current_gen = next_gen;
            history.library = library.to_owned();
            history.retained_generations += 1;
            history.total_pinned_bytes = history.total_pinned_bytes.saturating_add(artifact_bytes);
            history.modules = touched_modules;

            let mut resource_actions = Vec::new();
            for &(rust_ty, label, hash, size, align) in &staged.resources {
                register_dev_resource_layout_shaped(
                    rust_ty, label, hash, next_gen, size, align, None,
                );
                let action = match history
                    .resource_hashes
                    .insert(label.to_owned(), (hash, next_gen))
                {
                    Some((old_hash, old_gen)) if old_gen != next_gen => {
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

            let fingerprints: HashMap<String, u64> = staged
                .liveviews
                .iter()
                .map(|&(view_name, fp)| (view_name.to_owned(), fp))
                .collect();
            let mut changed_liveviews: Vec<(String, u64)> = fingerprints
                .iter()
                .filter(|(name, fp)| history.liveview_fingerprints.get(*name) != Some(*fp))
                .map(|(name, fp)| (name.clone(), *fp))
                .collect();
            changed_liveviews.sort();
            history.liveview_fingerprints = fingerprints;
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

            let beam_imports: Vec<(String, String, u32)> = staged
                .imports
                .iter()
                .map(|&(m, f, a)| (m.to_owned(), f.to_owned(), a))
                .collect();
            record_dev_crate_beam_imports(crate_name, beam_imports.clone());

            Ok(DevCrateReloadReport {
                crate_name: crate_name.to_owned(),
                dylib_gen: next_gen,
                pinned_path,
                artifact_bytes,
                updated_bifs,
                retired_bifs,
                kept_bifs,
                resource_actions,
                service_actions,
                beam_imports,
                changed_liveviews,
                swap_elapsed: started.elapsed(),
            })
        }
    }

    /// Bumps `CodeServer` module and dev epochs for every BEAM module whose
    /// entries `report` updated or retired.
    #[cfg(feature = "dev-reload-beam")]
    pub fn notify_code_server(
        &self,
        code_server: &dreamvm_core_code::CodeServer,
        atoms: &dreamvm_core_word::AtomTable,
        report: &DevCrateReloadReport,
    ) -> u64 {
        let mut latest_epoch = code_server.dev_epoch();
        let mut seen = Vec::new();
        for (m, _, _) in report.updated_bifs.iter().chain(&report.retired_bifs) {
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
    // Runs `f` on the thread-local staging collector only when `ctx` matches
    // the collector key recorded for the load running on this thread.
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
    feature = "beam-core",
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
pub(super) fn record_staged_reentrant_bif(
    ctx: *mut c_void,
    res: Result<crate::dev_reload::reentrant_bridge::StagedDevReentrantBif, String>,
) {
    ACTIVE_COLLECTOR.with(|cell| {
        let Some(expected) = cell.get() else {
            return;
        };
        COLLECTOR_STAGE.with(|stage| {
            let mut collector = stage.borrow_mut();
            if expected != ctx.addr() {
                collector
                    .failures
                    .push("mismatched collector context in submit_reentrant_bif".to_owned());
                return;
            }
            match res {
                Ok(staged) => collector.reentrant_bifs.push(staged),
                Err(msg) => collector.failures.push(msg),
            }
        });
    });
}

#[cfg(all(
    unix,
    feature = "dev-reload",
    not(feature = "beam-core"),
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_reentrant_bif_noop_cb(
    ctx: *mut c_void,
    _crate_name: DevStaticStr,
    _reg: *const DevReentrantBifRegistration,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_collector(ctx, |c| {
            c.failures
                .push("reentrant BIF registration requires host `beam-core` feature".to_owned());
        });
    }));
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

#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
extern "C" fn submit_liveview_provider_cb(
    ctx: *mut c_void,
    provider: *const dreamvm_core_bif::dev_abi::DevLiveViewProvider,
) {
    if let Some(provider) = crate::dev_reload::dlopen_ffi::pinned_registration(provider) {
        with_collector(ctx, |c| c.liveview_providers.push(provider));
    }
}

/// Copies `bytes`, the library `built_cdylib`, to a file no earlier load in
/// any process used: `<generations_dir>/<pid>/lib<crate>_gen<N>_<seq>.<ext>`,
/// with `seq` unique within this process. A path is never reused because
/// `dlopen` returns the library already mapped under the same path.
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
fn stage_generation_file(
    generations_dir: &Path,
    crate_name: &str,
    generation: u32,
    built_cdylib: &Path,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static STAGED: AtomicU64 = AtomicU64::new(0);

    let dir = generations_dir.join(std::process::id().to_string());
    std::fs::create_dir_all(&dir)?;
    let ext =
        built_cdylib
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or(if cfg!(target_os = "macos") {
                "dylib"
            } else {
                "so"
            });
    let name: String = crate_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let seq = STAGED.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("lib{name}_gen{generation}_{seq}.{ext}"));
    // Only an exited process with this pid can have left a file here.
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut file| file.write_all(bytes));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

#[cfg(all(
    test,
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
mod tests {
    use super::*;

    fn staged_files(generations: &Path) -> Vec<PathBuf> {
        let dir = generations.join(std::process::id().to_string());
        std::fs::read_dir(dir)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn every_staged_generation_gets_a_new_file_in_this_process_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let built = tmp.path().join("libleaf.so");
        let first = stage_generation_file(tmp.path(), "my-leaf", 1, &built, b"one").unwrap();
        let second = stage_generation_file(tmp.path(), "my_leaf", 1, &built, b"two").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        assert_eq!(
            first.parent(),
            Some(tmp.path().join(std::process::id().to_string()).as_path())
        );
    }

    #[test]
    fn a_library_that_fails_to_load_leaves_no_staged_file() {
        let tmp = tempfile::tempdir().unwrap();
        let generations = tmp.path().join("generations");
        // Carries the host stamp, so it passes the byte check, but is no library.
        let mut bytes = b"not a shared library ".to_vec();
        bytes.extend_from_slice(&AbiStamp::HOST.to_bytes());
        let built = tmp.path().join("libbogus.so");
        std::fs::write(&built, &bytes).unwrap();

        let registry = DevReloadRegistry::new(&generations);
        for _ in 0..2 {
            let err = registry
                .load_crate_generation("bogus", &built)
                .expect_err("not a loadable library");
            assert!(matches!(err, DevReloadError::Loader(_)), "{err}");
            assert_eq!(staged_files(&generations), Vec::<PathBuf>::new());
        }
        assert!(registry.loaded_crates().is_empty());
    }

    #[test]
    fn a_failed_staging_reports_the_io_error_as_its_source() {
        let err = DevReloadError::Io(std::io::Error::other("disk gone"));
        let source = std::error::Error::source(&err).expect("Io carries its error");
        let io = source
            .downcast_ref::<std::io::Error>()
            .expect("the nested io::Error");
        assert_eq!(io.to_string(), "disk gone");
    }
}
