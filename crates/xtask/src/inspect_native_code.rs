use std::fmt::{self, Write as _};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_native_code::{
    ArtifactDimensions, ArtifactKeyDigest, ArtifactMaterialKind, CpuProfile, Endianness,
    NATIVE_DIAGNOSTIC_ENCODING_VERSION, NATIVE_DIAGNOSTIC_SCHEMA_VERSION, NativeCodePlacement,
    NativeDefinitionDiagnostic, NativeDiagnosticBackend, NativeDiagnosticProduct,
    NativeDiagnosticRecord, NativeDiagnosticRelocationTarget, NativeDiagnosticValue,
    NativeEmissionRecipe, NativeExecutionProduct, NativeFunctionIdentity, NativeFunctionRole,
    NativeSemanticDecision, NativeSourceLocation, ObjectFormat,
};

const DEFAULT_OBJDUMP: &str = "objdump";

pub(crate) fn cmd_inspect_native_code(args: &[String]) -> Result<(), String> {
    let options = InspectOptions::parse(args).map_err(|error| error.to_string())?;
    let output = inspect_native_code(&options).map_err(|error| error.to_string())?;
    print!("{output}");
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InspectOptions {
    input: PathBuf,
    entry_label: u32,
    role: NativeFunctionRole,
    artifact_digest: Option<ArtifactKeyDigest>,
    objdump: PathBuf,
}

impl InspectOptions {
    fn parse(args: &[String]) -> Result<Self, InspectNativeCodeError> {
        let mut input = None;
        let mut entry_label = None;
        let mut role = None;
        let mut artifact_digest = None;
        let mut objdump = None;
        let mut index = 0;

        while index < args.len() {
            match args[index].as_str() {
                "--entry-label" => {
                    let value = option_value(args, &mut index, "--entry-label")?;
                    set_once(
                        &mut entry_label,
                        value.parse::<u32>().map_err(|_| {
                            InspectNativeCodeError::Usage(format!(
                                "invalid --entry-label value `{value}`; expected a decimal u32"
                            ))
                        })?,
                        "--entry-label",
                    )?;
                }
                "--role" => {
                    let value = option_value(args, &mut index, "--role")?;
                    set_once(&mut role, parse_role(value)?, "--role")?;
                }
                "--artifact-digest" => {
                    let value = option_value(args, &mut index, "--artifact-digest")?;
                    set_once(
                        &mut artifact_digest,
                        parse_artifact_digest(value)?,
                        "--artifact-digest",
                    )?;
                }
                "--objdump" => {
                    let value = option_value(args, &mut index, "--objdump")?;
                    set_once(&mut objdump, PathBuf::from(value), "--objdump")?;
                }
                option if option.starts_with('-') => {
                    return Err(InspectNativeCodeError::Usage(format!(
                        "unknown inspect-native-code option `{option}`"
                    )));
                }
                path => {
                    set_once(&mut input, PathBuf::from(path), "diagnostic record path")?;
                }
            }
            index += 1;
        }

        Ok(Self {
            input: input.ok_or_else(|| {
                InspectNativeCodeError::Usage(format!(
                    "missing diagnostic record path; {}",
                    inspect_usage()
                ))
            })?,
            entry_label: entry_label.ok_or_else(|| {
                InspectNativeCodeError::Usage("missing required --entry-label".to_owned())
            })?,
            role: role.ok_or_else(|| {
                InspectNativeCodeError::Usage("missing required --role".to_owned())
            })?,
            artifact_digest,
            objdump: objdump.unwrap_or_else(|| PathBuf::from(DEFAULT_OBJDUMP)),
        })
    }
}

fn option_value<'a>(
    args: &'a [String],
    index: &mut usize,
    option: &'static str,
) -> Result<&'a str, InspectNativeCodeError> {
    *index += 1;
    args.get(*index).map(String::as_str).ok_or_else(|| {
        InspectNativeCodeError::Usage(format!("missing value for {option}; {}", inspect_usage()))
    })
}

fn set_once<T>(
    slot: &mut Option<T>,
    value: T,
    name: &'static str,
) -> Result<(), InspectNativeCodeError> {
    if slot.replace(value).is_some() {
        return Err(InspectNativeCodeError::Usage(format!(
            "duplicate {name} selector"
        )));
    }
    Ok(())
}

fn inspect_usage() -> &'static str {
    "usage: cargo xtask inspect-native-code <RECORD> --entry-label <U32> \
--role <ROLE> [--artifact-digest <SHA256>] [--objdump <PATH>]"
}

fn parse_role(value: &str) -> Result<NativeFunctionRole, InspectNativeCodeError> {
    match value {
        "entry" => Ok(NativeFunctionRole::Entry),
        "tail-body" => Ok(NativeFunctionRole::TailBody),
        "tail-entry" => Ok(NativeFunctionRole::TailEntry),
        "fused-call" => Ok(NativeFunctionRole::FusedCall),
        "fused-body" => Ok(NativeFunctionRole::FusedBody),
        "fused-entry" => Ok(NativeFunctionRole::FusedEntry),
        "fused-tail" => Ok(NativeFunctionRole::FusedTail),
        "execution-word-integer-entry" => Ok(NativeFunctionRole::ExecutionWordIntegerEntry),
        "execution-word-integer-body" => Ok(NativeFunctionRole::ExecutionWordIntegerBody),
        _ => Err(InspectNativeCodeError::Usage(format!(
            "invalid native role `{value}`; expected entry, tail-body, \
tail-entry, fused-call, fused-body, fused-entry, fused-tail, \
execution-word-integer-entry, or execution-word-integer-body"
        ))),
    }
}

