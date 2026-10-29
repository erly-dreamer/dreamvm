//! Build one deterministic offline AOT inventory for an observed boot closure.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::PathBuf;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction};
use dreamvm_jit_cranelift::{
    StaticSourceEntryAdmission, project_static_module_aot, static_artifact_key,
    static_bif_abi_fingerprint,
};
use dreamvm_native_code::{
    ArtifactManifest, ArtifactManifestDecodeLimits, ArtifactMaterialKind,
    ArtifactRelocationEncoding, ArtifactRelocationKind, Fingerprint, NativeFunctionIdentity,
    NativeFunctionRole, NativeRejectionPhase, NativeRejectionReason, NativeSourceLocation,
    RuntimeIdentity, SyntheticSourceKind, helper_abi_fingerprint,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const SCHEMA_VERSION: u64 = 1;
const SELF_HASH_CONTRACT: &str = "sha256 of canonical compact JSON with content_sha256 set to null";
const RUNTIME_ATTRIBUTION_LIMITATION: &str =
    "offline packet only; runtime hook, catalog, and dispatch attribution is not supplied";
const MAX_ARCHIVE_ENTRIES: usize = 250_000;
const MAX_BEAM_BYTES: u64 = 256 * 1024 * 1024;

pub(crate) fn cmd_boot_aot_inventory(args: &[String]) -> Result<(), String> {
    let options = InventoryOptions::parse(args)?;
    let report = build_inventory(&options)?;
    let mut bytes = canonical_json_bytes(&report)?;
    bytes.push(b'\n');
    fs::write(&options.output, bytes).map_err(|error| {
        format!(
            "cannot write boot AOT inventory `{}`: {error}",
            options.output.display()
        )
    })?;
    println!("boot AOT inventory: {}", options.output.display());
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchiveRole {
    Runtime,
    Application,
}

impl ArchiveRole {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Application => "application",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArchiveInput {
    pub(crate) role: ArchiveRole,
    pub(crate) name: String,
    pub(crate) path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BootPopulationInputs {
    pub(crate) transcript: PathBuf,
    pub(crate) runtime_manifest: PathBuf,
    pub(crate) archives: Vec<ArchiveInput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InventoryOptions {
    transcript: PathBuf,
    runtime_manifest: PathBuf,
    archives: Vec<ArchiveInput>,
    output: PathBuf,
}

impl InventoryOptions {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut transcript = None;
        let mut runtime_manifest = None;
        let mut archives = Vec::new();
        let mut output = None;
        let mut index = 0;
        while index < args.len() {
            match args[index].as_str() {
                "--transcript" => {
                    transcript = Some(PathBuf::from(option_value(args, &mut index)?));
                }
                "--runtime-manifest" => {
                    runtime_manifest = Some(PathBuf::from(option_value(args, &mut index)?));
                }
                "--runtime-archive" => {
                    archives.push(parse_archive(
                        ArchiveRole::Runtime,
                        option_value(args, &mut index)?,
                    )?);
                }
                "--application-archive" => {
                    archives.push(parse_archive(
                        ArchiveRole::Application,
                        option_value(args, &mut index)?,
                    )?);
                }
                "--output" => output = Some(PathBuf::from(option_value(args, &mut index)?)),
                unknown => return Err(format!("unknown boot-aot-inventory option `{unknown}`")),
            }
            index += 1;
        }
        if archives.is_empty() {
            return Err("boot-aot-inventory requires at least one archive".to_owned());
        }
        let mut names = BTreeSet::new();
        for archive in &archives {
            if !names.insert((archive.role.as_str(), archive.name.as_str())) {
                return Err(format!(
                    "duplicate {} archive name `{}`",
                    archive.role.as_str(),
                    archive.name
                ));
            }
        }
        Ok(Self {
            transcript: transcript.ok_or("missing required --transcript")?,
            runtime_manifest: runtime_manifest.ok_or("missing required --runtime-manifest")?,
            archives,
            output: output.ok_or("missing required --output")?,
        })
    }
}

pub(crate) fn option_value<'a>(args: &'a [String], index: &mut usize) -> Result<&'a str, String> {
    *index += 1;
    args.get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("{} requires a value", args[*index - 1]))
}

pub(crate) fn parse_archive(role: ArchiveRole, value: &str) -> Result<ArchiveInput, String> {
    let (name, path) = value
        .split_once('=')
        .ok_or_else(|| format!("{} archive `{value}` must use NAME=PATH", role.as_str()))?;
    if name.is_empty() || path.is_empty() {
        return Err(format!(
            "{} archive `{value}` must have a non-empty name and path",
            role.as_str()
        ));
    }
    Ok(ArchiveInput {
        role,
        name: name.to_owned(),
        path: PathBuf::from(path),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TranscriptModule {
    pub(crate) load_ordinal: u64,
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) bytes: u64,
    pub(crate) admission: String,
    pub(crate) outcome: String,
}

fn parse_transcript(bytes: &[u8]) -> Result<Vec<TranscriptModule>, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| format!("load transcript is not UTF-8: {error}"))?;
    let mut resolved = BTreeMap::<String, (u64, String, u64)>::new();
    let mut prepared = BTreeMap::<String, String>::new();
    let mut published = BTreeMap::<String, String>::new();
    for (line_index, line) in text.lines().enumerate() {
        let line_number = line_index + 1;
        if line.is_empty() {
            continue;
        }
        let event: Value = serde_json::from_str(line).map_err(|error| {
            format!("load transcript line {line_number} is not exact JSON: {error}")
        })?;
        let object = event
            .as_object()
            .ok_or_else(|| format!("load transcript line {line_number} is not an object"))?;
        if object.get("target").and_then(Value::as_str) != Some("dreamvm_code_server::load") {
            continue;
        }
        let fields = object
            .get("fields")
            .and_then(Value::as_object)
            .ok_or_else(|| format!("load transcript line {line_number} has no fields object"))?;
        let message = fields.get("message").and_then(Value::as_str);
        match message {
            Some("module resolved") => {
                let module = transcript_module_name(fields, line_number)?;
                let source = required_string(fields, "source", line_number)?;
                if !matches!(
                    source.as_str(),
                    "embedded_archive" | "filesystem" | "ez_archive" | "primary_archive"
                ) {
                    return Err(format!(
                        "load transcript line {line_number} has unknown source `{source}`"
                    ));
                }
                let module_bytes = required_u64(fields, "bytes", line_number)?;
                let load_ordinal = u64::try_from(resolved.len())
                    .map_err(|_| "load transcript module count does not fit u64".to_owned())?;
                if resolved
                    .insert(module.clone(), (load_ordinal, source, module_bytes))
                    .is_some()
                {
                    return Err(format!("module `{module}` was resolved more than once"));
                }
            }
            Some("module prepared") => {
                let module = transcript_module_name(fields, line_number)?;
                let admission = required_string(fields, "admission", line_number)?;
                if !matches!(
                    admission.as_str(),
                    "accepted" | "raw_fallback" | "not_considered"
                ) {
                    return Err(format!(
                        "load transcript line {line_number} has unknown admission `{admission}`"
                    ));
                }
                if prepared.insert(module.clone(), admission).is_some() {
                    return Err(format!("module `{module}` was prepared more than once"));
                }
            }
            Some("module generation published") => {
                let module = transcript_module_name(fields, line_number)?;
                let outcome = required_string(fields, "outcome", line_number)?;
                if outcome != "loaded" {
                    return Err(format!(
                        "boot population module `{module}` has non-initial publication `{outcome}`"
                    ));
                }
                if published.insert(module.clone(), outcome).is_some() {
                    return Err(format!("module `{module}` was published more than once"));
                }
            }
            _ => {}
        }
    }
    if resolved.is_empty() || prepared.is_empty() || published.is_empty() {
        return Err(
            "load transcript must contain resolved, prepared, and published modules".to_owned(),
        );
    }
    let resolved_names = resolved.keys().cloned().collect::<BTreeSet<_>>();
    let prepared_names = prepared.keys().cloned().collect::<BTreeSet<_>>();
    let published_names = published.keys().cloned().collect::<BTreeSet<_>>();
    if resolved_names != prepared_names || resolved_names != published_names {
        return Err(format!(
            "resolved, prepared, and published module populations differ: resolved={resolved_names:?} prepared={prepared_names:?} published={published_names:?}"
        ));
    }
    Ok(resolved
        .into_iter()
        .map(|(name, (load_ordinal, source, bytes))| TranscriptModule {
            load_ordinal,
            admission: prepared.remove(&name).expect("populations matched"),
            outcome: published.remove(&name).expect("populations matched"),
            name,
            source,
            bytes,
        })
        .collect())
}

fn transcript_module_name(fields: &Map<String, Value>, line: usize) -> Result<String, String> {
    let module = required_string(fields, "module", line)?;
    if module.is_empty() {
        Err(format!("load transcript line {line} has an empty module"))
    } else {
        Ok(module)
    }
}

fn required_string(fields: &Map<String, Value>, name: &str, line: usize) -> Result<String, String> {
    fields
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("load transcript line {line} has no string `{name}`"))
}

