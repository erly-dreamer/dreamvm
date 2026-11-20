//! Executable-specific Rustler source-shim compatibility and native-cost inventories.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const SCHEMA_VERSION: u32 = 1;
const PROFILE: &str = "rustler-0.37.4-high-level-source-shim";
const LEDGER_AUTHORITY: &str = "docs/plans/rustler-shim-ledger.md";
const LEDGER_SCOPE: &str = "coarse profile summary; executable inventory and limitations, not terminal conformance certification";
const SEMANTIC_HASH_BASIS: &str = "dreamvm.native-costs.entry-semantics.v1";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ExecutableSubject {
    pub(crate) path: String,
    pub(crate) sha256: String,
    pub(crate) size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct RustlerCostEntry {
    pub(crate) identity: String,
    pub(crate) pole: &'static str,
    pub(crate) module: &'static str,
    pub(crate) function: &'static str,
    pub(crate) arity: u32,
    pub(crate) native_impl: &'static str,
    pub(crate) origin: &'static str,
    pub(crate) declared_cost_kind: &'static str,
    pub(crate) declared_cost: Option<&'static str>,
    pub(crate) evaluated_shape: &'static str,
    pub(crate) evaluated_constant: Option<u32>,
    pub(crate) cost_origin: &'static str,
    pub(crate) schedule: &'static str,
    pub(crate) charge_owner: &'static str,
    pub(crate) disposition: &'static str,
    pub(crate) disposition_reason: &'static str,
}

#[derive(Serialize)]
struct NativeCostsReport {
    schema_version: u32,
    executable: ExecutableSubject,
    build: Option<NativeCostsBuildProvenance>,
    semantic_hash_basis: &'static str,
    semantic_inventory_sha256: String,
    entries: Vec<NativeCostEntry>,
    coverage_gaps: Vec<NativeCostCoverageGap>,
}

#[derive(Serialize)]
struct NativeCostsBuildProvenance {
    runtime_profile: String,
    otp_archive_sha256: Option<String>,
    elixir_archive_sha256: Option<String>,
    rust_target: String,
    manifest_sha256: String,
    lockfile_sha256: String,
    application_bundle_sha256: Option<String>,
    applications: Vec<ApplicationProvenance>,
    natives: Vec<NativeProvenance>,
}

#[derive(Serialize)]
struct ApplicationProvenance {
    name: String,
    version: String,
    sha256: String,
}

#[derive(Serialize)]
struct NativeProvenance {
    name: String,
    source: String,
    rustler_shim: bool,
}

#[derive(Serialize)]
struct NativeCostCoverageGap {
    kind: &'static str,
    component: &'static str,
    reason: &'static str,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct NativeCostEntry {
    identity: String,
    fingerprint_basis: &'static str,
    fingerprint_sha256: String,
    pole: &'static str,
    module: &'static str,
    function: &'static str,
    arity: u32,
    native_impl: &'static str,
    origin: &'static str,
    authoring_surface: &'static str,
    declared_cost_kind: &'static str,
    declared_cost: Option<&'static str>,
    evaluated_shape: &'static str,
    evaluated_constant: Option<u32>,
    cost_origin: &'static str,
    schedule: &'static str,
    charge_owner: &'static str,
    capability: Option<&'static str>,
    disposition: &'static str,
    disposition_reason: &'static str,
}

impl NativeCostEntry {
    fn canonical_semantics(&self) -> Result<serde_json::Value, String> {
        let mut value = serde_json::to_value(self)
            .map_err(|error| format!("cannot serialize native-cost entry: {error}"))?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| "native-cost entry did not serialize as an object".to_owned())?;
        object.remove("fingerprint_basis");
        object.remove("fingerprint_sha256");
        Ok(value)
    }
}