fn parse_artifact_digest(value: &str) -> Result<ArtifactKeyDigest, InspectNativeCodeError> {
    if value.len() != 64 {
        return Err(InspectNativeCodeError::Usage(format!(
            "invalid --artifact-digest `{value}`; expected 64 lowercase hexadecimal characters"
        )));
    }
    let mut bytes = [0_u8; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let high = hex_nibble(pair[0]).ok_or_else(|| invalid_digest(value))?;
        let low = hex_nibble(pair[1]).ok_or_else(|| invalid_digest(value))?;
        bytes[index] = (high << 4) | low;
    }
    Ok(ArtifactKeyDigest::new(bytes))
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn invalid_digest(value: &str) -> InspectNativeCodeError {
    InspectNativeCodeError::Usage(format!(
        "invalid --artifact-digest `{value}`; expected 64 lowercase hexadecimal characters"
    ))
}

#[derive(Debug)]
enum InspectNativeCodeError {
    Usage(String),
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Decode(dreamvm_native_code::NativeDiagnosticError),
    RejectionHasNoRole,
    EntryLabelMismatch {
        requested: u32,
        actual: u32,
    },
    RoleMismatch {
        requested: NativeFunctionRole,
        actual: NativeFunctionRole,
    },
    MissingArtifactDigest {
        expected: ArtifactKeyDigest,
    },
    UnexpectedArtifactDigest {
        requested: ArtifactKeyDigest,
    },
    ArtifactDigestMismatch {
        requested: ArtifactKeyDigest,
        actual: ArtifactKeyDigest,
    },
    UnsupportedNativeProduct(&'static str),
    UnsupportedDisassemblyTarget(String),
    TemporaryDirectory(io::Error),
    WriteMachineCode {
        path: PathBuf,
        source: io::Error,
    },
    ToolSpawn {
        tool: PathBuf,
        operation: &'static str,
        source: io::Error,
    },
    ToolFailed {
        tool: PathBuf,
        operation: &'static str,
        status: String,
        stderr: String,
    },
    ToolOutputUtf8 {
        tool: PathBuf,
        operation: &'static str,
    },
}

impl fmt::Display for InspectNativeCodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => formatter.write_str(message),
            Self::Read { path, source } => write!(
                formatter,
                "cannot read native diagnostic record `{}`: {source}",
                path.display()
            ),
            Self::Decode(error) => write!(
                formatter,
                "cannot decode strict native diagnostic record: {error}"
            ),
            Self::RejectionHasNoRole => formatter.write_str(
                "native rejection records do not encode a definition role and cannot satisfy the required exact --role selector",
            ),
            Self::EntryLabelMismatch { requested, actual } => write!(
                formatter,
                "entry-label selector mismatch: requested {requested}, record contains {actual}"
            ),
            Self::RoleMismatch { requested, actual } => write!(
                formatter,
                "role selector mismatch: requested {}, record contains {}",
                role_name(*requested),
                role_name(*actual)
            ),
            Self::MissingArtifactDigest { expected } => write!(
                formatter,
                "record has artifact/comparison digest {expected}; pass --artifact-digest {expected}"
            ),
            Self::UnexpectedArtifactDigest { requested } => write!(
                formatter,
                "record has no artifact or comparison digest, but --artifact-digest {requested} was supplied"
            ),
            Self::ArtifactDigestMismatch { requested, actual } => write!(
                formatter,
                "artifact selector mismatch: requested {requested}, record contains {actual}"
            ),
            Self::UnsupportedNativeProduct(product) => write!(
                formatter,
                "native diagnostic product `{product}` is not supported by this diagnostic schema"
            ),
            Self::UnsupportedDisassemblyTarget(target) => write!(
                formatter,
                "native diagnostic target `{target}` is not supported by the raw x86_64 GNU/Linux disassembler"
            ),
            Self::TemporaryDirectory(source) => write!(
                formatter,
                "cannot create temporary directory for native disassembly: {source}"
            ),
            Self::WriteMachineCode { path, source } => write!(
                formatter,
                "cannot write temporary machine-code file `{}`: {source}",
                path.display()
            ),
            Self::ToolSpawn {
                tool,
                operation,
                source,
            } => write!(
                formatter,
                "cannot execute disassembler `{}` for {operation}: {source}; install GNU objdump or pass --objdump <PATH>",
                tool.display()
            ),
            Self::ToolFailed {
                tool,
                operation,
                status,
                stderr,
            } => write!(
                formatter,
                "disassembler `{}` failed during {operation} with {status}: {}; pass a working GNU-compatible tool with --objdump <PATH>",
                tool.display(),
                stderr.trim_end()
            ),
            Self::ToolOutputUtf8 { tool, operation } => write!(
                formatter,
                "disassembler `{}` returned non-UTF-8 {operation} output",
                tool.display()
            ),
        }
    }
}

impl std::error::Error for InspectNativeCodeError {}

fn validate_diagnostic_product(
    dimensions: &ArtifactDimensions,
) -> Result<(), InspectNativeCodeError> {
    if dimensions.product == NativeExecutionProduct::BorrowedNativeLoopAbi34 {
        return Err(InspectNativeCodeError::UnsupportedNativeProduct(
            "borrowed_native_loop_abi_3_4",
        ));
    }
    Ok(())
}

fn inspect_native_code(options: &InspectOptions) -> Result<String, InspectNativeCodeError> {
    let bytes = fs::read(&options.input).map_err(|source| InspectNativeCodeError::Read {
        path: options.input.clone(),
        source,
    })?;
    let record = NativeDiagnosticRecord::decode(&bytes).map_err(InspectNativeCodeError::Decode)?;
    let definition = match &record {
        NativeDiagnosticRecord::Definition(definition) => definition,
        NativeDiagnosticRecord::Rejection(_) => {
            return Err(InspectNativeCodeError::RejectionHasNoRole);
        }
    };

    let producer_dimensions = definition.producer.dimensions();
    validate_diagnostic_product(&producer_dimensions)?;
    if let Some(comparison) = &definition.comparison_artifact {
        validate_diagnostic_product(comparison.decode_key().dimensions())?;
    }
    validate_selectors(definition, options)?;
    validate_disassembly_target(&producer_dimensions)?;
    let disassembly = disassemble(&options.objdump, definition.evidence.machine_code.value())?;
    Ok(render_definition(definition, &disassembly))
}

fn validate_selectors(
    definition: &NativeDefinitionDiagnostic,
    options: &InspectOptions,
) -> Result<(), InspectNativeCodeError> {
    let function = definition.definition.shared().function();
    if function.entry_label() != options.entry_label {
        return Err(InspectNativeCodeError::EntryLabelMismatch {
            requested: options.entry_label,
            actual: function.entry_label(),
        });
    }
    if function.role() != options.role {
        return Err(InspectNativeCodeError::RoleMismatch {
            requested: options.role,
            actual: function.role(),
        });
    }

    let expected_digest = match definition.definition.product() {
        NativeDiagnosticProduct::StaticArtifact(digest) => Some(digest),
        NativeDiagnosticProduct::LiveJit => definition
            .comparison_artifact
            .as_ref()
            .map(|artifact| artifact.digest()),
    };
    match (options.artifact_digest, expected_digest) {
        (None, Some(expected)) => Err(InspectNativeCodeError::MissingArtifactDigest { expected }),
        (Some(requested), None) => {
            Err(InspectNativeCodeError::UnexpectedArtifactDigest { requested })
        }
        (Some(requested), Some(actual)) if requested != actual => {
            Err(InspectNativeCodeError::ArtifactDigestMismatch { requested, actual })
        }
        _ => Ok(()),
    }
}

