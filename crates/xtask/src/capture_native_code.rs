//! Produce one matched static and live native-code diagnostic pair.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, FunctionIr};
use dreamvm_jit_cranelift::{
    JitCompiler, NativeDiagnosticBatch, emit_static_module_artifact_with_diagnostics,
    static_artifact_key, static_bif_abi_fingerprint,
};
use dreamvm_native_code::{
    ArtifactKeyDigest, ArtifactManifest, ArtifactManifestDecodeLimits, Fingerprint,
    NativeDiagnosticDirectory, NativeDiagnosticRecord, NativeFunctionIdentity, NativeFunctionRole,
    NativeHelper, NativeSemanticDecision, NativeSourceId, NativeSourceLocation, RuntimeIdentity,
    helper_abi_fingerprint,
};

pub(crate) fn cmd_capture_native_code(args: &[String]) -> Result<(), String> {
    let options = CaptureOptions::parse(args).map_err(|error| error.to_string())?;
    let captured = capture_native_code(&options).map_err(|error| error.to_string())?;
    println!(
        "selected: entry-label={} role=entry",
        captured.selected.entry_label()
    );
    println!("comparison-digest: {}", captured.comparison);
    println!(
        "matched-dimensions: canonical-clif source-table semantic-decisions runtime-helper-identities"
    );
    println!("canonical-clif-sha256: {}", captured.proof.canonical_clif);
    println!("source-sites: {}", captured.proof.source_sites);
    println!("semantic-decisions: {}", captured.proof.semantic_decisions);
    println!("runtime-helper-abi: {}", captured.proof.helper_abi);
    for (index, helper) in captured.proof.runtime_helpers.iter().enumerate() {
        println!(
            "runtime-helper[{index}]: helper={:?} ordinal={} source={}",
            helper.helper,
            helper.helper.ordinal().get(),
            helper_source(helper.source)
        );
    }
    println!("static-record: {}", captured.static_path.display());
    println!("live-record: {}", captured.live_path.display());
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CaptureOptions {
    beam: PathBuf,
    runtime_manifest: PathBuf,
    entry_label: u32,
    role: NativeFunctionRole,
    output: PathBuf,
}

impl CaptureOptions {
    fn parse(args: &[String]) -> Result<Self, CaptureNativeCodeError> {
        let mut beam = None;
        let mut runtime_manifest = None;
        let mut entry_label = None;
        let mut role = None;
        let mut output = None;
        let mut index = 0;

        while index < args.len() {
            match args[index].as_str() {
                "--runtime-manifest" => {
                    let value = option_value(args, &mut index, "--runtime-manifest")?;
                    set_once(
                        &mut runtime_manifest,
                        PathBuf::from(value),
                        "--runtime-manifest",
                    )?;
                }
                "--entry-label" => {
                    let value = option_value(args, &mut index, "--entry-label")?;
                    let parsed = value.parse::<u32>().map_err(|_| {
                        CaptureNativeCodeError::Usage(format!(
                            "invalid --entry-label value `{value}`; expected a decimal u32"
                        ))
                    })?;
                    set_once(&mut entry_label, parsed, "--entry-label")?;
                }
                "--role" => {
                    let value = option_value(args, &mut index, "--role")?;
                    let parsed = parse_role(value)?;
                    if parsed != NativeFunctionRole::Entry {
                        return Err(CaptureNativeCodeError::Usage(format!(
                            "native role `{value}` is not supported by the first capture command; expected entry"
                        )));
                    }
                    set_once(&mut role, parsed, "--role")?;
                }
                "--output" => {
                    let value = option_value(args, &mut index, "--output")?;
                    set_once(&mut output, PathBuf::from(value), "--output")?;
                }
                option if option.starts_with('-') => {
                    return Err(CaptureNativeCodeError::Usage(format!(
                        "unknown capture-native-code option `{option}`"
                    )));
                }
                path => set_once(&mut beam, PathBuf::from(path), "BEAM path")?,
            }
            index += 1;
        }

        Ok(Self {
            beam: beam.ok_or_else(|| {
                CaptureNativeCodeError::Usage(format!("missing BEAM path; {}", capture_usage()))
            })?,
            runtime_manifest: runtime_manifest.ok_or_else(|| {
                CaptureNativeCodeError::Usage("missing required --runtime-manifest".to_owned())
            })?,
            entry_label: entry_label.ok_or_else(|| {
                CaptureNativeCodeError::Usage("missing required --entry-label".to_owned())
            })?,
            role: role.ok_or_else(|| {
                CaptureNativeCodeError::Usage("missing required --role".to_owned())
            })?,
            output: output.ok_or_else(|| {
                CaptureNativeCodeError::Usage("missing required --output".to_owned())
            })?,
        })
    }
}

fn option_value<'a>(
    args: &'a [String],
    index: &mut usize,
    option: &'static str,
) -> Result<&'a str, CaptureNativeCodeError> {
    *index += 1;
    args.get(*index).map(String::as_str).ok_or_else(|| {
        CaptureNativeCodeError::Usage(format!("missing value for {option}; {}", capture_usage()))
    })
}