pub(crate) fn write_native_costs_report(json: bool) -> Result<(), String> {
    let executable = executable_subject()?;
    let entries = collect_native_cost_entries()?;
    let semantics: Vec<_> = entries
        .iter()
        .map(NativeCostEntry::canonical_semantics)
        .collect::<Result<_, _>>()?;
    let semantic_inventory_sha256 = sha256_json(&semantics)?;
    let report = NativeCostsReport {
        schema_version: SCHEMA_VERSION,
        executable,
        build: dreamvm_resources::build_info().map(|info| NativeCostsBuildProvenance {
            runtime_profile: info.runtime_profile.clone(),
            otp_archive_sha256: info.otp_archive_sha256.clone(),
            elixir_archive_sha256: info.elixir_archive_sha256.clone(),
            rust_target: info.rust_target.clone(),
            manifest_sha256: info.manifest_sha256.clone(),
            lockfile_sha256: info.lockfile_sha256.clone(),
            application_bundle_sha256: info.application_bundle_sha256.clone(),
            applications: info
                .applications
                .iter()
                .map(|app| ApplicationProvenance {
                    name: app.name.clone(),
                    version: app.version.clone(),
                    sha256: app.sha256.clone(),
                })
                .collect(),
            natives: info
                .natives
                .iter()
                .map(|native| NativeProvenance {
                    name: native.name.clone(),
                    source: native.source.clone(),
                    rustler_shim: native.rustler_shim,
                })
                .collect(),
        }),
        semantic_hash_basis: SEMANTIC_HASH_BASIS,
        semantic_inventory_sha256,
        entries,
        coverage_gaps: vec![
            NativeCostCoverageGap {
                kind: "runtime-intercept-report-only",
                component: "ordered interpreter runtime-intercept chain",
                reason: "actual context-owning handlers and their live charges are outside the static BIF inventory; any shadow or fallback registration is declaration evidence only",
            },
            NativeCostCoverageGap {
                kind: "opcode-owned-native-report-only",
                component: "interpreter-owned opcode implementations",
                reason: "bytecode instructions and non-registration helpers have no standalone linked native declaration and are intentionally excluded from descriptor advice",
            },
        ],
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|error| format!("cannot serialize native-cost report: {error}"))?
        );
    } else {
        println!("Native cost census (advisory only)");
        println!("Executable: {}", report.executable.path);
        println!("Executable SHA-256: {}", report.executable.sha256);
        println!(
            "Semantic inventory SHA-256: {}",
            report.semantic_inventory_sha256
        );
        println!("Entries: {}", report.entries.len());
        for item in &report.entries {
            let declared = item.declared_cost.unwrap_or("<default/incomplete>");
            println!(
                "{}:{}/{} [{}] {} cost={} evaluated={} disposition={}",
                item.module,
                item.function,
                item.arity,
                item.pole,
                item.native_impl,
                declared,
                item.evaluated_constant
                    .map_or_else(|| "dynamic".into(), |value| value.to_string()),
                item.disposition,
            );
        }
        println!("Coverage gaps: {}", report.coverage_gaps.len());
    }
    Ok(())
}

pub(crate) fn executable_subject() -> Result<ExecutableSubject, String> {
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("cannot resolve the running executable: {error}"))?;
    let bytes = std::fs::read(&executable)
        .map_err(|error| format!("cannot read {}: {error}", executable.display()))?;
    Ok(ExecutableSubject {
        path: executable.display().to_string(),
        sha256: sha256_bytes(&bytes),
        size_bytes: bytes.len() as u64,
    })
}