fn validate_disassembly_target(
    dimensions: &ArtifactDimensions,
) -> Result<(), InspectNativeCodeError> {
    let target = &dimensions.target;
    if target.triple == "x86_64-unknown-linux-gnu"
        && target.object_format == ObjectFormat::Elf
        && target.endianness == Endianness::Little
        && target.pointer_width == 64
    {
        Ok(())
    } else {
        Err(InspectNativeCodeError::UnsupportedDisassemblyTarget(
            format!(
                "triple={:?} object-format={} endianness={} pointer-width={}",
                target.triple,
                object_format_name(target.object_format),
                endianness_name(target.endianness),
                target.pointer_width
            ),
        ))
    }
}

#[derive(Debug)]
struct Disassembly {
    tool: PathBuf,
    version: String,
    output: String,
}

fn disassemble(tool: &Path, machine_code: &[u8]) -> Result<Disassembly, InspectNativeCodeError> {
    let invocation_tool = if tool.is_relative() && tool.components().count() > 1 {
        std::env::current_dir()
            .map_err(|source| InspectNativeCodeError::ToolSpawn {
                tool: tool.to_owned(),
                operation: "relative tool path resolution",
                source,
            })?
            .join(tool)
    } else {
        tool.to_owned()
    };
    let version_output = Command::new(&invocation_tool)
        .arg("--version")
        .output()
        .map_err(|source| InspectNativeCodeError::ToolSpawn {
            tool: tool.to_owned(),
            operation: "version discovery",
            source,
        })?;
    let version = successful_tool_output(tool, "version discovery", version_output)?;

    let directory = tempfile::tempdir().map_err(InspectNativeCodeError::TemporaryDirectory)?;
    let binary_name = "native-code.bin";
    let binary_path = directory.path().join(binary_name);
    fs::write(&binary_path, machine_code).map_err(|source| {
        InspectNativeCodeError::WriteMachineCode {
            path: binary_path,
            source,
        }
    })?;
    let output = Command::new(&invocation_tool)
        .current_dir(directory.path())
        .args([
            "-D",
            "-b",
            "binary",
            "-m",
            "i386:x86-64",
            "-M",
            "intel",
            "--adjust-vma=0x0",
            "--no-show-raw-insn",
            binary_name,
        ])
        .output()
        .map_err(|source| InspectNativeCodeError::ToolSpawn {
            tool: tool.to_owned(),
            operation: "machine-code disassembly",
            source,
        })?;
    let output = successful_tool_output(tool, "machine-code disassembly", output)?;
    Ok(Disassembly {
        tool: tool.to_owned(),
        version,
        output,
    })
}