fn set_once<T>(
    slot: &mut Option<T>,
    value: T,
    name: &'static str,
) -> Result<(), CaptureNativeCodeError> {
    if slot.replace(value).is_some() {
        return Err(CaptureNativeCodeError::Usage(format!(
            "duplicate {name} selector"
        )));
    }
    Ok(())
}

fn parse_role(value: &str) -> Result<NativeFunctionRole, CaptureNativeCodeError> {
    match value {
        "entry" => Ok(NativeFunctionRole::Entry),
        "tail-body" => Ok(NativeFunctionRole::TailBody),
        "tail-entry" => Ok(NativeFunctionRole::TailEntry),
        "fused-call" => Ok(NativeFunctionRole::FusedCall),
        "fused-body" => Ok(NativeFunctionRole::FusedBody),
        "fused-entry" => Ok(NativeFunctionRole::FusedEntry),
        "fused-tail" => Ok(NativeFunctionRole::FusedTail),
        _ => Err(CaptureNativeCodeError::Usage(format!(
            "invalid native role `{value}`; expected entry"
        ))),
    }
}

fn capture_usage() -> &'static str {
    "usage: cargo xtask capture-native-code <BEAM> --runtime-manifest <MANIFEST> \
--entry-label <U32> --role entry --output <DIR>"
}