fn collect_native_cost_entries() -> Result<Vec<NativeCostEntry>, String> {
    dreamvm::retain_core_bif_registrations();
    let rustler_modules: BTreeSet<(&'static str, &'static str)> =
        inventory::iter::<dreamvm_core_code::nif_interception::ModuleNifInterception>
            .into_iter()
            .map(|entry| (entry.native_impl, entry.module))
            .collect();

    let mut raw: Vec<&'static dreamvm_core_bif::CoreBifRegistration> =
        inventory::iter::<dreamvm_core_bif::CoreBifRegistration>
            .into_iter()
            .collect();
    raw.sort_by(|left, right| {
        let lp = if left.wants_process {
            "process"
        } else {
            "stateless"
        };
        let rp = if right.wants_process {
            "process"
        } else {
            "stateless"
        };
        (
            left.module,
            left.function,
            left.arity,
            lp,
            left.native_impl,
            left.origin,
        )
            .cmp(&(
                right.module,
                right.function,
                right.arity,
                rp,
                right.native_impl,
                right.origin,
            ))
    });

    let mut seen_mfas = BTreeSet::new();
    let mut entries = Vec::with_capacity(raw.len());
    for reg in raw {
        let pole = if reg.wants_process {
            "process"
        } else {
            "stateless"
        };
        if !seen_mfas.insert((pole, reg.module, reg.function, reg.arity)) {
            continue;
        }
        let is_rustler = rustler_modules.contains(&(reg.native_impl, reg.module));
        let identity = serde_json::to_string(&(
            pole,
            reg.module,
            reg.function,
            reg.arity,
            reg.native_impl,
            reg.origin,
        ))
        .expect("native-cost identity serialization is infallible");
        let (
            authoring_surface,
            declared_cost_kind,
            declared_cost,
            cost_origin,
            disposition,
            disposition_reason,
        ) = if is_rustler {
            (
                "rustler",
                "literal",
                Some("1"),
                "explicit",
                "rustler-report-only",
                "the compatibility baseline is not author cost evidence",
            )
        } else if reg.base_cost == 1 {
            (
                "dream-bif",
                "default",
                None,
                "default",
                "eligible-default-advisory",
                "the macro supplied the advisory baseline",
            )
        } else {
            (
                "dream-bif",
                "literal",
                None,
                "explicit",
                "source-explicit-authoritative",
                "the source declaration pins this cost",
            )
        };
        let mut item = NativeCostEntry {
            identity,
            fingerprint_basis: SEMANTIC_HASH_BASIS,
            fingerprint_sha256: String::new(),
            pole,
            module: reg.module,
            function: reg.function,
            arity: reg.arity,
            native_impl: reg.native_impl,
            origin: reg.origin,
            authoring_surface,
            declared_cost_kind,
            declared_cost,
            evaluated_shape: "constant",
            evaluated_constant: Some(if is_rustler { 1 } else { reg.base_cost }),
            cost_origin,
            schedule: "normal",
            charge_owner: "descriptor",
            capability: reg.capability,
            disposition,
            disposition_reason,
        };
        item.fingerprint_sha256 = sha256_json(&item.canonical_semantics()?)?;
        entries.push(item);
    }
    Ok(entries)
}

fn rustler_entries() -> Result<Vec<RustlerCostEntry>, String> {
    collect_native_cost_entries().map(|entries| {
        entries
            .into_iter()
            .filter(|item| item.authoring_surface == "rustler")
            .map(|report| RustlerCostEntry {
                identity: report.identity,
                pole: report.pole,
                module: report.module,
                function: report.function,
                arity: report.arity,
                native_impl: report.native_impl,
                origin: report.origin,
                declared_cost_kind: report.declared_cost_kind,
                declared_cost: report.declared_cost,
                evaluated_shape: report.evaluated_shape,
                evaluated_constant: report.evaluated_constant,
                cost_origin: report.cost_origin,
                schedule: report.schedule,
                charge_owner: report.charge_owner,
                disposition: report.disposition,
                disposition_reason: report.disposition_reason,
            })
            .collect()
    })
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha256_json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_vec(value)
        .map(|bytes| sha256_bytes(&bytes))
        .map_err(|error| format!("cannot serialize semantic native-cost inventory: {error}"))
}