fn required_u64(fields: &Map<String, Value>, name: &str, line: usize) -> Result<u64, String> {
    fields
        .get(name)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("load transcript line {line} has no non-negative integer `{name}`"))
}

#[derive(Debug)]
pub(crate) struct OpenArchive {
    pub(crate) role: ArchiveRole,
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) sha256: Fingerprint,
}

#[derive(Debug)]
pub(crate) struct ResolvedArchiveModule {
    pub(crate) archive_ordinal: usize,
    pub(crate) archive_role: ArchiveRole,
    pub(crate) archive_name: String,
    pub(crate) entry: String,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct ResolvedBootModule {
    pub(crate) observed: TranscriptModule,
    pub(crate) archive: ResolvedArchiveModule,
}

#[derive(Debug)]
pub(crate) struct ResolvedBootPopulation {
    pub(crate) transcript_bytes: Vec<u8>,
    pub(crate) manifest_bytes: Vec<u8>,
    pub(crate) manifest: ArtifactManifest,
    pub(crate) archives: Vec<OpenArchive>,
    pub(crate) modules: Vec<ResolvedBootModule>,
}

fn open_archives(inputs: &[ArchiveInput]) -> Result<Vec<OpenArchive>, String> {
    inputs
        .iter()
        .map(|input| {
            let bytes = fs::read(&input.path).map_err(|error| {
                format!(
                    "cannot read {} archive `{}` from `{}`: {error}",
                    input.role.as_str(),
                    input.name,
                    input.path.display()
                )
            })?;
            zip::ZipArchive::new(Cursor::new(&bytes)).map_err(|error| {
                format!(
                    "{} archive `{}` is not a valid ZIP: {error}",
                    input.role.as_str(),
                    input.name
                )
            })?;
            Ok(OpenArchive {
                role: input.role,
                name: input.name.clone(),
                sha256: fingerprint(&bytes),
                bytes,
            })
        })
        .collect()
}

type IndexedArchive<'a> = (
    zip::ZipArchive<Cursor<&'a [u8]>>,
    BTreeMap<String, Vec<usize>>,
);

