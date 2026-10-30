//! Emit one deterministic native text-artifact corpus packet.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use dreamvm_jit_cranelift::native_text_corpus_diagnostic::{
    NativeTextCorpusBuildIdentity, NativeTextCorpusBuildIdentityUnavailableReason,
    NativeTextCorpusExactBuildIdentity, NativeTextCorpusFeatureBasis, NativeTextCorpusHostSupport,
    NativeTextCorpusMeasuredU64, NativeTextCorpusProviderObservation,
    TextArtifactAccountingObservation, TextArtifactBudgetActuals, TextArtifactBudgetDeclarations,
    TextArtifactBudgetDeclaredBytes, TextArtifactBudgetFailureStage,
    TextArtifactBudgetFailureWitness, TextArtifactBudgetObservation, TextArtifactBudgetSlack,
    TextArtifactBudgetTerminal, TextArtifactFailureMapExtent, TextArtifactMapBudgetObservation,
    TextArtifactMetadataBudgetObservation, TextArtifactObjectReservationObservation,
    TextArtifactObjectReservationTerminal, TextArtifactP1FailureWitness,
    TextArtifactP2FailureWitness, observe_native_text_corpus_provider,
    observe_text_artifact_budget,
};
use dreamvm_jit_cranelift::static_artifact_key;
use dreamvm_native_code::{
    AbiRequirement, ArtifactAbiRequirements, ArtifactDimensions, CpuProfile, Endianness,
    NativeExecutionProduct, ObjectFormat, RuntimeIdentity, TEXT_ARTIFACT_UNAVAILABLE_COSTS,
    TextArtifactCacheDisposition, TextArtifactMapProtection, TextArtifactPipelineDisposition,
    TextArtifactPlatformUnwindDisposition, TextArtifactSourceMapDisposition,
    TextArtifactUnavailableCost,
};
use serde_json::{Value, json};

use crate::boot_aot_inventory::{
    ArchiveInput, ArchiveRole, BootPopulationInputs, canonical_json_bytes, fingerprint, hex,
    inventory_bif_table, lower_module, option_value, parse_archive, resolve_boot_population,
    runtime_json,
};

const SCHEMA_VERSION: u64 = 1;
const BASIS: &str = "dreamvm.native-text-corpus.v1";
const SELF_HASH_CONTRACT: &str = "sha256 of canonical compact JSON with content_sha256 set to null";
const MAX_BEAM_BYTES: u64 = 256 * 1024 * 1024;

pub(crate) fn cmd_native_text_corpus(args: &[String]) -> Result<(), String> {
    let options = CorpusOptions::parse(args)?;
    let report = build_corpus(&options)?;
    let mut bytes = canonical_json_bytes(&report)?;
    bytes.push(b'\n');
    fs::write(&options.output, bytes).map_err(|error| {
        format!(
            "cannot write native text corpus `{}`: {error}",
            options.output.display()
        )
    })?;
    println!("native text corpus: {}", options.output.display());
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BeamSourceKind {
    Root,
    List,
}

impl BeamSourceKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "beam_root",
            Self::List => "beam_list",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BeamSourceInput {
    kind: BeamSourceKind,
    name: String,
    path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CorpusOptions {
    population: String,
    transcript: PathBuf,
    runtime_manifest: PathBuf,
    archives: Vec<ArchiveInput>,
    beam_sources: Vec<BeamSourceInput>,
    output: PathBuf,
}

impl CorpusOptions {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut population = None;
        let mut transcript = None;
        let mut runtime_manifest = None;
        let mut archives = Vec::new();
        let mut beam_sources = Vec::new();
        let mut output = None;
        let mut index = 0;
        while index < args.len() {
            match args[index].as_str() {
                "--population" => population = Some(option_value(args, &mut index)?.to_owned()),
                "--transcript" => {
                    transcript = Some(PathBuf::from(option_value(args, &mut index)?));
                }
                "--runtime-manifest" => {
                    runtime_manifest = Some(PathBuf::from(option_value(args, &mut index)?));
                }
                "--runtime-archive" => archives.push(parse_corpus_archive(
                    ArchiveRole::Runtime,
                    option_value(args, &mut index)?,
                )?),
                "--application-archive" => archives.push(parse_corpus_archive(
                    ArchiveRole::Application,
                    option_value(args, &mut index)?,
                )?),
                "--beam-root" => beam_sources.push(parse_beam_source(
                    BeamSourceKind::Root,
                    option_value(args, &mut index)?,
                )?),
                "--beam-list" => beam_sources.push(parse_beam_source(
                    BeamSourceKind::List,
                    option_value(args, &mut index)?,
                )?),
                "--output" => output = Some(PathBuf::from(option_value(args, &mut index)?)),
                unknown => return Err(format!("unknown native-text-corpus option `{unknown}`")),
            }
            index += 1;
        }
        let population = population.ok_or("missing required --population")?;
        validate_packet_label("--population", &population)?;
        if archives.is_empty() {
            return Err("native-text-corpus requires at least one archive".to_owned());
        }
        let mut archive_names = BTreeSet::new();
        for archive in &archives {
            validate_packet_label(
                &format!("--{}-archive", archive.role.as_str()),
                &archive.name,
            )?;
            if !archive_names.insert((archive.role.as_str(), archive.name.as_str())) {
                return Err(format!(
                    "duplicate {} archive name `{}`",
                    archive.role.as_str(),
                    archive.name
                ));
            }
        }
        let mut source_names = BTreeSet::new();
        for source in &beam_sources {
            if !source_names.insert(source.name.as_str()) {
                return Err(format!("duplicate BEAM source name `{}`", source.name));
            }
        }
        beam_sources.sort_by(|left, right| {
            (left.kind, left.name.as_str()).cmp(&(right.kind, right.name.as_str()))
        });
        Ok(Self {
            population,
            transcript: transcript.ok_or("missing required --transcript")?,
            runtime_manifest: runtime_manifest.ok_or("missing required --runtime-manifest")?,
            archives,
            beam_sources,
            output: output.ok_or("missing required --output")?,
        })
    }
}

fn parse_beam_source(kind: BeamSourceKind, value: &str) -> Result<BeamSourceInput, String> {
    let (name, path) = value
        .split_once('=')
        .ok_or_else(|| format!("{} {value:?} must use NAME=PATH", kind.as_str()))?;
    validate_packet_label(kind.as_str(), name)?;
    if path.is_empty() {
        return Err(format!("{} must have a non-empty path", kind.as_str()));
    }
    Ok(BeamSourceInput {
        kind,
        name: name.to_owned(),
        path: PathBuf::from(path),
    })
}

fn parse_corpus_archive(role: ArchiveRole, value: &str) -> Result<ArchiveInput, String> {
    let (name, path) = value
        .split_once('=')
        .ok_or_else(|| format!("{} archive {value:?} must use NAME=PATH", role.as_str()))?;
    validate_packet_label(&format!("--{}-archive", role.as_str()), name)?;
    if path.is_empty() {
        return Err(format!(
            "--{}-archive must have a non-empty path",
            role.as_str()
        ));
    }
    parse_archive(role, value)
}

fn validate_packet_label(kind: &str, label: &str) -> Result<(), String> {
    let valid = label.bytes().enumerate().all(|(index, byte)| match byte {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => true,
        b'.' | b'_' | b'-' => index > 0,
        _ => false,
    });
    if label.is_empty() || !valid || label == "." || label == ".." || label.ends_with('.') {
        return Err(format!(
            "{kind} label {label:?} must use a leading ASCII letter or digit followed only by ASCII letters, digits, dots, underscores, or hyphens"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SourceIdentity {
    kind: String,
    name: String,
    relative_path: String,
}

impl SourceIdentity {
    fn json(&self) -> Value {
        json!({
            "kind": self.kind,
            "name": self.name,
            "relative_path": self.relative_path,
        })
    }
}

#[derive(Debug)]
struct ModuleInput {
    source: SourceIdentity,
    load_ordinal: Option<u64>,
    archive_ordinal: Option<u64>,
    boot_observation: Option<BootObservation>,
    expected_module: Option<String>,
    raw_sha256: String,
    bytes: Vec<u8>,
}

impl ModuleInput {
    fn new(
        source: SourceIdentity,
        load_ordinal: Option<u64>,
        archive_ordinal: Option<u64>,
        boot_observation: Option<BootObservation>,
        expected_module: Option<String>,
        bytes: Vec<u8>,
    ) -> Self {
        let raw_sha256 = fingerprint(&bytes).to_string();
        Self {
            source,
            load_ordinal,
            archive_ordinal,
            boot_observation,
            expected_module,
            raw_sha256,
            bytes,
        }
    }
}

#[derive(Debug)]
struct BootObservation {
    resolution_source: String,
    admission: String,
    publication: String,
}

impl BootObservation {
    fn json(&self) -> Value {
        json!({
            "resolution_source": self.resolution_source,
            "admission": self.admission,
            "publication": self.publication,
        })
    }
}

#[derive(Debug)]
struct OpenBeamSource {
    kind: BeamSourceKind,
    name: String,
    list_bytes: Option<Vec<u8>>,
    normalized_paths: Vec<String>,
    modules: Vec<ModuleInput>,
}

fn open_beam_source(input: &BeamSourceInput) -> Result<OpenBeamSource, String> {
    let (list_bytes, paths) = match input.kind {
        BeamSourceKind::Root => {
            reject_symlink_components(&input.path, "BEAM root")?;
            (None, enumerate_beam_root(&input.path)?)
        }
        BeamSourceKind::List => {
            reject_symlink_components(&input.path, "BEAM list")?;
            let metadata = fs::symlink_metadata(&input.path).map_err(|error| {
                format!(
                    "cannot inspect BEAM list `{}`: {error}",
                    input.path.display()
                )
            })?;
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(format!(
                    "BEAM list `{}` is not a regular non-symlink file",
                    input.path.display()
                ));
            }
            let bytes = fs::read(&input.path).map_err(|error| {
                format!("cannot read BEAM list `{}`: {error}", input.path.display())
            })?;
            let paths = parse_beam_list(&bytes)?;
            (Some(bytes), paths)
        }
    };
    let base = match input.kind {
        BeamSourceKind::Root => input.path.clone(),
        BeamSourceKind::List => input
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
    };
    let canonical_base = fs::canonicalize(&base).map_err(|error| {
        format!(
            "cannot canonicalize BEAM source base `{}`: {error}",
            base.display()
        )
    })?;
    let mut modules = Vec::with_capacity(paths.len());
    for relative_path in &paths {
        let path = base.join(relative_path);
        reject_symlink_components(
            &path,
            &format!(
                "{} `{}` entry `{relative_path}`",
                input.kind.as_str(),
                input.name
            ),
        )?;
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "cannot inspect {} `{}` entry `{relative_path}`: {error}",
                input.kind.as_str(),
                input.name
            )
        })?;
        if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
            return Err(format!(
                "{} `{}` entry `{relative_path}` is not a regular non-symlink file",
                input.kind.as_str(),
                input.name
            ));
        }
        if metadata.len() > MAX_BEAM_BYTES {
            return Err(format!(
                "{} `{}` entry `{relative_path}` exceeds the {MAX_BEAM_BYTES} byte bound",
                input.kind.as_str(),
                input.name
            ));
        }
        let canonical_path = fs::canonicalize(&path).map_err(|error| {
            format!(
                "cannot canonicalize {} `{}` entry `{relative_path}`: {error}",
                input.kind.as_str(),
                input.name
            )
        })?;
        if !canonical_path.starts_with(&canonical_base) {
            return Err(format!(
                "{} `{}` entry `{relative_path}` escapes its canonical source base",
                input.kind.as_str(),
                input.name
            ));
        }
        let bytes = fs::read(&path).map_err(|error| {
            format!(
                "cannot read {} `{}` entry `{relative_path}`: {error}",
                input.kind.as_str(),
                input.name
            )
        })?;
        modules.push(ModuleInput::new(
            SourceIdentity {
                kind: input.kind.as_str().to_owned(),
                name: input.name.clone(),
                relative_path: relative_path.clone(),
            },
            None,
            None,
            None,
            None,
            bytes,
        ));
    }
    Ok(OpenBeamSource {
        kind: input.kind,
        name: input.name.clone(),
        list_bytes,
        normalized_paths: paths,
        modules,
    })
}

fn reject_symlink_components(path: &Path, subject: &str) -> Result<(), String> {
    let absolute = lexical_absolute(path)?;
    let mut current = PathBuf::new();
    for component in absolute.components() {
        current.push(component.as_os_str());
        if matches!(component, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        let metadata = fs::symlink_metadata(&current).map_err(|error| {
            format!(
                "cannot inspect {subject} path component `{}`: {error}",
                current.display()
            )
        })?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "{subject} path component `{}` is a symlink",
                current.display()
            ));
        }
    }
    Ok(())
}

fn lexical_absolute(path: &Path) -> Result<PathBuf, String> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("cannot resolve current directory: {error}"))?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!(
                    "path `{}` contains a non-normal parent component",
                    path.display()
                ));
            }
            Component::Normal(value) => normalized.push(value),
        }
    }
    Ok(normalized)
}

fn enumerate_beam_root(root: &Path) -> Result<Vec<String>, String> {
    let metadata = fs::symlink_metadata(root)
        .map_err(|error| format!("cannot inspect BEAM root `{}`: {error}", root.display()))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(format!(
            "BEAM root `{}` is not a non-symlink directory",
            root.display()
        ));
    }
    let mut pending = vec![root.to_path_buf()];
    let mut paths = Vec::new();
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory).map_err(|error| {
            format!(
                "cannot enumerate BEAM root `{}`: {error}",
                directory.display()
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "cannot enumerate BEAM root `{}`: {error}",
                    directory.display()
                )
            })?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("cannot inspect `{}`: {error}", path.display()))?;
            if metadata.file_type().is_symlink() {
                return Err(format!("BEAM root contains symlink `{}`", path.display()));
            }
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file()
                && path.extension().and_then(|value| value.to_str()) == Some("beam")
            {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|error| format!("cannot relativize `{}`: {error}", path.display()))?;
                paths.push(normalize_relative_path(relative)?);
            }
        }
    }
    paths.sort();
    reject_duplicate_paths(&paths)?;
    Ok(paths)
}

fn parse_beam_list(bytes: &[u8]) -> Result<Vec<String>, String> {
    let text =
        std::str::from_utf8(bytes).map_err(|error| format!("BEAM list is not UTF-8: {error}"))?;
    let mut paths = Vec::new();
    for (line_index, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        paths.push(
            normalize_relative_path(Path::new(line)).map_err(|error| {
                format!("BEAM list line {} is invalid: {error}", line_index + 1)
            })?,
        );
    }
    paths.sort();
    reject_duplicate_paths(&paths)?;
    Ok(paths)
}

fn normalize_relative_path(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or("relative BEAM path is not UTF-8")?;
    if text.is_empty() || text.starts_with('/') || text.contains('\\') {
        return Err(format!("`{text}` is not a normalized relative path"));
    }
    let segments = text.split('/').collect::<Vec<_>>();
    if segments.iter().any(|segment| segment.is_empty()) {
        return Err(format!("`{text}` contains an empty path component"));
    }
    let mut normalized = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => normalized.push(
                value
                    .to_str()
                    .ok_or("relative BEAM path component is not UTF-8")?,
            ),
            _ => return Err(format!("`{text}` is not a normalized relative path")),
        }
    }
    let normalized = normalized.join("/");
    if !normalized.ends_with(".beam") {
        return Err(format!("`{text}` does not name a .beam file"));
    }
    Ok(normalized)
}

fn reject_duplicate_paths(paths: &[String]) -> Result<(), String> {
    for pair in paths.windows(2) {
        if pair[0] == pair[1] {
            return Err(format!("duplicate normalized BEAM path `{}`", pair[0]));
        }
    }
    Ok(())
}

fn build_corpus(options: &CorpusOptions) -> Result<Value, String> {
    let bif_table = inventory_bif_table();
    let mut boot = resolve_boot_population(
        &BootPopulationInputs {
            transcript: options.transcript.clone(),
            runtime_manifest: options.runtime_manifest.clone(),
            archives: options.archives.clone(),
        },
        &bif_table,
    )?;
    let runtime = boot.manifest.key().dimensions().runtime.clone();
    let provider = observe_native_text_corpus_provider(runtime.clone());
    if provider.dimensions.runtime != runtime {
        return Err("native text corpus provider returned a different runtime identity".to_owned());
    }
    let provider_provenance = provider_json(&provider)?;

    let archive_provenance = boot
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

    let mut inputs = Vec::new();
    let mut source_identities = BTreeMap::new();
    let mut boot_modules = std::mem::take(&mut boot.modules);
    boot_modules.sort_by_key(|module| module.observed.load_ordinal);
    for module in boot_modules {
        let archive_ordinal = u64::try_from(module.archive.archive_ordinal)
            .map_err(|_| "archive ordinal does not fit u64".to_owned())?;
        let source = SourceIdentity {
            kind: match module.archive.archive_role {
                ArchiveRole::Runtime => "runtime_archive",
                ArchiveRole::Application => "application_archive",
            }
            .to_owned(),
            name: module.archive.archive_name,
            relative_path: normalize_relative_path(Path::new(&module.archive.entry)).map_err(
                |error| {
                    format!(
                        "archive entry `{}` has ambiguous provenance: {error}",
                        module.archive.entry
                    )
                },
            )?,
        };
        merge_module_input(
            &mut inputs,
            &mut source_identities,
            ModuleInput::new(
                source,
                Some(module.observed.load_ordinal),
                Some(archive_ordinal),
                Some(BootObservation {
                    resolution_source: module.observed.source,
                    admission: module.observed.admission,
                    publication: module.observed.outcome,
                }),
                Some(module.observed.name),
                module.archive.bytes,
            ),
        )?;
    }

    let mut beam_source_provenance = Vec::new();
    for source_input in &options.beam_sources {
        let source = open_beam_source(source_input)?;
        let normalized_list_bytes = normalized_list_bytes(&source.normalized_paths);
        beam_source_provenance.push(json!({
            "kind": source.kind.as_str(),
            "name": source.name,
            "source_list": source.list_bytes.as_ref().map(|bytes| json!({
                "bytes": bytes.len(),
                "sha256": fingerprint(bytes).to_string(),
            })),
            "normalized_relative_paths": {
                "count": source.normalized_paths.len(),
                "sha256": fingerprint(&normalized_list_bytes).to_string(),
            },
        }));
        for module in source.modules {
            merge_module_input(&mut inputs, &mut source_identities, module)?;
        }
    }

    validate_module_identity_merge(&inputs)?;

    let module_inputs = inputs
        .iter()
        .map(|input| {
            json!({
                "source": input.source.json(),
                "load_ordinal": input.load_ordinal,
                "archive_ordinal": input.archive_ordinal,
                "boot_observation": input.boot_observation.as_ref().map(BootObservation::json),
                "bytes": input.bytes.len(),
                "sha256": &input.raw_sha256,
            })
        })
        .collect::<Vec<_>>();
    let provenance = json!({
        "load_transcript": {
            "bytes": boot.transcript_bytes.len(),
            "sha256": fingerprint(&boot.transcript_bytes).to_string(),
        },
        "reference_manifest": {
            "bytes": boot.manifest_bytes.len(),
            "sha256": fingerprint(&boot.manifest_bytes).to_string(),
            "artifact": boot.manifest.artifact().to_string(),
            "raw_beam_sha256": boot.manifest.key().beam().to_string(),
        },
        "archives": archive_provenance,
        "beam_sources": beam_source_provenance,
        "runtime_identity": runtime_json(&runtime),
        "native_provider": provider_provenance,
        "ordered_module_inputs": module_inputs,
    });
    let input_basis = json!({
        "basis": BASIS,
        "schema_version": SCHEMA_VERSION,
        "population": options.population,
        "provenance": provenance,
    });
    let input_sha256 = fingerprint(&canonical_json_bytes(&input_basis)?).to_string();

    let mut module_names = BTreeMap::<String, String>::new();
    let mut occurrences = BTreeMap::<(String, String), Vec<Value>>::new();
    let mut records = Vec::with_capacity(inputs.len());
    for (ordinal, input) in inputs.into_iter().enumerate() {
        let ordinal = u64::try_from(ordinal)
            .map_err(|_| "corpus population ordinal does not fit u64".to_owned())?;
        let record = observe_module(ordinal, input, &runtime, &bif_table)?;
        if let Some(module) = &record.module_name {
            if let Some(previous) = module_names.insert(module.clone(), record.raw_sha256.clone())
                && previous != record.raw_sha256
            {
                return Err(format!(
                    "ambiguous duplicate module `{module}` has raw identities `{previous}` and `{}`",
                    record.raw_sha256
                ));
            }
            occurrences
                .entry((module.clone(), record.raw_sha256.clone()))
                .or_default()
                .push(json!({
                    "population_ordinal": ordinal,
                    "source": record.source.json(),
                }));
        }
        records.push(record);
    }
    validate_provider_actuals(&provider, &records)?;
    validate_artifact_observation_merge(&records)?;

    let duplicates = occurrences
        .into_iter()
        .filter_map(|((module, raw_sha256), sources)| {
            (sources.len() > 1).then(|| {
                json!({
                    "module": module,
                    "raw_beam_sha256": raw_sha256,
                    "occurrences": sources,
                })
            })
        })
        .collect::<Vec<_>>();
    let aggregates = aggregate_records(&records, measurement_availability(&provider))?;
    let modules = records
        .into_iter()
        .map(|record| record.value)
        .collect::<Vec<_>>();
    let mut report = json!({
        "schema_version": SCHEMA_VERSION,
        "basis": BASIS,
        "content_sha256": Value::Null,
        "self_hash_contract": SELF_HASH_CONTRACT,
        "population": options.population,
        "input_sha256": input_sha256,
        "provenance": provenance,
        "population_summary": {
            "module_inputs": modules.len(),
            "distinct_module_names": module_names.len(),
            "exact_duplicate_groups": duplicates.len(),
        },
        "modules": modules,
        "duplicates": duplicates,
        "aggregates": aggregates,
    });
    let content_sha256 = fingerprint(&canonical_json_bytes(&report)?).to_string();
    report["content_sha256"] = Value::String(content_sha256);
    Ok(report)
}