#[derive(Debug)]
enum CaptureNativeCodeError {
    Usage(String),
    Read {
        kind: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    Manifest(String),
    RuntimeInventory(String),
    RuntimeIdentityMismatch {
        dimension: &'static str,
        reference: Fingerprint,
        linked: Fingerprint,
    },
    Output(String),
    Beam(String),
    Atom(String),
    Lower(String),
    MissingEntry(u32),
    ArtifactKey(String),
    StaticCompile(String),
    StaticArtifactMissing,
    StaticArtifactInvalid(String),
    LiveCompiler(String),
    LiveCompile(String),
    RecordCount {
        producer: &'static str,
        actual: usize,
    },
    RejectionRecord(&'static str),
    PairMismatch(&'static str),
    Storage(String),
}

impl fmt::Display for CaptureNativeCodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => formatter.write_str(message),
            Self::Read { kind, path, source } => {
                write!(
                    formatter,
                    "cannot read {kind} `{}`: {source}",
                    path.display()
                )
            }
            Self::Manifest(message) => {
                write!(
                    formatter,
                    "cannot decode reference artifact manifest: {message}"
                )
            }
            Self::RuntimeInventory(message) => {
                write!(
                    formatter,
                    "cannot fingerprint the linked BIF inventory: {message}"
                )
            }
            Self::RuntimeIdentityMismatch {
                dimension,
                reference,
                linked,
            } => write!(
                formatter,
                "reference runtime identity has stale or foreign {dimension}: reference={reference} linked={linked}"
            ),
            Self::Output(message) => formatter.write_str(message),
            Self::Beam(message) => write!(formatter, "cannot parse raw BEAM input: {message}"),
            Self::Atom(message) => write!(formatter, "cannot admit BEAM atom: {message}"),
            Self::Lower(message) => write!(formatter, "cannot lower raw BEAM input: {message}"),
            Self::MissingEntry(entry) => {
                write!(
                    formatter,
                    "raw BEAM input has no function at entry label {entry}"
                )
            }
            Self::ArtifactKey(message) => {
                write!(
                    formatter,
                    "cannot construct current static artifact key: {message}"
                )
            }
            Self::StaticCompile(message) => {
                write!(formatter, "static diagnostic compilation failed: {message}")
            }
            Self::StaticArtifactMissing => {
                formatter.write_str("static diagnostic compilation admitted no native definitions")
            }
            Self::StaticArtifactInvalid(message) => {
                write!(
                    formatter,
                    "static diagnostic artifact is inconsistent: {message}"
                )
            }
            Self::LiveCompiler(message) => {
                write!(
                    formatter,
                    "cannot initialize live diagnostic compiler: {message}"
                )
            }
            Self::LiveCompile(message) => {
                write!(formatter, "live diagnostic compilation failed: {message}")
            }
            Self::RecordCount { producer, actual } => write!(
                formatter,
                "{producer} diagnostic producer returned {actual} records; expected exactly one definition record"
            ),
            Self::RejectionRecord(producer) => write!(
                formatter,
                "{producer} diagnostic producer returned a rejection; expected one definition record"
            ),
            Self::PairMismatch(dimension) => write!(
                formatter,
                "static and live diagnostic records disagree on required matched dimension `{dimension}`"
            ),
            Self::Storage(message) => {
                write!(formatter, "cannot persist native diagnostics: {message}")
            }
        }
    }
}

impl std::error::Error for CaptureNativeCodeError {}

struct CaptureResult {
    selected: NativeFunctionIdentity,
    comparison: ArtifactKeyDigest,
    proof: MatchedDiagnosticProof,
    static_path: PathBuf,
    live_path: PathBuf,
}