fn resolve_archive_module(
    module: &TranscriptModule,
    archives: &[OpenArchive],
    indexed_archives: &mut [IndexedArchive<'_>],
) -> Result<ResolvedArchiveModule, String> {
    let expected = format!("{}.beam", module.name);
    let mut candidates = Vec::new();
    for (archive_ordinal, (archive, (zip, index))) in
        archives.iter().zip(indexed_archives.iter_mut()).enumerate()
    {
        if let Some(entry_indices) = index.get(&expected) {
            for &entry_idx in entry_indices {
                let mut entry = zip.by_index(entry_idx).map_err(|error| {
                    format!(
                        "cannot inspect {} archive `{}` entry {entry_idx}: {error}",
                        archive.role.as_str(),
                        archive.name
                    )
                })?;
                let name = entry.name().to_owned();
                if entry.size() > MAX_BEAM_BYTES {
                    return Err(format!(
                        "archive entry `{name}` for module `{}` exceeds the {} byte bound",
                        module.name, MAX_BEAM_BYTES
                    ));
                }
                let mut bytes = Vec::with_capacity(entry.size() as usize);
                entry.read_to_end(&mut bytes).map_err(|error| {
                    format!(
                        "cannot read {} archive `{}` entry `{name}`: {error}",
                        archive.role.as_str(),
                        archive.name
                    )
                })?;
                candidates.push(ResolvedArchiveModule {
                    archive_ordinal,
                    archive_role: archive.role,
                    archive_name: archive.name.clone(),
                    entry: name,
                    bytes,
                });
            }
        }
    }
    match candidates.len() {
        0 => Err(format!(
            "published module `{}` is missing from the supplied archives",
            module.name
        )),
        1 => {
            let candidate = candidates.pop().expect("one candidate");
            if candidate.bytes.len() as u64 != module.bytes {
                return Err(format!(
                    "published module `{}` drifted from the transcript byte size: transcript={} archive={}",
                    module.name,
                    module.bytes,
                    candidate.bytes.len()
                ));
            }
            Ok(candidate)
        }
        count => Err(format!(
            "published module `{}` is ambiguous across {count} archive entries: {}",
            module.name,
            candidates
                .iter()
                .map(|candidate| format!("{}:{}", candidate.archive_name, candidate.entry))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

pub(crate) fn resolve_boot_population(
    inputs: &BootPopulationInputs,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<ResolvedBootPopulation, String> {
    let transcript_bytes = fs::read(&inputs.transcript).map_err(|error| {
        format!(
            "cannot read load transcript `{}`: {error}",
            inputs.transcript.display()
        )
    })?;
    let transcript = parse_transcript(&transcript_bytes)?;
    let manifest_bytes = fs::read(&inputs.runtime_manifest).map_err(|error| {
        format!(
            "cannot read reference artifact manifest `{}`: {error}",
            inputs.runtime_manifest.display()
        )
    })?;
    let manifest =
        ArtifactManifest::decode(&manifest_bytes, ArtifactManifestDecodeLimits::default())
            .map_err(|error| format!("reference artifact manifest is invalid: {error}"))?;
    let runtime = &manifest.key().dimensions().runtime;
    let archives = open_archives(&inputs.archives)?;
    validate_runtime(runtime, &archives)?;
    validate_linked_abis(runtime, bif_table)?;

    let mut indexed_archives = Vec::with_capacity(archives.len());
    for archive in &archives {
        let mut zip =
            zip::ZipArchive::new(Cursor::new(archive.bytes.as_slice())).map_err(|error| {
                format!(
                    "{} archive `{}` became unreadable: {error}",
                    archive.role.as_str(),
                    archive.name
                )
            })?;
        if zip.len() > MAX_ARCHIVE_ENTRIES {
            return Err(format!(
                "{} archive `{}` has {} entries, above the {} entry bound",
                archive.role.as_str(),
                archive.name,
                zip.len(),
                MAX_ARCHIVE_ENTRIES
            ));
        }
        let mut index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for entry_idx in 0..zip.len() {
            let entry = zip.by_index(entry_idx).map_err(|error| {
                format!(
                    "cannot inspect {} archive `{}` entry {entry_idx}: {error}",
                    archive.role.as_str(),
                    archive.name
                )
            })?;
            if !entry.is_dir() {
                let mut components = entry.name().rsplit('/');
                if let (Some(file_name), Some("ebin")) = (components.next(), components.next())
                    && file_name.ends_with(".beam")
                {
                    index
                        .entry(file_name.to_owned())
                        .or_default()
                        .push(entry_idx);
                }
            }
        }
        indexed_archives.push((zip, index));
    }

    let mut modules = Vec::with_capacity(transcript.len());
    for observed in transcript {
        let archive = resolve_archive_module(&observed, &archives, &mut indexed_archives)?;
        modules.push(ResolvedBootModule { observed, archive });
    }
    drop(indexed_archives);

    Ok(ResolvedBootPopulation {
        transcript_bytes,
        manifest_bytes,
        manifest,
        archives,
        modules,
    })
}

fn build_inventory(options: &InventoryOptions) -> Result<Value, String> {
    let bif_table = inventory_bif_table();
    let population = resolve_boot_population(
        &BootPopulationInputs {
            transcript: options.transcript.clone(),
            runtime_manifest: options.runtime_manifest.clone(),
            archives: options.archives.clone(),
        },
        &bif_table,
    )?;
    let runtime = &population.manifest.key().dimensions().runtime;

    let mut modules = Vec::with_capacity(population.modules.len());
    let mut total = Coverage::default();
    for resolved in &population.modules {
        let module = project_module(&resolved.observed, &resolved.archive, runtime, &bif_table)?;
        total.add(&module.coverage)?;
        modules.push(module.value);
    }

    let archive_provenance = population
        .archives
        .iter()
        .enumerate()
        .map(|(ordinal, archive)| {
            json!({
                "ordinal": ordinal,
                "role": archive.role.as_str(),
                "name": archive.name,
                "bytes": archive.bytes.len(),
                "sha256": archive.sha256.to_string(),
            })
        })
        .collect::<Vec<_>>();
    let mut report = json!({
        "schema_version": SCHEMA_VERSION,
        "basis": "dreamvm.boot-aot-inventory.v1",
        "content_sha256": Value::Null,
        "self_hash_contract": SELF_HASH_CONTRACT,
        "runtime_attribution": {
            "supplied": false,
            "limitation": RUNTIME_ATTRIBUTION_LIMITATION,
        },
        "provenance": {
            "load_transcript": {
                "bytes": population.transcript_bytes.len(),
                "sha256": fingerprint(&population.transcript_bytes).to_string(),
            },
            "reference_manifest": {
                "bytes": population.manifest_bytes.len(),
                "sha256": fingerprint(&population.manifest_bytes).to_string(),
                "artifact": population.manifest.artifact().to_string(),
                "raw_beam_sha256": population.manifest.key().beam().to_string(),
            },
            "archives": archive_provenance,
            "runtime_identity": runtime_json(runtime),
        },
        "module_population": {
            "count": modules.len(),
            "sha256": population_fingerprint(population.modules.iter().map(|module| module.observed.name.as_str()))?,
        },
        "modules": modules,
        "totals": total.json(),
    });
    let digest = fingerprint(&canonical_json_bytes(&report)?).to_string();
    report["content_sha256"] = Value::String(digest);
    Ok(report)
}

pub(crate) fn inventory_bif_table() -> dreamvm_bif_erlang::BifTable {
    dreamvm::build_bif_table()
}

fn validate_runtime(runtime: &RuntimeIdentity, archives: &[OpenArchive]) -> Result<(), String> {
    let supplied = archives
        .iter()
        .filter(|archive| archive.role == ArchiveRole::Runtime)
        .map(|archive| (archive.name.clone(), archive.sha256))
        .collect::<BTreeMap<_, _>>();
    if supplied != runtime.runtime_archives {
        return Err(format!(
            "supplied runtime archive identities differ from the reference manifest: expected={:?} supplied={supplied:?}",
            runtime.runtime_archives
        ));
    }
    Ok(())
}

fn validate_linked_abis(
    runtime: &RuntimeIdentity,
    bifs: &dreamvm_bif_erlang::BifTable,
) -> Result<(), String> {
    if runtime.helper_abi != helper_abi_fingerprint() {
        return Err(
            "reference runtime helper ABI differs from xtask's linked inventory".to_owned(),
        );
    }
    let bif_abi = static_bif_abi_fingerprint(bifs)
        .map_err(|error| format!("cannot fingerprint linked BIF inventory: {error}"))?;
    if runtime.bif_abi != bif_abi {
        return Err("reference runtime BIF ABI differs from xtask's linked inventory".to_owned());
    }
    Ok(())
}

#[derive(Debug)]
struct ProjectedModule {
    value: Value,
    coverage: Coverage,
}

fn project_module(
    observed: &TranscriptModule,
    resolved: &ResolvedArchiveModule,
    runtime: &RuntimeIdentity,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<ProjectedModule, String> {
    let repr = dreamvm_loader::parse_beam(&resolved.bytes)
        .map_err(|error| format!("cannot parse published module `{}`: {error}", observed.name))?;
    if repr.name.as_str() != observed.name {
        return Err(format!(
            "archive entry `{}` drifted: transcript names `{}`, BEAM names `{}`",
            resolved.entry,
            observed.name,
            repr.name.as_str()
        ));
    }
    let loaded = repr.loaded_info();
    let dream_module = lower_module(&repr, bif_table)
        .map_err(|error| format!("cannot lower published module `{}`: {error}", observed.name))?;
    let key = static_artifact_key(dream_module.metadata.source_identity, runtime.clone())
        .map_err(|error| format!("cannot key published module `{}`: {error}", observed.name))?;
    let projection =
        project_static_module_aot(&dream_module, &key, bif_table).map_err(|error| {
            format!(
                "cannot project published module `{}`: {error}",
                observed.name
            )
        })?;

    let source_entries = projection
        .source_entries()
        .iter()
        .map(|entry| {
            let admission = match entry.admission() {
                StaticSourceEntryAdmission::Admitted(identity) => json!({
                    "status": "admitted",
                    "definition": identity_json(*identity),
                }),
                StaticSourceEntryAdmission::Rejected(rejection) => json!({
                    "status": "rejected",
                    "phase": rejection_phase(rejection.phase()),
                    "reason": rejection_reason(rejection.reason()),
                    "detail": rejection.detail(),
                    "source": source_json(rejection.source()),
                    "dependency_entry_label": rejection.dependency_entry_label(),
                }),
            };
            json!({
                "entry_label": entry.entry_label(),
                "function": entry.function(),
                "arity": entry.arity(),
                "admission": admission,
            })
        })
        .collect::<Vec<_>>();
    let definitions = projection
        .definitions()
        .iter()
        .map(|definition| {
            let materials = definition
                .materials()
                .iter()
                .map(|material| {
                    json!({
                        "kind": material_kind(material.kind()),
                        "bytes": material.byte_len(),
                        "sha256": material.sha256().to_string(),
                    })
                })
                .collect::<Vec<_>>();
            let relocations = projection
                .relocations()
                .iter()
                .filter(|relocation| relocation.source() == definition.identity())
                .map(|relocation| {
                    json!({
                        "offset": relocation.offset(),
                        "target": identity_json(relocation.target()),
                        "kind": relocation_kind(relocation.kind()),
                        "encoding": relocation_encoding(relocation.encoding()),
                        "size_bits": relocation.size_bits(),
                        "addend": relocation.addend(),
                    })
                })
                .collect::<Vec<_>>();
            json!({
                "identity": identity_json(definition.identity()),
                "catalog_ordinal": definition.catalog_ordinal(),
                "code_bytes": definition.code_size(),
                "material_count": materials.len(),
                "material_bytes": definition.materials().iter().map(|material| material.byte_len()).sum::<u64>(),
                "materials": materials,
                "local_contexts": definition.local_contexts().iter().copied().map(identity_json).collect::<Vec<_>>(),
                "relocations": relocations,
            })
        })
        .collect::<Vec<_>>();
    let coverage = Coverage::from_projection(&projection)?;
    let external_calls = external_calls(&dream_module);
    let on_load = loaded.on_load.as_ref().map(|mfa| {
        json!({
            "module": mfa.module.as_str(),
            "function": mfa.function.as_str(),
            "arity": mfa.arity,
        })
    });
    Ok(ProjectedModule {
        coverage,
        value: json!({
            "module": observed.name,
            "transcript": {
                "source": observed.source,
                "bytes": observed.bytes,
                "admission": observed.admission,
                "publication": observed.outcome,
            },
            "archive": {
                "ordinal": resolved.archive_ordinal,
                "role": resolved.archive_role.as_str(),
                "name": resolved.archive_name,
                "entry": resolved.entry,
            },
            "loaded_module_info": {
                "name": loaded.name.as_str(),
                "md5": hex(&loaded.md5),
                "on_load": on_load,
            },
            "raw_beam": {
                "bytes": resolved.bytes.len(),
                "sha256": projection.raw_beam().to_string(),
            },
            "artifact": projection.artifact().to_string(),
            "object_identity": projection.object_identity().map(|object| json!({
                "bytes": object.byte_len(),
                "sha256": object.sha256().to_string(),
            })),
            "source_entries": source_entries,
            "definitions": definitions,
            "external_calls": external_calls,
            "coverage": coverage.json(),
        }),
    })
}

pub(crate) fn lower_module(
    repr: &dreamvm_loader::ModuleRepr,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<DreamModule, String> {
    let atoms = AtomTable::default();
    for atom in &repr.atoms {
        atoms
            .intern(atom.as_str())
            .map_err(|error| format!("cannot intern BEAM atom: {error}"))?;
    }
    dreamvm_ir::lower(repr, bif_table).map_err(|error| error.to_string())
}

fn external_calls(module: &DreamModule) -> Vec<Value> {
    let mut calls = Vec::new();
    for function in &module.functions {
        let (start, end) = function_instruction_range(module, function);
        for (offset, instruction) in module.instructions[start..end].iter().enumerate() {
            let (kind, dest) = match instruction {
                Instruction::CallExt { dest, .. } => ("call", dest),
                Instruction::CallExtOnly { dest, .. } => ("tail_call", dest),
                _ => continue,
            };
            calls.push(json!({
                "caller": {
                    "function": module
                        .atom(function.name)
                        .expect("a lowered function name belongs to its module image")
                        .as_str(),
                    "arity": function.arity,
                    "entry_label": function.entry.0,
                },
                "beam_offset": start + offset,
                "kind": kind,
                "target": {
                    "module": module
                        .atom(dest.module)
                        .expect("a lowered external module belongs to its module image")
                        .as_str(),
                    "function": module
                        .atom(dest.function)
                        .expect("a lowered external function belongs to its module image")
                        .as_str(),
                    "arity": dest.arity,
                },
            }));
        }
    }
    calls.sort_by_key(|call| {
        call["beam_offset"]
            .as_u64()
            .expect("external-call offsets are unsigned integers")
    });
    calls
}

fn function_instruction_range(module: &DreamModule, function: &FunctionIr) -> (usize, usize) {
    let start = *module.label_offsets.get(&function.entry).unwrap_or(&0);
    let mut end = module.instructions.len();
    for offset in start..module.instructions.len() {
        if matches!(module.instructions[offset], Instruction::FuncInfo { .. }) {
            end = if offset > 0
                && matches!(module.instructions[offset - 1], Instruction::Label { .. })
            {
                offset - 1
            } else {
                offset
            };
            break;
        }
    }
    (start, end)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Coverage {
    source_entries: u64,
    admitted_entries: u64,
    rejected_entries: u64,
    definitions: u64,
    code_bytes: u64,
    materials: u64,
    material_bytes: u64,
    relocations: u64,
}

impl Coverage {
    fn from_projection(
        projection: &dreamvm_jit_cranelift::StaticModuleAotProjection,
    ) -> Result<Self, String> {
        let admitted_entries = projection
            .source_entries()
            .iter()
            .filter(|entry| matches!(entry.admission(), StaticSourceEntryAdmission::Admitted(_)))
            .count() as u64;
        let rejected_entries = projection.source_entries().len() as u64 - admitted_entries;
        let mut coverage = Self {
            source_entries: projection.source_entries().len() as u64,
            admitted_entries,
            rejected_entries,
            definitions: projection.definitions().len() as u64,
            relocations: projection.relocations().len() as u64,
            ..Self::default()
        };
        for definition in projection.definitions() {
            coverage.code_bytes = checked_add(coverage.code_bytes, definition.code_size())?;
            coverage.materials =
                checked_add(coverage.materials, definition.materials().len() as u64)?;
            for material in definition.materials() {
                coverage.material_bytes =
                    checked_add(coverage.material_bytes, material.byte_len())?;
            }
        }
        Ok(coverage)
    }

    fn add(&mut self, other: &Self) -> Result<(), String> {
        self.source_entries = checked_add(self.source_entries, other.source_entries)?;
        self.admitted_entries = checked_add(self.admitted_entries, other.admitted_entries)?;
        self.rejected_entries = checked_add(self.rejected_entries, other.rejected_entries)?;
        self.definitions = checked_add(self.definitions, other.definitions)?;
        self.code_bytes = checked_add(self.code_bytes, other.code_bytes)?;
        self.materials = checked_add(self.materials, other.materials)?;
        self.material_bytes = checked_add(self.material_bytes, other.material_bytes)?;
        self.relocations = checked_add(self.relocations, other.relocations)?;
        Ok(())
    }

    fn json(self) -> Value {
        let basis_points = self
            .admitted_entries
            .saturating_mul(10_000)
            .checked_div(self.source_entries)
            .unwrap_or(0);
        json!({
            "coverage_ceiling": {
                "source_entries": self.source_entries,
                "admitted_entries": self.admitted_entries,
                "admitted_basis_points": basis_points,
            },
            "fallback_ceiling": {
                "bytecode_entries": self.rejected_entries,
            },
            "generated": {
                "definitions": self.definitions,
                "code_bytes": self.code_bytes,
                "materials": self.materials,
                "material_bytes": self.material_bytes,
                "relocations": self.relocations,
            },
        })
    }
}

fn checked_add(left: u64, right: u64) -> Result<u64, String> {
    left.checked_add(right)
        .ok_or_else(|| "boot AOT inventory aggregate overflow".to_owned())
}

pub(crate) fn runtime_json(runtime: &RuntimeIdentity) -> Value {
    json!({
        "otp_release": runtime.otp_release,
        "runtime_profile": runtime.runtime_profile,
        "runtime_archives": runtime.runtime_archives.iter().map(|(name, sha256)| {
            (name.clone(), Value::String(sha256.to_string()))
        }).collect::<Map<_, _>>(),
        "features": runtime.features.iter().collect::<Vec<_>>(),
        "capabilities": runtime.capabilities.iter().collect::<Vec<_>>(),
        "helper_abi": runtime.helper_abi.to_string(),
        "bif_abi": runtime.bif_abi.to_string(),
    })
}

fn identity_json(identity: NativeFunctionIdentity) -> Value {
    json!({
        "entry_label": identity.entry_label(),
        "role": function_role(identity.role()),
    })
}

const fn function_role(role: NativeFunctionRole) -> &'static str {
    match role {
        NativeFunctionRole::Entry => "entry",
        NativeFunctionRole::TailBody => "tail_body",
        NativeFunctionRole::TailEntry => "tail_entry",
        NativeFunctionRole::FusedCall => "fused_call",
        NativeFunctionRole::FusedBody => "fused_body",
        NativeFunctionRole::FusedEntry => "fused_entry",
        NativeFunctionRole::FusedTail => "fused_tail",
        NativeFunctionRole::ExecutionWordIntegerEntry => "execution_word_integer_entry",
        NativeFunctionRole::ExecutionWordIntegerBody => "execution_word_integer_body",
        NativeFunctionRole::ScopedTermControlEntry => "scoped_term_control_entry",
        NativeFunctionRole::ScopedTermControlBody => "scoped_term_control_body",
        NativeFunctionRole::ScopedTermControlOperationThunk => {
            "scoped_term_control_operation_thunk"
        }
        NativeFunctionRole::ScopedTransactionEntry => "scoped_transaction_entry",
        NativeFunctionRole::ScopedTransactionBody => "scoped_transaction_body",
        NativeFunctionRole::ScopedTransactionOperationThunk => "scoped_transaction_operation_thunk",
        NativeFunctionRole::CanonicalRunEntry => "canonical_run_entry",
    }
}

const fn rejection_phase(phase: NativeRejectionPhase) -> &'static str {
    match phase {
        NativeRejectionPhase::Admission => "admission",
        NativeRejectionPhase::Planning => "planning",
        NativeRejectionPhase::Lowering => "lowering",
        NativeRejectionPhase::Verification => "verification",
        NativeRejectionPhase::Definition => "definition",
        NativeRejectionPhase::Compilation => "compilation",
        NativeRejectionPhase::Finalization => "finalization",
    }
}

const fn rejection_reason(reason: NativeRejectionReason) -> &'static str {
    match reason {
        NativeRejectionReason::UnsupportedOpcode => "unsupported_opcode",
        NativeRejectionReason::UnsupportedShape => "unsupported_shape",
        NativeRejectionReason::MissingTypeFact => "missing_type_fact",
        NativeRejectionReason::InvalidTypeFact => "invalid_type_fact",
        NativeRejectionReason::UnavailableHelper => "unavailable_helper",
        NativeRejectionReason::UnsupportedTarget => "unsupported_target",
        NativeRejectionReason::BackendFailure => "backend_failure",
        NativeRejectionReason::VerificationFailure => "verification_failure",
        NativeRejectionReason::ResourceLimit => "resource_limit",
    }
}

fn source_json(source: Option<NativeSourceLocation>) -> Value {
    match source {
        Some(NativeSourceLocation::BeamInstruction { offset }) => json!({
            "kind": "beam_instruction",
            "offset": offset,
        }),
        Some(NativeSourceLocation::Synthetic {
            kind,
            nearest_beam_offset,
        }) => json!({
            "kind": "synthetic",
            "synthetic_kind": synthetic_source_kind(kind),
            "nearest_beam_offset": nearest_beam_offset,
        }),
        None => Value::Null,
    }
}

const fn synthetic_source_kind(kind: SyntheticSourceKind) -> &'static str {
    match kind {
        SyntheticSourceKind::EntrySetup => "entry_setup",
        SyntheticSourceKind::WrapperSetup => "wrapper_setup",
        SyntheticSourceKind::Prologue => "prologue",
        SyntheticSourceKind::Epilogue => "epilogue",
        SyntheticSourceKind::Guard => "guard",
        SyntheticSourceKind::Reduction => "reduction",
        SyntheticSourceKind::Yield => "yield",
        SyntheticSourceKind::Error => "error",
        SyntheticSourceKind::Deopt => "deopt",
        SyntheticSourceKind::Material => "material",
        SyntheticSourceKind::LocalContext => "local_context",
    }
}

const fn material_kind(kind: ArtifactMaterialKind) -> &'static str {
    match kind {
        ArtifactMaterialKind::LiteralEtf => "literal_etf",
        ArtifactMaterialKind::SelectCases => "select_cases",
        ArtifactMaterialKind::OperandEncoding => "operand_encoding",
        ArtifactMaterialKind::BitSyntaxCommands => "bit_syntax_commands",
        ArtifactMaterialKind::ModuleValueCoordinate => "module_value_coordinate",
        ArtifactMaterialKind::ModuleSelectCases => "module_select_cases",
    }
}

const fn relocation_kind(kind: ArtifactRelocationKind) -> &'static str {
    match kind {
        ArtifactRelocationKind::Absolute => "absolute",
        ArtifactRelocationKind::Relative => "relative",
        ArtifactRelocationKind::GotRelative => "got_relative",
        ArtifactRelocationKind::PltRelative => "plt_relative",
    }
}

const fn relocation_encoding(encoding: ArtifactRelocationEncoding) -> &'static str {
    match encoding {
        ArtifactRelocationEncoding::Generic => "generic",
        ArtifactRelocationEncoding::X86Branch => "x86_branch",
        ArtifactRelocationEncoding::X86RipRelative => "x86_rip_relative",
    }
}

fn population_fingerprint<'a>(modules: impl Iterator<Item = &'a str>) -> Result<String, String> {
    canonical_json_bytes(&Value::Array(
        modules
            .map(|module| Value::String(module.to_owned()))
            .collect(),
    ))
    .map(|bytes| fingerprint(&bytes).to_string())
}

pub(crate) fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>, String> {
    serde_json::to_vec(value)
        .map_err(|error| format!("cannot encode canonical inventory JSON: {error}"))
}

pub(crate) fn fingerprint(bytes: &[u8]) -> Fingerprint {
    Fingerprint::new(Sha256::digest(bytes).into())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(output, "{byte:02x}").expect("writing to String cannot fail");
    }
    output
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::Write;

    use dreamvm_jit_cranelift::{
        emit_static_module_artifact, static_artifact_key, static_bif_abi_fingerprint,
    };
    use dreamvm_native_code::{RuntimeIdentity, helper_abi_fingerprint};
    use tempfile::TempDir;
    use zip::write::FileOptions;

    use super::*;

    struct TestCase {
        _directory: TempDir,
        options: InventoryOptions,
        runtime_archive: PathBuf,
        application_archive: PathBuf,
        transcript: PathBuf,
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut output = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut output);
            let options = FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .last_modified_time(zip::DateTime::default());
            for (name, bytes) in entries {
                zip.start_file(*name, options).expect("start ZIP entry");
                zip.write_all(bytes).expect("write ZIP entry");
            }
            zip.finish().expect("finish ZIP");
        }
        output.into_inner()
    }

    fn transcript_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut lines = Vec::new();
        for (module, bytes) in entries {
            lines.push(json!({
                "target": "dreamvm_code_server::load",
                "fields": {
                    "message": "module resolved",
                    "module": module,
                    "source": "embedded_archive",
                    "bytes": bytes.len(),
                }
            }));
        }
        for (module, _) in entries {
            lines.push(json!({
                "target": "dreamvm_code_server::load",
                "fields": {
                    "message": "module prepared",
                    "module": module,
                    "admission": "not_considered",
                }
            }));
        }
        for (module, _) in entries {
            lines.push(json!({
                "target": "dreamvm_code_server::load",
                "fields": {
                    "message": "module generation published",
                    "module": module,
                    "outcome": "loaded",
                }
            }));
        }
        let mut bytes = lines
            .into_iter()
            .map(|line| serde_json::to_string(&line).expect("event JSON"))
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes();
        bytes.push(b'\n');
        bytes
    }

    fn lower_fixture(bytes: &[u8], bifs: &dreamvm_bif_erlang::BifTable) -> DreamModule {
        let repr = dreamvm_loader::parse_beam(bytes).expect("fixture parses");
        lower_module(&repr, bifs).expect("fixture lowers")
    }

    fn test_case() -> TestCase {
        let directory = tempfile::tempdir().expect("temporary directory");
        let runtime_archive = directory.path().join("runtime.zip");
        let application_archive = directory.path().join("application.zip");
        let transcript = directory.path().join("load.jsonl");
        let manifest = directory.path().join("reference.manifest");
        let output = directory.path().join("inventory.json");
        let runtime_bytes = zip_bytes(&[]);
        let rec_mutual = dreamvm_test_fixtures::fixture_bytes("rec_mutual");
        let on_load = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
        let application_bytes = zip_bytes(&[
            ("sample-1/ebin/rec_mutual.beam", rec_mutual),
            ("sample-1/ebin/on_load_ok.beam", on_load),
        ]);
        fs::write(&runtime_archive, &runtime_bytes).expect("runtime archive");
        fs::write(&application_archive, application_bytes).expect("application archive");
        fs::write(
            &transcript,
            transcript_bytes(&[("rec_mutual", rec_mutual), ("on_load_ok", on_load)]),
        )
        .expect("load transcript");

        let bifs = dreamvm::build_bif_table();
        let runtime = RuntimeIdentity {
            otp_release: "29".to_owned(),
            runtime_profile: "test".to_owned(),
            runtime_archives: BTreeMap::from([("otp".to_owned(), fingerprint(&runtime_bytes))]),
            features: BTreeSet::from(["test-feature".to_owned()]),
            capabilities: BTreeSet::from(["test-capability".to_owned()]),
            helper_abi: helper_abi_fingerprint(),
            bif_abi: static_bif_abi_fingerprint(&bifs).expect("BIF ABI"),
        };
        let module = lower_fixture(rec_mutual, &bifs);
        let key =
            static_artifact_key(module.metadata.source_identity, runtime).expect("reference key");
        let artifact = emit_static_module_artifact(&module, &key, &bifs)
            .expect("reference artifact emission")
            .expect("reference fixture has native definitions");
        fs::write(&manifest, artifact.manifest().canonical_bytes()).expect("reference manifest");

        TestCase {
            options: InventoryOptions {
                transcript: transcript.clone(),
                runtime_manifest: manifest,
                archives: vec![
                    ArchiveInput {
                        role: ArchiveRole::Runtime,
                        name: "otp".to_owned(),
                        path: runtime_archive.clone(),
                    },
                    ArchiveInput {
                        role: ArchiveRole::Application,
                        name: "sample".to_owned(),
                        path: application_archive.clone(),
                    },
                ],
                output,
            },
            _directory: directory,
            runtime_archive,
            application_archive,
            transcript,
        }
    }

    #[test]
    fn inventory_bif_abi_matches_the_production_manifest_identity() {
        let inventory =
            static_bif_abi_fingerprint(&inventory_bif_table()).expect("inventory BIF ABI");
        let production =
            static_bif_abi_fingerprint(&dreamvm::build_bif_table()).expect("production BIF ABI");
        assert_eq!(inventory, production);
    }

    #[test]
    fn real_boot_closure_projects_deterministically_and_self_hashes() {
        let case = test_case();
        let first = build_inventory(&case.options).expect("first inventory");
        let second = build_inventory(&case.options).expect("repeated inventory");
        assert_eq!(first, second);

        let modules = first["modules"].as_array().expect("module array");
        assert_eq!(modules.len(), 2);
        assert_eq!(modules[0]["module"], "on_load_ok");
        assert_eq!(
            modules[0]["loaded_module_info"]["on_load"]["function"],
            "init"
        );
        assert!(
            !modules[0]["external_calls"]
                .as_array()
                .expect("external calls")
                .is_empty()
        );
        assert_eq!(modules[1]["module"], "rec_mutual");
        assert!(
            !modules[1]["definitions"]
                .as_array()
                .expect("definitions")
                .is_empty()
        );
        assert_eq!(
            first["runtime_attribution"]["limitation"],
            RUNTIME_ATTRIBUTION_LIMITATION
        );
        assert_eq!(first["provenance"]["archives"][0]["role"], "runtime");
        assert_eq!(first["provenance"]["archives"][1]["role"], "application");

        let actual = first["content_sha256"]
            .as_str()
            .expect("content digest")
            .to_owned();
        let mut unhashed = first.clone();
        unhashed["content_sha256"] = Value::Null;
        assert_eq!(
            actual,
            fingerprint(&canonical_json_bytes(&unhashed).expect("canonical JSON")).to_string()
        );
    }

    #[test]
    fn transcript_populations_must_match_exactly_once() {
        let transcript = transcript_bytes(&[(
            "rec_mutual",
            dreamvm_test_fixtures::fixture_bytes("rec_mutual"),
        )]);
        let mut text = String::from_utf8(transcript).expect("transcript UTF-8");
        text.push_str(
            &serde_json::to_string(&json!({
                "target": "dreamvm_code_server::load",
                "fields": {
                    "message": "module generation published",
                    "module": "rec_mutual",
                    "outcome": "loaded",
                }
            }))
            .expect("event JSON"),
        );
        let error = parse_transcript(text.as_bytes()).expect_err("duplicate publication fails");
        assert!(error.contains("published more than once"), "{error}");
    }

    #[test]
    fn published_module_must_resolve_to_exactly_one_archive_entry() {
        let mut case = test_case();
        fs::write(&case.application_archive, zip_bytes(&[])).expect("empty application archive");
        let error = build_inventory(&case.options).expect_err("missing module fails");
        assert!(error.contains("is missing"), "{error}");

        let rec_mutual = dreamvm_test_fixtures::fixture_bytes("rec_mutual");
        let on_load = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
        fs::write(
            &case.application_archive,
            zip_bytes(&[
                ("sample-1/ebin/rec_mutual.beam", rec_mutual),
                ("sample-1/ebin/on_load_ok.beam", on_load),
            ]),
        )
        .expect("restore application archive");
        let duplicate = case._directory.path().join("duplicate.zip");
        fs::write(
            &duplicate,
            zip_bytes(&[("duplicate-1/ebin/on_load_ok.beam", on_load)]),
        )
        .expect("duplicate archive");
        case.options.archives.push(ArchiveInput {
            role: ArchiveRole::Application,
            name: "duplicate".to_owned(),
            path: duplicate,
        });
        let error = build_inventory(&case.options).expect_err("ambiguous module fails");
        assert!(error.contains("is ambiguous"), "{error}");
    }

    #[test]
    fn runtime_and_module_drift_fail_before_projection() {
        let case = test_case();
        fs::write(&case.runtime_archive, zip_bytes(&[("marker", b"changed")]))
            .expect("changed runtime archive");
        let error = build_inventory(&case.options).expect_err("runtime drift fails");
        assert!(
            error.contains("runtime archive identities differ"),
            "{error}"
        );

        let case = test_case();
        let arith = dreamvm_test_fixtures::fixture_bytes("arith");
        let on_load = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
        fs::write(
            &case.application_archive,
            zip_bytes(&[
                ("sample-1/ebin/rec_mutual.beam", arith),
                ("sample-1/ebin/on_load_ok.beam", on_load),
            ]),
        )
        .expect("drifted module archive");
        fs::write(
            &case.transcript,
            transcript_bytes(&[("rec_mutual", arith), ("on_load_ok", on_load)]),
        )
        .expect("matching drifted byte count");
        let error = build_inventory(&case.options).expect_err("module identity drift fails");
        assert!(error.contains("BEAM names `arith`"), "{error}");
    }
}
