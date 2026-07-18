//! Advisory inventory of native-cost declarations in the running executable.

use dreamvm_error::{
    BifCostMetadata, BifSchedule, CostOrigin, DeclaredBifCostKind, NativeAuthoringSurface,
    ReductionChargeOwner,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;

const SCHEMA_VERSION: u32 = 1;
const SEMANTIC_HASH_BASIS: &str = "dreamvm.native-costs.entry-semantics.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pole {
    Stateless,
    Process,
    Env,
}

#[derive(Debug, Clone, Copy)]
struct RegistrationSource {
    pole: Pole,
    module: &'static str,
    function: &'static str,
    arity: u32,
    native_impl: &'static str,
    origin: &'static str,
    cost: u32,
    dynamic: bool,
    metadata: BifCostMetadata,
    capability: Option<&'static str>,
}

#[derive(Serialize)]
struct Report {
    schema_version: u32,
    executable: ExecutableSubject,
    build: Option<BuildProvenance>,
    semantic_hash_basis: &'static str,
    semantic_inventory_sha256: String,
    entries: Vec<Entry>,
    coverage_gaps: Vec<CoverageGap>,
}

#[derive(Serialize)]
struct ExecutableSubject {
    path: String,
    sha256: String,
    size_bytes: u64,
}

#[derive(Serialize)]
struct BuildProvenance {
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
}

#[derive(Serialize)]
struct CoverageGap {
    kind: &'static str,
    component: &'static str,
    reason: &'static str,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct Entry {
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

impl Entry {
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

pub(crate) fn write_report(json: bool) -> Result<(), String> {
    let report = collect_report()?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|error| format!("cannot serialize native-cost report: {error}"))?
        );
    } else {
        print_human(&report);
    }
    Ok(())
}

fn collect_report() -> Result<Report, String> {
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("cannot resolve the running executable: {error}"))?;
    let bytes = fs::read(&executable)
        .map_err(|error| format!("cannot read {}: {error}", executable.display()))?;

    let mut registrations = Vec::new();
    registrations.extend(
        dreamvm_error::inventory::iter::<dreamvm_error::BifRegistration>
            .into_iter()
            .map(|entry| RegistrationSource {
                pole: Pole::Stateless,
                module: entry.module,
                function: entry.function,
                arity: entry.arity,
                native_impl: entry.native_impl,
                origin: entry.origin,
                cost: entry.cost,
                dynamic: entry.cost_fn.is_some(),
                metadata: entry.cost_metadata,
                capability: entry.capability,
            }),
    );
    registrations.extend(
        dreamvm_error::inventory::iter::<dreamvm_process::ProcessBifRegistration>
            .into_iter()
            .map(|entry| RegistrationSource {
                pole: Pole::Process,
                module: entry.module,
                function: entry.function,
                arity: entry.arity,
                native_impl: entry.native_impl,
                origin: entry.origin,
                cost: entry.cost,
                dynamic: entry.cost_fn.is_some(),
                metadata: entry.cost_metadata,
                capability: None,
            }),
    );
    registrations.extend(
        dreamvm_error::inventory::iter::<dreamvm_bif_traits::EnvBifRegistration>
            .into_iter()
            .map(|entry| RegistrationSource {
                pole: Pole::Env,
                module: entry.module,
                function: entry.function,
                arity: entry.arity,
                native_impl: entry.native_impl,
                origin: entry.origin,
                cost: entry.cost,
                dynamic: entry.cost_fn.is_some(),
                metadata: entry.cost_metadata,
                capability: None,
            }),
    );
    let entries = canonical_entries(registrations)?;
    let semantic_inventory_sha256 = semantic_inventory_sha256(&entries)?;
    Ok(Report {
        schema_version: SCHEMA_VERSION,
        executable: ExecutableSubject {
            path: executable.display().to_string(),
            sha256: sha256(&bytes),
            size_bytes: bytes.len() as u64,
        },
        build: dreamvm_resources::build_info().map(build_provenance),
        semantic_hash_basis: SEMANTIC_HASH_BASIS,
        semantic_inventory_sha256,
        entries,
        coverage_gaps: vec![
            CoverageGap {
                kind: "runtime-intercept-report-only",
                component: "ordered interpreter runtime-intercept chain",
                reason: "actual context-owning handlers and their live charges are outside the three inventories; any shadow or fallback registration is declaration evidence only",
            },
            CoverageGap {
                kind: "opcode-owned-native-report-only",
                component: "interpreter-owned opcode implementations",
                reason: "bytecode instructions and non-registration helpers have no standalone linked native declaration and are intentionally excluded from descriptor advice",
            },
        ],
    })
}