struct MatchedDiagnosticProof {
    canonical_clif: Fingerprint,
    source_sites: usize,
    semantic_decisions: usize,
    helper_abi: Fingerprint,
    runtime_helpers: Vec<MatchedRuntimeHelper>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MatchedRuntimeHelper {
    helper: NativeHelper,
    source: NativeSourceLocation,
}

fn capture_native_code(options: &CaptureOptions) -> Result<CaptureResult, CaptureNativeCodeError> {
    let manifest_bytes = read_input("runtime manifest", &options.runtime_manifest)?;
    let reference =
        ArtifactManifest::decode(&manifest_bytes, ArtifactManifestDecodeLimits::default())
            .map_err(|error| CaptureNativeCodeError::Manifest(error.to_string()))?;
    let runtime = reference.key().dimensions().runtime.clone();

    let beam_bytes = read_input("raw BEAM input", &options.beam)?;
    let repr = dreamvm_loader::parse_beam(&beam_bytes)
        .map_err(|error| CaptureNativeCodeError::Beam(error.to_string()))?;
    ensure_output_ready(&options.output)?;

    let bif_table = Arc::new(dreamvm::build_bif_table());
    validate_runtime_identity(&runtime, bif_table.as_ref())?;
    let module = lower_module(&repr, bif_table.as_ref())?;
    let function = exact_entry(&module, options.entry_label)?;
    let function_name = function.name.clone();
    let function_arity = function.arity;
    let selected = NativeFunctionIdentity::new(options.entry_label, options.role);
    let key = static_artifact_key(module.metadata.source_identity, runtime)
        .map_err(|error| CaptureNativeCodeError::ArtifactKey(error.to_string()))?;

    let mut static_batch = NativeDiagnosticBatch::new(selected, &key);
    let static_artifact = emit_static_module_artifact_with_diagnostics(
        &module,
        &key,
        bif_table.as_ref(),
        &mut static_batch,
    )
    .map_err(|error| CaptureNativeCodeError::StaticCompile(error.to_string()))?
    .ok_or(CaptureNativeCodeError::StaticArtifactMissing)?;
    static_artifact
        .manifest()
        .validate_object(static_artifact.object())
        .map_err(|error| CaptureNativeCodeError::StaticArtifactInvalid(error.to_string()))?;

    let mut live_batch = NativeDiagnosticBatch::new(selected, &key);
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table))
        .map_err(|error| CaptureNativeCodeError::LiveCompiler(error.to_string()))?;
    let _compiled = compiler
        .compile_function_with_diagnostics(&module, function_name, function_arity, &mut live_batch)
        .map_err(|error| CaptureNativeCodeError::LiveCompile(error.to_string()))?;

    let static_record = exactly_one_definition("static", static_batch)?;
    let live_record = exactly_one_definition("live", live_batch)?;
    let proof = validate_matched_pair(&static_record, &live_record, selected, key.digest())?;

    ensure_output_ready(&options.output)?;
    let directory = NativeDiagnosticDirectory::create(&options.output)
        .map_err(|error| CaptureNativeCodeError::Storage(error.to_string()))?;
    let static_write = directory
        .persist(&static_record)
        .map_err(|error| CaptureNativeCodeError::Storage(error.to_string()))?;
    let live_write = directory
        .persist(&live_record)
        .map_err(|error| CaptureNativeCodeError::Storage(error.to_string()))?;

    Ok(CaptureResult {
        selected,
        comparison: key.digest(),
        proof,
        static_path: static_write.path().to_owned(),
        live_path: live_write.path().to_owned(),
    })
}

fn helper_source(source: NativeSourceLocation) -> String {
    match source {
        NativeSourceLocation::BeamInstruction { offset } => format!("beam-offset={offset}"),
        NativeSourceLocation::Synthetic {
            kind,
            nearest_beam_offset,
        } => format!(
            "synthetic={kind:?},nearest-beam-offset={}",
            nearest_beam_offset
                .map(|offset| offset.to_string())
                .unwrap_or_else(|| "none".to_owned())
        ),
    }
}

fn read_input(kind: &'static str, path: &Path) -> Result<Vec<u8>, CaptureNativeCodeError> {
    fs::read(path).map_err(|source| CaptureNativeCodeError::Read {
        kind,
        path: path.to_owned(),
        source,
    })
}

fn ensure_output_ready(path: &Path) -> Result<(), CaptureNativeCodeError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_dir() => {
            Err(CaptureNativeCodeError::Output(format!(
                "native diagnostic output `{}` is not a directory",
                path.display()
            )))
        }
        Ok(_) => {
            let mut entries = fs::read_dir(path).map_err(|source| {
                CaptureNativeCodeError::Output(format!(
                    "cannot inspect native diagnostic output `{}`: {source}",
                    path.display()
                ))
            })?;
            match entries.next() {
                None => Ok(()),
                Some(Ok(entry)) => Err(CaptureNativeCodeError::Output(format!(
                    "native diagnostic output `{}` is not empty; found `{}`",
                    path.display(),
                    entry.file_name().to_string_lossy()
                ))),
                Some(Err(source)) => Err(CaptureNativeCodeError::Output(format!(
                    "cannot inspect native diagnostic output `{}`: {source}",
                    path.display()
                ))),
            }
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(CaptureNativeCodeError::Output(format!(
            "cannot inspect native diagnostic output `{}`: {source}",
            path.display()
        ))),
    }
}

fn exact_entry(
    module: &DreamModule,
    entry_label: u32,
) -> Result<&FunctionIr, CaptureNativeCodeError> {
    module
        .functions
        .iter()
        .find(|function| function.entry.0 == entry_label)
        .ok_or(CaptureNativeCodeError::MissingEntry(entry_label))
}