fn successful_tool_output(
    tool: &Path,
    operation: &'static str,
    output: std::process::Output,
) -> Result<String, InspectNativeCodeError> {
    if !output.status.success() {
        return Err(InspectNativeCodeError::ToolFailed {
            tool: tool.to_owned(),
            operation,
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    String::from_utf8(output.stdout).map_err(|_| InspectNativeCodeError::ToolOutputUtf8 {
        tool: tool.to_owned(),
        operation,
    })
}

fn render_definition(definition: &NativeDefinitionDiagnostic, disassembly: &Disassembly) -> String {
    let mut output = String::new();
    let shared = definition.definition.shared();
    let function = shared.function();

    section(&mut output, "selection");
    line(&mut output, "record", "definition");
    line(
        &mut output,
        "diagnostic-schema-version",
        NATIVE_DIAGNOSTIC_SCHEMA_VERSION,
    );
    line(
        &mut output,
        "diagnostic-encoding-version",
        NATIVE_DIAGNOSTIC_ENCODING_VERSION,
    );
    line(&mut output, "entry-label", function.entry_label());
    line(&mut output, "role", role_name(function.role()));
    line(&mut output, "symbol", quoted(&definition.symbol));
    match definition.catalog_entry {
        Some(ordinal) => line(&mut output, "catalog-entry", ordinal),
        None => line(&mut output, "catalog-entry", "none"),
    }
    for (index, mfa) in definition.definition.navigation().iter().enumerate() {
        writeln!(
            output,
            "navigation[{index}]: {:?}:{}/{} entry-label={}",
            mfa.module(),
            mfa.function(),
            mfa.arity(),
            mfa.entry_label()
        )
        .unwrap();
    }

    section(&mut output, "shared-product-identity");
    match shared.source() {
        dreamvm_loader::BeamSourceIdentity::RawBeam(raw) => line(&mut output, "raw-beam", raw),
        dreamvm_loader::BeamSourceIdentity::Synthetic => {
            line(&mut output, "raw-beam", "synthetic (non-durable)")
        }
    }
    line(&mut output, "backend", backend_name(definition.backend));
    match definition.definition.product() {
        NativeDiagnosticProduct::LiveJit => line(&mut output, "product", "live-jit"),
        NativeDiagnosticProduct::StaticArtifact(digest) => {
            line(&mut output, "product", "static-artifact");
            line(&mut output, "artifact-digest", digest);
        }
    }

    section(&mut output, "producer");
    line(
        &mut output,
        "producer-fingerprint",
        definition.producer.fingerprint(),
    );
    line(
        &mut output,
        "producer-contract-bytes",
        definition.producer.canonical_contract().len(),
    );
    render_dimensions(&mut output, "producer", &definition.producer.dimensions());

    section(&mut output, "comparison");
    match &definition.comparison_artifact {
        Some(comparison) => {
            line(&mut output, "comparison-digest", comparison.digest());
            line(&mut output, "comparison-raw-beam", comparison.raw_beam());
            line(
                &mut output,
                "comparison-key-bytes",
                comparison.canonical_bytes().len(),
            );
            render_dimensions(
                &mut output,
                "comparison",
                comparison.decode_key().dimensions(),
            );
        }
        None => line(&mut output, "comparison-artifact", "none"),
    }

    section(&mut output, "recipe");
    render_recipe(&mut output, &definition.recipe);

    section(&mut output, "source-table");
    for source in &definition.sources {
        writeln!(
            output,
            "source[{}]: {}",
            source.id().index(),
            source_location(source.origin())
        )
        .unwrap();
    }

    section(&mut output, "semantic-decisions");
    if definition.decisions.is_empty() {
        output.push_str("<none>\n");
    }
    for (index, decision) in definition.decisions.iter().enumerate() {
        writeln!(output, "decision[{index}]: {}", semantic_decision(decision)).unwrap();
    }

    section(&mut output, "raw-clif");
    render_text_evidence(&mut output, &definition.evidence.raw_clif);
    section(&mut output, "canonical-clif");
    render_text_evidence(&mut output, &definition.evidence.canonical_clif);
    section(&mut output, "vcode");
    match &definition.evidence.vcode {
        Some(vcode) => render_text_evidence(&mut output, vcode),
        None => output.push_str("<none>\n"),
    }

    section(&mut output, "machine-code");
    line(
        &mut output,
        "machine-sha256",
        definition.evidence.machine_code.sha256(),
    );
    line(
        &mut output,
        "machine-bytes",
        definition.evidence.machine_code.value().len(),
    );
    match &definition.evidence.placement {
        NativeCodePlacement::LiveAddress(address) => {
            line(
                &mut output,
                "placement",
                format_args!("live-address=0x{address:016x}"),
            );
            line(
                &mut output,
                "placement-comparability",
                "non-comparable process-local navigation only",
            );
        }
        NativeCodePlacement::ObjectSection { section, offset } => {
            line(
                &mut output,
                "placement",
                format_args!("object-section={section:?} offset=0x{offset:x}"),
            );
            line(&mut output, "placement-comparability", "static navigation");
        }
    }
    line(
        &mut output,
        "frame-to-fp-offset",
        definition.evidence.frame_to_fp_offset,
    );
    line(&mut output, "alignment", definition.evidence.alignment);
    output.push_str("hex:\n");
    render_hex(&mut output, definition.evidence.machine_code.value());

    section(&mut output, "source-ranges");
    for (index, range) in definition.evidence.source_ranges.iter().enumerate() {
        writeln!(
            output,
            "range[{index}]: start=0x{:x} end=0x{:x} source={}",
            range.start,
            range.end,
            range.source.index()
        )
        .unwrap();
    }

    section(&mut output, "relocations");
    if definition.evidence.relocations.is_empty() {
        output.push_str("<none>\n");
    }
    for (index, relocation) in definition.evidence.relocations.iter().enumerate() {
        writeln!(
            output,
            "relocation[{index}]: offset=0x{:x} width={} kind={} backend-kind={:?} target={} addend={}",
            relocation.offset,
            relocation.width,
            format_debug(relocation.kind),
            relocation.backend_kind,
            relocation_target(&relocation.target),
            relocation.addend
        )
        .unwrap();
    }

    section(&mut output, "disassembly");
    line(&mut output, "tool", quoted_path(&disassembly.tool));
    output.push_str("tool-version:\n");
    render_exact_block(&mut output, &disassembly.version);
    output.push_str("output:\n");
    render_exact_block(&mut output, &disassembly.output);
    output
}

fn backend_name(backend: NativeDiagnosticBackend) -> &'static str {
    match backend {
        NativeDiagnosticBackend::Cranelift => "cranelift",
    }
}

fn render_dimensions(output: &mut String, prefix: &str, dimensions: &ArtifactDimensions) {
    let schemas = dimensions.schemas;
    line(
        output,
        &format!("{prefix}.product"),
        match dimensions.product {
            NativeExecutionProduct::LegacyOwningAbi12 => "LegacyOwningAbi12",
            NativeExecutionProduct::ExecutionWordIntegerAbi20 => "ExecutionWordIntegerAbi20",
            NativeExecutionProduct::ScopedTermControlAbi30 => "ScopedTermControlAbi30",
            NativeExecutionProduct::BorrowedNativeLoopAbi34 => "BorrowedNativeLoopAbi34",
        },
    );
    let provider_abi = dimensions.product.abi_version();
    line(
        output,
        &format!("{prefix}.provider-abi"),
        format_args!("{}.{}", provider_abi.major(), provider_abi.minor()),
    );
    for (name, value) in [
        ("manifest", schemas.manifest()),
        ("lowering", schemas.lowering()),
        ("helper", schemas.helper()),
        ("dispatch", schemas.dispatch()),
        ("admission", schemas.admission()),
        ("deopt", schemas.deopt()),
        ("continuation", schemas.continuation()),
        ("cost", schemas.cost()),
    ] {
        line(output, &format!("{prefix}.schema.{name}"), value);
    }
    line(
        output,
        &format!("{prefix}.compiler.backend"),
        quoted(&dimensions.compiler.backend),
    );
    line(
        output,
        &format!("{prefix}.compiler.version"),
        quoted(&dimensions.compiler.version),
    );
    render_string_map(
        output,
        &format!("{prefix}.compiler.shared-flag"),
        &dimensions.compiler.shared_flags,
    );

    line(
        output,
        &format!("{prefix}.target.triple"),
        quoted(&dimensions.target.triple),
    );
    line(
        output,
        &format!("{prefix}.target.object-format"),
        object_format_name(dimensions.target.object_format),
    );
    line(
        output,
        &format!("{prefix}.target.endianness"),
        endianness_name(dimensions.target.endianness),
    );
    line(
        output,
        &format!("{prefix}.target.pointer-width"),
        dimensions.target.pointer_width,
    );
    line(
        output,
        &format!("{prefix}.target.cpu-profile"),
        cpu_profile(&dimensions.target.cpu_profile),
    );
    render_string_map(
        output,
        &format!("{prefix}.target.isa-flag"),
        &dimensions.target.isa_flags,
    );

    let codegen = &dimensions.codegen;
    for (name, value) in [
        ("optimization-level", codegen.optimization_level.as_str()),
        ("calling-convention", codegen.calling_convention.as_str()),
        ("relocation-model", codegen.relocation_model.as_str()),
        ("code-model", codegen.code_model.as_str()),
    ] {
        line(output, &format!("{prefix}.codegen.{name}"), quoted(value));
    }
    for (name, value) in [
        ("preserve-frame-pointers", codegen.preserve_frame_pointers),
        ("unwind", codegen.unwind),
        ("per-function-sections", codegen.per_function_sections),
        ("use-colocated-libcalls", codegen.use_colocated_libcalls),
    ] {
        line(output, &format!("{prefix}.codegen.{name}"), value);
    }

    let runtime = &dimensions.runtime;
    line(
        output,
        &format!("{prefix}.runtime.otp-release"),
        quoted(&runtime.otp_release),
    );
    line(
        output,
        &format!("{prefix}.runtime.profile"),
        quoted(&runtime.runtime_profile),
    );
    if runtime.runtime_archives.is_empty() {
        line(output, &format!("{prefix}.runtime.archive"), "<none>");
    }
    for (name, fingerprint) in &runtime.runtime_archives {
        writeln!(output, "{prefix}.runtime.archive[{name:?}]: {fingerprint}").unwrap();
    }
    render_string_set(
        output,
        &format!("{prefix}.runtime.feature"),
        &runtime.features,
    );
    render_string_set(
        output,
        &format!("{prefix}.runtime.capability"),
        &runtime.capabilities,
    );
    line(
        output,
        &format!("{prefix}.runtime.helper-abi"),
        runtime.helper_abi,
    );
    line(
        output,
        &format!("{prefix}.runtime.bif-abi"),
        runtime.bif_abi,
    );
}

fn render_string_map(
    output: &mut String,
    name: &str,
    values: &std::collections::BTreeMap<String, String>,
) {
    if values.is_empty() {
        line(output, name, "<none>");
    }
    for (key, value) in values {
        writeln!(output, "{name}[{key:?}]: {value:?}").unwrap();
    }
}

fn render_string_set(output: &mut String, name: &str, values: &std::collections::BTreeSet<String>) {
    if values.is_empty() {
        line(output, name, "<none>");
    }
    for (index, value) in values.iter().enumerate() {
        writeln!(output, "{name}[{index}]: {value:?}").unwrap();
    }
}

fn render_recipe(output: &mut String, recipe: &NativeEmissionRecipe) {
    match recipe {
        NativeEmissionRecipe::Ordinary { entry_label } => {
            line(output, "kind", "ordinary");
            line(output, "entry-label", entry_label);
        }
        NativeEmissionRecipe::ListFilterRemNeZero {
            entry_label,
            cost_pack,
        } => {
            line(output, "kind", "list-filter-rem-ne-zero");
            line(output, "entry-label", entry_label);
            line(output, "cost-pack", cost_pack);
        }
        NativeEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            calling_convention,
        } => {
            line(output, "kind", "recursion-body");
            line(output, "members", u32_list(members));
            line(output, "selected-entry", selected_entry);
            line(
                output,
                "calling-convention",
                format_debug(*calling_convention),
            );
        }
        NativeEmissionRecipe::TailEntryWrapper { body } => {
            line(output, "kind", "tail-entry-wrapper");
            line(output, "body", function_identity(*body));
        }
        NativeEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            line(output, "kind", "fused-call");
            line(output, "members", u32_list(members));
            line(output, "selected-entry", selected_entry);
        }
        NativeEmissionRecipe::FusedSharedBody { members } => {
            line(output, "kind", "fused-shared-body");
            line(output, "members", u32_list(members));
        }
        NativeEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            line(output, "kind", "fused-entry-wrapper");
            line(output, "entry-label", entry_label);
            line(output, "body", function_identity(*body));
        }
        NativeEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            line(output, "kind", "fused-tail");
            line(output, "members", u32_list(members));
            line(output, "selected-entry", selected_entry);
        }
    }
}

