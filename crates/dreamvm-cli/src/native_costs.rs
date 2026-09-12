//! Advisory inventory of native-cost declarations in the running executable.

use dreamvm_error::{
    BifCostMetadata, BifSchedule, DeclaredBifCostKind, DeclaredBifCostProvenance,
    NativeAuthoringSurface, ReductionChargeOwner,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{BifFn, NativeOutcome};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;

const SCHEMA_VERSION: u32 = 1;
const SEMANTIC_HASH_BASIS: &str = "dreamvm.native-costs.entry-semantics.v1";
#[cfg(not(feature = "term-heap-kernel-migration"))]
const SUBJECT_SCHEMA_VERSION: u32 = 1;
#[cfg(not(feature = "term-heap-kernel-migration"))]
const SUBJECT_BASIS: &str = "dreamvm.native-costs.measurement-subject.v1";
#[cfg(not(feature = "term-heap-kernel-migration"))]
const SUBJECT_WARMUP_ITERATIONS: u64 = 64;

#[derive(Debug, Clone, Copy)]
struct RegistrationCost {
    expression: Option<&'static str>,
    constant: Option<u32>,
}

impl RegistrationCost {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn legacy(model: dreamvm_error::BifCostModel) -> Self {
        Self {
            expression: model.expression(),
            constant: model.constant(),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected(model: dreamvm_bif_traits::BifCostModel) -> Self {
        Self {
            expression: model.expression(),
            constant: model.constant(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pole {
    Stateless,
    Process,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
    cost: RegistrationCost,
    metadata: BifCostMetadata,
    capability: Option<&'static str>,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    stateless_func: Option<BifFn>,
}

struct InventoryEntry {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    source: RegistrationSource,
    report: Entry,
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

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ExecutableSubject {
    pub(crate) path: String,
    pub(crate) sha256: String,
    pub(crate) size_bytes: u64,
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
    rustler_shim: bool,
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

/// The Rustler-relevant subset of one canonical native-cost inventory row.
///
/// This is intentionally produced from the native-cost census's already
/// validated and sorted inventory. The Rustler compatibility report does not
/// maintain a second BIF registry walk or reinterpret cost metadata.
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Serialize)]
struct SubjectReport {
    schema_version: u32,
    basis: &'static str,
    semantic_hash_basis: &'static str,
    semantic_inventory_sha256: String,
    identity: String,
    fingerprint_sha256: String,
    mode: &'static str,
    arity: u32,
    args_etf_sha256: String,
    warmup_iterations: u64,
    iterations: u64,
    outcome_etf_sha256: String,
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn run_subject(
    identity: &str,
    fingerprint: &str,
    args_etf_hex: &str,
    iterations: u64,
    mode: &str,
) -> Result<(), String> {
    if iterations == 0 {
        return Err("native-cost subject iterations must be greater than zero".to_owned());
    }
    if fingerprint.len() != 64
        || !fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(
            "native-cost subject fingerprint must be 64 lowercase hexadecimal characters"
                .to_owned(),
        );
    }

    let inventory = canonical_inventory(registration_sources())?;
    let semantic_inventory_sha256 = semantic_inventory_sha256(
        &inventory
            .iter()
            .map(|item| item.report.clone())
            .collect::<Vec<_>>(),
    )?;
    let item = inventory
        .iter()
        .find(|item| item.report.identity == identity)
        .ok_or_else(|| {
            "native-cost subject identity is not present in this executable".to_owned()
        })?;
    if item.report.fingerprint_sha256 != fingerprint {
        return Err(format!(
            "native-cost subject fingerprint is stale for {}",
            item.report.identity
        ));
    }
    validate_subject_entry(item)?;

    let args_bytes = decode_hex(args_etf_hex)?;
    let args_term = dreamvm_etf::binary_to_term(&args_bytes)
        .map_err(|error| format!("native-cost subject arguments are not valid ETF: {error}"))?;
    let canonical = dreamvm_etf::term_to_binary(&args_term)
        .map_err(|error| format!("cannot canonicalize native-cost subject arguments: {error}"))?;
    if canonical != args_bytes {
        return Err(
            "native-cost subject arguments must use canonical ETF with no trailing bytes"
                .to_owned(),
        );
    }
    let args = proper_list(&args_term)?;
    if args.len() != item.report.arity as usize {
        return Err(format!(
            "native-cost subject argument list has arity {}, expected {}",
            args.len(),
            item.report.arity
        ));
    }

    let (mode, func): (&'static str, BifFn) = match mode {
        "target" => (
            "target",
            item.source
                .stateless_func
                .expect("validated stateless entries retain their function"),
        ),
        "control" => ("control", raw_term_noop),
        _ => return Err("native-cost subject mode must be `target` or `control`".to_owned()),
    };

    // A previous in-process command cannot leave body-owned accounting in this
    // observation. Observable entries are descriptor-only, so any new value is
    // a declaration bug and is rejected below rather than timed as target work.
    let _ = dreamvm_error::extra_reductions::take_extra_reductions();
    invoke_subject(func, &args, SUBJECT_WARMUP_ITERATIONS, "warmup")?;
    let outcome = invoke_subject(func, &args, iterations, "measurement")?;
    let extra = dreamvm_error::extra_reductions::take_extra_reductions();
    if extra != 0 {
        return Err(format!(
            "observable descriptor-owned native-cost subject reported {extra} body reductions"
        ));
    }
    let outcome_bytes = dreamvm_etf::term_to_binary(&outcome)
        .map_err(|error| format!("cannot encode native-cost subject outcome: {error}"))?;
    let report = SubjectReport {
        schema_version: SUBJECT_SCHEMA_VERSION,
        basis: SUBJECT_BASIS,
        semantic_hash_basis: SEMANTIC_HASH_BASIS,
        semantic_inventory_sha256,
        identity: item.report.identity.clone(),
        fingerprint_sha256: item.report.fingerprint_sha256.clone(),
        mode,
        arity: item.report.arity,
        args_etf_sha256: sha256(&args_bytes),
        warmup_iterations: SUBJECT_WARMUP_ITERATIONS,
        iterations,
        outcome_etf_sha256: sha256(&outcome_bytes),
    };
    println!(
        "{}",
        serde_json::to_string(&report)
            .map_err(|error| format!("cannot serialize native-cost subject report: {error}"))?
    );
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn run_subject(
    _identity: &str,
    _fingerprint: &str,
    _args_etf_hex: &str,
    _iterations: u64,
    _mode: &str,
) -> Result<(), String> {
    Err(
        "native-cost measurement subjects are unavailable in the selected lexical term composition"
            .to_owned(),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn validate_subject_entry(item: &InventoryEntry) -> Result<(), String> {
    let entry = &item.report;
    if item.source.pole != Pole::Stateless || item.source.stateless_func.is_none() {
        return Err(format!(
            "native-cost subject refuses {} pole entries; only stateless shims are measurable",
            entry.pole
        ));
    }
    let metadata = item.source.metadata;
    let expected_disposition = match metadata.declared_provenance {
        DeclaredBifCostProvenance::Explicit => "source-explicit-authoritative",
        DeclaredBifCostProvenance::Default => "eligible-default-advisory",
    };
    if metadata.authoring_surface != NativeAuthoringSurface::DreamBif
        || metadata.schedule != BifSchedule::Normal
        || metadata.charge_owner != ReductionChargeOwner::DispatchDescriptor
        || item.source.cost.constant.is_none()
        || item.source.capability.is_some()
        || entry.disposition != expected_disposition
    {
        return Err(format!(
            "native-cost subject refuses disposition `{}`; only capability-free normal stateless DREAM constants with descriptor-owned charging are observable",
            entry.disposition
        ));
    }
    Ok(())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn invoke_subject(
    func: BifFn,
    args: &[Term],
    iterations: u64,
    phase: &str,
) -> Result<Term, String> {
    let mut last = Term::nil();
    for _ in 0..iterations {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            func(std::hint::black_box(args))
        }))
        .map_err(|_| format!("native-cost subject panicked during {phase}"))?;
        match std::hint::black_box(outcome) {
            NativeOutcome::Return(value) => last = value,
            NativeOutcome::Except(_) => {
                return Err(format!("native-cost subject raised during {phase}"));
            }
            NativeOutcome::Trap(_) => {
                return Err(format!("native-cost subject trapped during {phase}"));
            }
            NativeOutcome::Yielding(_) => {
                return Err(format!("native-cost subject yielded during {phase}"));
            }
            NativeOutcome::ApplyFunCall { .. } => {
                return Err(format!(
                    "native-cost subject requested a callback during {phase}"
                ));
            }
            NativeOutcome::AwaitMailbox(_) => {
                return Err(format!("native-cost subject parked during {phase}"));
            }
        }
    }
    Ok(last)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn raw_term_noop(args: &[Term]) -> NativeOutcome {
    std::hint::black_box(args);
    NativeOutcome::Return(Term::nil())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn proper_list(term: &Term) -> Result<Vec<Term>, String> {
    let mut values = Vec::new();
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => return Ok(values),
            ReprView::Cons(head, tail) => {
                values.push(head.clone());
                cursor = tail;
            }
            _ => {
                return Err(
                    "native-cost subject ETF value must be a proper argument list".to_owned(),
                );
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_hex(value: &str) -> Result<Vec<u8>, String> {
    if !value.len().is_multiple_of(2) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(
            "native-cost subject ETF hex must contain complete hexadecimal bytes".to_owned(),
        );
    }
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).expect("ASCII hex is UTF-8");
            u8::from_str_radix(text, 16)
                .map_err(|error| format!("invalid native-cost subject ETF hex: {error}"))
        })
        .collect()
}

fn collect_report() -> Result<Report, String> {
    let executable = executable_subject()?;

    let inventory = canonical_inventory(registration_sources())?;
    let entries: Vec<_> = inventory.into_iter().map(|item| item.report).collect();
    let semantic_inventory_sha256 = semantic_inventory_sha256(&entries)?;
    Ok(Report {
        schema_version: SCHEMA_VERSION,
        executable,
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

pub(crate) fn executable_subject() -> Result<ExecutableSubject, String> {
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("cannot resolve the running executable: {error}"))?;
    let bytes = fs::read(&executable)
        .map_err(|error| format!("cannot read {}: {error}", executable.display()))?;
    Ok(ExecutableSubject {
        path: executable.display().to_string(),
        sha256: sha256(&bytes),
        size_bytes: bytes.len() as u64,
    })
}

pub(crate) fn rustler_entries() -> Result<Vec<RustlerCostEntry>, String> {
    canonical_inventory(registration_sources()).map(|inventory| {
        inventory
            .into_iter()
            .filter(|item| item.report.authoring_surface == "rustler")
            .map(|item| {
                let report = item.report;
                RustlerCostEntry {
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
                }
            })
            .collect()
    })
}

fn registration_sources() -> Vec<RegistrationSource> {
    let mut registrations = Vec::new();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
                cost: RegistrationCost::legacy(entry.cost_model),
                metadata: entry.cost_metadata,
                capability: entry.capability,
                stateless_func: Some(entry.func),
            }),
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    registrations.extend(
        dreamvm_error::inventory::iter::<dreamvm_bif_traits::BifRegistration>
            .into_iter()
            .map(|entry| RegistrationSource {
                pole: Pole::Stateless,
                module: entry.module,
                function: entry.function,
                arity: entry.arity,
                native_impl: entry.native_impl,
                origin: entry.origin,
                cost: RegistrationCost::selected(entry.cost_model),
                metadata: entry.cost_metadata,
                capability: entry.capability,
            }),
    );
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
                cost: RegistrationCost::legacy(entry.cost_model),
                metadata: entry.cost_metadata,
                capability: None,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                stateless_func: None,
            }),
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    registrations.extend(
        dreamvm_error::inventory::iter::<dreamvm_process::SelectedProcessBifRegistration>
            .into_iter()
            .map(|entry| RegistrationSource {
                pole: Pole::Process,
                module: entry.module,
                function: entry.function,
                arity: entry.arity,
                native_impl: entry.native_impl,
                origin: entry.origin,
                cost: RegistrationCost::selected(entry.cost_model),
                metadata: entry.cost_metadata,
                capability: None,
            }),
    );
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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
                cost: RegistrationCost::legacy(entry.cost_model),
                metadata: entry.cost_metadata,
                capability: None,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                stateless_func: None,
            }),
    );
    registrations
}

#[cfg(test)]
fn canonical_entries(sources: Vec<RegistrationSource>) -> Result<Vec<Entry>, String> {
    canonical_inventory(sources).map(|items| items.into_iter().map(|item| item.report).collect())
}

fn canonical_inventory(sources: Vec<RegistrationSource>) -> Result<Vec<InventoryEntry>, String> {
    let mut entries: Vec<_> = sources
        .into_iter()
        .map(|source| InventoryEntry {
            report: entry(source),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            source,
        })
        .collect();
    entries.sort_by(|left, right| {
        (
            left.report.module,
            left.report.function,
            left.report.arity,
            left.report.pole,
            left.report.native_impl,
            left.report.origin,
        )
            .cmp(&(
                right.report.module,
                right.report.function,
                right.report.arity,
                right.report.pole,
                right.report.native_impl,
                right.report.origin,
            ))
    });

    let mut mfas = BTreeMap::new();
    let mut identities = BTreeMap::new();
    for item in &entries {
        // The runtime deliberately permits the same MFA in different poles:
        // process/env dispatch owns contextful calls ahead of a stateless
        // fallback. Two rows in the same pole are ambiguous.
        let report = &item.report;
        let mfa = (report.pole, report.module, report.function, report.arity);
        if let Some(previous) = mfas.insert(mfa, report.identity.as_str()) {
            return Err(format!(
                "ambiguous native-cost rows for {} {}:{}/{}: {previous} and {}",
                report.pole, report.module, report.function, report.arity, report.identity
            ));
        }
        if identities.insert(report.identity.as_str(), ()).is_some() {
            return Err(format!(
                "duplicate native-cost identity: {}",
                report.identity
            ));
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
        declared_cost: source.cost.expression.or(metadata.declared_cost),
        evaluated_shape: if source.cost.expression.is_some() {
            "dynamic-callback"
        } else {
            "constant"
        },
        evaluated_constant: source.cost.constant,
        cost_origin: cost_origin(metadata.declared_provenance),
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
    match metadata.declared_provenance {
        DeclaredBifCostProvenance::Explicit => (
            "source-explicit-authoritative",
            "the source declaration pins this cost",
        ),
        DeclaredBifCostProvenance::Default => (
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

fn cost_origin(value: DeclaredBifCostProvenance) -> &'static str {
    match value {
        DeclaredBifCostProvenance::Explicit => "explicit",
        DeclaredBifCostProvenance::Default => "default",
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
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
                rustler_shim: native.rustler_shim,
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    fn dynamic_test_cost(_args: &[Term]) -> u32 {
        3
    }

    fn source(module: &'static str, function: &'static str) -> RegistrationSource {
        RegistrationSource {
            pole: Pole::Stateless,
            module,
            function,
            arity: 0,
            native_impl: "test-native",
            origin: "test_native",
            cost: RegistrationCost::legacy(dreamvm_error::BifCostModel::Constant(1)),
            metadata: BifCostMetadata::declared(
                DeclaredBifCostProvenance::Default,
                ReductionChargeOwner::DispatchDescriptor,
                BifSchedule::Normal,
                NativeAuthoringSurface::DreamBif,
                DeclaredBifCostKind::Default,
                None,
            ),
            capability: None,
            stateless_func: Some(raw_term_noop),
        }
    }

    fn inventory_entry(source: RegistrationSource) -> InventoryEntry {
        InventoryEntry {
            report: entry(source),
            source,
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
    fn dynamic_expression_is_reported_from_the_executable_model() {
        let mut dynamic = source("a", "dynamic");
        dynamic.cost = RegistrationCost::legacy(dreamvm_error::BifCostModel::NativeCallback {
            callback: dynamic_test_cost,
            expression: "len(arg1) / 8",
        });
        dynamic.metadata.declared_cost_kind = DeclaredBifCostKind::DynamicDsl;
        dynamic.metadata.declared_cost = None;

        let report = entry(dynamic);
        assert_eq!(report.declared_cost, Some("len(arg1) / 8"));
        assert_eq!(report.evaluated_shape, "dynamic-callback");
        assert_eq!(report.evaluated_constant, None);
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
    fn offline_observation_preserves_policy_and_rejects_unsafe_shapes() {
        let default = source("a", "default");
        validate_subject_entry(&inventory_entry(default)).unwrap();

        let mut explicit = source("a", "explicit");
        explicit.metadata.declared_provenance = DeclaredBifCostProvenance::Explicit;
        explicit.metadata.declared_cost_kind = DeclaredBifCostKind::Literal;
        explicit.metadata.declared_cost = Some("1");
        let explicit = inventory_entry(explicit);
        assert_eq!(explicit.report.disposition, "source-explicit-authoritative");
        validate_subject_entry(&explicit).unwrap();

        let mut dynamic = source("a", "dynamic");
        dynamic.cost = RegistrationCost::legacy(dreamvm_error::BifCostModel::NativeCallback {
            callback: dynamic_test_cost,
            expression: "len(arg1)",
        });
        assert!(validate_subject_entry(&inventory_entry(dynamic)).is_err());

        let mut capable = source("a", "capable");
        capable.capability = Some("network");
        assert!(validate_subject_entry(&inventory_entry(capable)).is_err());

        let mut process = source("a", "process");
        process.pole = Pole::Process;
        assert!(validate_subject_entry(&inventory_entry(process)).is_err());

        let mut dirty = source("a", "dirty");
        dirty.metadata.schedule = BifSchedule::DirtyCpu;
        assert!(validate_subject_entry(&inventory_entry(dirty)).is_err());

        let mut split = source("a", "split");
        split.metadata.charge_owner = ReductionChargeOwner::DispatchDescriptorAndContinuation;
        assert!(validate_subject_entry(&inventory_entry(split)).is_err());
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