#[derive(Debug, Serialize)]
struct Report {
    schema_version: u32,
    profile: &'static str,
    executable: ExecutableSubject,
    build: Option<BuildSubject>,
    crates: Vec<CrateReport>,
    ledger_authority: &'static str,
    ledger_scope: &'static str,
    supported: Vec<LedgerItem>,
    caveats: Vec<LedgerItem>,
    permanent_declines: Vec<LedgerItem>,
    coverage_gaps: Vec<CoverageGap>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct BuildSubject {
    runtime_profile: String,
    rust_target: String,
    manifest_sha256: String,
    lockfile_sha256: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct CrateReport {
    native_impl: String,
    manifest: Option<ManifestNative>,
    linked_rustler_surface: bool,
    modules: Vec<ModuleReport>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct ManifestNative {
    source: String,
    rustler_shim: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct ModuleReport {
    module: String,
    interception: Option<InterceptionReport>,
    nifs: Vec<RustlerCostEntry>,
    resources: Vec<ResourceReport>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct InterceptionReport {
    load_callback: bool,
    owner_provenance: String,
    owner_version: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct ResourceReport {
    registered_name: String,
    rust_type: String,
    custom_destructor: bool,
    ordinary_drop: bool,
    down_callback: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
struct LedgerItem {
    id: &'static str,
    summary: &'static str,
    guidance: &'static str,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct CoverageGap {
    kind: &'static str,
    subject: String,
    reason: &'static str,
}

#[derive(Debug, Clone)]
struct LinkedModule {
    module: &'static str,
    native_impl: &'static str,
    load_callback: bool,
    owner_provenance: &'static str,
    owner_version: &'static str,
}

#[derive(Debug, Clone)]
struct LinkedResource {
    module: &'static str,
    native_impl: &'static str,
    registered_name: &'static str,
    rust_type: &'static str,
    custom_destructor: bool,
    ordinary_drop: bool,
    down_callback: bool,
}

pub(crate) fn write_report(json: bool) -> Result<(), String> {
    let report = collect_report()?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|error| format!(
                "cannot serialize Rustler compatibility report: {error}"
            ))?
        );
    } else {
        print_human(&report);
    }
    Ok(())
}

fn collect_report() -> Result<Report, String> {
    let modules = inventory::iter::<dreamvm_core_code::nif_interception::ModuleNifInterception>
        .into_iter()
        .map(|entry| LinkedModule {
            module: entry.module,
            native_impl: entry.native_impl,
            load_callback: false,
            owner_provenance: entry.verified_against.provenance,
            owner_version: entry.verified_against.version,
        })
        .collect();

    collect_from(
        executable_subject()?,
        dreamvm_resources::build_info(),
        modules,
        rustler_entries()?,
        Vec::new(),
    )
}

fn collect_from(
    executable: ExecutableSubject,
    build: Option<&dreamvm_resources::BuildInfo>,
    modules: Vec<LinkedModule>,
    nifs: Vec<RustlerCostEntry>,
    resources: Vec<LinkedResource>,
) -> Result<Report, String> {
    let mut manifest = BTreeMap::new();
    if let Some(build) = build {
        for native in &build.natives {
            if manifest
                .insert(
                    native.name.clone(),
                    ManifestNative {
                        source: native.source.clone(),
                        rustler_shim: native.rustler_shim,
                    },
                )
                .is_some()
            {
                return Err(format!(
                    "duplicate native crate in assembled build provenance: {}",
                    native.name
                ));
            }
        }
    }

    let mut module_reports: BTreeMap<(String, String), ModuleReport> = BTreeMap::new();
    for entry in modules {
        let key = (entry.native_impl.to_owned(), entry.module.to_owned());
        let report = module_reports.entry(key).or_insert_with(|| ModuleReport {
            module: entry.module.to_owned(),
            interception: None,
            nifs: Vec::new(),
            resources: Vec::new(),
        });
        if report.interception.is_some() {
            return Err(format!(
                "duplicate Rustler module interception for {} owned by {}",
                entry.module, entry.native_impl
            ));
        }
        report.interception = Some(InterceptionReport {
            load_callback: entry.load_callback,
            owner_provenance: entry.owner_provenance.to_owned(),
            owner_version: entry.owner_version.to_owned(),
        });
    }
    for entry in nifs {
        let key = (entry.native_impl.to_owned(), entry.module.to_owned());
        module_reports
            .entry(key)
            .or_insert_with(|| ModuleReport {
                module: entry.module.to_owned(),
                interception: None,
                nifs: Vec::new(),
                resources: Vec::new(),
            })
            .nifs
            .push(entry);
    }
    for entry in resources {
        let key = (entry.native_impl.to_owned(), entry.module.to_owned());
        module_reports
            .entry(key)
            .or_insert_with(|| ModuleReport {
                module: entry.module.to_owned(),
                interception: None,
                nifs: Vec::new(),
                resources: Vec::new(),
            })
            .resources
            .push(ResourceReport {
                registered_name: entry.registered_name.to_owned(),
                rust_type: entry.rust_type.to_owned(),
                custom_destructor: entry.custom_destructor,
                ordinary_drop: entry.ordinary_drop,
                down_callback: entry.down_callback,
            });
    }

    for module in module_reports.values_mut() {
        module.nifs.sort_by(|left, right| {
            (
                left.module,
                left.function,
                left.arity,
                left.pole,
                left.origin,
            )
                .cmp(&(
                    right.module,
                    right.function,
                    right.arity,
                    right.pole,
                    right.origin,
                ))
        });
        module.resources.sort_by(|left, right| {
            (&left.registered_name, &left.rust_type)
                .cmp(&(&right.registered_name, &right.rust_type))
        });
    }

    let mut owners: BTreeSet<String> = module_reports
        .keys()
        .map(|(native_impl, _)| native_impl.clone())
        .collect();
    owners.extend(
        manifest
            .iter()
            .filter(|(_, native)| native.rustler_shim)
            .map(|(name, _)| name.clone()),
    );

    let mut crates = Vec::new();
    for owner in owners {
        let modules = module_reports
            .iter()
            .filter(|((native_impl, _), _)| native_impl == &owner)
            .map(|(_, module)| module.clone())
            .collect::<Vec<_>>();
        crates.push(CrateReport {
            native_impl: owner.clone(),
            manifest: manifest.get(&owner).cloned(),
            linked_rustler_surface: !modules.is_empty(),
            modules,
        });
    }

    let mut coverage_gaps = fixed_coverage_gaps(build.is_some());
    for krate in &crates {
        match &krate.manifest {
            Some(native) if native.rustler_shim && !krate.linked_rustler_surface => {
                coverage_gaps.push(CoverageGap {
                    kind: "manifest-without-static-surface",
                    subject: krate.native_impl.clone(),
                    reason: "the manifest enabled the shim, but this executable exposes no generated Rustler module, NIF, or automatic resource declaration for the crate",
                });
            }
            Some(native) if !native.rustler_shim && krate.linked_rustler_surface => {
                coverage_gaps.push(CoverageGap {
                    kind: "linked-surface-without-manifest-shim",
                    subject: krate.native_impl.clone(),
                    reason: "the executable links Rustler-generated inventory but its assembly provenance does not mark this crate as a rustler_shim entry",
                });
            }
            None if krate.linked_rustler_surface => coverage_gaps.push(CoverageGap {
                kind: "linked-surface-without-build-provenance",
                subject: krate.native_impl.clone(),
                reason: "link-time Rustler inventory exists, but no matching generated-build native entry is available",
            }),
            _ => {}
        }
        for module in &krate.modules {
            if module.interception.is_none() {
                coverage_gaps.push(CoverageGap {
                    kind: "module-surface-without-init",
                    subject: format!("{}:{}", krate.native_impl, module.module),
                    reason: "Rustler-authored NIF or resource inventory is linked without a matching init!-generated module interception",
                });
            }
            for nif in &module.nifs {
                if nif.evaluated_shape != "constant"
                    || nif.evaluated_constant != Some(1)
                    || nif.disposition != "rustler-report-only"
                {
                    coverage_gaps.push(CoverageGap {
                        kind: "unexpected-rustler-cost-metadata",
                        subject: format!(
                            "{}:{}:{}/{}",
                            krate.native_impl, module.module, nif.function, nif.arity
                        ),
                        reason: "the linked Rustler NIF no longer carries the fixed-one report-only compatibility metadata expected by this profile",
                    });
                }
            }
        }
    }
    coverage_gaps.sort_by(|left, right| {
        (left.kind, left.subject.as_str()).cmp(&(right.kind, right.subject.as_str()))
    });

    Ok(Report {
        schema_version: SCHEMA_VERSION,
        profile: PROFILE,
        executable,
        build: build.map(|build| BuildSubject {
            runtime_profile: build.runtime_profile.clone(),
            rust_target: build.rust_target.clone(),
            manifest_sha256: build.manifest_sha256.clone(),
            lockfile_sha256: build.lockfile_sha256.clone(),
        }),
        crates,
        ledger_authority: LEDGER_AUTHORITY,
        ledger_scope: LEDGER_SCOPE,
        supported: supported_ledger(),
        caveats: caveat_ledger(),
        permanent_declines: permanent_decline_ledger(),
        coverage_gaps,
    })
}

fn fixed_coverage_gaps(generated_build: bool) -> Vec<CoverageGap> {
    let mut gaps = vec![
        CoverageGap {
            kind: "static-inventory-only",
            subject: "runtime behavior".to_owned(),
            reason: "the report describes declarations linked into this executable; it does not invoke NIFs, load modules, or certify conformance",
        },
        CoverageGap {
            kind: "manual-resource-registration",
            subject: "Env::register::<T>()".to_owned(),
            reason: "manual load-callback registration is runtime code and is not represented by the automatic resource declaration inventory",
        },
        CoverageGap {
            kind: "undefined-map-order",
            subject: "MapIterator".to_owned(),
            reason: "Rustler does not define cross-runtime map pair order, so this report neither detects nor promises one",
        },
    ];
    if !generated_build {
        gaps.push(CoverageGap {
            kind: "build-provenance-unavailable",
            subject: "native manifest entries".to_owned(),
            reason: "this executable did not register generated BuildInfo, so rustler_shim manifest choices cannot be correlated with linked inventory",
        });
    }
    gaps
}

fn supported_ledger() -> Vec<LedgerItem> {
    vec![
        LedgerItem {
            id: "same-source-assembly",
            summary: "Rustler 0.37.4 crates can be linked through the source shim without rewriting their high-level NIF declarations.",
            guidance: "Set rustler_shim = true on the native crate's dream.build.toml entry.",
        },
        LedgerItem {
            id: "safe-codecs-and-derives",
            summary: "The documented safe scalar, collection, binary, term, Serde, and derive surface is available in normal and admitted dirty calls.",
            guidance: "Use the public Rustler compatibility guide for exact type and feature coverage.",
        },
        LedgerItem {
            id: "scheduler-aware-dispatch",
            summary: "Normal, DirtyCpu, and DirtyIo declarations retain their scheduling class and Rustler run-to-completion contract.",
            guidance: "Treat the fixed reduction value shown for each NIF as compatibility metadata, not measured cost.",
        },
        LedgerItem {
            id: "module-load-and-resources",
            summary: "init! load callbacks, transactional automatic resources, destructors, down callbacks, monitors, and safe resource binaries use VM-owned lifecycle paths.",
            guidance: "Inspect each module and resource row below to see which callbacks this executable actually linked.",
        },
        LedgerItem {
            id: "bounded-env-capabilities",
            summary: "Documented atom, reference, local-pid query/send, portable and same-VM local ETF, and initialization operations use explicit call or VM authority.",
            guidance: "Use DREAM-native handles when new code needs capabilities outside the compatibility profile.",
        },
        LedgerItem {
            id: "vm-local-etf-and-resource-recovery",
            summary: "Hash-validated same-VM LOCAL_EXT and weak recovery of live Rustler resources from encoded or textual references use the exact VM identity domain.",
            guidance: "ETF bytes and reference text carry identity only: retain a resource owner while recovery is required, and expect expired or foreign identities to remain ordinary references.",
        },
    ]
}

fn caveat_ledger() -> Vec<LedgerItem> {
    vec![
        LedgerItem {
            id: "profile-not-complete-rustler",
            summary: "This is a high-level Rustler 0.37.4 source profile, not an implementation of every upstream API or the C NIF ABI.",
            guidance: "Check the Rustler compatibility reference before adopting an untested dependency.",
        },
        LedgerItem {
            id: "map-order-unspecified",
            summary: "MapIterator pair order is deliberately not portable between ERTS and DREAM.",
            guidance: "Compare map content or sort a semantic projection instead of depending on iteration order.",
        },
        LedgerItem {
            id: "cost-is-report-only",
            summary: "Rustler NIF rows use a fixed compatibility reduction baseline; it is not author intent or calibrated physical cost.",
            guidance: "Use DREAM-native cost declarations when scheduler accounting is part of a new API's design.",
        },
    ]
}

fn permanent_decline_ledger() -> Vec<LedgerItem> {
    vec![
        LedgerItem {
            id: "raw-c-nif-abi",
            summary: "NIF_TERM, NIF_ENV, ErlNif*, enif_*, dynamic shared-library loading, and raw resource calls are not provided.",
            guidance: "Use the high-level source shim or port the function to DREAM-native APIs.",
        },
        LedgerItem {
            id: "handleless-owned-env",
            summary: "OwnedEnv and SavedTerm are incompatible with DREAM's explicit multi-VM ownership model.",
            guidance: "Use an explicit Vm, Node, or ProcessHandle and canonical OwnedTerm values.",
        },
        LedgerItem {
            id: "arbitrary-thread-send",
            summary: "Rustler spawn, JobSpawner, and ThreadSpawner depend on handleless arbitrary-thread send and are not provided.",
            guidance: "Use DREAM's explicit runtime-owned task and process handles.",
        },
        LedgerItem {
            id: "retrofitted-dirty-cancellation",
            summary: "DREAM does not add cancellation to an unchanged Rustler dirty body after admission.",
            guidance: "Port to a DREAM-native cancellable operation when cancellation is required.",
        },
        LedgerItem {
            id: "unsafe-and-raw-helpers",
            summary: "Unchecked subbinary/resource helpers, raw constructors, EnifAllocator, and raw Nif entries remain absent.",
            guidance: "Use the checked high-level operations or a purpose-built DREAM-native boundary.",
        },
    ]
}

fn print_human(report: &Report) {
    println!("{}", render_human(report));
}

fn render_human(report: &Report) -> String {
    let mut lines = vec![
        "Rustler compatibility inventory".to_owned(),
        format!("Profile: {}", report.profile),
        format!("Executable: {}", report.executable.path),
        format!(
            "Generated build provenance: {}",
            if report.build.is_some() {
                "available"
            } else {
                "unavailable"
            }
        ),
        format!("Rustler crates: {}", report.crates.len()),
    ];
    for krate in &report.crates {
        let manifest = match &krate.manifest {
            Some(native) => format!(
                "manifest rustler_shim={} source={}",
                native.rustler_shim, native.source
            ),
            None => "manifest provenance unavailable".to_owned(),
        };
        lines.push(format!(
            "- {} ({manifest}; linked_surface={})",
            krate.native_impl, krate.linked_rustler_surface
        ));
        for module in &krate.modules {
            lines.push(format!(
                "  {}: {} NIF(s), {} resource(s), init={}",
                module.module,
                module.nifs.len(),
                module.resources.len(),
                module.interception.is_some()
            ));
            for nif in &module.nifs {
                let fixed = nif
                    .evaluated_constant
                    .map_or_else(|| "dynamic".to_owned(), |value| value.to_string());
                lines.push(format!(
                    "    {}/{} [{}] schedule={} cost={} disposition={}",
                    nif.function, nif.arity, nif.pole, nif.schedule, fixed, nif.disposition
                ));
            }
            for resource in &module.resources {
                lines.push(format!(
                    "    resource {} ({}) ordinary_drop={} custom_destructor={} down_callback={}",
                    resource.registered_name,
                    resource.rust_type,
                    resource.ordinary_drop,
                    resource.custom_destructor,
                    resource.down_callback
                ));
            }
        }
    }
    lines.push(format!(
        "Supported profile families: {}",
        report.supported.len()
    ));
    lines.push(format!("Caveats: {}", report.caveats.len()));
    lines.extend(report.caveats.iter().map(|item| format!("- {}", item.id)));
    lines.push(format!(
        "Permanent declines: {}",
        report.permanent_declines.len()
    ));
    lines.extend(
        report
            .permanent_declines
            .iter()
            .map(|item| format!("- {}", item.id)),
    );
    lines.push(format!("Coverage gaps: {}", report.coverage_gaps.len()));
    lines.extend(
        report
            .coverage_gaps
            .iter()
            .map(|gap| format!("- {} [{}]", gap.kind, gap.subject)),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executable() -> ExecutableSubject {
        ExecutableSubject {
            path: "/tmp/dreamvm".to_owned(),
            sha256: "00".repeat(32),
            size_bytes: 42,
        }
    }

    fn nif(module: &'static str, function: &'static str) -> RustlerCostEntry {
        RustlerCostEntry {
            identity: format!(
                "[\"stateless\",\"{module}\",\"{function}\",1,\"demo-native\",\"demo\"]"
            ),
            pole: "stateless",
            module,
            function,
            arity: 1,
            native_impl: "demo-native",
            origin: "demo",
            declared_cost_kind: "literal",
            declared_cost: Some("1"),
            evaluated_shape: "constant",
            evaluated_constant: Some(1),
            cost_origin: "explicit",
            schedule: "normal",
            charge_owner: "descriptor",
            disposition: "rustler-report-only",
            disposition_reason: "the compatibility baseline is not author cost evidence",
        }
    }

    #[test]
    fn synthetic_inventory_is_grouped_sorted_and_honest() {
        let build = dreamvm_resources::BuildInfo {
            runtime_profile: "minimal".to_owned(),
            otp_archive_sha256: None,
            elixir_archive_sha256: None,
            rust_target: "x86_64-unknown-linux-gnu".to_owned(),
            manifest_sha256: "manifest".to_owned(),
            lockfile_sha256: "lock".to_owned(),
            applications: vec![],
            application_bundle_sha256: None,
            natives: vec![dreamvm_resources::NativeCrate {
                name: "demo-native".to_owned(),
                source: "path:native/demo".to_owned(),
                rustler_shim: true,
            }],
        };
        let modules = vec![LinkedModule {
            module: "Elixir.Demo.Native",
            native_impl: "demo-native",
            load_callback: true,
            owner_provenance: "demo-native 0.1.0",
            owner_version: "0.1.0",
        }];
        let resources = vec![LinkedResource {
            module: "Elixir.Demo.Native",
            native_impl: "demo-native",
            registered_name: "Elixir.Demo.Buffer",
            rust_type: "demo::Buffer",
            custom_destructor: true,
            ordinary_drop: true,
            down_callback: true,
        }];

        let report = collect_from(
            executable(),
            Some(&build),
            modules,
            vec![
                nif("Elixir.Demo.Native", "z"),
                nif("Elixir.Demo.Native", "a"),
            ],
            resources,
        )
        .unwrap();
        assert_eq!(report.schema_version, 1);
        assert_eq!(report.build.as_ref().unwrap().manifest_sha256, "manifest");
        assert_eq!(report.crates.len(), 1);
        let krate = &report.crates[0];
        assert_eq!(krate.native_impl, "demo-native");
        assert!(krate.manifest.as_ref().unwrap().rustler_shim);
        assert!(krate.linked_rustler_surface);
        assert_eq!(krate.modules[0].nifs[0].function, "a");
        assert_eq!(krate.modules[0].nifs[0].disposition, "rustler-report-only");
        assert_eq!(krate.modules[0].nifs[0].evaluated_constant, Some(1));
        assert!(krate.modules[0].resources[0].custom_destructor);
        assert!(krate.modules[0].resources[0].down_callback);
        assert!(
            report
                .coverage_gaps
                .iter()
                .all(|gap| gap.kind != "build-provenance-unavailable")
        );

        let human = render_human(&report);
        assert!(human.contains(
            "resource Elixir.Demo.Buffer (demo::Buffer) ordinary_drop=true \
             custom_destructor=true down_callback=true"
        ));
        assert!(human.contains("- profile-not-complete-rustler"));
        assert!(human.contains("- raw-c-nif-abi"));
        assert!(human.contains("- static-inventory-only [runtime behavior]"));
    }

    #[test]
    fn manifest_and_inventory_mismatches_are_reported_not_hidden() {
        let build = dreamvm_resources::BuildInfo {
            runtime_profile: "minimal".to_owned(),
            otp_archive_sha256: None,
            elixir_archive_sha256: None,
            rust_target: "target".to_owned(),
            manifest_sha256: "manifest".to_owned(),
            lockfile_sha256: "lock".to_owned(),
            applications: vec![],
            application_bundle_sha256: None,
            natives: vec![dreamvm_resources::NativeCrate {
                name: "manifest-only".to_owned(),
                source: "path:native/manifest-only".to_owned(),
                rustler_shim: true,
            }],
        };
        let mut unexpected_cost = nif("Elixir.Demo.Native", "call");
        unexpected_cost.evaluated_constant = Some(2);
        let report = collect_from(
            executable(),
            Some(&build),
            vec![],
            vec![unexpected_cost],
            vec![],
        )
        .unwrap();

        assert!(report.coverage_gaps.iter().any(|gap| {
            gap.kind == "manifest-without-static-surface" && gap.subject == "manifest-only"
        }));
        assert!(report.coverage_gaps.iter().any(|gap| {
            gap.kind == "linked-surface-without-build-provenance" && gap.subject == "demo-native"
        }));
        assert!(report.coverage_gaps.iter().any(|gap| {
            gap.kind == "module-surface-without-init"
                && gap.subject == "demo-native:Elixir.Demo.Native"
        }));
        assert!(report.coverage_gaps.iter().any(|gap| {
            gap.kind == "unexpected-rustler-cost-metadata"
                && gap.subject == "demo-native:Elixir.Demo.Native:call/1"
        }));
    }

    #[test]
    fn coarse_ledger_ids_are_unique_and_named_in_the_public_reference() {
        let reference = include_str!("../../../docs/reference/rustler-compatibility-report.md");
        let mut ids = BTreeSet::new();
        for item in supported_ledger()
            .into_iter()
            .chain(caveat_ledger())
            .chain(permanent_decline_ledger())
        {
            assert!(ids.insert(item.id), "duplicate ledger id {}", item.id);
            assert!(
                reference.contains(&format!("`{}`", item.id)),
                "public report reference omitted ledger id {}",
                item.id
            );
        }
    }
}