fn canonical_entries(sources: Vec<RegistrationSource>) -> Result<Vec<Entry>, String> {
    let mut entries: Vec<_> = sources.into_iter().map(entry).collect();
    entries.sort_by(|left, right| {
        (
            left.module,
            left.function,
            left.arity,
            left.pole,
            left.native_impl,
            left.origin,
        )
            .cmp(&(
                right.module,
                right.function,
                right.arity,
                right.pole,
                right.native_impl,
                right.origin,
            ))
    });

    let mut mfas = BTreeMap::new();
    let mut identities = BTreeMap::new();
    for item in &entries {
        // The runtime deliberately permits the same MFA in different poles:
        // process/env dispatch owns contextful calls ahead of a stateless
        // fallback. Two rows in the same pole are ambiguous.
        let mfa = (item.pole, item.module, item.function, item.arity);
        if let Some(previous) = mfas.insert(mfa, item.identity.as_str()) {
            return Err(format!(
                "ambiguous native-cost rows for {} {}:{}/{}: {previous} and {}",
                item.pole, item.module, item.function, item.arity, item.identity
            ));
        }
        if identities.insert(item.identity.as_str(), ()).is_some() {
            return Err(format!("duplicate native-cost identity: {}", item.identity));
        }
    }
    Ok(entries)
}

fn entry(source: RegistrationSource) -> Entry {
    let metadata = source.metadata;
    let pole = pole(source.pole);
    let identity = serde_json::to_string(&(
        pole,
        source.module,
        source.function,
        source.arity,
        source.native_impl,
        source.origin,
    ))
    .expect("native-cost identity serialization is infallible");
    let (disposition, disposition_reason) = disposition(metadata);
    let mut item = Entry {
        identity,
        fingerprint_basis: SEMANTIC_HASH_BASIS,
        fingerprint_sha256: String::new(),
        pole,
        module: source.module,
        function: source.function,
        arity: source.arity,
        native_impl: source.native_impl,
        origin: source.origin,
        authoring_surface: authoring_surface(metadata.authoring_surface),
        declared_cost_kind: declared_cost_kind(metadata.declared_cost_kind),
        declared_cost: metadata.declared_cost,
        evaluated_shape: if source.dynamic {
            "dynamic-callback"
        } else {
            "constant"
        },
        evaluated_constant: (!source.dynamic).then_some(source.cost),
        cost_origin: cost_origin(metadata.origin),
        schedule: schedule(metadata.schedule),
        charge_owner: charge_owner(metadata.charge_owner),
        capability: source.capability,
        disposition,
        disposition_reason,
    };
    item.fingerprint_sha256 = sha256_json(
        &item
            .canonical_semantics()
            .expect("entry serialization is infallible"),
    )
    .expect("canonical entry serialization is infallible");
    item
}

fn semantic_inventory_sha256(entries: &[Entry]) -> Result<String, String> {
    let semantics: Vec<_> = entries
        .iter()
        .map(Entry::canonical_semantics)
        .collect::<Result<_, _>>()?;
    sha256_json(&semantics)
}

fn disposition(metadata: BifCostMetadata) -> (&'static str, &'static str) {
    if metadata.authoring_surface == NativeAuthoringSurface::Rustler {
        return (
            "rustler-report-only",
            "the compatibility baseline is not author cost evidence",
        );
    }
    if metadata.declared_cost_kind == DeclaredBifCostKind::LegacyIncomplete {
        return (
            "legacy-incomplete",
            "the manual row lacks complete declaration evidence",
        );
    }
    if metadata.schedule != BifSchedule::Normal {
        return (
            "dirty-report-only",
            "dirty scheduling is not comparable to scheduler-thread work",
        );
    }
    if metadata.charge_owner != ReductionChargeOwner::DispatchDescriptor {
        return (
            "body-continuation-intercept-report-only",
            "live work is charged outside the descriptor",
        );
    }
    match metadata.origin {
        CostOrigin::Explicit => (
            "source-explicit-authoritative",
            "the source declaration pins this cost",
        ),
        CostOrigin::Default => (
            "eligible-default-advisory",
            "the macro supplied the advisory baseline",
        ),
    }
}

fn authoring_surface(value: NativeAuthoringSurface) -> &'static str {
    match value {
        NativeAuthoringSurface::DreamBif => "dream-bif",
        NativeAuthoringSurface::Rustler => "rustler",
        NativeAuthoringSurface::LegacyManual => "legacy-manual",
    }
}