fn lower_module(
    repr: &dreamvm_loader::ModuleRepr,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<DreamModule, CaptureNativeCodeError> {
    let atoms = AtomTable::default();
    for atom in &repr.atoms {
        atoms
            .intern(atom.as_str())
            .map_err(|error| CaptureNativeCodeError::Atom(error.to_string()))?;
    }
    dreamvm_ir::lower(repr, &TableLowerer(&atoms), bif_table)
        .map_err(|error| CaptureNativeCodeError::Lower(error.to_string()))
}

fn validate_runtime_identity(
    runtime: &RuntimeIdentity,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<(), CaptureNativeCodeError> {
    require_runtime_fingerprint(
        "helper ABI fingerprint",
        runtime.helper_abi,
        helper_abi_fingerprint(),
    )?;
    let linked_bif_abi = static_bif_abi_fingerprint(bif_table)
        .map_err(|error| CaptureNativeCodeError::RuntimeInventory(error.to_string()))?;
    require_runtime_fingerprint("BIF ABI fingerprint", runtime.bif_abi, linked_bif_abi)
}

fn require_runtime_fingerprint(
    dimension: &'static str,
    reference: Fingerprint,
    linked: Fingerprint,
) -> Result<(), CaptureNativeCodeError> {
    if reference == linked {
        Ok(())
    } else {
        Err(CaptureNativeCodeError::RuntimeIdentityMismatch {
            dimension,
            reference,
            linked,
        })
    }
}

fn exactly_one_definition(
    producer: &'static str,
    batch: NativeDiagnosticBatch,
) -> Result<NativeDiagnosticRecord, CaptureNativeCodeError> {
    let mut records = batch.into_records();
    if records.len() != 1 {
        return Err(CaptureNativeCodeError::RecordCount {
            producer,
            actual: records.len(),
        });
    }
    let record = records.pop().expect("one checked record remains");
    match record {
        NativeDiagnosticRecord::Definition(_) => Ok(record),
        NativeDiagnosticRecord::Rejection(_) => {
            Err(CaptureNativeCodeError::RejectionRecord(producer))
        }
    }
}

fn validate_matched_pair(
    static_record: &NativeDiagnosticRecord,
    live_record: &NativeDiagnosticRecord,
    selected: NativeFunctionIdentity,
    comparison: ArtifactKeyDigest,
) -> Result<MatchedDiagnosticProof, CaptureNativeCodeError> {
    let NativeDiagnosticRecord::Definition(static_definition) = static_record else {
        return Err(CaptureNativeCodeError::RejectionRecord("static"));
    };
    let NativeDiagnosticRecord::Definition(live_definition) = live_record else {
        return Err(CaptureNativeCodeError::RejectionRecord("live"));
    };

    require_match(
        static_definition.definition.shared() == live_definition.definition.shared()
            && static_definition.definition.shared().function() == selected,
        "source-and-definition",
    )?;
    require_match(
        static_definition.definition.navigation() == live_definition.definition.navigation(),
        "MFA-navigation",
    )?;
    require_match(
        static_definition.backend == live_definition.backend,
        "backend-family",
    )?;
    require_match(
        static_definition.comparison_artifact == live_definition.comparison_artifact
            && static_definition
                .comparison_artifact
                .as_ref()
                .is_some_and(|key| key.digest() == comparison),
        "comparison-key",
    )?;
    let comparison_helper_abi = static_definition
        .comparison_artifact
        .as_ref()
        .expect("matched comparison key is present")
        .decode_key()
        .dimensions()
        .runtime
        .helper_abi;
    let static_helper_abi = static_definition.producer.dimensions().runtime.helper_abi;
    let live_helper_abi = live_definition.producer.dimensions().runtime.helper_abi;
    require_match(
        static_helper_abi == live_helper_abi && static_helper_abi == comparison_helper_abi,
        "runtime-helper-abi",
    )?;
    require_match(static_definition.recipe == live_definition.recipe, "recipe")?;
    require_match(
        static_definition.sources == live_definition.sources,
        "source-table",
    )?;
    let static_helpers = runtime_helpers(static_definition)?;
    let live_helpers = runtime_helpers(live_definition)?;
    require_match(static_helpers == live_helpers, "runtime-helper-identities")?;
    require_match(
        static_definition.decisions == live_definition.decisions,
        "semantic-decisions",
    )?;
    require_match(
        static_definition.evidence.canonical_clif == live_definition.evidence.canonical_clif,
        "canonical-completed-clif",
    )?;
    require_match(
        static_definition.producer.dimensions().compiler.version
            == live_definition.producer.dimensions().compiler.version,
        "cranelift-version",
    )?;
    Ok(MatchedDiagnosticProof {
        canonical_clif: static_definition.evidence.canonical_clif.sha256(),
        source_sites: static_definition.sources.len(),
        semantic_decisions: static_definition.decisions.len(),
        helper_abi: static_helper_abi,
        runtime_helpers: static_helpers,
    })
}

fn runtime_helpers(
    definition: &dreamvm_native_code::NativeDefinitionDiagnostic,
) -> Result<Vec<MatchedRuntimeHelper>, CaptureNativeCodeError> {
    definition
        .decisions
        .iter()
        .filter_map(|decision| match decision {
            NativeSemanticDecision::HelperCall { source, helper } => Some((*source, *helper)),
            _ => None,
        })
        .map(|(source, helper)| {
            source_location(&definition.sources, source)
                .map(|source| MatchedRuntimeHelper { helper, source })
        })
        .collect()
}

fn source_location(
    sources: &[dreamvm_native_code::NativeSourceSite],
    id: NativeSourceId,
) -> Result<NativeSourceLocation, CaptureNativeCodeError> {
    sources
        .iter()
        .find(|source| source.id() == id)
        .map(|source| source.origin())
        .ok_or(CaptureNativeCodeError::PairMismatch(
            "runtime-helper-source-mapping",
        ))
}

fn require_match(condition: bool, dimension: &'static str) -> Result<(), CaptureNativeCodeError> {
    if condition {
        Ok(())
    } else {
        Err(CaptureNativeCodeError::PairMismatch(dimension))
    }
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm::AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("parsed BEAM atom was pre-interned before lowering")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_jit_cranelift::{emit_static_module_artifact, static_bif_abi_fingerprint};
    use dreamvm_native_code::{
        Fingerprint, NativeDiagnosticProduct, RuntimeIdentity, helper_abi_fingerprint,
    };

    use super::*;

    fn valid_args() -> Vec<String> {
        vec![
            "probe.beam".to_owned(),
            "--runtime-manifest".to_owned(),
            "reference.manifest".to_owned(),
            "--entry-label".to_owned(),
            "2".to_owned(),
            "--role".to_owned(),
            "entry".to_owned(),
            "--output".to_owned(),
            "diagnostics".to_owned(),
        ]
    }

    #[test]
    fn parser_requires_one_complete_entry_capture_selection() {
        let parsed = CaptureOptions::parse(&valid_args()).unwrap();
        assert_eq!(parsed.beam, PathBuf::from("probe.beam"));
        assert_eq!(parsed.runtime_manifest, PathBuf::from("reference.manifest"));
        assert_eq!(parsed.entry_label, 2);
        assert_eq!(parsed.role, NativeFunctionRole::Entry);
        assert_eq!(parsed.output, PathBuf::from("diagnostics"));

        for omitted in [vec!["probe.beam".to_owned()], valid_args()[2..].to_vec()] {
            assert!(CaptureOptions::parse(&omitted).is_err());
        }
    }

    #[test]
    fn parser_rejects_duplicates_unknowns_bad_labels_and_non_entry_roles() {
        let mut duplicate = valid_args();
        duplicate.extend(["--output".to_owned(), "other".to_owned()]);
        assert!(CaptureOptions::parse(&duplicate).is_err());

        let mut unknown = valid_args();
        unknown.extend(["--mystery".to_owned(), "value".to_owned()]);
        assert!(CaptureOptions::parse(&unknown).is_err());

        let mut bad_label = valid_args();
        bad_label[4] = "not-a-label".to_owned();
        assert!(CaptureOptions::parse(&bad_label).is_err());

        let mut non_entry = valid_args();
        non_entry[6] = "tail-body".to_owned();
        let error = CaptureOptions::parse(&non_entry).unwrap_err().to_string();
        assert!(error.contains("not supported"));
        assert!(error.contains("expected entry"));

        let mut extra_beam = valid_args();
        extra_beam.push("second.beam".to_owned());
        assert!(CaptureOptions::parse(&extra_beam).is_err());
    }

    #[test]
    fn output_must_be_absent_or_empty() {
        let root = tempfile::tempdir().unwrap();
        let absent = root.path().join("absent");
        ensure_output_ready(&absent).unwrap();

        let empty = root.path().join("empty");
        fs::create_dir(&empty).unwrap();
        ensure_output_ready(&empty).unwrap();

        fs::write(empty.join("occupied"), b"data").unwrap();
        assert!(ensure_output_ready(&empty).is_err());

        let file = root.path().join("file");
        fs::write(&file, b"data").unwrap();
        assert!(ensure_output_ready(&file).is_err());
    }

    fn test_runtime(bif_table: &dreamvm_bif_erlang::BifTable) -> RuntimeIdentity {
        RuntimeIdentity {
            otp_release: "test".to_owned(),
            runtime_profile: "capture-test".to_owned(),
            runtime_archives: BTreeMap::from([(
                "fixture".to_owned(),
                Fingerprint::new([0x31; 32]),
            )]),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: helper_abi_fingerprint(),
            bif_abi: static_bif_abi_fingerprint(bif_table).unwrap(),
        }
    }

    #[test]
    fn reference_runtime_must_match_linked_helper_and_bif_inventories() {
        let bif_table = dreamvm::build_bif_table();
        let runtime = test_runtime(&bif_table);
        validate_runtime_identity(&runtime, &bif_table).unwrap();

        let mut stale_helper = runtime.clone();
        stale_helper.helper_abi = Fingerprint::new([0x41; 32]);
        assert!(matches!(
            validate_runtime_identity(&stale_helper, &bif_table),
            Err(CaptureNativeCodeError::RuntimeIdentityMismatch {
                dimension: "helper ABI fingerprint",
                ..
            })
        ));

        let mut stale_bif = runtime;
        stale_bif.bif_abi = Fingerprint::new([0x42; 32]);
        assert!(matches!(
            validate_runtime_identity(&stale_bif, &bif_table),
            Err(CaptureNativeCodeError::RuntimeIdentityMismatch {
                dimension: "BIF ABI fingerprint",
                ..
            })
        ));
    }

    #[test]
    fn real_sum32_capture_certifies_the_matched_native_front_halves() {
        let root = tempfile::tempdir().unwrap();
        let beam_path = root.path().join("jit_bitmatch.beam");
        fs::write(
            &beam_path,
            dreamvm_test_fixtures::fixture_bytes("jit_bitmatch"),
        )
        .unwrap();

        let bif_table = dreamvm::build_bif_table();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_bitmatch"))
            .unwrap();
        let module = lower_module(&repr, &bif_table).unwrap();
        let reference_key =
            static_artifact_key(module.metadata.source_identity, test_runtime(&bif_table)).unwrap();
        let reference = emit_static_module_artifact(&module, &reference_key, &bif_table)
            .unwrap()
            .unwrap();
        let manifest_path = root.path().join("reference.manifest");
        fs::write(&manifest_path, reference.manifest().canonical_bytes()).unwrap();

        let output = root.path().join("diagnostics");
        let result = capture_native_code(&CaptureOptions {
            beam: beam_path,
            runtime_manifest: manifest_path,
            entry_label: 2,
            role: NativeFunctionRole::Entry,
            output,
        })
        .unwrap();
        assert_eq!(
            result.selected,
            NativeFunctionIdentity::new(2, NativeFunctionRole::Entry)
        );
        assert_eq!(result.comparison, reference_key.digest());
        assert_ne!(result.static_path, result.live_path);

        let static_record =
            NativeDiagnosticRecord::decode(&fs::read(&result.static_path).unwrap()).unwrap();
        let live_record =
            NativeDiagnosticRecord::decode(&fs::read(&result.live_path).unwrap()).unwrap();
        let proof = validate_matched_pair(
            &static_record,
            &live_record,
            result.selected,
            result.comparison,
        )
        .unwrap();
        assert_eq!(proof.canonical_clif, result.proof.canonical_clif);
        assert_eq!(proof.source_sites, result.proof.source_sites);
        assert_eq!(proof.semantic_decisions, result.proof.semantic_decisions);
        assert_eq!(proof.helper_abi, result.proof.helper_abi);
        assert_eq!(proof.helper_abi, helper_abi_fingerprint());
        assert_eq!(proof.runtime_helpers, result.proof.runtime_helpers);
        assert!(proof.source_sites > 0);
        assert!(proof.semantic_decisions > 0);
        assert!(proof.runtime_helpers.iter().any(|helper| {
            helper.helper == NativeHelper::BsStartMatch
                && matches!(helper.source, NativeSourceLocation::BeamInstruction { .. })
        }));
        let bs_match_helpers = proof
            .runtime_helpers
            .iter()
            .filter(|helper| helper.helper == NativeHelper::BsMatch)
            .collect::<Vec<_>>();
        assert_eq!(bs_match_helpers.len(), 1);
        assert!(matches!(
            bs_match_helpers[0].source,
            NativeSourceLocation::BeamInstruction { .. }
        ));
        let NativeDiagnosticRecord::Definition(static_definition) = &static_record else {
            panic!("static capture must be a definition");
        };
        let NativeDiagnosticRecord::Definition(live_definition) = &live_record else {
            panic!("live capture must be a definition");
        };
        assert!(matches!(
            static_definition.definition.product(),
            NativeDiagnosticProduct::StaticArtifact(_)
        ));
        assert_eq!(
            live_definition.definition.product(),
            NativeDiagnosticProduct::LiveJit
        );
        assert_ne!(
            static_definition.evidence.placement,
            live_definition.evidence.placement
        );

        let mut helper_drift = live_record.clone();
        let NativeDiagnosticRecord::Definition(drifted_definition) = &mut helper_drift else {
            unreachable!("live capture is a definition");
        };
        let bs_match = drifted_definition
            .decisions
            .iter_mut()
            .find(|decision| {
                matches!(
                    decision,
                    NativeSemanticDecision::HelperCall {
                        helper: NativeHelper::BsMatch,
                        ..
                    }
                )
            })
            .expect("sum32 must select the bs-match helper");
        let NativeSemanticDecision::HelperCall { helper, .. } = bs_match else {
            unreachable!("selected decision is a helper call");
        };
        *helper = NativeHelper::BsGetBinary2;
        assert!(matches!(
            validate_matched_pair(
                &static_record,
                &helper_drift,
                result.selected,
                result.comparison,
            ),
            Err(CaptureNativeCodeError::PairMismatch(
                "runtime-helper-identities"
            ))
        ));

        let static_render =
            crate::inspect_native_code::render_definition_for_capture_test(&static_record).unwrap();
        let live_render =
            crate::inspect_native_code::render_definition_for_capture_test(&live_record).unwrap();
        for rendered in [static_render, live_render] {
            assert!(rendered.contains("entry-label: 2"));
            assert!(rendered.contains("role: entry"));
            assert!(rendered.contains("[semantic-decisions]"));
            assert!(rendered.contains("[canonical-clif]"));
        }
    }
}
