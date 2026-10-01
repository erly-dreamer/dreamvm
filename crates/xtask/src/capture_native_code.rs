//! Capture offline object diagnostics for one exact BEAM entry.

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, FunctionIr};
use dreamvm_jit_cranelift::{
    NativeDiagnosticBatch, emit_static_module_artifact_with_diagnostics, static_artifact_key,
    static_bif_abi_fingerprint,
};
use dreamvm_native_code::{
    ArtifactKeyDigest, ArtifactManifest, ArtifactManifestDecodeLimits, Fingerprint,
    NativeDiagnosticDirectory, NativeDiagnosticRecord, NativeFunctionIdentity, NativeFunctionRole,
    RuntimeIdentity, helper_abi_fingerprint,
};
use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

pub(crate) fn cmd_capture_native_code(args: &[String]) -> Result<(), String> {
    let options = CaptureOptions::parse(args).map_err(|error| error.to_string())?;
    let result = capture_native_code(&options).map_err(|error| error.to_string())?;
    println!(
        "selected: entry-label={} role=entry",
        result.selected.entry_label()
    );
    println!("comparison-digest: {}", result.comparison);
    println!("object-record: {}", result.path.display());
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
    StaticArtifactInvalid(String),
    RecordCount {
        producer: &'static str,
        actual: usize,
    },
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
            Self::StaticArtifactInvalid(message) => {
                write!(
                    formatter,
                    "static diagnostic artifact is inconsistent: {message}"
                )
            }
            Self::RecordCount { producer, actual } => write!(
                formatter,
                "{producer} diagnostic producer returned {actual} records; expected exactly one record"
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
    path: PathBuf,
}

fn capture_native_code(options: &CaptureOptions) -> Result<CaptureResult, CaptureNativeCodeError> {
    let reference = ArtifactManifest::decode(
        &read_input("runtime manifest", &options.runtime_manifest)?,
        ArtifactManifestDecodeLimits::default(),
    )
    .map_err(|error| CaptureNativeCodeError::Manifest(error.to_string()))?;
    let repr = dreamvm_loader::parse_beam(&read_input("raw BEAM input", &options.beam)?)
        .map_err(|error| CaptureNativeCodeError::Beam(error.to_string()))?;
    ensure_output_ready(&options.output)?;
    let bifs = dreamvm::build_bif_table();
    let runtime = reference.key().dimensions().runtime.clone();
    validate_runtime_identity(&runtime, &bifs)?;
    let module = lower_module(&repr, &bifs)?;
    exact_entry(&module, options.entry_label)?;
    let selected = NativeFunctionIdentity::new(options.entry_label, options.role);
    let key = static_artifact_key(module.metadata.source_identity, runtime)
        .map_err(|error| CaptureNativeCodeError::ArtifactKey(error.to_string()))?;
    let mut batch = NativeDiagnosticBatch::new(selected, &key);
    if let Some(artifact) =
        emit_static_module_artifact_with_diagnostics(&module, &key, &bifs, &mut batch)
            .map_err(|error| CaptureNativeCodeError::StaticCompile(error.to_string()))?
    {
        artifact
            .manifest()
            .validate_object(artifact.object())
            .map_err(|error| CaptureNativeCodeError::StaticArtifactInvalid(error.to_string()))?;
    }
    let record = exactly_one_record("object", batch)?;
    let directory = NativeDiagnosticDirectory::create(&options.output)
        .map_err(|error| CaptureNativeCodeError::Storage(error.to_string()))?;
    let written = directory
        .persist(&record)
        .map_err(|error| CaptureNativeCodeError::Storage(error.to_string()))?;
    Ok(CaptureResult {
        selected,
        comparison: key.digest(),
        path: written.path().to_owned(),
    })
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
    dreamvm_ir::lower(repr, bif_table)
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

fn exactly_one_record(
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
    Ok(record)
}
#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_jit_cranelift::emit_static_module_artifact;
    use std::collections::{BTreeMap, BTreeSet};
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
    fn real_sum32_capture_preserves_offline_object_evidence() {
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
        let record = NativeDiagnosticRecord::decode(&fs::read(&result.path).unwrap()).unwrap();
        assert!(matches!(record, NativeDiagnosticRecord::Definition(_)));
    }
}