fn provider_json(provider: &NativeTextCorpusProviderObservation) -> Result<Value, String> {
    if provider.build.cranelift_version != provider.dimensions.compiler.version {
        return Err(format!(
            "provider compiler version `{}` differs from measurement build `{}`",
            provider.dimensions.compiler.version, provider.build.cranelift_version
        ));
    }
    validate_build_token("JIT crate version", &provider.build.jit_crate_version)?;
    validate_build_token("Cranelift version", &provider.build.cranelift_version)?;
    let mut value = json!({
        "basis": "dreamvm.native-text-corpus-provider.v1",
        "fingerprint_contract": "sha256 of canonical compact provider JSON with fingerprint_sha256 set to null",
        "fingerprint_sha256": Value::Null,
        "dimensions": dimensions_json(&provider.dimensions),
        "abi_requirements": abi_requirements_json(provider.abi_requirements),
        "measurement_build": {
            "jit_crate_version": provider.build.jit_crate_version,
            "cranelift_version": provider.build.cranelift_version,
            "xtask_crate_version": env!("CARGO_PKG_VERSION"),
            "identity": build_identity_json(&provider.build.identity)?,
        },
        "measurement_evidence": measurement_availability(provider).json(),
        "host_support": host_support_json(&provider.host_support)?,
        "target_page_size": measured_u64_json(&provider.target_page_size)?,
    });
    let fingerprint_sha256 = fingerprint(&canonical_json_bytes(&value)?).to_string();
    value["fingerprint_sha256"] = Value::String(fingerprint_sha256);
    Ok(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MeasurementAvailability {
    Exact,
    Unavailable {
        reason_code: &'static str,
        reason: &'static str,
    },
}

impl MeasurementAvailability {
    fn json(self) -> Value {
        match self {
            Self::Exact => json!({ "availability": "exact" }),
            Self::Unavailable {
                reason_code,
                reason,
            } => json!({
                "availability": "unavailable",
                "reason_code": reason_code,
                "reason": reason,
            }),
        }
    }
}

fn measurement_availability(
    provider: &NativeTextCorpusProviderObservation,
) -> MeasurementAvailability {
    if matches!(
        provider.build.identity,
        NativeTextCorpusBuildIdentity::Unavailable { .. }
    ) {
        return MeasurementAvailability::Unavailable {
            reason_code: "measurement_build_identity_unavailable",
            reason: "the complete identifying measurement build basis is unavailable",
        };
    }
    if matches!(
        provider.host_support,
        NativeTextCorpusHostSupport::Unavailable { .. }
    ) {
        return MeasurementAvailability::Unavailable {
            reason_code: "loader_host_unavailable",
            reason: "the safe artifact loader is unavailable on the measurement host",
        };
    }
    if matches!(
        provider.target_page_size,
        NativeTextCorpusMeasuredU64::Unavailable { .. }
    ) {
        return MeasurementAvailability::Unavailable {
            reason_code: "target_page_size_unavailable",
            reason: "the target page size is unavailable on the measurement host",
        };
    }
    MeasurementAvailability::Exact
}

fn build_identity_json(identity: &NativeTextCorpusBuildIdentity) -> Result<Value, String> {
    match identity {
        NativeTextCorpusBuildIdentity::Exact(identity) => {
            validate_exact_build_identity(identity)?;
            Ok(json!({
                "availability": "exact",
                "source": {
                    "revision": identity.source_revision,
                    "dirty": identity.source_dirty,
                },
                "rustc": {
                    "release": identity.rustc.release,
                    "commit_hash": identity.rustc.commit_hash,
                    "host_triple": identity.rustc.host_triple,
                },
                "build_profile": identity.build_profile,
                "target_triple": identity.target_triple,
                "relevant_features": feature_basis_json(identity.relevant_features),
            }))
        }
        NativeTextCorpusBuildIdentity::Unavailable { reason } => {
            let (reason_code, reason) = build_unavailability(*reason);
            Ok(json!({
                "availability": "unavailable",
                "reason_code": reason_code,
                "reason": reason,
            }))
        }
    }
}

fn validate_exact_build_identity(
    identity: &NativeTextCorpusExactBuildIdentity,
) -> Result<(), String> {
    validate_revision("source revision", &identity.source_revision)?;
    validate_build_token("rustc release", &identity.rustc.release)?;
    validate_revision("rustc commit hash", &identity.rustc.commit_hash)?;
    validate_build_token("rustc host triple", &identity.rustc.host_triple)?;
    validate_build_token("build profile", &identity.build_profile)?;
    validate_build_token("target triple", &identity.target_triple)?;
    if !identity.relevant_features.native_text_corpus
        || (identity.relevant_features.register_storage_tournament
            && !identity.relevant_features.test_observability)
        || (identity.relevant_features.code_lifetime_tournament_loom
            && !identity.relevant_features.code_lifetime_tournament)
    {
        return Err("native text corpus measurement build feature basis is invalid".to_owned());
    }
    Ok(())
}

fn validate_revision(field: &str, value: &str) -> Result<(), String> {
    if matches!(value.len(), 40 | 64)
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        && value.bytes().all(|byte| !byte.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err(format!(
            "native text corpus measurement build {field} is invalid"
        ))
    }
}

fn validate_build_token(field: &str, value: &str) -> Result<(), String> {
    if !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
    {
        Ok(())
    } else {
        Err(format!(
            "native text corpus measurement build {field} is invalid"
        ))
    }
}

fn validate_path_free_text(field: &str, value: &str) -> Result<(), String> {
    if !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
        && !value.contains('/')
        && !value.contains('\\')
    {
        Ok(())
    } else {
        Err(format!("native text corpus provider {field} is invalid"))
    }
}

fn feature_basis_json(features: NativeTextCorpusFeatureBasis) -> Value {
    json!({
        "unsafe_jit": features.unsafe_jit,
        "execution_word_jit": features.execution_word_jit,
        "unsafe_arena": features.unsafe_arena,
        "term_heap_kernel_migration": features.term_heap_kernel_migration,
        "native_text_corpus": features.native_text_corpus,
        "test_observability": features.test_observability,
        "register_storage_tournament": features.register_storage_tournament,
        "code_lifetime_tournament": features.code_lifetime_tournament,
        "code_lifetime_tournament_loom": features.code_lifetime_tournament_loom,
    })
}

const fn build_unavailability(
    reason: NativeTextCorpusBuildIdentityUnavailableReason,
) -> (&'static str, &'static str) {
    match reason {
        NativeTextCorpusBuildIdentityUnavailableReason::MissingSourceRevision => (
            "missing_source_revision",
            "the build did not establish a source revision",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::InvalidSourceRevision => (
            "invalid_source_revision",
            "the build source revision was not a canonical Git object identity",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::MissingSourceDirtyState => (
            "missing_source_dirty_state",
            "the build did not establish source dirty state",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::InvalidSourceDirtyState => (
            "invalid_source_dirty_state",
            "the build source dirty state was not canonical",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::MissingRustcIdentity => (
            "missing_rustc_identity",
            "the build did not establish the complete rustc identity",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::InvalidRustcIdentity => (
            "invalid_rustc_identity",
            "the build rustc identity was not canonical and path-free",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::MissingBuildProfile => (
            "missing_build_profile",
            "the build did not establish its Cargo profile",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::InvalidBuildProfile => (
            "invalid_build_profile",
            "the build Cargo profile was not canonical and path-free",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::MissingTargetTriple => (
            "missing_target_triple",
            "the build did not establish its target triple",
        ),
        NativeTextCorpusBuildIdentityUnavailableReason::InvalidTargetTriple => (
            "invalid_target_triple",
            "the build target triple was not canonical and path-free",
        ),
    }
}

fn dimensions_json(dimensions: &ArtifactDimensions) -> Value {
    json!({
        "product": match dimensions.product {
            NativeExecutionProduct::LegacyOwningAbi12 => "legacy_owning_abi_1_2",
            NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21 => "execution_word_integer_machine_child_abi_2_1",
            NativeExecutionProduct::ExecutionWordIntegerScalarBinaryAbi22 => "execution_word_integer_scalar_binary_abi_2_2",
            NativeExecutionProduct::ScopedTermControlAbi30 => "scoped_term_control_abi_3_0",
            NativeExecutionProduct::ScopedTransactionAbi35 => "scoped_transaction_abi_3_5",
        },
        "schemas": {
            "manifest": dimensions.schemas.manifest(),
            "lowering": dimensions.schemas.lowering(),
            "helper": dimensions.schemas.helper(),
            "dispatch": dimensions.schemas.dispatch(),
            "admission": dimensions.schemas.admission(),
            "deopt": dimensions.schemas.deopt(),
            "continuation": dimensions.schemas.continuation(),
            "cost": dimensions.schemas.cost(),
        },
        "compiler": {
            "backend": dimensions.compiler.backend,
            "version": dimensions.compiler.version,
            "shared_flags": dimensions.compiler.shared_flags,
        },
        "target": {
            "triple": dimensions.target.triple,
            "object_format": match dimensions.target.object_format {
                ObjectFormat::Elf => "elf",
                ObjectFormat::Coff => "coff",
                ObjectFormat::MachO => "mach_o",
            },
            "endianness": match dimensions.target.endianness {
                Endianness::Little => "little",
                Endianness::Big => "big",
            },
            "pointer_width": dimensions.target.pointer_width,
            "cpu_profile": match &dimensions.target.cpu_profile {
                CpuProfile::Baseline => json!({ "kind": "baseline" }),
                CpuProfile::Native { cpu_name } => json!({
                    "kind": "native",
                    "cpu_name": cpu_name,
                }),
                CpuProfile::HostDetected { detector } => json!({
                    "kind": "host_detected",
                    "detector": detector,
                }),
            },
            "isa_flags": dimensions.target.isa_flags,
        },
        "codegen": {
            "optimization_level": dimensions.codegen.optimization_level,
            "calling_convention": dimensions.codegen.calling_convention,
            "relocation_model": dimensions.codegen.relocation_model,
            "code_model": dimensions.codegen.code_model,
            "preserve_frame_pointers": dimensions.codegen.preserve_frame_pointers,
            "unwind": dimensions.codegen.unwind,
            "per_function_sections": dimensions.codegen.per_function_sections,
            "use_colocated_libcalls": dimensions.codegen.use_colocated_libcalls,
        },
        "runtime": runtime_json(&dimensions.runtime),
    })
}

fn abi_requirements_json(requirements: ArtifactAbiRequirements) -> Value {
    let helper_catalog = requirements.helper_catalog();
    json!({
        "runtime_ctx": abi_requirement_json(requirements.runtime_ctx()),
        "code_ctx": abi_requirement_json(requirements.code_ctx()),
        "native_frame": abi_requirement_json(requirements.native_frame()),
        "helper_catalog": {
            "major": helper_catalog.major(),
            "minor": helper_catalog.minor(),
        },
        "helper_count": requirements.helper_count(),
    })
}

fn abi_requirement_json(requirement: AbiRequirement) -> Value {
    json!({
        "kind": requirement.kind.get(),
        "minimum_version": {
            "major": requirement.minimum_version.major(),
            "minor": requirement.minimum_version.minor(),
        },
        "minimum_layout": {
            "size": requirement.minimum_layout.size(),
            "align": requirement.minimum_layout.align(),
        },
    })
}

fn host_support_json(support: &NativeTextCorpusHostSupport) -> Result<Value, String> {
    match support {
        NativeTextCorpusHostSupport::Supported => Ok(json!({ "availability": "supported" })),
        NativeTextCorpusHostSupport::Unavailable { reason } => {
            validate_path_free_text("host support reason", reason)?;
            Ok(json!({
                "availability": "unavailable",
                "reason": reason,
            }))
        }
    }
}

fn measured_u64_json(measurement: &NativeTextCorpusMeasuredU64) -> Result<Value, String> {
    match measurement {
        NativeTextCorpusMeasuredU64::Exact(value) => Ok(json!({
            "availability": "exact",
            "value": value,
        })),
        NativeTextCorpusMeasuredU64::Unavailable { reason } => {
            validate_path_free_text("target page size reason", reason)?;
            Ok(json!({
                "availability": "unavailable",
                "reason": reason,
            }))
        }
    }
}

fn normalized_list_bytes(paths: &[String]) -> Vec<u8> {
    let mut bytes = paths.join("\n").into_bytes();
    if !paths.is_empty() {
        bytes.push(b'\n');
    }
    bytes
}

fn validate_provider_actuals(
    provider: &NativeTextCorpusProviderObservation,
    records: &[ModuleRecord],
) -> Result<(), String> {
    for record in records {
        let Some(actuals) = record.actuals else {
            continue;
        };
        match (&provider.host_support, &provider.target_page_size) {
            (
                NativeTextCorpusHostSupport::Supported,
                NativeTextCorpusMeasuredU64::Exact(target_page_size),
            ) if actuals.target_page_size == *target_page_size => {}
            (
                NativeTextCorpusHostSupport::Supported,
                NativeTextCorpusMeasuredU64::Exact(target_page_size),
            ) => {
                return Err(format!(
                    "artifact `{}` used page size {}, provider reported {target_page_size}",
                    record.artifact.as_deref().unwrap_or("unkeyed"),
                    actuals.target_page_size
                ));
            }
            (
                NativeTextCorpusHostSupport::Supported,
                NativeTextCorpusMeasuredU64::Unavailable { reason },
            ) => {
                return Err(format!(
                    "artifact actuals exist while the supported host page size is unavailable: {reason}"
                ));
            }
            (NativeTextCorpusHostSupport::Unavailable { reason }, _) => {
                return Err(format!(
                    "artifact actuals exist while native loading is unavailable: {reason}"
                ));
            }
        }
    }
    Ok(())
}

fn validate_artifact_observation_merge(records: &[ModuleRecord]) -> Result<(), String> {
    let mut projections = BTreeMap::<&str, &Value>::new();
    for record in records {
        let Some(artifact) = record.artifact.as_deref() else {
            continue;
        };
        let projection = &record.value["projection"];
        match projections.get(artifact) {
            Some(previous) if *previous != projection => {
                return Err(format!(
                    "artifact observation drift for exact key `{artifact}` across duplicate inputs"
                ));
            }
            Some(_) => {}
            None => {
                projections.insert(artifact, projection);
            }
        }
    }
    Ok(())
}

fn merge_module_input(
    modules: &mut Vec<ModuleInput>,
    sources: &mut BTreeMap<SourceIdentity, String>,
    input: ModuleInput,
) -> Result<(), String> {
    let raw_sha256 = &input.raw_sha256;
    match sources.get(&input.source) {
        Some(previous) if previous != raw_sha256 => Err(format!(
            "source provenance drift for {} `{}` entry `{}`: `{previous}` versus `{raw_sha256}`",
            input.source.kind, input.source.name, input.source.relative_path
        )),
        Some(_) => Err(format!(
            "ambiguous duplicate source provenance for {} `{}` entry `{}`",
            input.source.kind, input.source.name, input.source.relative_path
        )),
        None => {
            sources.insert(input.source.clone(), input.raw_sha256.clone());
            modules.push(input);
            Ok(())
        }
    }
}

fn validate_module_identity_merge(inputs: &[ModuleInput]) -> Result<(), String> {
    let mut modules = BTreeMap::<String, String>::new();
    for input in inputs {
        let Ok(repr) = dreamvm_loader::parse_beam(&input.bytes) else {
            continue;
        };
        let module = repr.name.as_str();
        if let Some(expected) = &input.expected_module
            && expected != module
        {
            return Err(format!(
                "source provenance drift: transcript names module `{expected}`, BEAM names `{module}`"
            ));
        }
        let raw_sha256 = input.raw_sha256.clone();
        if let Some(previous) = modules.insert(module.to_owned(), raw_sha256.clone())
            && previous != raw_sha256
        {
            return Err(format!(
                "ambiguous duplicate module `{module}` has raw identities `{previous}` and `{raw_sha256}`"
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ModuleRecord {
    source: SourceIdentity,
    module_name: Option<String>,
    raw_sha256: String,
    artifact: Option<String>,
    terminal_kind: String,
    failure_stage: Option<String>,
    declarations_unavailable: Vec<String>,
    actuals_unavailable: Vec<String>,
    saturated: bool,
    actuals: Option<TextArtifactBudgetActuals>,
    declarations: Option<TextArtifactBudgetDeclarations>,
    accounting_while_live: Option<TextArtifactAccountingObservation>,
    accounting_after_drop: Option<TextArtifactAccountingObservation>,
    value: Value,
}

fn observe_module(
    ordinal: u64,
    input: ModuleInput,
    runtime: &RuntimeIdentity,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<ModuleRecord, String> {
    let raw_sha256 = input.raw_sha256;
    let source = input.source;
    let base = json!({
        "population_ordinal": ordinal,
        "source": source.json(),
        "load_ordinal": input.load_ordinal,
        "archive_ordinal": input.archive_ordinal,
        "boot_observation": input.boot_observation.as_ref().map(BootObservation::json),
        "raw_beam": {
            "bytes": input.bytes.len(),
            "sha256": raw_sha256,
        },
    });
    let repr = match dreamvm_loader::parse_beam(&input.bytes) {
        Ok(repr) => repr,
        Err(error) => {
            return Ok(rejected_record(
                base,
                source,
                raw_sha256,
                None,
                "parse_rejected",
                "beam_parse",
                error.to_string(),
            ));
        }
    };
    let module_name = repr.name.as_str().to_owned();
    if let Some(expected) = input.expected_module
        && expected != module_name
    {
        return Err(format!(
            "source provenance drift: transcript names module `{expected}`, BEAM names `{module_name}`"
        ));
    }
    let loaded = repr.loaded_info();
    let dream_module = match lower_module(&repr, bif_table) {
        Ok(module) => module,
        Err(error) => {
            let value = with_identity(
                base,
                &module_name,
                &loaded,
                None,
                json!({
                    "terminal": {
                        "kind": "lower_rejected",
                        "stage": "ir_lowering",
                    },
                    "declarations": Value::Null,
                    "object_reservation": Value::Null,
                    "actuals": Value::Null,
                    "slack": Value::Null,
                    "accounting_while_live": Value::Null,
                    "accounting_after_drop": Value::Null,
                    "failure_witness": Value::Null,
                    "validation": {
                        "shape": "valid",
                        "accounting_while_live": lifecycle_not_applicable("IR lowering failed before artifact loading"),
                        "accounting_after_drop": lifecycle_not_applicable("IR lowering failed before artifact loading"),
                    },
                    "failure": {
                        "stage": "ir_lowering",
                        "detail": error,
                    },
                }),
            );
            return Ok(ModuleRecord {
                source,
                module_name: Some(module_name),
                raw_sha256,
                artifact: None,
                terminal_kind: "lower_rejected".to_owned(),
                failure_stage: Some("ir_lowering".to_owned()),
                declarations_unavailable: Vec::new(),
                actuals_unavailable: Vec::new(),
                saturated: false,
                actuals: None,
                declarations: None,
                accounting_while_live: None,
                accounting_after_drop: None,
                value,
            });
        }
    };
    let key = match static_artifact_key(dream_module.metadata.source_identity, runtime.clone()) {
        Ok(key) => key,
        Err(error) => {
            let value = with_identity(
                base,
                &module_name,
                &loaded,
                None,
                json!({
                    "terminal": {
                        "kind": "key_rejected",
                        "stage": "artifact_key",
                    },
                    "declarations": Value::Null,
                    "object_reservation": Value::Null,
                    "actuals": Value::Null,
                    "slack": Value::Null,
                    "accounting_while_live": Value::Null,
                    "accounting_after_drop": Value::Null,
                    "failure_witness": Value::Null,
                    "validation": {
                        "shape": "valid",
                        "accounting_while_live": lifecycle_not_applicable("artifact key construction failed before artifact loading"),
                        "accounting_after_drop": lifecycle_not_applicable("artifact key construction failed before artifact loading"),
                    },
                    "failure": {
                        "stage": "artifact_key",
                        "detail": error.to_string(),
                    },
                }),
            );
            return Ok(ModuleRecord {
                source,
                module_name: Some(module_name),
                raw_sha256,
                artifact: None,
                terminal_kind: "key_rejected".to_owned(),
                failure_stage: Some("artifact_key".to_owned()),
                declarations_unavailable: Vec::new(),
                actuals_unavailable: Vec::new(),
                saturated: false,
                actuals: None,
                declarations: None,
                accounting_while_live: None,
                accounting_after_drop: None,
                value,
            });
        }
    };
    let observation = observe_text_artifact_budget(&dream_module, &key, bif_table, None);
    let artifact = observation.artifact.to_string();
    let projection = observation_json(&observation)?;
    let (terminal_kind, failure_stage) = terminal_identity(&observation.terminal);
    let declarations_unavailable = observation
        .declarations
        .as_ref()
        .map(declaration_unavailable)
        .unwrap_or_default();
    let actuals_unavailable = observation
        .actuals
        .as_ref()
        .map(|actuals| {
            actuals
                .unavailable_costs
                .iter()
                .map(|cost| unavailable_cost(*cost).to_owned())
                .collect()
        })
        .unwrap_or_default();
    let saturated = observation
        .accounting_while_live
        .iter()
        .chain(observation.accounting_after_drop.iter())
        .any(|accounting| accounting.saturated);
    let value = with_identity(base, &module_name, &loaded, Some(&artifact), projection);
    Ok(ModuleRecord {
        source,
        module_name: Some(module_name),
        raw_sha256,
        artifact: Some(artifact),
        terminal_kind: terminal_kind.to_owned(),
        failure_stage: failure_stage.map(str::to_owned),
        declarations_unavailable,
        actuals_unavailable,
        saturated,
        actuals: observation.actuals,
        declarations: observation.declarations,
        accounting_while_live: observation.accounting_while_live,
        accounting_after_drop: observation.accounting_after_drop,
        value,
    })
}

fn rejected_record(
    mut base: Value,
    source: SourceIdentity,
    raw_sha256: String,
    module_name: Option<String>,
    terminal_kind: &str,
    failure_stage: &str,
    detail: String,
) -> ModuleRecord {
    base["module_identity"] = Value::Null;
    base["artifact"] = Value::Null;
    base["projection"] = json!({
        "terminal": {
            "kind": terminal_kind,
            "stage": failure_stage,
        },
        "declarations": Value::Null,
        "object_reservation": Value::Null,
        "actuals": Value::Null,
        "slack": Value::Null,
        "accounting_while_live": Value::Null,
        "accounting_after_drop": Value::Null,
        "failure_witness": Value::Null,
        "validation": {
            "shape": "valid",
            "accounting_while_live": lifecycle_not_applicable("BEAM parsing failed before artifact loading"),
            "accounting_after_drop": lifecycle_not_applicable("BEAM parsing failed before artifact loading"),
        },
        "failure": {
            "stage": failure_stage,
            "detail": detail,
        },
    });
    ModuleRecord {
        source,
        module_name,
        raw_sha256,
        artifact: None,
        terminal_kind: terminal_kind.to_owned(),
        failure_stage: Some(failure_stage.to_owned()),
        declarations_unavailable: Vec::new(),
        actuals_unavailable: Vec::new(),
        saturated: false,
        actuals: None,
        declarations: None,
        accounting_while_live: None,
        accounting_after_drop: None,
        value: base,
    }
}

fn with_identity(
    mut base: Value,
    module_name: &str,
    loaded: &dreamvm_loader::LoadedModuleInfo,
    artifact: Option<&str>,
    projection: Value,
) -> Value {
    base["module_identity"] = json!({
        "module": module_name,
        "md5": hex(&loaded.md5),
        "on_load": loaded.on_load.as_ref().map(|mfa| json!({
            "module": mfa.module.as_str(),
            "function": mfa.function.as_str(),
            "arity": mfa.arity,
        })),
    });
    base["artifact"] = artifact.map_or(Value::Null, |value| Value::String(value.to_owned()));
    base["projection"] = projection;
    base
}

fn observation_json(observation: &TextArtifactBudgetObservation) -> Result<Value, String> {
    let validation = validate_observation(observation)?;
    let (terminal, failure) = match &observation.terminal {
        TextArtifactBudgetTerminal::Completed => (json!({ "kind": "completed" }), Value::Null),
        TextArtifactBudgetTerminal::NoDefinitions {
            rejected_entry_count,
        } => (
            json!({
                "kind": "no_definitions",
                "rejected_entry_count": rejected_entry_count,
            }),
            Value::Null,
        ),
        TextArtifactBudgetTerminal::Rejected(failure) => (
            json!({
                "kind": "diagnostic_rejected",
                "stage": failure_stage(failure.stage),
            }),
            json!({
                "stage": failure_stage(failure.stage),
                "detail": failure.detail,
            }),
        ),
    };
    Ok(json!({
        "terminal": terminal,
        "source_entry_count": observation.source_entry_count,
        "declarations": observation.declarations.as_ref().map(declarations_json),
        "object_reservation": observation.object_reservation.as_ref().map(object_reservation_json),
        "actuals": observation.actuals.as_ref().map(actuals_json),
        "slack": observation.slack.as_ref().map(slack_json),
        "accounting_while_live": observation.accounting_while_live.as_ref().map(accounting_json),
        "accounting_after_drop": observation.accounting_after_drop.as_ref().map(accounting_json),
        "failure_witness": observation.failure_witness.as_ref().map(failure_witness_json),
        "validation": validation,
        "failure": failure,
    }))
}

fn validate_declaration_cardinalities(
    source_entry_count: u64,
    declarations: TextArtifactBudgetDeclarations,
    require_source_join: bool,
) -> Result<Value, String> {
    let classified_source_entries = declarations
        .admitted_source_entry_count
        .checked_add(declarations.rejected_entry_count)
        .ok_or_else(|| "text-artifact source cardinality overflows u64".to_owned())?;
    if declarations.artifact_count != 1
        || declarations.definition_count == 0
        || declarations.recipe_count != declarations.definition_count
        || declarations.definition_count < declarations.admitted_source_entry_count
        || classified_source_entries != declarations.source_entry_count
        || (require_source_join && declarations.source_entry_count != source_entry_count)
        || (!require_source_join && declarations.source_entry_count == source_entry_count)
    {
        return Err(
            "text-artifact source, definition, and rejection cardinalities are incoherent"
                .to_owned(),
        );
    }
    Ok(json!({
        "availability": "exact",
        "artifact_count": declarations.artifact_count,
        "observed_source_entry_count": source_entry_count,
        "prepared_source_entry_count": declarations.source_entry_count,
        "admitted_source_entry_count": declarations.admitted_source_entry_count,
        "rejected_entry_count": declarations.rejected_entry_count,
        "definition_count": declarations.definition_count,
        "recipe_count": declarations.recipe_count,
        "source_join": if require_source_join { "exact" } else { "rejected_mismatch" },
    }))
}

fn cardinalities_unavailable(source_entry_count: u64, reason: &str) -> Value {
    json!({
        "availability": "unavailable",
        "source_entry_count": source_entry_count,
        "reason": reason,
    })
}

fn validate_object_reservation(
    reservation: TextArtifactObjectReservationObservation,
) -> Result<Value, String> {
    let exact = reservation.exact_serialized_bytes;
    if reservation.allocation_attempted_after_exact_size && exact.is_none() {
        return Err("object reservation attempted allocation without an exact size".to_owned());
    }
    if reservation.allocation_attempted_before_exact_size && exact.is_some() {
        return Err(
            "object reservation mixed pre-reservation allocation with an exact size".to_owned(),
        );
    }
    match reservation.terminal {
        TextArtifactObjectReservationTerminal::Accepted => {
            let Some(exact) = exact else {
                return Err("accepted object reservation has no exact size".to_owned());
            };
            if exact == 0
                || reservation.allocation_attempted_before_exact_size
                || !reservation.allocation_attempted_after_exact_size
                || reservation
                    .diagnostic_limit_bytes
                    .is_some_and(|limit| limit < exact)
            {
                return Err("accepted object reservation has an incoherent disposition".to_owned());
            }
        }
        TextArtifactObjectReservationTerminal::RejectedByLimit => {
            let (Some(exact), Some(limit)) = (exact, reservation.diagnostic_limit_bytes) else {
                return Err("bounded object rejection lacks an exact size and limit".to_owned());
            };
            if exact == 0
                || limit >= exact
                || reservation.allocation_attempted_before_exact_size
                || reservation.allocation_attempted_after_exact_size
            {
                return Err("bounded object rejection has an incoherent disposition".to_owned());
            }
        }
        TextArtifactObjectReservationTerminal::AllocationFailed => {
            let Some(exact) = exact else {
                return Err("object allocation failure has no exact size".to_owned());
            };
            if exact == 0
                || reservation.allocation_attempted_before_exact_size
                || !reservation.allocation_attempted_after_exact_size
                || reservation
                    .diagnostic_limit_bytes
                    .is_some_and(|limit| limit < exact)
            {
                return Err("object allocation failure has an incoherent disposition".to_owned());
            }
        }
        TextArtifactObjectReservationTerminal::ProtocolViolation => {}
    }
    Ok(json!({
        "availability": "exact",
        "terminal": match reservation.terminal {
            TextArtifactObjectReservationTerminal::Accepted => "accepted",
            TextArtifactObjectReservationTerminal::RejectedByLimit => "rejected_by_limit",
            TextArtifactObjectReservationTerminal::AllocationFailed => "allocation_failed",
            TextArtifactObjectReservationTerminal::ProtocolViolation => "protocol_violation",
        },
    }))
}

fn validate_map_actuals(
    map: TextArtifactMapBudgetObservation,
    target_page_size: u64,
    protection: TextArtifactMapProtection,
    map_name: &str,
) -> Result<(), String> {
    let content_and_internal = map
        .content_bytes
        .checked_add(map.internal_padding_bytes)
        .ok_or_else(|| format!("{map_name} logical-byte equation overflows"))?;
    let logical_and_tail = map
        .logical_bytes
        .checked_add(map.tail_padding_bytes)
        .ok_or_else(|| format!("{map_name} mapped-byte equation overflows"))?;
    if map.section_count == 0
        || map.content_bytes == 0
        || content_and_internal != map.logical_bytes
        || logical_and_tail != map.mapped_bytes
        || map.mapped_bytes == 0
        || !map.mapped_bytes.is_multiple_of(target_page_size)
        || map.protection != protection
    {
        return Err(format!("{map_name} physical byte equations are incoherent"));
    }
    Ok(())
}

fn validate_completed_actuals(
    declarations: TextArtifactBudgetDeclarations,
    reservation: TextArtifactObjectReservationObservation,
    actuals: TextArtifactBudgetActuals,
    require_reservation_join: bool,
) -> Result<Value, String> {
    if (require_reservation_join
        && reservation.exact_serialized_bytes != Some(actuals.object_bytes))
        || actuals.object_bytes == 0
        || actuals.definition_count != declarations.definition_count
        || actuals.definition_count == 0
        || actuals.relocation_field_bytes
            != actuals
                .relocation_count
                .checked_mul(4)
                .ok_or_else(|| "relocation field-byte equation overflows".to_owned())?
        || actuals.target_page_size == 0
        || !actuals.target_page_size.is_power_of_two()
    {
        return Err("completed terminal has incoherent object or definition actuals".to_owned());
    }
    validate_map_actuals(
        actuals.text,
        actuals.target_page_size,
        TextArtifactMapProtection::ReadExecute,
        "text map",
    )?;
    if let Some(material) = actuals.material {
        validate_map_actuals(
            material,
            actuals.target_page_size,
            TextArtifactMapProtection::ReadOnly,
            "material map",
        )?;
    }
    if (actuals.material_count == 0) != actuals.material.is_none() {
        return Err("material inventory and material-map presence disagree".to_owned());
    }
    let material_logical = actuals.material.map_or(0, |map| map.logical_bytes);
    let material_mapped = actuals.material.map_or(0, |map| map.mapped_bytes);
    let material_content = actuals.material.map_or(0, |map| map.content_bytes);
    let logical_bytes = actuals
        .text
        .logical_bytes
        .checked_add(material_logical)
        .ok_or_else(|| "total logical bytes overflow".to_owned())?;
    let mapped_bytes = actuals
        .text
        .mapped_bytes
        .checked_add(material_mapped)
        .ok_or_else(|| "total mapped bytes overflow".to_owned())?;
    let content_bytes = actuals
        .text
        .content_bytes
        .checked_add(material_content)
        .ok_or_else(|| "total content bytes overflow".to_owned())?;
    let padding_bytes = mapped_bytes
        .checked_sub(content_bytes)
        .ok_or_else(|| "total padding bytes underflow".to_owned())?;
    let section_count = u64::from(actuals.text.section_count)
        .checked_add(u64::from(
            actuals.material.map_or(0, |map| map.section_count),
        ))
        .ok_or_else(|| "section count overflows".to_owned())?;
    let retained_schema_bytes = [
        actuals.metadata.section_inventory_bytes,
        actuals.metadata.definition_inventory_bytes,
        actuals.metadata.material_inventory_bytes,
        actuals.metadata.relocation_inventory_bytes,
        actuals.metadata.schema_owner_bytes,
    ]
    .into_iter()
    .try_fold(0_u64, |total, value| total.checked_add(value))
    .ok_or_else(|| "retained schema bytes overflow".to_owned())?;
    let retained_heap_bytes = [
        actuals.metadata.canonical_descriptor_bytes,
        actuals.metadata.canonical_key_bytes,
        retained_schema_bytes,
        actuals.metadata.concrete_owner_bytes,
    ]
    .into_iter()
    .try_fold(0_u64, |total, value| total.checked_add(value))
    .ok_or_else(|| "retained heap bytes overflow".to_owned())?;
    let retained_requested_bytes = mapped_bytes
        .checked_add(retained_heap_bytes)
        .ok_or_else(|| "retained requested bytes overflow".to_owned())?;
    let build_peak = actuals
        .object_bytes
        .checked_add(actuals.p1_build_scratch_peak_bytes)
        .ok_or_else(|| "P1 build peak overflows".to_owned())?;
    let transient_peak = build_peak.max(actuals.p2_seal_scratch_peak_bytes);
    if actuals.logical_bytes != logical_bytes
        || actuals.mapped_bytes != mapped_bytes
        || actuals.padding_bytes != padding_bytes
        || actuals.section_count != section_count
        || actuals.material_payload_bytes != material_content
        || actuals.metadata.retained_schema_bytes != retained_schema_bytes
        || actuals.metadata.retained_heap_bytes != retained_heap_bytes
        || actuals.retained_requested_bytes != retained_requested_bytes
        || actuals.transient_peak_bytes != transient_peak
        || !actuals.section_alignments_verified
        || !actuals.seal_completed
        || actuals.maximum_requested_alignment != actuals.maximum_verified_alignment
        || actuals.maximum_requested_alignment.is_none()
        || actuals
            .maximum_requested_alignment
            .is_some_and(|alignment| alignment > actuals.target_page_size)
        || actuals.cache != TextArtifactCacheDisposition::CoherentX86_64
        || actuals.pipeline != TextArtifactPipelineDisposition::ProcessWideSynchronized
        || actuals.source_map != TextArtifactSourceMapDisposition::AbsentForProduct
        || actuals.platform_unwind != TextArtifactPlatformUnwindDisposition::NotRegisteredForProduct
        || actuals.metadata.source_map_bytes != 0
        || actuals.metadata.platform_unwind_bytes != 0
        || actuals.unavailable_costs != TEXT_ARTIFACT_UNAVAILABLE_COSTS
    {
        return Err("completed terminal has incoherent P2 physical facts".to_owned());
    }
    Ok(json!({
        "availability": "exact",
        "definition_count": actuals.definition_count,
        "material_count": actuals.material_count,
        "relocation_count": actuals.relocation_count,
        "map_count": 1 + u64::from(actuals.material.is_some()),
        "mapped_bytes": actuals.mapped_bytes,
        "retained_requested_bytes": actuals.retained_requested_bytes,
        "transient_peak_bytes": actuals.transient_peak_bytes,
    }))
}

fn expected_declared_slack(
    declaration: TextArtifactBudgetDeclaredBytes,
    actual: u64,
    dimension: &str,
) -> Result<TextArtifactBudgetDeclaredBytes, String> {
    match declaration {
        TextArtifactBudgetDeclaredBytes::Exact(declared) => declared
            .checked_sub(actual)
            .map(TextArtifactBudgetDeclaredBytes::Exact)
            .ok_or_else(|| format!("actual {dimension} exceeds its prepared declaration")),
        TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection => {
            Ok(TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection)
        }
    }
}

fn expected_budget_slack(
    declarations: TextArtifactBudgetDeclarations,
    actuals: TextArtifactBudgetActuals,
) -> Result<TextArtifactBudgetSlack, String> {
    Ok(TextArtifactBudgetSlack {
        object_bytes: expected_declared_slack(
            declarations.object_bytes,
            actuals.object_bytes,
            "object bytes",
        )?,
        text_mapped_bytes: expected_declared_slack(
            declarations.text_mapped_bytes,
            actuals.text.mapped_bytes,
            "text mapped bytes",
        )?,
        material_mapped_bytes: expected_declared_slack(
            declarations.material_mapped_bytes,
            actuals.material.map_or(0, |material| material.mapped_bytes),
            "material mapped bytes",
        )?,
        sealed_metadata_bytes: expected_declared_slack(
            declarations.sealed_metadata_bytes,
            actuals.metadata.retained_heap_bytes,
            "sealed metadata bytes",
        )?,
        retained_requested_bytes: expected_declared_slack(
            declarations.retained_requested_bytes,
            actuals.retained_requested_bytes,
            "retained requested bytes",
        )?,
        transient_build_bytes: expected_declared_slack(
            declarations.transient_build_bytes,
            actuals.transient_peak_bytes,
            "transient build bytes",
        )?,
    })
}

fn validate_budget_slack(
    declarations: TextArtifactBudgetDeclarations,
    actuals: TextArtifactBudgetActuals,
    slack: TextArtifactBudgetSlack,
) -> Result<(), String> {
    if slack != expected_budget_slack(declarations, actuals)? {
        return Err(
            "completed text-artifact slack differs from exact declaration minus actual equations"
                .to_owned(),
        );
    }
    Ok(())
}

fn validate_observation(observation: &TextArtifactBudgetObservation) -> Result<Value, String> {
    let invalid = |detail: &str| {
        Err(format!(
            "text-artifact observation `{}` is incoherent: {detail}",
            observation.artifact
        ))
    };
    match &observation.terminal {
        TextArtifactBudgetTerminal::Completed => {
            let (Some(declarations), Some(reservation), Some(actuals), Some(slack)) = (
                observation.declarations,
                observation.object_reservation,
                observation.actuals,
                observation.slack,
            ) else {
                return invalid(
                    "completed terminal lacks declarations, reservation, actuals, or slack",
                );
            };
            if observation.failure_witness.is_some() {
                return invalid("completed terminal carries a failure witness");
            }
            let (Some(while_live), Some(after_drop)) = (
                observation.accounting_while_live,
                observation.accounting_after_drop,
            ) else {
                return invalid("completed terminal lacks both lifecycle boundaries");
            };
            let cardinalities = validate_declaration_cardinalities(
                observation.source_entry_count,
                declarations,
                true,
            )?;
            let reservation_validation = validate_object_reservation(reservation)?;
            if reservation.terminal != TextArtifactObjectReservationTerminal::Accepted {
                return invalid("completed terminal has an incoherent object reservation");
            }
            let map_count = 1_u64
                .checked_add(u64::from(actuals.material.is_some()))
                .ok_or_else(|| "text-artifact live map count overflows u64".to_owned())?;
            let actuals_validation =
                validate_completed_actuals(declarations, reservation, actuals, true)?;
            validate_budget_slack(declarations, actuals, slack)?;
            validate_completed_lifecycle_boundary(while_live, actuals, false, "while_live")?;
            validate_completed_lifecycle_boundary(after_drop, actuals, true, "after_drop")?;
            Ok(json!({
                "shape": "valid",
                "cardinalities": cardinalities,
                "object_reservation": reservation_validation,
                "physical_actuals": actuals_validation,
                "accounting_while_live": validate_lifecycle_boundary(
                    while_live,
                    0,
                    0,
                    1,
                    map_count,
                    actuals.mapped_bytes,
                    "while_live",
                )?,
                "accounting_after_drop": validate_lifecycle_boundary(
                    after_drop,
                    0,
                    0,
                    0,
                    0,
                    0,
                    "after_drop",
                )?,
                "lifecycle_transition": validate_completed_lifecycle_transition(
                    while_live,
                    after_drop,
                    map_count,
                    actuals.mapped_bytes,
                )?,
            }))
        }
        TextArtifactBudgetTerminal::NoDefinitions {
            rejected_entry_count,
        } => {
            if observation.declarations.is_some()
                || observation.object_reservation.is_some()
                || observation.actuals.is_some()
                || observation.slack.is_some()
                || observation.accounting_while_live.is_some()
                || observation.accounting_after_drop.is_some()
                || observation.failure_witness.is_some()
            {
                return invalid("no-definitions terminal carries build or lifecycle values");
            }
            if *rejected_entry_count != observation.source_entry_count {
                return invalid("no-definitions rejected count differs from source entries");
            }
            Ok(json!({
                "shape": "valid",
                "cardinalities": {
                    "availability": "exact",
                    "source_entry_count": observation.source_entry_count,
                    "admitted_source_entry_count": 0,
                    "rejected_entry_count": rejected_entry_count,
                    "definition_count": 0,
                },
                "accounting_while_live": lifecycle_not_applicable("no artifact load was attempted"),
                "accounting_after_drop": lifecycle_not_applicable("no artifact owner was created"),
            }))
        }
        TextArtifactBudgetTerminal::Rejected(failure) => {
            let declarations_expected = matches!(
                failure.stage,
                TextArtifactBudgetFailureStage::ObjectEmission
                    | TextArtifactBudgetFailureStage::ObjectOutputReservation
                    | TextArtifactBudgetFailureStage::P1Load
                    | TextArtifactBudgetFailureStage::P2Seal
                    | TextArtifactBudgetFailureStage::ObservationJoin
            );
            if declarations_expected != observation.declarations.is_some() {
                return invalid("rejection stage and declaration availability disagree");
            }
            let early_join_mismatch = failure.stage
                == TextArtifactBudgetFailureStage::ObservationJoin
                && observation.object_reservation.is_none()
                && observation.accounting_after_drop.is_none();
            let cardinalities = observation.declarations.map_or_else(
                || {
                    Ok(cardinalities_unavailable(
                        observation.source_entry_count,
                        "the terminal precedes complete prepared-build declarations",
                    ))
                },
                |declarations| {
                    validate_declaration_cardinalities(
                        observation.source_entry_count,
                        declarations,
                        !early_join_mismatch,
                    )
                },
            )?;
            let reservation_validation = observation.object_reservation.map_or_else(
                || Ok(json!({ "availability": "not_applicable" })),
                validate_object_reservation,
            )?;
            match failure.stage {
                TextArtifactBudgetFailureStage::KeyValidation
                | TextArtifactBudgetFailureStage::Planning
                | TextArtifactBudgetFailureStage::ConsumerProjection
                | TextArtifactBudgetFailureStage::Preparation
                | TextArtifactBudgetFailureStage::ObjectEmission => {
                    if observation.object_reservation.is_some()
                        || observation.actuals.is_some()
                        || observation.slack.is_some()
                        || observation.accounting_while_live.is_some()
                        || observation.accounting_after_drop.is_some()
                        || observation.failure_witness.is_some()
                    {
                        return invalid("pre-loader rejection carries loader evidence");
                    }
                    Ok(json!({
                        "shape": "valid",
                        "cardinalities": cardinalities,
                        "object_reservation": reservation_validation,
                        "accounting_while_live": lifecycle_not_applicable("rejection occurred before the loader boundary"),
                        "accounting_after_drop": lifecycle_not_applicable("rejection occurred before the loader boundary"),
                    }))
                }
                TextArtifactBudgetFailureStage::ObjectOutputReservation => {
                    if !observation.object_reservation.is_some_and(|reservation| {
                        reservation.terminal != TextArtifactObjectReservationTerminal::Accepted
                    }) || observation.actuals.is_some()
                        || observation.slack.is_some()
                        || observation.accounting_while_live.is_some()
                        || observation.accounting_after_drop.is_some()
                        || observation.failure_witness.is_some()
                    {
                        return invalid("object-reservation rejection has incoherent evidence");
                    }
                    Ok(json!({
                        "shape": "valid",
                        "cardinalities": cardinalities,
                        "object_reservation": reservation_validation,
                        "accounting_while_live": lifecycle_not_applicable("object reservation rejected before the loader boundary"),
                        "accounting_after_drop": lifecycle_not_applicable("object reservation rejected before the loader boundary"),
                    }))
                }
                TextArtifactBudgetFailureStage::P1Load | TextArtifactBudgetFailureStage::P2Seal => {
                    let (Some(reservation), Some(after_drop), Some(witness)) = (
                        observation.object_reservation,
                        observation.accounting_after_drop,
                        observation.failure_witness,
                    ) else {
                        return invalid(
                            "loader rejection lacks reservation, accounting, or witness",
                        );
                    };
                    if reservation.terminal != TextArtifactObjectReservationTerminal::Accepted
                        || observation.actuals.is_some()
                        || observation.slack.is_some()
                        || observation.accounting_while_live.is_some()
                    {
                        return invalid("loader rejection has incoherent optional evidence");
                    }
                    let after_drop = validate_rejected_lifecycle(
                        after_drop,
                        failure.stage,
                        reservation,
                        witness,
                    )?;
                    Ok(json!({
                        "shape": "valid",
                        "cardinalities": cardinalities,
                        "object_reservation": reservation_validation,
                        "accounting_while_live": lifecycle_not_applicable("a rejected loader exposes no live artifact owner"),
                        "accounting_after_drop": after_drop,
                    }))
                }
                TextArtifactBudgetFailureStage::ObservationJoin => {
                    if early_join_mismatch {
                        if observation.actuals.is_some()
                            || observation.slack.is_some()
                            || observation.accounting_while_live.is_some()
                            || observation.failure_witness.is_some()
                        {
                            return invalid("early observation join carries loader evidence");
                        }
                        return Ok(json!({
                            "shape": "valid",
                            "cardinalities": cardinalities,
                            "object_reservation": reservation_validation,
                            "accounting_while_live": lifecycle_not_applicable("observation join rejected before the loader boundary"),
                            "accounting_after_drop": lifecycle_not_applicable("observation join rejected before the loader boundary"),
                        }));
                    }
                    let (Some(reservation), Some(actuals), Some(while_live), Some(after_drop)) = (
                        observation.object_reservation,
                        observation.actuals,
                        observation.accounting_while_live,
                        observation.accounting_after_drop,
                    ) else {
                        return invalid("late observation join lacks completed loader evidence");
                    };
                    if reservation.terminal != TextArtifactObjectReservationTerminal::Accepted
                        || observation.slack.is_some()
                        || observation.failure_witness.is_some()
                    {
                        return invalid("late observation join has incoherent optional evidence");
                    }
                    let declarations = observation
                        .declarations
                        .expect("validated observation join has declarations");
                    let physical_actuals =
                        validate_completed_actuals(declarations, reservation, actuals, false)?;
                    let reservation_joined =
                        reservation.exact_serialized_bytes == Some(actuals.object_bytes);
                    let slack_joined = expected_budget_slack(declarations, actuals).is_ok();
                    if reservation_joined && slack_joined {
                        return invalid("late observation join carries no failed exact equation");
                    }
                    validate_completed_lifecycle_boundary(
                        while_live,
                        actuals,
                        false,
                        "late_join_while_live",
                    )?;
                    validate_completed_lifecycle_boundary(
                        after_drop,
                        actuals,
                        true,
                        "late_join_after_drop",
                    )?;
                    let map_count = 1 + u64::from(actuals.material.is_some());
                    Ok(json!({
                        "shape": "valid",
                        "cardinalities": cardinalities,
                        "object_reservation": reservation_validation,
                        "physical_actuals": physical_actuals,
                        "accounting_while_live": validate_lifecycle_boundary(
                            while_live,
                            0,
                            0,
                            1,
                            map_count,
                            actuals.mapped_bytes,
                            "late_join_while_live",
                        )?,
                        "accounting_after_drop": validate_lifecycle_boundary(
                            after_drop,
                            0,
                            0,
                            0,
                            0,
                            0,
                            "late_join_after_drop",
                        )?,
                        "lifecycle_transition": validate_completed_lifecycle_transition(
                            while_live,
                            after_drop,
                            map_count,
                            actuals.mapped_bytes,
                        )?,
                    }))
                }
            }
        }
    }
}

fn validate_completed_lifecycle_boundary(
    accounting: TextArtifactAccountingObservation,
    actuals: TextArtifactBudgetActuals,
    after_drop: bool,
    boundary: &str,
) -> Result<(), String> {
    if accounting.saturated {
        return Ok(());
    }
    let map_count = 1 + u64::from(actuals.material.is_some());
    let expected = TextArtifactAccountingObservation {
        load_attempts: 1,
        build_failures: 0,
        successful_loads: 1,
        drafts_constructed: 1,
        object_bytes_received: actuals.object_bytes,
        object_bytes_retired: actuals.object_bytes,
        scratch_owners_received: 2,
        scratch_owners_retired: 2,
        maps_created: map_count,
        mapped_bytes_created: actuals.mapped_bytes,
        relocation_writes: actuals.relocation_count,
        final_owner_drops: u64::from(after_drop),
        proven_map_drop_completions: if after_drop { map_count } else { 0 },
        proven_mapped_bytes_retired: if after_drop { actuals.mapped_bytes } else { 0 },
        unconfirmed_map_reclaims: 0,
        unconfirmed_mapped_bytes: 0,
        contained_dependency_unwinds: 0,
        saturated: false,
    };
    if accounting != expected {
        return Err(format!(
            "completed text-artifact lifecycle `{boundary}` is not one exact load pass"
        ));
    }
    Ok(())
}

fn validate_failure_map_extent(
    extent: TextArtifactFailureMapExtent,
    map_name: &str,
) -> Result<(), String> {
    let logical_bytes = extent
        .content_bytes
        .checked_add(extent.internal_padding_bytes)
        .ok_or_else(|| format!("{map_name} failure-witness logical extent overflows"))?;
    let mapped_bytes = extent
        .logical_bytes
        .checked_add(extent.tail_padding_bytes)
        .ok_or_else(|| format!("{map_name} failure-witness mapped extent overflows"))?;
    if extent.content_bytes == 0
        || extent.logical_bytes != logical_bytes
        || extent.mapped_bytes != mapped_bytes
        || extent.mapped_bytes == 0
        || extent.section_count == 0
    {
        return Err(format!(
            "{map_name} failure-witness physical extents are incoherent"
        ));
    }
    Ok(())
}

fn failure_map_totals(
    text: Option<TextArtifactFailureMapExtent>,
    material: Option<TextArtifactFailureMapExtent>,
) -> Result<(u64, u64), String> {
    if material.is_some() && text.is_none() {
        return Err("material failure witness exists without a text map".to_owned());
    }
    if let Some(text) = text {
        validate_failure_map_extent(text, "text map")?;
    }
    if let Some(material) = material {
        validate_failure_map_extent(material, "material map")?;
    }
    let map_count = u64::from(text.is_some())
        .checked_add(u64::from(material.is_some()))
        .ok_or_else(|| "failure-witness map count overflows".to_owned())?;
    let mapped_bytes = text
        .map_or(0, |map| map.mapped_bytes)
        .checked_add(material.map_or(0, |map| map.mapped_bytes))
        .ok_or_else(|| "failure-witness mapped bytes overflow".to_owned())?;
    Ok((map_count, mapped_bytes))
}

fn validate_rejected_lifecycle(
    accounting: TextArtifactAccountingObservation,
    stage: TextArtifactBudgetFailureStage,
    reservation: TextArtifactObjectReservationObservation,
    witness: TextArtifactBudgetFailureWitness,
) -> Result<Value, String> {
    let (object_bytes, map_count, mapped_bytes, relocation_writes, lifecycle) =
        match (stage, witness) {
            (
                TextArtifactBudgetFailureStage::P1Load,
                TextArtifactBudgetFailureWitness::P1Load(TextArtifactP1FailureWitness {
                    object_bytes,
                    text,
                    material,
                    applied_relocation_count,
                }),
            ) => {
                let (map_count, mapped_bytes) = failure_map_totals(text, material)?;
                if map_count == 0 && applied_relocation_count != 0 {
                    return Err(
                        "P1 failure witness records relocation writes without a text map"
                            .to_owned(),
                    );
                }
                (
                    object_bytes,
                    map_count,
                    mapped_bytes,
                    applied_relocation_count,
                    (1, 0, 0, 1, 0),
                )
            }
            (
                TextArtifactBudgetFailureStage::P2Seal,
                TextArtifactBudgetFailureWitness::P2Seal(TextArtifactP2FailureWitness {
                    object_bytes,
                    text,
                    material,
                    planned_relocation_count,
                }),
            ) => {
                let (map_count, mapped_bytes) = failure_map_totals(Some(text), material)?;
                (
                    object_bytes,
                    map_count,
                    mapped_bytes,
                    planned_relocation_count,
                    (0, 1, 1, 2, 1),
                )
            }
            _ => {
                return Err("loader failure stage and typed physical witness disagree".to_owned());
            }
        };
    if reservation.exact_serialized_bytes != Some(object_bytes) {
        return Err("loader failure witness differs from the exact object reservation".to_owned());
    }
    let conservation =
        validate_lifecycle_boundary(accounting, 0, 0, 0, 0, 0, "rejected_after_drop")?;
    if accounting.saturated {
        return Ok(conservation);
    }
    let (build_failures, successful_loads, drafts_constructed, scratch_owners, owner_drops) =
        lifecycle;
    let terminal_map_count = accounting
        .proven_map_drop_completions
        .checked_add(accounting.unconfirmed_map_reclaims);
    let terminal_mapped_bytes = accounting
        .proven_mapped_bytes_retired
        .checked_add(accounting.unconfirmed_mapped_bytes);
    let proven_terminal_shape = (accounting.proven_map_drop_completions == 0)
        == (accounting.proven_mapped_bytes_retired == 0);
    let unconfirmed_terminal_shape =
        (accounting.unconfirmed_map_reclaims == 0) == (accounting.unconfirmed_mapped_bytes == 0);
    if accounting.load_attempts != 1
        || accounting.build_failures != build_failures
        || accounting.successful_loads != successful_loads
        || accounting.drafts_constructed != drafts_constructed
        || accounting.object_bytes_received != object_bytes
        || accounting.object_bytes_retired != object_bytes
        || accounting.scratch_owners_received != scratch_owners
        || accounting.scratch_owners_retired != scratch_owners
        || accounting.maps_created != map_count
        || accounting.mapped_bytes_created != mapped_bytes
        || accounting.relocation_writes != relocation_writes
        || accounting.final_owner_drops != owner_drops
        || terminal_map_count != Some(map_count)
        || terminal_mapped_bytes != Some(mapped_bytes)
        || !proven_terminal_shape
        || !unconfirmed_terminal_shape
        || accounting.contained_dependency_unwinds != accounting.unconfirmed_map_reclaims
    {
        return Err("rejected text-artifact lifecycle is not one exact load pass".to_owned());
    }
    Ok(json!({
        "availability": "exact",
        "one_pass_terminal": failure_stage(stage),
        "load_attempts": 1,
        "successful_loads": successful_loads,
        "build_failures": build_failures,
        "drafts_constructed": drafts_constructed,
        "object_bytes_received": object_bytes,
        "object_bytes_retired": object_bytes,
        "scratch_owners_received": scratch_owners,
        "scratch_owners_retired": scratch_owners,
        "maps_created": map_count,
        "mapped_bytes_created": mapped_bytes,
        "relocation_writes": relocation_writes,
        "final_owner_drops": owner_drops,
        "terminal_map_count": terminal_map_count,
        "terminal_mapped_bytes": terminal_mapped_bytes,
        "contained_dependency_unwinds": accounting.contained_dependency_unwinds,
        "unconfirmed_map_reclaims": accounting.unconfirmed_map_reclaims,
        "terminal_conservation": conservation,
    }))
}

fn validate_monotonic_transition(
    before: TextArtifactAccountingObservation,
    after: TextArtifactAccountingObservation,
) -> Result<(), String> {
    macro_rules! require_monotonic {
        ($($field:ident),+ $(,)?) => {
            if $(after.$field < before.$field)||+ {
                return Err("text-artifact lifecycle counter decreased between boundaries".to_owned());
            }
        };
    }
    require_monotonic!(
        load_attempts,
        build_failures,
        successful_loads,
        drafts_constructed,
        object_bytes_received,
        object_bytes_retired,
        scratch_owners_received,
        scratch_owners_retired,
        maps_created,
        mapped_bytes_created,
        relocation_writes,
        final_owner_drops,
        proven_map_drop_completions,
        proven_mapped_bytes_retired,
        unconfirmed_map_reclaims,
        unconfirmed_mapped_bytes,
        contained_dependency_unwinds,
    );
    if before.saturated && !after.saturated {
        return Err("text-artifact lifecycle saturation cleared between boundaries".to_owned());
    }
    Ok(())
}

fn validate_completed_lifecycle_transition(
    while_live: TextArtifactAccountingObservation,
    after_drop: TextArtifactAccountingObservation,
    map_count: u64,
    mapped_bytes: u64,
) -> Result<Value, String> {
    validate_monotonic_transition(while_live, after_drop)?;
    if while_live.saturated || after_drop.saturated {
        return Ok(json!({
            "availability": "unavailable",
            "reason": "one or both lifecycle boundaries saturated",
        }));
    }
    let stable = while_live.load_attempts == after_drop.load_attempts
        && while_live.build_failures == after_drop.build_failures
        && while_live.successful_loads == after_drop.successful_loads
        && while_live.drafts_constructed == after_drop.drafts_constructed
        && while_live.object_bytes_received == after_drop.object_bytes_received
        && while_live.object_bytes_retired == after_drop.object_bytes_retired
        && while_live.scratch_owners_received == after_drop.scratch_owners_received
        && while_live.scratch_owners_retired == after_drop.scratch_owners_retired
        && while_live.maps_created == after_drop.maps_created
        && while_live.mapped_bytes_created == after_drop.mapped_bytes_created
        && while_live.relocation_writes == after_drop.relocation_writes;
    let owner_drop_delta = after_drop
        .final_owner_drops
        .checked_sub(while_live.final_owner_drops);
    let before_map_terminals = while_live
        .proven_map_drop_completions
        .checked_add(while_live.unconfirmed_map_reclaims);
    let after_map_terminals = after_drop
        .proven_map_drop_completions
        .checked_add(after_drop.unconfirmed_map_reclaims);
    let map_terminal_delta = after_map_terminals
        .zip(before_map_terminals)
        .and_then(|(after, before)| after.checked_sub(before));
    let before_byte_terminals = while_live
        .proven_mapped_bytes_retired
        .checked_add(while_live.unconfirmed_mapped_bytes);
    let after_byte_terminals = after_drop
        .proven_mapped_bytes_retired
        .checked_add(after_drop.unconfirmed_mapped_bytes);
    let mapped_byte_terminal_delta = after_byte_terminals
        .zip(before_byte_terminals)
        .and_then(|(after, before)| after.checked_sub(before));
    let unconfirmed_delta = after_drop
        .unconfirmed_map_reclaims
        .checked_sub(while_live.unconfirmed_map_reclaims);
    let unwind_delta = after_drop
        .contained_dependency_unwinds
        .checked_sub(while_live.contained_dependency_unwinds);
    if !stable
        || owner_drop_delta != Some(1)
        || map_terminal_delta != Some(map_count)
        || mapped_byte_terminal_delta != Some(mapped_bytes)
        || unwind_delta != unconfirmed_delta
    {
        return Err(
            "completed text-artifact lifecycle changes outside final owner/map retirement"
                .to_owned(),
        );
    }
    Ok(json!({
        "availability": "exact",
        "nonterminal_counters_stable": stable,
        "final_owner_drop_delta": owner_drop_delta,
        "map_terminal_delta": map_terminal_delta,
        "mapped_byte_terminal_delta": mapped_byte_terminal_delta,
        "contained_unwind_delta": unwind_delta,
        "unconfirmed_map_delta": unconfirmed_delta,
    }))
}

fn validate_lifecycle_boundary(
    accounting: TextArtifactAccountingObservation,
    live_object_bytes: u64,
    live_scratch_owners: u64,
    live_owners: u64,
    live_maps: u64,
    live_mapped_bytes: u64,
    boundary: &str,
) -> Result<Value, String> {
    let load = accounting.load_terminals_conserve();
    let objects = accounting.object_terminals_conserve(live_object_bytes);
    let scratch = accounting.scratch_terminals_conserve(live_scratch_owners);
    let owners = accounting.final_owner_terminals_conserve(live_owners);
    let maps = accounting.map_terminals_conserve(live_maps, live_mapped_bytes);
    if accounting.saturated {
        return Ok(json!({
            "availability": "inconclusive",
            "reason": "lifecycle accounting saturated",
            "expected_live_object_bytes": live_object_bytes,
            "expected_live_scratch_owners": live_scratch_owners,
            "expected_live_owners": live_owners,
            "expected_live_maps": live_maps,
            "expected_live_mapped_bytes": live_mapped_bytes,
        }));
    }
    if !load || !objects || !scratch || !owners || !maps {
        return Err(format!(
            "text-artifact lifecycle `{boundary}` does not conserve: load={load}, objects={objects}, scratch={scratch}, owners={owners}, maps={maps}"
        ));
    }
    Ok(json!({
        "availability": "exact",
        "load_terminals_conserve": load,
        "object_terminals_conserve": objects,
        "scratch_terminals_conserve": scratch,
        "final_owner_terminals_conserve": owners,
        "map_terminals_conserve": maps,
        "expected_live_object_bytes": live_object_bytes,
        "expected_live_scratch_owners": live_scratch_owners,
        "expected_live_owners": live_owners,
        "expected_live_maps": live_maps,
        "expected_live_mapped_bytes": live_mapped_bytes,
    }))
}

fn lifecycle_not_applicable(reason: &str) -> Value {
    json!({
        "availability": "not_applicable",
        "reason": reason,
    })
}

fn declarations_json(declarations: &TextArtifactBudgetDeclarations) -> Value {
    json!({
        "artifact_count": declarations.artifact_count,
        "source_entry_count": declarations.source_entry_count,
        "admitted_source_entry_count": declarations.admitted_source_entry_count,
        "definition_count": declarations.definition_count,
        "rejected_entry_count": declarations.rejected_entry_count,
        "local_binding_count": declarations.local_binding_count,
        "recipe_count": declarations.recipe_count,
        "recipe_member_count": declarations.recipe_member_count,
        "canonical_key_bytes": declared_bytes_json(declarations.canonical_key_bytes),
        "identity_heap_payload_bytes": declared_bytes_json(declarations.identity_heap_payload_bytes),
        "object_bytes": declared_bytes_json(declarations.object_bytes),
        "text_mapped_bytes": declared_bytes_json(declarations.text_mapped_bytes),
        "material_mapped_bytes": declared_bytes_json(declarations.material_mapped_bytes),
        "sealed_metadata_bytes": declared_bytes_json(declarations.sealed_metadata_bytes),
        "retained_requested_bytes": declared_bytes_json(declarations.retained_requested_bytes),
        "transient_build_bytes": declared_bytes_json(declarations.transient_build_bytes),
    })
}

fn declared_bytes_json(bytes: TextArtifactBudgetDeclaredBytes) -> Value {
    match bytes {
        TextArtifactBudgetDeclaredBytes::Exact(bytes) => json!({
            "availability": "exact",
            "bytes": bytes,
        }),
        TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection => json!({
            "availability": "unavailable_before_object_inspection",
        }),
    }
}

fn object_reservation_json(reservation: &TextArtifactObjectReservationObservation) -> Value {
    json!({
        "exact_serialized_bytes": reservation.exact_serialized_bytes,
        "diagnostic_limit_bytes": reservation.diagnostic_limit_bytes,
        "allocation_attempted_before_exact_size": reservation.allocation_attempted_before_exact_size,
        "allocation_attempted_after_exact_size": reservation.allocation_attempted_after_exact_size,
        "terminal": match reservation.terminal {
            TextArtifactObjectReservationTerminal::Accepted => "accepted",
            TextArtifactObjectReservationTerminal::RejectedByLimit => "rejected_by_limit",
            TextArtifactObjectReservationTerminal::AllocationFailed => "allocation_failed",
            TextArtifactObjectReservationTerminal::ProtocolViolation => "protocol_violation",
        },
    })
}

fn map_json(map: &TextArtifactMapBudgetObservation) -> Value {
    json!({
        "content_bytes": map.content_bytes,
        "logical_bytes": map.logical_bytes,
        "mapped_bytes": map.mapped_bytes,
        "internal_padding_bytes": map.internal_padding_bytes,
        "tail_padding_bytes": map.tail_padding_bytes,
        "section_count": map.section_count,
        "protection": map_protection(map.protection),
    })
}

fn failure_map_extent_json(extent: &TextArtifactFailureMapExtent) -> Value {
    json!({
        "content_bytes": extent.content_bytes,
        "logical_bytes": extent.logical_bytes,
        "mapped_bytes": extent.mapped_bytes,
        "internal_padding_bytes": extent.internal_padding_bytes,
        "tail_padding_bytes": extent.tail_padding_bytes,
        "section_count": extent.section_count,
    })
}

fn failure_witness_json(witness: &TextArtifactBudgetFailureWitness) -> Value {
    match witness {
        TextArtifactBudgetFailureWitness::P1Load(witness) => json!({
            "stage": "p1_load",
            "object_bytes": witness.object_bytes,
            "text": witness.text.as_ref().map(failure_map_extent_json),
            "material": witness.material.as_ref().map(failure_map_extent_json),
            "applied_relocation_count": witness.applied_relocation_count,
        }),
        TextArtifactBudgetFailureWitness::P2Seal(witness) => json!({
            "stage": "p2_seal",
            "object_bytes": witness.object_bytes,
            "text": failure_map_extent_json(&witness.text),
            "material": witness.material.as_ref().map(failure_map_extent_json),
            "planned_relocation_count": witness.planned_relocation_count,
        }),
    }
}

fn metadata_json(metadata: &TextArtifactMetadataBudgetObservation) -> Value {
    json!({
        "canonical_descriptor_bytes": metadata.canonical_descriptor_bytes,
        "canonical_key_bytes": metadata.canonical_key_bytes,
        "section_inventory_bytes": metadata.section_inventory_bytes,
        "definition_inventory_bytes": metadata.definition_inventory_bytes,
        "material_inventory_bytes": metadata.material_inventory_bytes,
        "relocation_inventory_bytes": metadata.relocation_inventory_bytes,
        "schema_owner_bytes": metadata.schema_owner_bytes,
        "concrete_owner_bytes": metadata.concrete_owner_bytes,
        "retained_schema_bytes": metadata.retained_schema_bytes,
        "retained_heap_bytes": metadata.retained_heap_bytes,
        "source_map_bytes": metadata.source_map_bytes,
        "platform_unwind_bytes": metadata.platform_unwind_bytes,
    })
}

fn actuals_json(actuals: &TextArtifactBudgetActuals) -> Value {
    json!({
        "object_bytes": actuals.object_bytes,
        "definition_count": actuals.definition_count,
        "material_count": actuals.material_count,
        "relocation_count": actuals.relocation_count,
        "text": map_json(&actuals.text),
        "material": actuals.material.as_ref().map(map_json),
        "logical_bytes": actuals.logical_bytes,
        "mapped_bytes": actuals.mapped_bytes,
        "padding_bytes": actuals.padding_bytes,
        "metadata": metadata_json(&actuals.metadata),
        "retained_requested_bytes": actuals.retained_requested_bytes,
        "material_payload_bytes": actuals.material_payload_bytes,
        "relocation_field_bytes": actuals.relocation_field_bytes,
        "p1_build_scratch_peak_bytes": actuals.p1_build_scratch_peak_bytes,
        "p2_seal_scratch_peak_bytes": actuals.p2_seal_scratch_peak_bytes,
        "transient_peak_bytes": actuals.transient_peak_bytes,
        "physical_contract": {
            "target_page_size": actuals.target_page_size,
            "section_count": actuals.section_count,
            "maximum_requested_alignment": actuals.maximum_requested_alignment,
            "maximum_verified_alignment": actuals.maximum_verified_alignment,
            "section_alignments_verified": actuals.section_alignments_verified,
            "seal": if actuals.seal_completed { "completed" } else { "incomplete" },
            "cache": cache_disposition(actuals.cache),
            "pipeline": pipeline_disposition(actuals.pipeline),
            "source_map": source_map_disposition(actuals.source_map),
            "platform_unwind": platform_unwind_disposition(actuals.platform_unwind),
        },
        "unavailable_costs": actuals.unavailable_costs.iter().map(|cost| unavailable_cost(*cost)).collect::<Vec<_>>(),
    })
}

const fn map_protection(protection: TextArtifactMapProtection) -> &'static str {
    match protection {
        TextArtifactMapProtection::ReadExecute => "read_execute",
        TextArtifactMapProtection::ReadOnly => "read_only",
    }
}

const fn cache_disposition(disposition: TextArtifactCacheDisposition) -> &'static str {
    match disposition {
        TextArtifactCacheDisposition::CoherentX86_64 => "coherent_x86_64",
    }
}

const fn pipeline_disposition(disposition: TextArtifactPipelineDisposition) -> &'static str {
    match disposition {
        TextArtifactPipelineDisposition::ProcessWideSynchronized => "process_wide_synchronized",
    }
}

const fn source_map_disposition(disposition: TextArtifactSourceMapDisposition) -> &'static str {
    match disposition {
        TextArtifactSourceMapDisposition::AbsentForProduct => "absent_for_product",
    }
}

const fn platform_unwind_disposition(
    disposition: TextArtifactPlatformUnwindDisposition,
) -> &'static str {
    match disposition {
        TextArtifactPlatformUnwindDisposition::NotRegisteredForProduct => {
            "not_registered_for_product"
        }
    }
}

fn slack_json(slack: &TextArtifactBudgetSlack) -> Value {
    json!({
        "object_bytes": declared_bytes_json(slack.object_bytes),
        "text_mapped_bytes": declared_bytes_json(slack.text_mapped_bytes),
        "material_mapped_bytes": declared_bytes_json(slack.material_mapped_bytes),
        "sealed_metadata_bytes": declared_bytes_json(slack.sealed_metadata_bytes),
        "retained_requested_bytes": declared_bytes_json(slack.retained_requested_bytes),
        "transient_build_bytes": declared_bytes_json(slack.transient_build_bytes),
    })
}

fn accounting_json(accounting: &TextArtifactAccountingObservation) -> Value {
    json!({
        "load_attempts": accounting.load_attempts,
        "build_failures": accounting.build_failures,
        "successful_loads": accounting.successful_loads,
        "drafts_constructed": accounting.drafts_constructed,
        "object_bytes_received": accounting.object_bytes_received,
        "object_bytes_retired": accounting.object_bytes_retired,
        "scratch_owners_received": accounting.scratch_owners_received,
        "scratch_owners_retired": accounting.scratch_owners_retired,
        "maps_created": accounting.maps_created,
        "mapped_bytes_created": accounting.mapped_bytes_created,
        "relocation_writes": accounting.relocation_writes,
        "final_owner_drops": accounting.final_owner_drops,
        "proven_map_drop_completions": accounting.proven_map_drop_completions,
        "proven_mapped_bytes_retired": accounting.proven_mapped_bytes_retired,
        "unconfirmed_map_reclaims": accounting.unconfirmed_map_reclaims,
        "unconfirmed_mapped_bytes": accounting.unconfirmed_mapped_bytes,
        "contained_dependency_unwinds": accounting.contained_dependency_unwinds,
        "saturated": accounting.saturated,
    })
}

fn terminal_identity(
    terminal: &TextArtifactBudgetTerminal,
) -> (&'static str, Option<&'static str>) {
    match terminal {
        TextArtifactBudgetTerminal::Completed => ("completed", None),
        TextArtifactBudgetTerminal::NoDefinitions { .. } => ("no_definitions", None),
        TextArtifactBudgetTerminal::Rejected(failure) => {
            ("diagnostic_rejected", Some(failure_stage(failure.stage)))
        }
    }
}

const fn failure_stage(stage: TextArtifactBudgetFailureStage) -> &'static str {
    match stage {
        TextArtifactBudgetFailureStage::KeyValidation => "key_validation",
        TextArtifactBudgetFailureStage::Planning => "planning",
        TextArtifactBudgetFailureStage::ConsumerProjection => "consumer_projection",
        TextArtifactBudgetFailureStage::Preparation => "preparation",
        TextArtifactBudgetFailureStage::ObjectEmission => "object_emission",
        TextArtifactBudgetFailureStage::ObjectOutputReservation => "object_output_reservation",
        TextArtifactBudgetFailureStage::P1Load => "p1_load",
        TextArtifactBudgetFailureStage::P2Seal => "p2_seal",
        TextArtifactBudgetFailureStage::ObservationJoin => "observation_join",
    }
}

fn declaration_unavailable(declarations: &TextArtifactBudgetDeclarations) -> Vec<String> {
    [
        ("canonical_key_bytes", declarations.canonical_key_bytes),
        (
            "identity_heap_payload_bytes",
            declarations.identity_heap_payload_bytes,
        ),
        ("object_bytes", declarations.object_bytes),
        ("text_mapped_bytes", declarations.text_mapped_bytes),
        ("material_mapped_bytes", declarations.material_mapped_bytes),
        ("sealed_metadata_bytes", declarations.sealed_metadata_bytes),
        (
            "retained_requested_bytes",
            declarations.retained_requested_bytes,
        ),
        ("transient_build_bytes", declarations.transient_build_bytes),
    ]
    .into_iter()
    .filter(|(_, value)| {
        matches!(
            value,
            TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection
        )
    })
    .map(|(name, _)| name.to_owned())
    .collect()
}

const fn unavailable_cost(cost: TextArtifactUnavailableCost) -> &'static str {
    match cost {
        TextArtifactUnavailableCost::ResidentSet => "resident_set",
        TextArtifactUnavailableCost::PageTables => "page_tables",
        TextArtifactUnavailableCost::AllocatorMetadata => "allocator_metadata",
        TextArtifactUnavailableCost::KernelMetadata => "kernel_metadata",
        TextArtifactUnavailableCost::ParserContainerAllocations => "parser_container_allocations",
        TextArtifactUnavailableCost::SealContainerCapacity => "seal_container_capacity",
        TextArtifactUnavailableCost::ReferenceCountHeader => "reference_count_header",
        TextArtifactUnavailableCost::SharedObserverAllocation => "shared_observer_allocation",
    }
}

#[derive(Debug, Default)]
struct Aggregate {
    population_entries: u64,
    keyed_entries: u64,
    terminals: BTreeMap<String, u64>,
    failure_stages: BTreeMap<String, u64>,
    metrics: BTreeMap<String, Vec<u64>>,
    declarations_unavailable: BTreeSet<String>,
    actuals_unavailable: BTreeSet<String>,
    saturated: bool,
    lifecycle_while_live: LifecycleAggregate,
    lifecycle_after_drop: LifecycleAggregate,
}

impl Aggregate {
    fn add(&mut self, record: &ModuleRecord) -> Result<(), String> {
        self.population_entries = checked_add(self.population_entries, 1)?;
        if record.artifact.is_some() {
            self.keyed_entries = checked_add(self.keyed_entries, 1)?;
        }
        increment(&mut self.terminals, &record.terminal_kind)?;
        if let Some(stage) = &record.failure_stage {
            increment(&mut self.failure_stages, stage)?;
        }
        self.declarations_unavailable
            .extend(record.declarations_unavailable.iter().cloned());
        self.actuals_unavailable
            .extend(record.actuals_unavailable.iter().cloned());
        self.saturated |= record.saturated;
        let (live_owners, live_maps, live_mapped_bytes) = if record.accounting_while_live.is_some()
        {
            let actuals = record.actuals.ok_or_else(|| {
                "live lifecycle accounting has no corresponding artifact actuals".to_owned()
            })?;
            (
                1,
                1_u64
                    .checked_add(u64::from(actuals.material.is_some()))
                    .ok_or_else(|| "aggregate live map count overflows u64".to_owned())?,
                actuals.mapped_bytes,
            )
        } else {
            (0, 0, 0)
        };
        self.lifecycle_while_live.add(
            record.accounting_while_live,
            0,
            0,
            live_owners,
            live_maps,
            live_mapped_bytes,
        )?;
        self.lifecycle_after_drop
            .add(record.accounting_after_drop, 0, 0, 0, 0, 0)?;
        if let Some(declarations) = &record.declarations {
            self.metric("source_entry_count", declarations.source_entry_count);
            self.metric("definition_count", declarations.definition_count);
            self.metric("rejected_entry_count", declarations.rejected_entry_count);
            self.metric("local_binding_count", declarations.local_binding_count);
            self.metric("recipe_count", declarations.recipe_count);
            self.metric("recipe_member_count", declarations.recipe_member_count);
            self.declared_metric("canonical_key_bytes", declarations.canonical_key_bytes);
            self.declared_metric(
                "identity_heap_payload_bytes",
                declarations.identity_heap_payload_bytes,
            );
        }
        if let Some(actuals) = &record.actuals {
            self.metric("object_bytes", actuals.object_bytes);
            self.metric("text_mapped_bytes", actuals.text.mapped_bytes);
            self.metric(
                "material_mapped_bytes",
                actuals.material.map_or(0, |material| material.mapped_bytes),
            );
            self.metric("logical_bytes", actuals.logical_bytes);
            self.metric("mapped_bytes", actuals.mapped_bytes);
            self.metric("padding_bytes", actuals.padding_bytes);
            self.metric(
                "sealed_metadata_bytes",
                actuals.metadata.retained_heap_bytes,
            );
            self.metric("retained_requested_bytes", actuals.retained_requested_bytes);
            self.metric("material_payload_bytes", actuals.material_payload_bytes);
            self.metric("relocation_field_bytes", actuals.relocation_field_bytes);
            self.metric(
                "p1_build_scratch_peak_bytes",
                actuals.p1_build_scratch_peak_bytes,
            );
            self.metric(
                "p2_seal_scratch_peak_bytes",
                actuals.p2_seal_scratch_peak_bytes,
            );
            self.metric("transient_peak_bytes", actuals.transient_peak_bytes);
        }
        Ok(())
    }

    fn metric(&mut self, name: &str, value: u64) {
        self.metrics.entry(name.to_owned()).or_default().push(value);
    }

    fn declared_metric(&mut self, name: &str, value: TextArtifactBudgetDeclaredBytes) {
        if let TextArtifactBudgetDeclaredBytes::Exact(value) = value {
            self.metric(name, value);
        }
    }

    fn json(self) -> Result<Value, String> {
        let metrics = self
            .metrics
            .into_iter()
            .map(|(name, values)| Ok((name, metric_summary(values)?)))
            .collect::<Result<serde_json::Map<_, _>, String>>()?;
        Ok(json!({
            "population_entries": self.population_entries,
            "artifact_key_entries": self.keyed_entries,
            "terminal_counts": self.terminals,
            "failure_stage_counts": self.failure_stages,
            "metrics": metrics,
            "unavailable": {
                "prebuild_declarations": self.declarations_unavailable,
                "actual_costs": self.actuals_unavailable,
            },
            "accounting_saturated": self.saturated,
            "lifecycle": {
                "while_live": self.lifecycle_while_live.json("while_live")?,
                "after_drop": self.lifecycle_after_drop.json("after_drop")?,
            },
        }))
    }
}

#[derive(Debug, Default)]
struct LifecycleAggregate {
    rows_with_accounting: u64,
    rows_without_accounting: u64,
    saturated_rows: u64,
    totals: TextArtifactAccountingObservation,
    expected_live_object_bytes: u64,
    expected_live_scratch_owners: u64,
    expected_live_owners: u64,
    expected_live_maps: u64,
    expected_live_mapped_bytes: u64,
    unavailable: bool,
}

impl LifecycleAggregate {
    fn add(
        &mut self,
        accounting: Option<TextArtifactAccountingObservation>,
        live_object_bytes: u64,
        live_scratch_owners: u64,
        live_owners: u64,
        live_maps: u64,
        live_mapped_bytes: u64,
    ) -> Result<(), String> {
        let Some(accounting) = accounting else {
            self.rows_without_accounting = checked_add(self.rows_without_accounting, 1)?;
            return Ok(());
        };
        self.rows_with_accounting = checked_add(self.rows_with_accounting, 1)?;
        if accounting.saturated {
            self.saturated_rows = checked_add(self.saturated_rows, 1)?;
            self.unavailable = true;
            return Ok(());
        }
        if self.unavailable {
            return Ok(());
        }
        add_accounting(&mut self.totals, accounting)?;
        self.expected_live_object_bytes =
            checked_add(self.expected_live_object_bytes, live_object_bytes)?;
        self.expected_live_scratch_owners =
            checked_add(self.expected_live_scratch_owners, live_scratch_owners)?;
        self.expected_live_owners = checked_add(self.expected_live_owners, live_owners)?;
        self.expected_live_maps = checked_add(self.expected_live_maps, live_maps)?;
        self.expected_live_mapped_bytes =
            checked_add(self.expected_live_mapped_bytes, live_mapped_bytes)?;
        Ok(())
    }

    fn json(self, boundary: &str) -> Result<Value, String> {
        if self.unavailable {
            return Ok(json!({
                "rows_with_accounting": self.rows_with_accounting,
                "rows_without_accounting": self.rows_without_accounting,
                "saturated_rows": self.saturated_rows,
                "totals": {
                    "availability": "unavailable",
                    "reason": "one or more lifecycle snapshots saturated",
                },
                "conservation": {
                    "availability": "inconclusive",
                    "reason": "one or more lifecycle snapshots saturated",
                },
            }));
        }
        let load = self.totals.load_terminals_conserve();
        let objects = self
            .totals
            .object_terminals_conserve(self.expected_live_object_bytes);
        let scratch = self
            .totals
            .scratch_terminals_conserve(self.expected_live_scratch_owners);
        let owners = self
            .totals
            .final_owner_terminals_conserve(self.expected_live_owners);
        let maps = self
            .totals
            .map_terminals_conserve(self.expected_live_maps, self.expected_live_mapped_bytes);
        if !load || !objects || !scratch || !owners || !maps {
            return Err(format!(
                "aggregate lifecycle `{boundary}` does not conserve: load={load}, objects={objects}, scratch={scratch}, owners={owners}, maps={maps}"
            ));
        }
        Ok(json!({
            "rows_with_accounting": self.rows_with_accounting,
            "rows_without_accounting": self.rows_without_accounting,
            "saturated_rows": self.saturated_rows,
            "totals": {
                "availability": "exact",
                "values": accounting_json(&self.totals),
            },
            "conservation": {
                "availability": "exact",
                "load_terminals_conserve": load,
                "object_terminals_conserve": objects,
                "scratch_terminals_conserve": scratch,
                "final_owner_terminals_conserve": owners,
                "map_terminals_conserve": maps,
                "expected_live_object_bytes": self.expected_live_object_bytes,
                "expected_live_scratch_owners": self.expected_live_scratch_owners,
                "expected_live_owners": self.expected_live_owners,
                "expected_live_maps": self.expected_live_maps,
                "expected_live_mapped_bytes": self.expected_live_mapped_bytes,
            },
        }))
    }
}

fn add_accounting(
    total: &mut TextArtifactAccountingObservation,
    value: TextArtifactAccountingObservation,
) -> Result<(), String> {
    macro_rules! add_field {
        ($field:ident) => {
            total.$field = checked_add(total.$field, value.$field)?;
        };
    }
    add_field!(load_attempts);
    add_field!(build_failures);
    add_field!(successful_loads);
    add_field!(drafts_constructed);
    add_field!(object_bytes_received);
    add_field!(object_bytes_retired);
    add_field!(scratch_owners_received);
    add_field!(scratch_owners_retired);
    add_field!(maps_created);
    add_field!(mapped_bytes_created);
    add_field!(relocation_writes);
    add_field!(final_owner_drops);
    add_field!(proven_map_drop_completions);
    add_field!(proven_mapped_bytes_retired);
    add_field!(unconfirmed_map_reclaims);
    add_field!(unconfirmed_mapped_bytes);
    add_field!(contained_dependency_unwinds);
    total.saturated = false;
    Ok(())
}

fn aggregate_records(
    records: &[ModuleRecord],
    measurement: MeasurementAvailability,
) -> Result<Value, String> {
    let mut load_order = Aggregate::default();
    let mut unique_keys = Aggregate::default();
    let mut seen_keys = BTreeSet::new();
    let mut retained_requested_bytes = 0_u64;
    let mut conservative_peak_bytes = 0_u64;
    let mut phase_ledger = Vec::new();
    let mut non_artifact_rows = Vec::new();
    let mut incomplete_candidates = Vec::new();
    let mut envelope_complete = true;
    if let MeasurementAvailability::Unavailable {
        reason_code,
        reason,
    } = measurement
    {
        incomplete_candidates.push(json!({
            "scope": "measurement_basis",
            "reason_code": reason_code,
            "reason": reason,
        }));
        envelope_complete = false;
    }
    for record in records {
        load_order.add(record)?;
        let Some(artifact) = &record.artifact else {
            non_artifact_rows.push(json!({
                "artifact": Value::Null,
                "source": record.source.json(),
                "raw_beam_sha256": record.raw_sha256,
                "terminal": record.terminal_kind,
                "failure_stage": record.failure_stage,
                "disposition": "not_applicable",
                "reason": "the module did not produce a persistent native artifact key",
            }));
            continue;
        };
        if !seen_keys.insert(artifact.clone()) {
            continue;
        }
        unique_keys.add(record)?;
        if record.terminal_kind == "no_definitions" {
            non_artifact_rows.push(json!({
                "artifact": artifact,
                "terminal": "no_definitions",
                "disposition": "not_applicable",
                "reason": "the module produced no native artifact definition",
            }));
            continue;
        }
        let Some(actuals) = record.actuals else {
            incomplete_candidates.push(json!({
                "artifact": artifact,
                "terminal": record.terminal_kind,
                "failure_stage": record.failure_stage,
                "reason": "required unique artifact candidate has no exact P1/P2 actuals",
            }));
            envelope_complete = false;
            continue;
        };
        if record.saturated {
            incomplete_candidates.push(json!({
                "artifact": artifact,
                "terminal": record.terminal_kind,
                "failure_stage": record.failure_stage,
                "reason": "required unique artifact candidate has saturated lifecycle accounting",
            }));
            envelope_complete = false;
            continue;
        }
        if !envelope_complete {
            incomplete_candidates.push(json!({
                "artifact": artifact,
                "terminal": record.terminal_kind,
                "failure_stage": record.failure_stage,
                "reason": "a prior unique candidate made the retained predecessor extent unavailable",
            }));
            continue;
        }
        let before_retained_requested_bytes = retained_requested_bytes;
        let with_current_retained = checked_add(
            before_retained_requested_bytes,
            actuals.retained_requested_bytes,
        )?;
        let candidate_conservative_peak_bytes =
            checked_add(with_current_retained, actuals.transient_peak_bytes)?;
        conservative_peak_bytes = conservative_peak_bytes.max(candidate_conservative_peak_bytes);
        retained_requested_bytes = with_current_retained;
        phase_ledger.push(json!({
            "artifact": artifact,
            "before_retained_requested_bytes": before_retained_requested_bytes,
            "current_retained_requested_bytes": actuals.retained_requested_bytes,
            "current_transient_peak_bytes": actuals.transient_peak_bytes,
            "conservative_coexistence_peak_bytes": candidate_conservative_peak_bytes,
            "after_retained_requested_bytes": retained_requested_bytes,
        }));
    }
    let high_water = if incomplete_candidates.is_empty() {
        json!({
            "availability": "exact_conservative_envelope",
            "basis": "checked prior retained plus current retained owners and mappings plus the current P1/P2 transient peak; all are conservatively treated as coexisting",
            "phase_ledger": phase_ledger,
            "non_artifact_rows": non_artifact_rows,
            "peak_total_requested_bytes": conservative_peak_bytes,
            "final_retained_requested_bytes": retained_requested_bytes,
        })
    } else {
        json!({
            "availability": "unavailable",
            "basis": "the checked conservative coexistence envelope requires exact actuals and unsaturated lifecycle accounting for every required unique artifact candidate",
            "reason": "one or more required unique artifact candidates lack complete exact evidence",
            "incomplete_candidates": incomplete_candidates,
            "completed_prefix_phase_ledger": phase_ledger,
            "non_artifact_rows": non_artifact_rows,
        })
    };
    Ok(json!({
        "load_order": load_order.json()?,
        "unique_artifact_keys": unique_keys.json()?,
        "unique_artifact_high_water": high_water,
    }))
}

fn increment(counts: &mut BTreeMap<String, u64>, name: &str) -> Result<(), String> {
    let value = counts.entry(name.to_owned()).or_default();
    *value = checked_add(*value, 1)?;
    Ok(())
}

fn metric_summary(mut values: Vec<u64>) -> Result<Value, String> {
    values.sort_unstable();
    let sum = values
        .iter()
        .try_fold(0_u64, |sum, value| checked_add(sum, *value))?;
    let count = u64::try_from(values.len())
        .map_err(|_| "metric population count does not fit u64".to_owned())?;
    Ok(json!({
        "count": count,
        "sum": sum,
        "max": values.last().copied(),
        "percentiles": {
            "method": "nearest_rank",
            "p50": nearest_rank(&values, 50)?,
            "p90": nearest_rank(&values, 90)?,
            "p95": nearest_rank(&values, 95)?,
            "p99": nearest_rank(&values, 99)?,
            "p100": nearest_rank(&values, 100)?,
        },
    }))
}

fn nearest_rank(values: &[u64], percentile: u64) -> Result<Option<u64>, String> {
    if !(1..=100).contains(&percentile) {
        return Err(format!(
            "nearest-rank percentile `{percentile}` is outside 1 through 100"
        ));
    }
    if values.is_empty() {
        return Ok(None);
    }
    let population = u128::try_from(values.len())
        .map_err(|_| "nearest-rank population does not fit u128".to_owned())?;
    let numerator = population
        .checked_mul(u128::from(percentile))
        .and_then(|value| value.checked_add(99))
        .ok_or_else(|| "nearest-rank numerator overflow".to_owned())?;
    let rank = numerator / 100;
    let index = usize::try_from(
        rank.checked_sub(1)
            .ok_or_else(|| "nearest-rank produced a zero rank".to_owned())?,
    )
    .map_err(|_| "nearest-rank index does not fit usize".to_owned())?;
    values
        .get(index)
        .copied()
        .map(Some)
        .ok_or_else(|| "nearest-rank index exceeds the metric population".to_owned())
}

fn checked_add(left: u64, right: u64) -> Result<u64, String> {
    left.checked_add(right)
        .ok_or_else(|| "native text corpus aggregate overflow".to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::{Cursor, Write};

    use dreamvm_jit_cranelift::native_text_corpus_diagnostic::NativeTextCorpusRustcIdentity;
    use dreamvm_jit_cranelift::native_text_corpus_diagnostic::TextArtifactBudgetFailure;
    use dreamvm_jit_cranelift::{
        emit_static_module_artifact, static_artifact_key, static_bif_abi_fingerprint,
    };
    use dreamvm_native_code::{RuntimeIdentity, helper_abi_fingerprint};
    use tempfile::TempDir;
    use zip::write::FileOptions;

    use super::*;

    struct TestCorpus {
        _directory: TempDir,
        options: CorpusOptions,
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

    fn transcript_bytes(module: &str, bytes: &[u8]) -> Vec<u8> {
        let events = [
            json!({
                "target": "dreamvm_code_server::load",
                "fields": {
                    "message": "module resolved",
                    "module": module,
                    "source": "embedded_archive",
                    "bytes": bytes.len(),
                }
            }),
            json!({
                "target": "dreamvm_code_server::load",
                "fields": {
                    "message": "module prepared",
                    "module": module,
                    "admission": "not_considered",
                }
            }),
            json!({
                "target": "dreamvm_code_server::load",
                "fields": {
                    "message": "module generation published",
                    "module": module,
                    "outcome": "loaded",
                }
            }),
        ];
        let mut bytes = events
            .iter()
            .map(|event| serde_json::to_string(event).expect("event JSON"))
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes();
        bytes.push(b'\n');
        bytes
    }

    fn test_corpus() -> TestCorpus {
        let directory = tempfile::tempdir().expect("temporary directory");
        let runtime_archive = directory.path().join("runtime.zip");
        let application_archive = directory.path().join("application.zip");
        let transcript = directory.path().join("load.jsonl");
        let manifest = directory.path().join("reference.manifest");
        let beam_root = directory.path().join("root");
        let beam_list = directory.path().join("population.list");
        let listed = directory.path().join("listed");
        let output = directory.path().join("corpus.json");
        fs::create_dir_all(beam_root.join("duplicates")).expect("BEAM root");
        fs::create_dir_all(&listed).expect("listed root");

        let arith = dreamvm_test_fixtures::fixture_bytes("arith");
        let d1c_stub = dreamvm_test_fixtures::fixture_bytes("d1c_stub");
        let sieve = dreamvm_test_fixtures::fixture_bytes("sieve");
        let runtime_bytes = zip_bytes(&[]);
        fs::write(&runtime_archive, &runtime_bytes).expect("runtime archive");
        fs::write(
            &application_archive,
            zip_bytes(&[("sample-1/ebin/arith.beam", arith)]),
        )
        .expect("application archive");
        fs::write(&transcript, transcript_bytes("arith", arith)).expect("load transcript");
        fs::write(beam_root.join("duplicates/arith.beam"), arith).expect("duplicate fixture");
        fs::write(beam_root.join("d1c_stub.beam"), d1c_stub).expect("no-definition fixture");
        fs::write(listed.join("sieve.beam"), sieve).expect("listed fixture");
        fs::write(&beam_list, b"listed/sieve.beam\n").expect("BEAM list");

        let bifs = inventory_bif_table();
        let runtime = RuntimeIdentity {
            otp_release: "29".to_owned(),
            runtime_profile: "native-text-corpus-test".to_owned(),
            runtime_archives: BTreeMap::from([("otp".to_owned(), fingerprint(&runtime_bytes))]),
            features: BTreeSet::from(["fixture".to_owned()]),
            capabilities: BTreeSet::from(["native-text-corpus".to_owned()]),
            helper_abi: helper_abi_fingerprint(),
            bif_abi: static_bif_abi_fingerprint(&bifs).expect("BIF ABI"),
        };
        let repr = dreamvm_loader::parse_beam(arith).expect("fixture parses");
        let module = lower_module(&repr, &bifs).expect("fixture lowers");
        let key = static_artifact_key(module.metadata.source_identity, runtime)
            .expect("reference artifact key");
        let artifact = emit_static_module_artifact(&module, &key, &bifs)
            .expect("reference artifact")
            .expect("arith has definitions");
        fs::write(&manifest, artifact.manifest().canonical_bytes()).expect("reference manifest");

        let args = vec![
            "--population".to_owned(),
            "small-fixture-corpus".to_owned(),
            "--transcript".to_owned(),
            transcript.display().to_string(),
            "--runtime-manifest".to_owned(),
            manifest.display().to_string(),
            "--runtime-archive".to_owned(),
            format!("otp={}", runtime_archive.display()),
            "--application-archive".to_owned(),
            format!("sample={}", application_archive.display()),
            "--beam-list".to_owned(),
            format!("listed={}", beam_list.display()),
            "--beam-root".to_owned(),
            format!("fixtures={}", beam_root.display()),
            "--output".to_owned(),
            output.display().to_string(),
        ];
        TestCorpus {
            options: CorpusOptions::parse(&args).expect("corpus options"),
            _directory: directory,
        }
    }

    fn exact_build_identity(source_dirty: bool) -> NativeTextCorpusBuildIdentity {
        NativeTextCorpusBuildIdentity::Exact(NativeTextCorpusExactBuildIdentity {
            source_revision: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            source_dirty,
            rustc: NativeTextCorpusRustcIdentity {
                release: "1.90.0".to_owned(),
                commit_hash: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
                host_triple: "x86_64-unknown-linux-gnu".to_owned(),
            },
            build_profile: "test".to_owned(),
            target_triple: "x86_64-unknown-linux-gnu".to_owned(),
            relevant_features: NativeTextCorpusFeatureBasis {
                unsafe_jit: false,
                execution_word_jit: false,
                unsafe_arena: false,
                term_heap_kernel_migration: false,
                native_text_corpus: true,
                test_observability: false,
                register_storage_tournament: false,
                code_lifetime_tournament: false,
                code_lifetime_tournament_loom: false,
            },
        })
    }

    fn test_provider() -> NativeTextCorpusProviderObservation {
        let corpus = test_corpus();
        let bifs = inventory_bif_table();
        let boot = resolve_boot_population(
            &BootPopulationInputs {
                transcript: corpus.options.transcript.clone(),
                runtime_manifest: corpus.options.runtime_manifest.clone(),
                archives: corpus.options.archives.clone(),
            },
            &bifs,
        )
        .expect("boot population");
        observe_native_text_corpus_provider(boot.manifest.key().dimensions().runtime.clone())
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn completed_arith_observation() -> TextArtifactBudgetObservation {
        let corpus = test_corpus();
        let bifs = inventory_bif_table();
        let boot = resolve_boot_population(
            &BootPopulationInputs {
                transcript: corpus.options.transcript.clone(),
                runtime_manifest: corpus.options.runtime_manifest.clone(),
                archives: corpus.options.archives.clone(),
            },
            &bifs,
        )
        .expect("boot population");
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
            .expect("fixture parses");
        let module = lower_module(&repr, &bifs).expect("fixture lowers");
        let key = static_artifact_key(
            module.metadata.source_identity,
            boot.manifest.key().dimensions().runtime.clone(),
        )
        .expect("artifact key");
        let observation = observe_text_artifact_budget(&module, &key, &bifs, None);
        assert!(matches!(
            observation.terminal,
            TextArtifactBudgetTerminal::Completed
        ));
        observation
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn assert_observation_mutation_rejected(
        baseline: &TextArtifactBudgetObservation,
        label: &str,
        mutate: impl FnOnce(&mut TextArtifactBudgetObservation),
    ) {
        let mut observation = baseline.clone();
        mutate(&mut observation);
        let error = match observation_json(&observation) {
            Ok(_) => panic!("{label} mutation was accepted"),
            Err(error) => error,
        };
        assert!(!error.is_empty(), "{label} returned an empty error");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn failure_extent(map: TextArtifactMapBudgetObservation) -> TextArtifactFailureMapExtent {
        TextArtifactFailureMapExtent {
            content_bytes: map.content_bytes,
            logical_bytes: map.logical_bytes,
            mapped_bytes: map.mapped_bytes,
            internal_padding_bytes: map.internal_padding_bytes,
            tail_padding_bytes: map.tail_padding_bytes,
            section_count: u64::from(map.section_count),
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn material_failure_extent(target_page_size: u64) -> TextArtifactFailureMapExtent {
        let content_bytes = 8;
        TextArtifactFailureMapExtent {
            content_bytes,
            logical_bytes: content_bytes,
            mapped_bytes: target_page_size,
            internal_padding_bytes: 0,
            tail_padding_bytes: target_page_size - content_bytes,
            section_count: 1,
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn rejected_loader_observation(
        baseline: &TextArtifactBudgetObservation,
        witness: TextArtifactBudgetFailureWitness,
    ) -> TextArtifactBudgetObservation {
        let reservation = baseline.object_reservation.expect("object reservation");
        let (stage, object_bytes, map_count, mapped_bytes, relocation_writes, lifecycle) =
            match witness {
                TextArtifactBudgetFailureWitness::P1Load(witness) => {
                    let (map_count, mapped_bytes) =
                        failure_map_totals(witness.text, witness.material)
                            .expect("coherent P1 witness");
                    (
                        TextArtifactBudgetFailureStage::P1Load,
                        witness.object_bytes,
                        map_count,
                        mapped_bytes,
                        witness.applied_relocation_count,
                        (1, 0, 0, 1, 0),
                    )
                }
                TextArtifactBudgetFailureWitness::P2Seal(witness) => {
                    let (map_count, mapped_bytes) =
                        failure_map_totals(Some(witness.text), witness.material)
                            .expect("coherent P2 witness");
                    (
                        TextArtifactBudgetFailureStage::P2Seal,
                        witness.object_bytes,
                        map_count,
                        mapped_bytes,
                        witness.planned_relocation_count,
                        (0, 1, 1, 2, 1),
                    )
                }
            };
        assert_eq!(reservation.exact_serialized_bytes, Some(object_bytes));
        let (build_failures, successful_loads, drafts_constructed, scratch_owners, owner_drops) =
            lifecycle;
        TextArtifactBudgetObservation {
            artifact: baseline.artifact,
            source_entry_count: baseline.source_entry_count,
            declarations: baseline.declarations,
            object_reservation: Some(reservation),
            actuals: None,
            slack: None,
            accounting_while_live: None,
            accounting_after_drop: Some(TextArtifactAccountingObservation {
                load_attempts: 1,
                build_failures,
                successful_loads,
                drafts_constructed,
                object_bytes_received: object_bytes,
                object_bytes_retired: object_bytes,
                scratch_owners_received: scratch_owners,
                scratch_owners_retired: scratch_owners,
                maps_created: map_count,
                mapped_bytes_created: mapped_bytes,
                relocation_writes,
                final_owner_drops: owner_drops,
                proven_map_drop_completions: map_count,
                proven_mapped_bytes_retired: mapped_bytes,
                unconfirmed_map_reclaims: 0,
                unconfirmed_mapped_bytes: 0,
                contained_dependency_unwinds: 0,
                saturated: false,
            }),
            failure_witness: Some(witness),
            terminal: TextArtifactBudgetTerminal::Rejected(TextArtifactBudgetFailure {
                stage,
                detail: "synthetic exact failure boundary".to_owned(),
            }),
        }
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    fn late_join_observation(
        baseline: &TextArtifactBudgetObservation,
    ) -> TextArtifactBudgetObservation {
        let mut observation = baseline.clone();
        let reservation = observation
            .object_reservation
            .as_mut()
            .expect("object reservation");
        reservation.exact_serialized_bytes = reservation
            .exact_serialized_bytes
            .and_then(|bytes| bytes.checked_add(1));
        observation.slack = None;
        observation.terminal = TextArtifactBudgetTerminal::Rejected(TextArtifactBudgetFailure {
            stage: TextArtifactBudgetFailureStage::ObservationJoin,
            detail: "exact object join mismatch".to_owned(),
        });
        observation
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn canonical_packet_is_deterministic_normalized_and_self_hashed() {
        let corpus = test_corpus();
        let first = build_corpus(&corpus.options).expect("first packet");
        let second = build_corpus(&corpus.options).expect("repeated packet");
        assert_eq!(first, second);
        assert_eq!(first["basis"], BASIS);
        assert_eq!(first["population_summary"]["module_inputs"], 4);
        assert_eq!(first["population_summary"]["exact_duplicate_groups"], 1);
        assert_eq!(first["modules"][0]["module_identity"]["module"], "arith");
        assert_eq!(
            first["modules"][1]["source"]["relative_path"],
            "d1c_stub.beam"
        );
        assert_eq!(
            first["modules"][1]["projection"]["terminal"]["kind"],
            "no_definitions"
        );
        assert_eq!(
            first["modules"][2]["source"]["relative_path"],
            "duplicates/arith.beam"
        );
        assert_eq!(
            first["modules"][3]["source"]["relative_path"],
            "listed/sieve.beam"
        );
        assert_eq!(first["provenance"]["beam_sources"][0]["kind"], "beam_root");
        assert_eq!(
            first["provenance"]["beam_sources"][0]["normalized_relative_paths"]["sha256"],
            fingerprint(b"d1c_stub.beam\nduplicates/arith.beam\n").to_string()
        );
        assert_eq!(first["provenance"]["beam_sources"][1]["kind"], "beam_list");
        assert_eq!(
            first["provenance"]["beam_sources"][1]["normalized_relative_paths"]["sha256"],
            fingerprint(b"listed/sieve.beam\n").to_string()
        );
        let provider = &first["provenance"]["native_provider"];
        assert_eq!(provider["dimensions"]["compiler"]["backend"], "cranelift");
        assert_eq!(provider["host_support"]["availability"], "supported");
        assert_eq!(
            first["modules"][0]["projection"]["actuals"]["physical_contract"]["target_page_size"],
            provider["target_page_size"]["value"]
        );
        assert_eq!(
            first["modules"][0]["projection"]["actuals"]["physical_contract"]["seal"],
            "completed"
        );
        assert_eq!(
            first["modules"][0]["projection"]["actuals"]["text"]["protection"],
            "read_execute"
        );
        let provider_fingerprint = provider["fingerprint_sha256"]
            .as_str()
            .expect("provider fingerprint")
            .to_owned();
        let mut unhashed_provider = provider.clone();
        unhashed_provider["fingerprint_sha256"] = Value::Null;
        assert_eq!(
            provider_fingerprint,
            fingerprint(
                &canonical_json_bytes(&unhashed_provider).expect("canonical provider JSON")
            )
            .to_string()
        );
        assert_eq!(
            first["modules"][0]["projection"]["validation"]["accounting_after_drop"]["map_terminals_conserve"],
            true
        );
        assert_eq!(
            first["modules"][0]["projection"]["validation"]["lifecycle_transition"]["final_owner_drop_delta"],
            1
        );
        assert_eq!(
            first["aggregates"]["load_order"]["lifecycle"]["after_drop"]["totals"]["values"]["load_attempts"],
            3
        );
        assert_eq!(
            first["aggregates"]["unique_artifact_keys"]["lifecycle"]["while_live"]["conservation"]
                ["expected_live_owners"],
            2
        );
        let input_basis = json!({
            "basis": BASIS,
            "schema_version": SCHEMA_VERSION,
            "population": first["population"],
            "provenance": first["provenance"],
        });
        assert_eq!(
            first["input_sha256"],
            fingerprint(&canonical_json_bytes(&input_basis).expect("input JSON")).to_string()
        );
        let packet_text = String::from_utf8(canonical_json_bytes(&first).expect("packet JSON"))
            .expect("packet UTF-8");
        assert!(!packet_text.contains(corpus._directory.path().to_str().expect("UTF-8 path")));

        let actual = first["content_sha256"]
            .as_str()
            .expect("content digest")
            .to_owned();
        let mut unhashed = first;
        unhashed["content_sha256"] = Value::Null;
        assert_eq!(
            actual,
            fingerprint(&canonical_json_bytes(&unhashed).expect("canonical JSON")).to_string()
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn small_packet_matches_committed_budget_golden() {
        let corpus = test_corpus();
        let packet = build_corpus(&corpus.options).expect("packet");
        let projection = json!({
            "population_summary": packet["population_summary"],
            "modules": packet["modules"].as_array().expect("modules").iter().map(|module| json!({
                "module": module["module_identity"]["module"],
                "source": module["source"],
                "terminal": module["projection"]["terminal"],
                "declarations": module["projection"]["declarations"].as_object().map(|declarations| json!({
                    "source_entry_count": declarations["source_entry_count"],
                    "admitted_source_entry_count": declarations["admitted_source_entry_count"],
                    "definition_count": declarations["definition_count"],
                    "rejected_entry_count": declarations["rejected_entry_count"],
                    "local_binding_count": declarations["local_binding_count"],
                    "recipe_member_count": declarations["recipe_member_count"],
                    "identity_heap_payload_bytes": declarations["identity_heap_payload_bytes"],
                    "object_bytes": declarations["object_bytes"],
                })),
                "actuals": module["projection"]["actuals"].as_object().map(|actuals| json!({
                    "object_bytes": actuals["object_bytes"],
                    "definition_count": actuals["definition_count"],
                    "material_count": actuals["material_count"],
                    "relocation_count": actuals["relocation_count"],
                    "text_mapped_bytes": actuals["text"]["mapped_bytes"],
                    "material_mapped_bytes": actuals["material"].as_object().map_or(0, |material| material["mapped_bytes"].as_u64().expect("mapped bytes")),
                    "retained_requested_bytes": actuals["retained_requested_bytes"],
                    "transient_peak_bytes": actuals["transient_peak_bytes"],
                })),
                "accounting_after_drop": module["projection"]["accounting_after_drop"].as_object().map(|accounting| json!({
                    "load_attempts": accounting["load_attempts"],
                    "successful_loads": accounting["successful_loads"],
                    "build_failures": accounting["build_failures"],
                    "drafts_constructed": accounting["drafts_constructed"],
                    "object_bytes_received": accounting["object_bytes_received"],
                    "object_bytes_retired": accounting["object_bytes_retired"],
                    "scratch_owners_received": accounting["scratch_owners_received"],
                    "scratch_owners_retired": accounting["scratch_owners_retired"],
                    "maps_created": accounting["maps_created"],
                    "mapped_bytes_created": accounting["mapped_bytes_created"],
                    "relocation_writes": accounting["relocation_writes"],
                    "final_owner_drops": accounting["final_owner_drops"],
                    "proven_map_drop_completions": accounting["proven_map_drop_completions"],
                    "proven_mapped_bytes_retired": accounting["proven_mapped_bytes_retired"],
                    "saturated": accounting["saturated"],
                })),
            })).collect::<Vec<_>>(),
            "duplicates": packet["duplicates"].as_array().expect("duplicates").iter().map(|duplicate| json!({
                "module": duplicate["module"],
                "occurrence_ordinals": duplicate["occurrences"].as_array().expect("occurrences").iter().map(|occurrence| occurrence["population_ordinal"].clone()).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "terminal_counts": packet["aggregates"]["load_order"]["terminal_counts"],
            "unique_artifact_high_water": packet["aggregates"]["unique_artifact_high_water"],
        });
        let expected: Value = serde_json::from_slice(include_bytes!(
            "../tests/goldens/native_text_corpus_small.json"
        ))
        .expect("golden JSON");
        assert_eq!(projection, expected);
    }

    #[cfg(not(all(target_arch = "x86_64", target_os = "linux", not(miri))))]
    #[test]
    fn unsupported_host_packet_is_hashed_and_has_no_cap() {
        let corpus = test_corpus();
        let packet = build_corpus(&corpus.options).expect("typed unavailable packet");
        assert_eq!(
            packet["provenance"]["native_provider"]["host_support"]["availability"],
            "unavailable"
        );
        assert_eq!(
            packet["provenance"]["native_provider"]["measurement_evidence"]["availability"],
            "unavailable"
        );
        let high_water = &packet["aggregates"]["unique_artifact_high_water"];
        assert_eq!(high_water["availability"], "unavailable");
        assert!(high_water.get("peak_total_requested_bytes").is_none());
        assert!(high_water.get("final_retained_requested_bytes").is_none());
        assert!(
            packet["modules"]
                .as_array()
                .expect("modules")
                .iter()
                .all(|module| module["projection"]["actuals"].is_null())
        );
        let digest = packet["content_sha256"]
            .as_str()
            .expect("content digest")
            .to_owned();
        let mut unhashed = packet;
        unhashed["content_sha256"] = Value::Null;
        assert_eq!(
            digest,
            fingerprint(&canonical_json_bytes(&unhashed).expect("canonical JSON")).to_string()
        );
    }

    #[test]
    fn build_identity_changes_provider_and_input_hashes() {
        let mut clean = test_provider();
        clean.build.identity = exact_build_identity(false);
        let mut dirty = clean.clone();
        dirty.build.identity = exact_build_identity(true);
        let clean_json = provider_json(&clean).expect("clean provider");
        let dirty_json = provider_json(&dirty).expect("dirty provider");
        assert_eq!(
            clean_json["measurement_build"]["identity"]["source"]["dirty"],
            false
        );
        assert_eq!(
            dirty_json["measurement_build"]["identity"]["source"]["dirty"],
            true
        );
        assert_ne!(
            clean_json["fingerprint_sha256"],
            dirty_json["fingerprint_sha256"]
        );
        assert_eq!(
            clean_json["measurement_build"]["identity"]["relevant_features"]
                .as_object()
                .expect("feature basis")
                .len(),
            9
        );
        let input_hash = |provider: Value| {
            fingerprint(
                &canonical_json_bytes(&json!({
                    "basis": BASIS,
                    "schema_version": SCHEMA_VERSION,
                    "native_provider": provider,
                }))
                .expect("input basis"),
            )
        };
        assert_ne!(input_hash(clean_json), input_hash(dirty_json));
    }

    #[test]
    fn unavailable_or_malicious_build_identity_fails_closed() {
        let mut unavailable = test_provider();
        unavailable.build.identity = NativeTextCorpusBuildIdentity::Unavailable {
            reason: NativeTextCorpusBuildIdentityUnavailableReason::MissingSourceRevision,
        };
        let provider = provider_json(&unavailable).expect("typed unavailable provider");
        assert_eq!(
            provider["measurement_build"]["identity"]["reason_code"],
            "missing_source_revision"
        );
        assert_eq!(
            provider["measurement_evidence"]["availability"],
            "unavailable"
        );
        let aggregate = aggregate_records(&[], measurement_availability(&unavailable))
            .expect("typed unavailable aggregate");
        let high_water = &aggregate["unique_artifact_high_water"];
        assert_eq!(high_water["availability"], "unavailable");
        assert!(high_water.get("peak_total_requested_bytes").is_none());
        assert!(high_water.get("final_retained_requested_bytes").is_none());

        let mut malicious = unavailable;
        malicious.build.identity = exact_build_identity(false);
        let secret = "private/path";
        let NativeTextCorpusBuildIdentity::Exact(identity) = &mut malicious.build.identity else {
            unreachable!("test installs exact identity");
        };
        identity.target_triple = secret.to_owned();
        let error = provider_json(&malicious).expect_err("path-like identity fails closed");
        assert!(error.contains("target triple is invalid"), "{error}");
        assert!(!error.contains(secret), "{error}");
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn lifecycle_and_cardinality_mutations_fail_closed() {
        let baseline = completed_arith_observation();
        observation_json(&baseline).expect("baseline observation");

        assert_observation_mutation_rejected(&baseline, "duplicate attempt", |observation| {
            observation
                .accounting_while_live
                .as_mut()
                .expect("live accounting")
                .load_attempts += 1;
        });
        assert_observation_mutation_rejected(&baseline, "duplicate success", |observation| {
            observation
                .accounting_after_drop
                .as_mut()
                .expect("drop accounting")
                .successful_loads += 1;
        });
        assert_observation_mutation_rejected(&baseline, "duplicate draft", |observation| {
            observation
                .accounting_after_drop
                .as_mut()
                .expect("drop accounting")
                .drafts_constructed += 1;
        });
        assert_observation_mutation_rejected(&baseline, "object imbalance", |observation| {
            observation
                .accounting_after_drop
                .as_mut()
                .expect("drop accounting")
                .object_bytes_retired -= 1;
        });
        assert_observation_mutation_rejected(&baseline, "scratch imbalance", |observation| {
            observation
                .accounting_after_drop
                .as_mut()
                .expect("drop accounting")
                .scratch_owners_retired -= 1;
        });
        assert_observation_mutation_rejected(&baseline, "missing rejection", |observation| {
            observation
                .declarations
                .as_mut()
                .expect("declarations")
                .rejected_entry_count -= 1;
        });
        assert_observation_mutation_rejected(&baseline, "excess rejection", |observation| {
            observation
                .declarations
                .as_mut()
                .expect("declarations")
                .rejected_entry_count += 1;
        });
        assert_observation_mutation_rejected(&baseline, "definition actual", |observation| {
            observation
                .actuals
                .as_mut()
                .expect("actuals")
                .definition_count += 1;
        });
        assert_observation_mutation_rejected(&baseline, "map accounting", |observation| {
            observation
                .accounting_after_drop
                .as_mut()
                .expect("drop accounting")
                .maps_created += 1;
        });
        assert_observation_mutation_rejected(&baseline, "terminal option", |observation| {
            observation.object_reservation = None;
        });

        macro_rules! assert_counter_is_monotonic {
            ($($field:ident),+ $(,)?) => {
                $(
                    let mut before = TextArtifactAccountingObservation::default();
                    before.$field = 1;
                    assert!(
                        validate_monotonic_transition(
                            before,
                            TextArtifactAccountingObservation::default(),
                        )
                        .is_err(),
                        "{} decrease was accepted",
                        stringify!($field),
                    );
                )+
            };
        }
        assert_counter_is_monotonic!(
            load_attempts,
            build_failures,
            successful_loads,
            drafts_constructed,
            object_bytes_received,
            object_bytes_retired,
            scratch_owners_received,
            scratch_owners_retired,
            maps_created,
            mapped_bytes_created,
            relocation_writes,
            final_owner_drops,
            proven_map_drop_completions,
            proven_mapped_bytes_retired,
            unconfirmed_map_reclaims,
            unconfirmed_mapped_bytes,
            contained_dependency_unwinds,
        );
        let saturated = TextArtifactAccountingObservation {
            saturated: true,
            ..TextArtifactAccountingObservation::default()
        };
        assert!(
            validate_monotonic_transition(saturated, TextArtifactAccountingObservation::default())
                .is_err()
        );

        let mut saturated_observation = baseline;
        saturated_observation
            .accounting_while_live
            .as_mut()
            .expect("live accounting")
            .saturated = true;
        saturated_observation
            .accounting_after_drop
            .as_mut()
            .expect("drop accounting")
            .saturated = true;
        let packet = observation_json(&saturated_observation)
            .expect("sticky saturated observation remains typed");
        assert_eq!(
            packet["validation"]["lifecycle_transition"]["availability"],
            "unavailable"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn rejected_failure_witness_equations_and_mutations_fail_closed() {
        let completed = completed_arith_observation();
        let actuals = completed.actuals.expect("completed actuals");
        let object_bytes = actuals.object_bytes;
        let text = failure_extent(actuals.text);
        let material = actuals
            .material
            .map(failure_extent)
            .unwrap_or_else(|| material_failure_extent(actuals.target_page_size));

        let p1_pre_map = rejected_loader_observation(
            &completed,
            TextArtifactBudgetFailureWitness::P1Load(TextArtifactP1FailureWitness {
                object_bytes,
                text: None,
                material: None,
                applied_relocation_count: 0,
            }),
        );
        observation_json(&p1_pre_map).expect("exact P1 pre-map rejection");
        assert_observation_mutation_rejected(
            &p1_pre_map,
            "P1 pre-map object retirement",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting")
                    .object_bytes_retired -= 1;
            },
        );
        assert_observation_mutation_rejected(
            &p1_pre_map,
            "P1 pre-map scratch retirement",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting")
                    .scratch_owners_retired -= 1;
            },
        );

        let p1_one_map = rejected_loader_observation(
            &completed,
            TextArtifactBudgetFailureWitness::P1Load(TextArtifactP1FailureWitness {
                object_bytes,
                text: Some(text),
                material: None,
                applied_relocation_count: 0,
            }),
        );
        observation_json(&p1_one_map).expect("exact P1 one-map rejection");
        assert_observation_mutation_rejected(
            &p1_one_map,
            "P1 one-map captured extent",
            |observation| {
                let Some(TextArtifactBudgetFailureWitness::P1Load(witness)) =
                    &mut observation.failure_witness
                else {
                    panic!("P1 witness");
                };
                witness.text.as_mut().expect("text extent").mapped_bytes += 1;
            },
        );

        let p1_two_maps = rejected_loader_observation(
            &completed,
            TextArtifactBudgetFailureWitness::P1Load(TextArtifactP1FailureWitness {
                object_bytes,
                text: Some(text),
                material: Some(material),
                applied_relocation_count: 0,
            }),
        );
        observation_json(&p1_two_maps).expect("exact P1 two-map rejection");
        for (label, delta) in [
            ("map count above witness", 1_i64),
            ("map count below witness", -1),
        ] {
            assert_observation_mutation_rejected(&p1_two_maps, label, |observation| {
                let accounting = observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting");
                accounting.maps_created =
                    accounting.maps_created.checked_add_signed(delta).unwrap();
            });
        }
        for (label, delta) in [
            ("mapped bytes above witness", 1_i64),
            ("mapped bytes below witness", -1),
        ] {
            assert_observation_mutation_rejected(&p1_two_maps, label, |observation| {
                let accounting = observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting");
                accounting.mapped_bytes_created = accounting
                    .mapped_bytes_created
                    .checked_add_signed(delta)
                    .unwrap();
            });
        }
        assert_observation_mutation_rejected(
            &p1_two_maps,
            "P1 map terminal count",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting")
                    .proven_map_drop_completions -= 1;
            },
        );
        assert_observation_mutation_rejected(
            &p1_two_maps,
            "P1 map terminal bytes",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting")
                    .proven_mapped_bytes_retired -= 1;
            },
        );
        assert_observation_mutation_rejected(
            &p1_two_maps,
            "P1 contained unwind equation",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting")
                    .contained_dependency_unwinds += 1;
            },
        );

        let p1_partial_relocation = rejected_loader_observation(
            &completed,
            TextArtifactBudgetFailureWitness::P1Load(TextArtifactP1FailureWitness {
                object_bytes,
                text: Some(text),
                material: actuals.material.map(failure_extent),
                applied_relocation_count: 1,
            }),
        );
        observation_json(&p1_partial_relocation).expect("exact P1 partial-relocation rejection");
        assert_observation_mutation_rejected(
            &p1_partial_relocation,
            "P1 relocation count plus one",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting")
                    .relocation_writes += 1;
            },
        );
        assert_observation_mutation_rejected(
            &p1_partial_relocation,
            "P1 relocation count maximum",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("P1 accounting")
                    .relocation_writes = u64::MAX;
            },
        );

        let p2 = rejected_loader_observation(
            &completed,
            TextArtifactBudgetFailureWitness::P2Seal(TextArtifactP2FailureWitness {
                object_bytes,
                text,
                material: actuals.material.map(failure_extent),
                planned_relocation_count: actuals.relocation_count,
            }),
        );
        observation_json(&p2).expect("exact P2 rejection");
        assert_observation_mutation_rejected(&p2, "P2 relocation inventory", |observation| {
            let Some(TextArtifactBudgetFailureWitness::P2Seal(witness)) =
                &mut observation.failure_witness
            else {
                panic!("P2 witness");
            };
            witness.planned_relocation_count += 1;
        });
        assert_observation_mutation_rejected(&p2, "P2 owner terminal", |observation| {
            observation
                .accounting_after_drop
                .as_mut()
                .expect("P2 accounting")
                .final_owner_drops -= 1;
        });

        let late_join = late_join_observation(&completed);
        observation_json(&late_join).expect("exact late observation join rejection");
        assert_observation_mutation_rejected(
            &late_join,
            "late join loses safe actuals",
            |observation| observation.actuals = None,
        );
        assert_observation_mutation_rejected(
            &late_join,
            "late join after-drop P2 equation",
            |observation| {
                observation
                    .accounting_after_drop
                    .as_mut()
                    .expect("late join accounting")
                    .relocation_writes += 1;
            },
        );

        let mut early_join = completed.clone();
        early_join.source_entry_count += 1;
        early_join.object_reservation = None;
        early_join.actuals = None;
        early_join.slack = None;
        early_join.accounting_while_live = None;
        early_join.accounting_after_drop = None;
        early_join.failure_witness = None;
        early_join.terminal = TextArtifactBudgetTerminal::Rejected(TextArtifactBudgetFailure {
            stage: TextArtifactBudgetFailureStage::ObservationJoin,
            detail: "prepared source-entry mismatch".to_owned(),
        });
        observation_json(&early_join).expect("early join has no loader evidence");
        assert_observation_mutation_rejected(
            &early_join,
            "early join injected loader witness",
            |observation| {
                observation.failure_witness = p1_pre_map.failure_witness;
            },
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn exact_slack_dispositions_unavailable_costs_and_no_definition_mutations_fail_closed() {
        let baseline = completed_arith_observation();
        let actuals = baseline.actuals.expect("completed actuals");
        let margin = 17_u64;
        let mut exact_slack = baseline.clone();
        let declarations = exact_slack.declarations.as_mut().expect("declarations");
        declarations.object_bytes = TextArtifactBudgetDeclaredBytes::Exact(
            actuals.object_bytes.checked_add(margin).unwrap(),
        );
        declarations.text_mapped_bytes = TextArtifactBudgetDeclaredBytes::Exact(
            actuals.text.mapped_bytes.checked_add(margin).unwrap(),
        );
        declarations.material_mapped_bytes = TextArtifactBudgetDeclaredBytes::Exact(
            actuals
                .material
                .map_or(0, |material| material.mapped_bytes)
                .checked_add(margin)
                .unwrap(),
        );
        declarations.sealed_metadata_bytes = TextArtifactBudgetDeclaredBytes::Exact(
            actuals
                .metadata
                .retained_heap_bytes
                .checked_add(margin)
                .unwrap(),
        );
        declarations.retained_requested_bytes = TextArtifactBudgetDeclaredBytes::Exact(
            actuals
                .retained_requested_bytes
                .checked_add(margin)
                .unwrap(),
        );
        declarations.transient_build_bytes = TextArtifactBudgetDeclaredBytes::Exact(
            actuals.transient_peak_bytes.checked_add(margin).unwrap(),
        );
        exact_slack.slack = Some(TextArtifactBudgetSlack {
            object_bytes: TextArtifactBudgetDeclaredBytes::Exact(margin),
            text_mapped_bytes: TextArtifactBudgetDeclaredBytes::Exact(margin),
            material_mapped_bytes: TextArtifactBudgetDeclaredBytes::Exact(margin),
            sealed_metadata_bytes: TextArtifactBudgetDeclaredBytes::Exact(margin),
            retained_requested_bytes: TextArtifactBudgetDeclaredBytes::Exact(margin),
            transient_build_bytes: TextArtifactBudgetDeclaredBytes::Exact(margin),
        });
        observation_json(&exact_slack).expect("exact synthetic slack equations");
        macro_rules! assert_slack_field_exact {
            ($($field:ident),+ $(,)?) => {
                $(
                    assert_observation_mutation_rejected(
                        &exact_slack,
                        concat!(stringify!($field), " slack"),
                        |observation| {
                            observation.slack.as_mut().expect("slack").$field =
                                TextArtifactBudgetDeclaredBytes::Exact(margin + 1);
                        },
                    );
                )+
            };
        }
        assert_slack_field_exact!(
            object_bytes,
            text_mapped_bytes,
            material_mapped_bytes,
            sealed_metadata_bytes,
            retained_requested_bytes,
            transient_build_bytes,
        );

        assert_observation_mutation_rejected(&baseline, "source-map bytes", |observation| {
            observation
                .actuals
                .as_mut()
                .expect("actuals")
                .metadata
                .source_map_bytes = 1;
        });
        assert_observation_mutation_rejected(&baseline, "platform unwind bytes", |observation| {
            observation
                .actuals
                .as_mut()
                .expect("actuals")
                .metadata
                .platform_unwind_bytes = 1;
        });
        assert_observation_mutation_rejected(
            &baseline,
            "canonical unavailable-cost order",
            |observation| {
                observation
                    .actuals
                    .as_mut()
                    .expect("actuals")
                    .unavailable_costs
                    .swap(0, 1);
            },
        );

        let mut no_definitions = baseline.clone();
        no_definitions.declarations = None;
        no_definitions.object_reservation = None;
        no_definitions.actuals = None;
        no_definitions.slack = None;
        no_definitions.accounting_while_live = None;
        no_definitions.accounting_after_drop = None;
        no_definitions.failure_witness = None;
        no_definitions.terminal = TextArtifactBudgetTerminal::NoDefinitions {
            rejected_entry_count: no_definitions.source_entry_count,
        };
        observation_json(&no_definitions).expect("exact no-definition terminal");
        assert_observation_mutation_rejected(
            &no_definitions,
            "no-definition count below source",
            |observation| {
                let TextArtifactBudgetTerminal::NoDefinitions {
                    rejected_entry_count,
                } = &mut observation.terminal
                else {
                    panic!("no-definition terminal");
                };
                *rejected_entry_count -= 1;
            },
        );
        assert_observation_mutation_rejected(
            &no_definitions,
            "no-definition count above source",
            |observation| {
                let TextArtifactBudgetTerminal::NoDefinitions {
                    rejected_entry_count,
                } = &mut observation.terminal
                else {
                    panic!("no-definition terminal");
                };
                *rejected_entry_count += 1;
            },
        );
    }

    #[test]
    fn relative_paths_are_exact_and_lists_reject_aliases() {
        assert_eq!(
            normalize_relative_path(Path::new("otp/kernel/ebin/code.beam"))
                .expect("normalized path"),
            "otp/kernel/ebin/code.beam"
        );
        for rejected in [
            "/absolute.beam",
            "../escape.beam",
            "./alias.beam",
            "a//alias.beam",
            "a\\alias.beam",
            "not-beam.txt",
        ] {
            assert!(
                normalize_relative_path(Path::new(rejected)).is_err(),
                "accepted `{rejected}`"
            );
        }
        let error =
            parse_beam_list(b"b.beam\na.beam\na.beam\n").expect_err("normalized duplicate fails");
        assert!(error.contains("duplicate normalized BEAM path"), "{error}");
    }

    #[test]
    fn bare_current_directory_beam_list_resolves_from_dot() {
        let fixture = dreamvm_test_fixtures::fixture_bytes("sieve");
        let mut beam = tempfile::Builder::new()
            .prefix("native-text-corpus-bare-")
            .suffix(".beam")
            .tempfile_in(".")
            .expect("temporary BEAM in the current directory");
        beam.write_all(fixture).expect("temporary BEAM bytes");
        beam.flush().expect("flush temporary BEAM");
        let beam_name = beam
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .expect("UTF-8 temporary BEAM name")
            .to_owned();

        let mut list = tempfile::Builder::new()
            .prefix("native-text-corpus-bare-")
            .suffix(".list")
            .tempfile_in(".")
            .expect("temporary list in the current directory");
        writeln!(list, "{beam_name}").expect("temporary BEAM list");
        list.flush().expect("flush temporary BEAM list");
        let list_name = PathBuf::from(
            list.path()
                .file_name()
                .expect("temporary list has a bare file name"),
        );

        let source = open_beam_source(&BeamSourceInput {
            kind: BeamSourceKind::List,
            name: "bare-list".to_owned(),
            path: list_name,
        })
        .expect("bare current-directory list resolves from dot");
        assert_eq!(source.normalized_paths, [beam_name]);
        assert_eq!(source.modules.len(), 1);
        assert_eq!(source.modules[0].bytes, fixture);
    }

    #[test]
    fn packet_labels_reject_path_like_and_non_printable_values() {
        for rejected in [
            "",
            ".hidden",
            "..",
            "../escape",
            "nested/name",
            "nested\\name",
            "C:drive",
            "~home",
            "white space",
            "control\nname",
            "unicode-é",
        ] {
            let error = validate_packet_label("fixture", rejected)
                .expect_err("malicious packet label fails closed");
            assert!(error.contains("label"), "{error}");
        }
        for accepted in ["otp", "sample-1", "small.fixture", "fixture_set"] {
            validate_packet_label("fixture", accepted).expect("safe packet label");
        }
        assert!(parse_beam_source(BeamSourceKind::List, "../bad=list.txt").is_err());
        assert!(parse_beam_source(BeamSourceKind::Root, "C:bad=root").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn beam_lists_reject_list_and_target_symlink_components() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().expect("temporary directory");
        let fixture = dreamvm_test_fixtures::fixture_bytes("sieve");

        let real_list = directory.path().join("real.list");
        fs::write(&real_list, b"sieve.beam\n").expect("real list");
        let linked_list = directory.path().join("linked.list");
        symlink(&real_list, &linked_list).expect("list symlink");
        let error = open_beam_source(&BeamSourceInput {
            kind: BeamSourceKind::List,
            name: "linked-list".to_owned(),
            path: linked_list,
        })
        .expect_err("list symlink fails closed");
        assert!(error.contains("is a symlink"), "{error}");

        let actual_directory = directory.path().join("actual");
        fs::create_dir(&actual_directory).expect("actual directory");
        fs::write(actual_directory.join("sieve.beam"), fixture).expect("real BEAM");
        let linked_directory = directory.path().join("linked-directory");
        symlink(&actual_directory, &linked_directory).expect("directory symlink");
        let intermediate_list = directory.path().join("intermediate.list");
        fs::write(&intermediate_list, b"linked-directory/sieve.beam\n").expect("intermediate list");
        let error = open_beam_source(&BeamSourceInput {
            kind: BeamSourceKind::List,
            name: "intermediate".to_owned(),
            path: intermediate_list,
        })
        .expect_err("intermediate target symlink fails closed");
        assert!(error.contains("is a symlink"), "{error}");

        let target_symlink = directory.path().join("alias.beam");
        symlink(actual_directory.join("sieve.beam"), &target_symlink).expect("target symlink");
        let target_list = directory.path().join("target.list");
        fs::write(&target_list, b"alias.beam\n").expect("target list");
        let error = open_beam_source(&BeamSourceInput {
            kind: BeamSourceKind::List,
            name: "target".to_owned(),
            path: target_list,
        })
        .expect_err("final target symlink fails closed");
        assert!(error.contains("is a symlink"), "{error}");

        let real_list_directory = directory.path().join("list-directory");
        fs::create_dir(&real_list_directory).expect("list directory");
        fs::write(
            real_list_directory.join("population.list"),
            b"../actual/sieve.beam\n",
        )
        .expect("nested list");
        let linked_list_directory = directory.path().join("list-directory-link");
        symlink(&real_list_directory, &linked_list_directory).expect("list directory symlink");
        let error = open_beam_source(&BeamSourceInput {
            kind: BeamSourceKind::List,
            name: "list-component".to_owned(),
            path: linked_list_directory.join("population.list"),
        })
        .expect_err("intermediate list symlink fails closed");
        assert!(error.contains("is a symlink"), "{error}");
    }

    #[test]
    fn source_merge_rejects_drift_and_ambiguous_repetition() {
        fn input(bytes: &[u8]) -> ModuleInput {
            ModuleInput::new(
                SourceIdentity {
                    kind: "beam_root".to_owned(),
                    name: "fixture".to_owned(),
                    relative_path: "arith.beam".to_owned(),
                },
                None,
                None,
                None,
                None,
                bytes.to_vec(),
            )
        }
        let mut modules = Vec::new();
        let mut sources = BTreeMap::new();
        merge_module_input(&mut modules, &mut sources, input(b"first")).expect("first source");
        let duplicate = merge_module_input(&mut modules, &mut sources, input(b"first"))
            .expect_err("ambiguous repetition fails");
        assert!(
            duplicate.contains("ambiguous duplicate source"),
            "{duplicate}"
        );
        let drift = merge_module_input(&mut modules, &mut sources, input(b"second"))
            .expect_err("provenance drift fails");
        assert!(drift.contains("provenance drift"), "{drift}");

        let first = ModuleRecord {
            source: SourceIdentity {
                kind: "beam_root".to_owned(),
                name: "first".to_owned(),
                relative_path: "same.beam".to_owned(),
            },
            module_name: Some("same".to_owned()),
            raw_sha256: "raw".to_owned(),
            artifact: Some("artifact".to_owned()),
            terminal_kind: "completed".to_owned(),
            failure_stage: None,
            declarations_unavailable: Vec::new(),
            actuals_unavailable: Vec::new(),
            saturated: false,
            actuals: None,
            declarations: None,
            accounting_while_live: None,
            accounting_after_drop: None,
            value: json!({ "projection": { "terminal": "first" } }),
        };
        let mut second = first.clone();
        second.source.name = "second".to_owned();
        second.value["projection"]["terminal"] = Value::String("second".to_owned());
        let error = validate_artifact_observation_merge(&[first, second])
            .expect_err("duplicate artifact observation drift fails closed");
        assert!(error.contains("observation drift"), "{error}");
    }

    #[test]
    fn distinct_raw_generations_of_one_module_are_ambiguous() {
        let mut corpus = test_corpus();
        let root = corpus._directory.path().join("ambiguous");
        fs::create_dir_all(&root).expect("ambiguous root");
        fs::write(
            root.join("delete_reload_target.beam"),
            dreamvm_test_fixtures::fixture_bytes("delete_reload_target"),
        )
        .expect("first generation");
        fs::write(
            root.join("delete_reload_target_v2.beam"),
            dreamvm_test_fixtures::fixture_bytes("delete_reload_target_v2"),
        )
        .expect("second generation");
        corpus.options.beam_sources.push(BeamSourceInput {
            kind: BeamSourceKind::Root,
            name: "ambiguous".to_owned(),
            path: root,
        });
        corpus.options.beam_sources.sort_by(|left, right| {
            (left.kind, left.name.as_str()).cmp(&(right.kind, right.name.as_str()))
        });
        let error = build_corpus(&corpus.options).expect_err("ambiguous module fails");
        assert!(
            error.contains("ambiguous duplicate module `delete_reload_target`"),
            "{error}"
        );
    }

    #[test]
    fn malformed_beam_has_a_typed_parse_terminal() {
        let corpus = test_corpus();
        let bifs = inventory_bif_table();
        let boot = resolve_boot_population(
            &BootPopulationInputs {
                transcript: corpus.options.transcript.clone(),
                runtime_manifest: corpus.options.runtime_manifest.clone(),
                archives: corpus.options.archives.clone(),
            },
            &bifs,
        )
        .expect("boot population");
        let record = observe_module(
            0,
            ModuleInput::new(
                SourceIdentity {
                    kind: "beam_root".to_owned(),
                    name: "invalid".to_owned(),
                    relative_path: "invalid.beam".to_owned(),
                },
                None,
                None,
                None,
                None,
                b"not a BEAM".to_vec(),
            ),
            &boot.manifest.key().dimensions().runtime,
            &bifs,
        )
        .expect("typed record");
        assert_eq!(record.terminal_kind, "parse_rejected");
        assert_eq!(record.failure_stage.as_deref(), Some("beam_parse"));
        assert_eq!(
            record.value["projection"]["terminal"]["kind"],
            "parse_rejected"
        );
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
    #[test]
    fn diagnostic_failure_stage_and_detail_remain_typed() {
        let corpus = test_corpus();
        let bifs = inventory_bif_table();
        let boot = resolve_boot_population(
            &BootPopulationInputs {
                transcript: corpus.options.transcript.clone(),
                runtime_manifest: corpus.options.runtime_manifest.clone(),
                archives: corpus.options.archives.clone(),
            },
            &bifs,
        )
        .expect("boot population");
        let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
        let repr = dreamvm_loader::parse_beam(bytes).expect("fixture parses");
        let module = lower_module(&repr, &bifs).expect("fixture lowers");
        let key = static_artifact_key(
            module.metadata.source_identity,
            boot.manifest.key().dimensions().runtime.clone(),
        )
        .expect("artifact key");
        let bounded = observe_text_artifact_budget(&module, &key, &bifs, Some(1));
        let packet = observation_json(&bounded).expect("coherent reservation rejection");
        assert_eq!(packet["terminal"]["stage"], "object_output_reservation");
        let mut incoherent_reservation = bounded;
        incoherent_reservation
            .object_reservation
            .as_mut()
            .expect("rejected reservation")
            .terminal = TextArtifactObjectReservationTerminal::Accepted;
        let error = observation_json(&incoherent_reservation)
            .expect_err("accepted reservation cannot explain rejection");
        assert!(error.contains("incoherent disposition"), "{error}");

        let mut observation = observe_text_artifact_budget(&module, &key, &bifs, None);
        let mut incoherent_transition = observation.clone();
        incoherent_transition
            .accounting_after_drop
            .as_mut()
            .expect("after-drop accounting")
            .relocation_writes += 1;
        let error = observation_json(&incoherent_transition)
            .expect_err("unrelated post-drop counter change fails closed");
        assert!(error.contains("one exact load pass"), "{error}");

        let mut incoherent = observation.clone();
        incoherent.terminal = TextArtifactBudgetTerminal::Rejected(TextArtifactBudgetFailure {
            stage: TextArtifactBudgetFailureStage::P1Load,
            detail: "fixture rejection".to_owned(),
        });
        let error = observation_json(&incoherent).expect_err("actuals on rejection fail closed");
        assert!(!error.is_empty(), "{error}");

        observation = late_join_observation(&observation);
        observation.terminal = TextArtifactBudgetTerminal::Rejected(TextArtifactBudgetFailure {
            stage: TextArtifactBudgetFailureStage::ObservationJoin,
            detail: "fixture rejection".to_owned(),
        });
        let packet = observation_json(&observation).expect("coherent typed rejection");
        assert_eq!(packet["terminal"]["kind"], "diagnostic_rejected");
        assert_eq!(packet["terminal"]["stage"], "observation_join");
        assert_eq!(packet["failure"]["stage"], "observation_join");
        assert_eq!(packet["failure"]["detail"], "fixture rejection");
    }

    #[test]
    fn nearest_rank_and_overflow_are_explicit() {
        assert_eq!(nearest_rank(&[1, 2, 3, 4, 5], 50), Ok(Some(3)));
        assert_eq!(nearest_rank(&[1, 2, 3, 4, 5], 90), Ok(Some(5)));
        assert_eq!(nearest_rank(&[], 99), Ok(None));
        assert!(nearest_rank(&[1], 0).is_err());
        assert!(nearest_rank(&[1], 101).is_err());
        assert!(checked_add(u64::MAX, 1).is_err());
    }

    #[test]
    fn aggregate_propagates_saturation_and_unavailable_dimensions() {
        let record = ModuleRecord {
            source: SourceIdentity {
                kind: "beam_root".to_owned(),
                name: "fixture".to_owned(),
                relative_path: "fixture.beam".to_owned(),
            },
            module_name: Some("fixture".to_owned()),
            raw_sha256: "raw".to_owned(),
            artifact: Some("artifact".to_owned()),
            terminal_kind: "diagnostic_rejected".to_owned(),
            failure_stage: Some("p1_load".to_owned()),
            declarations_unavailable: vec!["object_bytes".to_owned()],
            actuals_unavailable: vec!["resident_set".to_owned()],
            saturated: true,
            actuals: None,
            declarations: None,
            accounting_while_live: None,
            accounting_after_drop: Some(TextArtifactAccountingObservation {
                saturated: true,
                ..TextArtifactAccountingObservation::default()
            }),
            value: Value::Null,
        };
        let packet =
            aggregate_records(&[record], MeasurementAvailability::Exact).expect("aggregate");
        assert_eq!(packet["load_order"]["accounting_saturated"], true);
        assert_eq!(
            packet["load_order"]["unavailable"]["prebuild_declarations"][0],
            "object_bytes"
        );
        assert_eq!(
            packet["load_order"]["unavailable"]["actual_costs"][0],
            "resident_set"
        );
        assert_eq!(
            packet["load_order"]["lifecycle"]["after_drop"]["totals"]["availability"],
            "unavailable"
        );
        assert_eq!(
            packet["unique_artifact_high_water"]["availability"],
            "unavailable"
        );
        assert!(
            packet["unique_artifact_high_water"]
                .get("peak_total_requested_bytes")
                .is_none()
        );
    }
}