fn semantic_decision(decision: &NativeSemanticDecision) -> String {
    match decision {
        NativeSemanticDecision::TypeFactAvailable {
            fact_id,
            source,
            value,
            fact,
        } => format!(
            "type-fact-available fact={} source={} value={} type={}",
            fact_id.index(),
            source.index(),
            diagnostic_value(*value),
            format_debug(*fact)
        ),
        NativeSemanticDecision::TypeFactConsumed { fact_id, source } => format!(
            "type-fact-consumed fact={} source={}",
            fact_id.index(),
            source.index()
        ),
        NativeSemanticDecision::Guard {
            source,
            kind,
            disposition,
        } => format!(
            "guard source={} kind={} disposition={}",
            source.index(),
            format_debug(*kind),
            format_debug(*disposition)
        ),
        NativeSemanticDecision::HelperCall { source, helper } => format!(
            "helper-call source={} helper={:?} ordinal={}",
            source.index(),
            helper,
            helper.ordinal().get()
        ),
        NativeSemanticDecision::Materialization {
            source,
            kind,
            ordinal,
        } => format!(
            "materialization source={} kind={} ordinal={ordinal}",
            source.index(),
            material_kind(*kind)
        ),
        NativeSemanticDecision::Exit { source, kind } => format!(
            "exit source={} kind={}",
            source.index(),
            format_debug(*kind)
        ),
    }
}

fn render_text_evidence(output: &mut String, evidence: &dreamvm_native_code::NativeDiagnosticText) {
    line(output, "sha256", evidence.sha256());
    line(output, "utf8-bytes", evidence.value().len());
    output.push_str("text:\n");
    render_exact_block(output, evidence.value());
}

fn render_exact_block(output: &mut String, value: &str) {
    line(output, "exact-bytes", value.len());
    output.push_str("<<<\n");
    output.push_str(value);
    if !value.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(">>>\n");
}

fn render_hex(output: &mut String, bytes: &[u8]) {
    for (offset, chunk) in bytes.chunks(16).enumerate() {
        write!(output, "{:08x}:", offset * 16).unwrap();
        for byte in chunk {
            write!(output, " {byte:02x}").unwrap();
        }
        output.push('\n');
    }
}

fn source_location(location: NativeSourceLocation) -> String {
    match location {
        NativeSourceLocation::BeamInstruction { offset } => {
            format!("beam-offset={offset}")
        }
        NativeSourceLocation::Synthetic {
            kind,
            nearest_beam_offset,
        } => format!(
            "synthetic={} nearest-beam-offset={}",
            format_debug(kind),
            nearest_beam_offset
                .map(|offset| offset.to_string())
                .unwrap_or_else(|| "none".to_owned())
        ),
    }
}