fn declared_cost_kind(value: DeclaredBifCostKind) -> &'static str {
    match value {
        DeclaredBifCostKind::Default => "default",
        DeclaredBifCostKind::Literal => "literal",
        DeclaredBifCostKind::ConstPath => "const-path",
        DeclaredBifCostKind::DynamicDsl => "dynamic-dsl",
        DeclaredBifCostKind::LegacyIncomplete => "legacy-incomplete",
    }
}

fn cost_origin(value: CostOrigin) -> &'static str {
    match value {
        CostOrigin::Explicit => "explicit",
        CostOrigin::Default => "default",
    }
}

fn schedule(value: BifSchedule) -> &'static str {
    match value {
        BifSchedule::Normal => "normal",
        BifSchedule::DirtyCpu => "dirty-cpu",
        BifSchedule::DirtyIo => "dirty-io",
    }
}

fn charge_owner(value: ReductionChargeOwner) -> &'static str {
    match value {
        ReductionChargeOwner::DispatchDescriptor => "descriptor",
        ReductionChargeOwner::DispatchDescriptorAndBody => "descriptor-and-body",
        ReductionChargeOwner::DispatchDescriptorAndContinuation => "descriptor-and-continuation",
        ReductionChargeOwner::RuntimeIntercept => "runtime-intercept",
    }
}

fn pole(value: Pole) -> &'static str {
    match value {
        Pole::Stateless => "stateless",
        Pole::Process => "process",
        Pole::Env => "env",
    }
}

fn build_provenance(info: &dreamvm_resources::BuildInfo) -> BuildProvenance {
    BuildProvenance {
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
            })
            .collect(),
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha256_json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_vec(value)
        .map(|bytes| sha256(&bytes))
        .map_err(|error| format!("cannot serialize semantic native-cost inventory: {error}"))
}

fn print_human(report: &Report) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn source(module: &'static str, function: &'static str) -> RegistrationSource {
        RegistrationSource {
            pole: Pole::Stateless,
            module,
            function,
            arity: 0,
            native_impl: "test-native",
            origin: "test_native",
            cost: 1,
            dynamic: false,
            metadata: BifCostMetadata::declared(
                CostOrigin::Default,
                ReductionChargeOwner::DispatchDescriptor,
                BifSchedule::Normal,
                NativeAuthoringSurface::DreamBif,
                DeclaredBifCostKind::Default,
                None,
            ),
            capability: None,
        }
    }

    #[test]
    fn canonical_order_and_hash_ignore_input_and_function_pointer_order() {
        let first = canonical_entries(vec![source("z", "b"), source("a", "a")]).unwrap();
        let second = canonical_entries(vec![source("a", "a"), source("z", "b")]).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            semantic_inventory_sha256(&first).unwrap(),
            semantic_inventory_sha256(&second).unwrap()
        );
    }

    #[test]
    fn duplicate_mfa_is_rejected_as_ambiguous() {
        let error = canonical_entries(vec![source("a", "a"), source("a", "a")])
            .expect_err("duplicate must fail");
        assert!(error.contains("ambiguous native-cost rows"));
    }

    #[test]
    fn default_row_is_advisory_and_schema_keys_are_stable() {
        let entry = entry(source("a", "a"));
        assert_eq!(entry.disposition, "eligible-default-advisory");
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(value["declared_cost_kind"], "default");
        assert_eq!(value["evaluated_constant"], 1);
        assert_eq!(value["fingerprint_basis"], SEMANTIC_HASH_BASIS);
        assert_eq!(
            entry.fingerprint_sha256,
            sha256_json(&entry.canonical_semantics().unwrap()).unwrap(),
            "the emitted fingerprint is recomputable by omitting the two fingerprint fields"
        );
    }

    #[test]
    fn same_mfa_in_different_poles_is_preserved() {
        let stateless = source("shared", "call");
        let mut process = stateless;
        process.pole = Pole::Process;

        let entries = canonical_entries(vec![stateless, process]).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].pole, "process");
        assert_eq!(entries[1].pole, "stateless");
    }

    #[test]
    fn identity_escapes_unusual_beam_names_without_delimiter_ambiguity() {
        let item = entry(source("Elixir.Strange|Module", "call/:\"quoted\""));
        let fields: Vec<serde_json::Value> = serde_json::from_str(&item.identity).unwrap();
        assert_eq!(fields[1], "Elixir.Strange|Module");
        assert_eq!(fields[2], "call/:\"quoted\"");
        assert_eq!(fields[3], 0);
    }
}