fn relocation_target(target: &NativeDiagnosticRelocationTarget) -> String {
    match target {
        NativeDiagnosticRelocationTarget::Definition(function) => {
            format!("definition({})", function_identity(*function))
        }
        NativeDiagnosticRelocationTarget::Helper(helper) => {
            format!("helper({helper:?},ordinal={})", helper.ordinal().get())
        }
        NativeDiagnosticRelocationTarget::Symbol(symbol) => format!("symbol({symbol:?})"),
    }
}

fn function_identity(function: NativeFunctionIdentity) -> String {
    format!(
        "entry-label={} role={}",
        function.entry_label(),
        role_name(function.role())
    )
}

fn diagnostic_value(value: NativeDiagnosticValue) -> String {
    match value {
        NativeDiagnosticValue::X(index) => format!("x({index})"),
        NativeDiagnosticValue::Y(index) => format!("y({index})"),
        NativeDiagnosticValue::Temporary(index) => format!("temporary({index})"),
        NativeDiagnosticValue::Result => "result".to_owned(),
    }
}

fn role_name(role: NativeFunctionRole) -> &'static str {
    match role {
        NativeFunctionRole::Entry => "entry",
        NativeFunctionRole::TailBody => "tail-body",
        NativeFunctionRole::TailEntry => "tail-entry",
        NativeFunctionRole::FusedCall => "fused-call",
        NativeFunctionRole::FusedBody => "fused-body",
        NativeFunctionRole::FusedEntry => "fused-entry",
        NativeFunctionRole::FusedTail => "fused-tail",
        NativeFunctionRole::ExecutionWordIntegerEntry => "execution-word-integer-entry",
        NativeFunctionRole::ExecutionWordIntegerBody => "execution-word-integer-body",
        NativeFunctionRole::ScopedTermControlEntry => "scoped-term-control-entry",
        NativeFunctionRole::ScopedTermControlBody => "scoped-term-control-body",
        NativeFunctionRole::ScopedTermControlOperationThunk => {
            "scoped-term-control-operation-thunk"
        }
        NativeFunctionRole::BorrowedNativeLoopEntry => "unsupported-borrowed-native-loop-entry",
        NativeFunctionRole::BorrowedNativeLoopBody => "unsupported-borrowed-native-loop-body",
        NativeFunctionRole::BorrowedNativeLoopCallExtBoundary => {
            "unsupported-borrowed-native-loop-call-ext-boundary"
        }
    }
}

fn object_format_name(format: ObjectFormat) -> &'static str {
    match format {
        ObjectFormat::Elf => "elf",
        ObjectFormat::Coff => "coff",
        ObjectFormat::MachO => "mach-o",
    }
}

fn endianness_name(endianness: Endianness) -> &'static str {
    match endianness {
        Endianness::Little => "little",
        Endianness::Big => "big",
    }
}

fn cpu_profile(profile: &CpuProfile) -> String {
    match profile {
        CpuProfile::Baseline => "baseline".to_owned(),
        CpuProfile::Native { cpu_name } => format!("native cpu-name={cpu_name:?}"),
        CpuProfile::HostDetected { detector } => {
            format!("host-detected detector={detector:?}")
        }
    }
}

fn material_kind(kind: ArtifactMaterialKind) -> &'static str {
    match kind {
        ArtifactMaterialKind::LiteralEtf => "literal-etf",
        ArtifactMaterialKind::SelectCases => "select-cases",
        ArtifactMaterialKind::OperandEncoding => "operand-encoding",
        ArtifactMaterialKind::BitSyntaxCommands => "bit-syntax-commands",
        ArtifactMaterialKind::ModuleValueCoordinate => "module-value-coordinate",
        ArtifactMaterialKind::ModuleSelectCases => "module-select-cases",
    }
}

fn u32_list(values: &[u32]) -> String {
    let mut rendered = String::from("[");
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            rendered.push(',');
        }
        write!(rendered, "{value}").unwrap();
    }
    rendered.push(']');
    rendered
}

fn format_debug(value: impl fmt::Debug) -> String {
    format!("{value:?}")
}

fn quoted(value: &str) -> String {
    format!("{value:?}")
}

fn quoted_path(value: &Path) -> String {
    format!("{:?}", value.display().to_string())
}

fn section(output: &mut String, name: &str) {
    if !output.is_empty() {
        output.push('\n');
    }
    writeln!(output, "[{name}]").unwrap();
}

fn line(output: &mut String, name: &str, value: impl fmt::Display) {
    writeln!(output, "{name}: {value}").unwrap();
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};
    use dreamvm_native_code::{
        ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, Fingerprint,
        NativeCompilerEvidence, NativeDiagnosticArtifactKey, NativeDiagnosticBackend,
        NativeDiagnosticBytes, NativeDiagnosticDefinition, NativeDiagnosticMfa,
        NativeDiagnosticProducerIdentity, NativeDiagnosticRelocation,
        NativeDiagnosticRelocationKind, NativeDiagnosticText, NativeExitKind, NativeHelper,
        NativeMachineSourceRange, NativeSourceId, NativeSourceSite, PersistentArtifactKey,
        RuntimeIdentity, SyntheticSourceKind, TargetSpec, helper_abi_fingerprint,
    };

    use super::*;

    fn dimensions() -> ArtifactDimensions {
        ArtifactDimensions {
            product: NativeExecutionProduct::LegacyOwningAbi12,
            schemas: ArtifactSchemaVersions::new(1, 3, 1, 2, 4, 2, 3, 1),
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: "0.133.1".to_owned(),
                shared_flags: BTreeMap::from([
                    ("is_pic".to_owned(), "true".to_owned()),
                    ("opt_level".to_owned(), "speed".to_owned()),
                ]),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29.0".to_owned(),
                runtime_profile: "release".to_owned(),
                runtime_archives: BTreeMap::from([(
                    "dreamvm-runtime".to_owned(),
                    Fingerprint::new([0x91; 32]),
                )]),
                features: BTreeSet::from(["unsafe-jit".to_owned()]),
                capabilities: BTreeSet::from(["native-aot-v1".to_owned()]),
                helper_abi: helper_abi_fingerprint(),
                bif_abi: Fingerprint::new([0x92; 32]),
            },
        }
    }

    fn definition_record() -> NativeDiagnosticRecord {
        let raw = RawBeamSha256::new([0x11; 32]);
        let persistent =
            PersistentArtifactKey::try_new(BeamSourceIdentity::RawBeam(raw), dimensions()).unwrap();
        let comparison = NativeDiagnosticArtifactKey::new(&persistent);
        let function = NativeFunctionIdentity::new(7, NativeFunctionRole::Entry);
        let beam = NativeSourceId::from_index(0).unwrap();
        let guard = NativeSourceId::from_index(1).unwrap();
        NativeDiagnosticRecord::Definition(NativeDefinitionDiagnostic {
            definition: NativeDiagnosticDefinition::static_artifact(
                raw,
                persistent.digest(),
                function,
                vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
            ),
            producer: NativeDiagnosticProducerIdentity::new(raw, dimensions()),
            comparison_artifact: Some(comparison),
            backend: NativeDiagnosticBackend::Cranelift,
            recipe: NativeEmissionRecipe::Ordinary { entry_label: 7 },
            symbol: "dream_probe_run_1".to_owned(),
            catalog_entry: Some(3),
            sources: vec![
                NativeSourceSite::new(beam, NativeSourceLocation::BeamInstruction { offset: 41 }),
                NativeSourceSite::new(
                    guard,
                    NativeSourceLocation::Synthetic {
                        kind: SyntheticSourceKind::Guard,
                        nearest_beam_offset: Some(41),
                    },
                ),
            ],
            decisions: vec![
                NativeSemanticDecision::HelperCall {
                    source: beam,
                    helper: NativeHelper::StoreInt,
                },
                NativeSemanticDecision::Exit {
                    source: guard,
                    kind: NativeExitKind::Return,
                },
            ],
            evidence: Box::new(NativeCompilerEvidence {
                raw_clif: NativeDiagnosticText::new("function u0:0() {\n  return\n}"),
                canonical_clif: NativeDiagnosticText::new("function definition() {\n  return\n}"),
                vcode: Some(NativeDiagnosticText::new("block0:\n  ret")),
                machine_code: NativeDiagnosticBytes::new(vec![0x55, 0x90, 0x5d, 0xc3]),
                placement: NativeCodePlacement::ObjectSection {
                    section: ".text.dream_probe_run".to_owned(),
                    offset: 64,
                },
                source_ranges: vec![
                    NativeMachineSourceRange {
                        start: 0,
                        end: 2,
                        source: beam,
                    },
                    NativeMachineSourceRange {
                        start: 2,
                        end: 4,
                        source: guard,
                    },
                ],
                frame_to_fp_offset: 16,
                alignment: 16,
                relocations: vec![NativeDiagnosticRelocation {
                    offset: 0,
                    width: 1,
                    kind: NativeDiagnosticRelocationKind::Absolute,
                    backend_kind: "Abs1".to_owned(),
                    target: NativeDiagnosticRelocationTarget::Symbol("probe".to_owned()),
                    addend: 0,
                }],
            }),
        })
    }

    fn live_definition_record() -> NativeDiagnosticRecord {
        let mut record = definition_record();
        let NativeDiagnosticRecord::Definition(definition) = &mut record else {
            unreachable!();
        };
        let raw_beam = definition.producer.raw_beam();
        let function = definition.definition.shared().function();
        definition.definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(raw_beam),
            function,
            definition.definition.navigation().to_vec(),
        );
        definition.catalog_entry = None;
        definition.evidence.placement = NativeCodePlacement::LiveAddress(0x1234_5000);
        let mut producer_dimensions = definition.producer.dimensions();
        producer_dimensions.target.cpu_profile = CpuProfile::HostDetected {
            detector: "cranelift-native".to_owned(),
        };
        producer_dimensions
            .target
            .isa_flags
            .insert("has_sse2".to_owned(), "true".to_owned());
        definition.producer = NativeDiagnosticProducerIdentity::new(raw_beam, producer_dimensions);
        record
    }

    #[cfg(unix)]
    fn fake_objdump(directory: &Path, fail_disassembly: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = directory.join(if fail_disassembly {
            "failing-objdump"
        } else {
            "fake-objdump"
        });
        let body = if fail_disassembly {
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf 'fake-objdump 1.0\\n'; exit 0; fi\nprintf 'deliberate failure\\n' >&2\nexit 19\n"
        } else {
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf 'fake-objdump 1.0\\n'; exit 0; fi\nif [ \"$*\" != \"-D -b binary -m i386:x86-64 -M intel --adjust-vma=0x0 --no-show-raw-insn native-code.bin\" ]; then printf 'unexpected args: %s\\n' \"$*\" >&2; exit 18; fi\nprintf 'native-code.bin: file format binary\\n00000000 <.data>:\\n   0: nop\\n'\n"
        };
        fs::write(&path, body).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn write_record(directory: &Path, record: &NativeDiagnosticRecord) -> PathBuf {
        let path = directory.join("record.ndg");
        fs::write(&path, record.canonical_bytes().unwrap()).unwrap();
        path
    }

    fn artifact_digest(record: &NativeDiagnosticRecord) -> ArtifactKeyDigest {
        let NativeDiagnosticRecord::Definition(definition) = record else {
            unreachable!();
        };
        match definition.definition.product() {
            NativeDiagnosticProduct::StaticArtifact(digest) => digest,
            NativeDiagnosticProduct::LiveJit => definition
                .comparison_artifact
                .as_ref()
                .expect("live fixture has a comparison artifact")
                .digest(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn rendering_is_deterministic_and_invokes_the_selected_disassembler() {
        let directory = tempfile::tempdir().unwrap();
        let record = definition_record();
        let options = InspectOptions {
            input: write_record(directory.path(), &record),
            entry_label: 7,
            role: NativeFunctionRole::Entry,
            artifact_digest: Some(artifact_digest(&record)),
            objdump: fake_objdump(directory.path(), false),
        };

        let first = inspect_native_code(&options).unwrap();
        let second = inspect_native_code(&options).unwrap();
        assert_eq!(first, second);
        assert!(first.contains("[shared-product-identity]"));
        assert!(first.contains("producer.product: LegacyOwningAbi12"));
        assert!(first.contains("producer.provider-abi: 1.2"));
        assert!(first.contains("comparison.product: LegacyOwningAbi12"));
        assert!(first.contains("comparison.provider-abi: 1.2"));
        assert!(first.contains("source[0]: beam-offset=41"));
        assert!(first.contains("source[1]: synthetic=Guard nearest-beam-offset=41"));
        assert!(first.contains("producer.compiler.version: \"0.133.1\""));
        assert!(first.contains("comparison-digest:"));
        assert!(first.contains("machine-sha256:"));
        assert!(first.contains("00000000: 55 90 5d c3"));
        assert!(first.contains("fake-objdump 1.0"));
        assert!(first.contains("native-code.bin: file format binary"));
    }

    #[cfg(unix)]
    #[test]
    fn exact_selectors_fail_before_disassembly() {
        let directory = tempfile::tempdir().unwrap();
        let record = definition_record();
        let base = InspectOptions {
            input: write_record(directory.path(), &record),
            entry_label: 7,
            role: NativeFunctionRole::Entry,
            artifact_digest: Some(artifact_digest(&record)),
            objdump: directory.path().join("must-not-run"),
        };

        let mut wrong_entry = base.clone();
        wrong_entry.entry_label = 8;
        assert!(matches!(
            inspect_native_code(&wrong_entry),
            Err(InspectNativeCodeError::EntryLabelMismatch { .. })
        ));

        let mut wrong_role = base.clone();
        wrong_role.role = NativeFunctionRole::TailBody;
        assert!(matches!(
            inspect_native_code(&wrong_role),
            Err(InspectNativeCodeError::RoleMismatch { .. })
        ));

        let mut missing_digest = base.clone();
        missing_digest.artifact_digest = None;
        assert!(matches!(
            inspect_native_code(&missing_digest),
            Err(InspectNativeCodeError::MissingArtifactDigest { .. })
        ));

        let mut wrong_digest = base;
        wrong_digest.artifact_digest = Some(ArtifactKeyDigest::new([0x77; 32]));
        assert!(matches!(
            inspect_native_code(&wrong_digest),
            Err(InspectNativeCodeError::ArtifactDigestMismatch { .. })
        ));
    }

    #[test]
    fn damaged_input_reports_the_strict_codec_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("damaged.ndg");
        fs::write(&path, b"not a diagnostic").unwrap();
        let options = InspectOptions {
            input: path,
            entry_label: 7,
            role: NativeFunctionRole::Entry,
            artifact_digest: None,
            objdump: PathBuf::from("must-not-run"),
        };

        assert!(matches!(
            inspect_native_code(&options),
            Err(InspectNativeCodeError::Decode(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn host_detected_live_x86_64_is_disassembled_and_address_is_noncomparable() {
        let directory = tempfile::tempdir().unwrap();
        let record = live_definition_record();
        let options = InspectOptions {
            input: write_record(directory.path(), &record),
            entry_label: 7,
            role: NativeFunctionRole::Entry,
            artifact_digest: Some(artifact_digest(&record)),
            objdump: fake_objdump(directory.path(), false),
        };

        let output = inspect_native_code(&options).unwrap();
        assert!(output.contains("host-detected detector=\"cranelift-native\""));
        assert!(output.contains("producer.target.isa-flag[\"has_sse2\"]: \"true\""));
        assert!(output.contains("live-address=0x0000000012345000"));
        assert!(output.contains("non-comparable process-local navigation only"));
    }

    #[test]
    fn non_x86_64_or_non_elf_producer_is_rejected_before_disassembly() {
        let directory = tempfile::tempdir().unwrap();
        for mutate in [
            |dimensions: &mut ArtifactDimensions| {
                dimensions.target.triple = "aarch64-unknown-linux-gnu".to_owned();
            },
            |dimensions: &mut ArtifactDimensions| {
                dimensions.target.object_format = ObjectFormat::Coff;
            },
        ] {
            let mut record = definition_record();
            let NativeDiagnosticRecord::Definition(definition) = &mut record else {
                unreachable!();
            };
            let mut producer_dimensions = definition.producer.dimensions();
            mutate(&mut producer_dimensions);
            definition.producer = NativeDiagnosticProducerIdentity::new(
                definition.producer.raw_beam(),
                producer_dimensions,
            );
            let options = InspectOptions {
                input: write_record(directory.path(), &record),
                entry_label: 7,
                role: NativeFunctionRole::Entry,
                artifact_digest: Some(artifact_digest(&record)),
                objdump: directory.path().join("must-not-run"),
            };

            assert!(matches!(
                inspect_native_code(&options),
                Err(InspectNativeCodeError::UnsupportedDisassemblyTarget(_))
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn failing_disassembler_is_typed_and_actionable() {
        let directory = tempfile::tempdir().unwrap();
        let record = definition_record();
        let options = InspectOptions {
            input: write_record(directory.path(), &record),
            entry_label: 7,
            role: NativeFunctionRole::Entry,
            artifact_digest: Some(artifact_digest(&record)),
            objdump: fake_objdump(directory.path(), true),
        };

        let error = inspect_native_code(&options).unwrap_err();
        assert!(matches!(error, InspectNativeCodeError::ToolFailed { .. }));
        assert!(error.to_string().contains("--objdump <PATH>"));
        assert!(error.to_string().contains("deliberate failure"));
    }

    #[test]
    fn missing_disassembler_is_typed_and_actionable() {
        let directory = tempfile::tempdir().unwrap();
        let record = definition_record();
        let options = InspectOptions {
            input: write_record(directory.path(), &record),
            entry_label: 7,
            role: NativeFunctionRole::Entry,
            artifact_digest: Some(artifact_digest(&record)),
            objdump: directory.path().join("missing-objdump"),
        };

        let error = inspect_native_code(&options).unwrap_err();
        assert!(matches!(error, InspectNativeCodeError::ToolSpawn { .. }));
        assert!(error.to_string().contains("--objdump <PATH>"));
        assert!(error.to_string().contains("install GNU objdump"));
    }

    #[test]
    fn command_line_requires_exact_definition_selectors() {
        let args = vec![
            "record.ndg".to_owned(),
            "--entry-label".to_owned(),
            "7".to_owned(),
            "--role".to_owned(),
            "entry".to_owned(),
            "--artifact-digest".to_owned(),
            "11".repeat(32),
        ];
        let parsed = InspectOptions::parse(&args).unwrap();
        assert_eq!(parsed.input, PathBuf::from("record.ndg"));
        assert_eq!(parsed.entry_label, 7);
        assert_eq!(parsed.role, NativeFunctionRole::Entry);
        assert_eq!(
            parsed.artifact_digest,
            Some(ArtifactKeyDigest::new([0x11; 32]))
        );

        assert!(InspectOptions::parse(&["record.ndg".to_owned()]).is_err());
    }
}
