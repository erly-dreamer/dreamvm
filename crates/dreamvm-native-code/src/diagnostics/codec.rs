use crate::wire::{BoundedLenError, LeReader, LeWriter};
use crate::{
    ArtifactKeyDigest, ArtifactMaterialKind, HelperOrdinal, NativeFunctionIdentity,
    NativeFunctionRole, NativeHelper,
};
use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};

use super::identity::*;

pub(crate) const NATIVE_DIAGNOSTIC_MAGIC: &[u8; 8] = b"DREAMNDG";

impl From<BoundedLenError> for NativeDiagnosticError {
    fn from(value: BoundedLenError) -> Self {
        match value {
            BoundedLenError::Truncated => Self::Truncated,
            BoundedLenError::Limit { what, limit, .. } => Self::LimitExceeded {
                field: what,
                maximum: limit,
            },
            BoundedLenError::HostSize(what) => Self::LimitExceeded {
                field: what,
                maximum: usize::MAX,
            },
        }
    }
}

fn unknown_tag(field: &'static str, tag: impl Into<u64>) -> NativeDiagnosticError {
    NativeDiagnosticError::UnknownTag {
        field,
        tag: tag.into(),
    }
}

pub(crate) fn encode_record(
    record: &NativeDiagnosticRecord,
) -> Result<Vec<u8>, NativeDiagnosticError> {
    record.validate()?;
    let mut writer = LeWriter::new();
    writer.fixed(NATIVE_DIAGNOSTIC_MAGIC);
    writer.u32(NATIVE_DIAGNOSTIC_ENCODING_VERSION);
    writer.u32(NATIVE_DIAGNOSTIC_SCHEMA_VERSION);
    writer.u32(0);
    match record {
        NativeDiagnosticRecord::Definition(rec) => {
            writer.u8(1);
            writer.reserved_u24();
            encode_definition_writer(&mut writer, rec);
        }
        NativeDiagnosticRecord::Rejection(rec) => {
            writer.u8(2);
            writer.reserved_u24();
            encode_rejection_writer(&mut writer, rec);
        }
    }
    Ok(writer.into_inner())
}

pub(crate) fn decode_record(
    bytes: &[u8],
    limits: NativeDiagnosticDecodeLimits,
) -> Result<NativeDiagnosticRecord, NativeDiagnosticError> {
    if bytes.len() > limits.max_record_bytes {
        return Err(NativeDiagnosticError::RecordTooLarge {
            actual: bytes.len(),
            maximum: limits.max_record_bytes,
        });
    }
    let mut input = DiagnosticReader::new(bytes, limits);
    if input.take(8)? != NATIVE_DIAGNOSTIC_MAGIC {
        return Err(NativeDiagnosticError::InvalidMagic);
    }
    let encoding = input.u32()?;
    if encoding != NATIVE_DIAGNOSTIC_ENCODING_VERSION {
        return Err(NativeDiagnosticError::UnsupportedEncodingVersion(encoding));
    }
    let schema = input.u32()?;
    if schema != NATIVE_DIAGNOSTIC_SCHEMA_VERSION {
        return Err(NativeDiagnosticError::UnsupportedSchemaVersion(schema));
    }
    input.reserved_u32()?;
    let tag = input.u8()?;
    input.reserved_u24()?;
    let record = match tag {
        1 => NativeDiagnosticRecord::Definition(decode_definition(&mut input)?),
        2 => NativeDiagnosticRecord::Rejection(decode_rejection(&mut input)?),
        tag => return Err(unknown_tag("record", tag)),
    };
    if !input.is_empty() {
        return Err(NativeDiagnosticError::TrailingBytes);
    }
    record.validate()?;
    Ok(record)
}

#[cfg(test)]
pub(crate) fn encode_definition(output: &mut Vec<u8>, record: &NativeDefinitionDiagnostic) {
    let mut writer = LeWriter(std::mem::take(output));
    encode_definition_writer(&mut writer, record);
    *output = writer.0;
}

#[cfg(test)]
pub(crate) fn encode_rejection(output: &mut Vec<u8>, record: &NativeRejectionDiagnostic) {
    let mut writer = LeWriter(std::mem::take(output));
    encode_rejection_writer(&mut writer, record);
    *output = writer.0;
}

fn encode_definition_writer(writer: &mut LeWriter, record: &NativeDefinitionDiagnostic) {
    let BeamSourceIdentity::RawBeam(raw) = record.definition.shared.source else {
        unreachable!("validated durable definition has raw BEAM identity")
    };
    writer.fixed(raw.as_bytes());
    encode_function(writer, record.definition.shared.function);
    match record.definition.product {
        NativeDiagnosticProduct::LiveJit => writer.u8(1),
        NativeDiagnosticProduct::StaticArtifact(artifact) => {
            writer.u8(2);
            writer.fixed(artifact.as_bytes());
        }
    }
    writer.reserved_u24();
    encode_navigation(writer, record.definition.navigation());
    encode_producer(writer, &record.producer);
    encode_optional_artifact(writer, record.comparison_artifact.as_ref());
    writer.u8(record.backend as u8);
    writer.reserved_u24();
    encode_recipe(writer, &record.recipe);
    writer.string(&record.symbol);
    encode_optional_u32(writer, record.catalog_entry);
    writer.u64(record.sources.len() as u64);
    for source in &record.sources {
        encode_source_site(writer, *source);
    }
    writer.u64(record.decisions.len() as u64);
    for decision in &record.decisions {
        encode_decision(writer, decision);
    }
    encode_evidence(writer, &record.evidence);
}

fn encode_rejection_writer(writer: &mut LeWriter, record: &NativeRejectionDiagnostic) {
    writer.fixed(record.raw_beam.as_bytes());
    encode_producer(writer, &record.producer);
    encode_optional_artifact(writer, record.comparison_artifact.as_ref());
    writer.u8(record.backend as u8);
    match record.product {
        NativeDiagnosticProduct::LiveJit => writer.u8(1),
        NativeDiagnosticProduct::StaticArtifact(artifact) => {
            writer.u8(2);
            writer.fixed(artifact.as_bytes());
        }
    }
    writer.u16(0);
    writer.u32(record.entry_label);
    encode_navigation(writer, &record.navigation);
    writer.u8(record.phase as u8);
    writer.u8(record.reason as u8);
    writer.u16(0);
    writer.string(&record.detail);
    match record.source {
        Some(source) => {
            writer.u8(1);
            writer.reserved_u24();
            encode_source_location(writer, source);
        }
        None => {
            writer.u8(0);
            writer.reserved_u24();
        }
    }
}

fn encode_navigation(writer: &mut LeWriter, navigation: &[NativeDiagnosticMfa]) {
    writer.u64(navigation.len() as u64);
    for mfa in navigation {
        writer.string(&mfa.module);
        writer.string(&mfa.function);
        writer.u32(mfa.arity);
        writer.u32(mfa.entry_label);
    }
}

fn encode_function(writer: &mut LeWriter, function: NativeFunctionIdentity) {
    writer.u32(function.entry_label());
    writer.u8(function.role().code());
    writer.reserved_u24();
}

fn encode_artifact_key(writer: &mut LeWriter, artifact_key: &NativeDiagnosticArtifactKey) {
    writer.bytes(&artifact_key.canonical_bytes);
}

fn encode_producer(writer: &mut LeWriter, producer: &NativeDiagnosticProducerIdentity) {
    writer.bytes(&producer.canonical_contract);
}

fn encode_optional_artifact(
    writer: &mut LeWriter,
    artifact_key: Option<&NativeDiagnosticArtifactKey>,
) {
    match artifact_key {
        Some(artifact_key) => {
            writer.u8(1);
            writer.reserved_u24();
            encode_artifact_key(writer, artifact_key);
        }
        None => {
            writer.u8(0);
            writer.reserved_u24();
        }
    }
}

fn encode_optional_u32(writer: &mut LeWriter, value: Option<u32>) {
    match value {
        Some(value) => {
            writer.u8(1);
            writer.reserved_u24();
            writer.u32(value);
        }
        None => {
            writer.u8(0);
            writer.reserved_u24();
        }
    }
}

fn encode_recipe(writer: &mut LeWriter, recipe: &NativeEmissionRecipe) {
    match recipe {
        NativeEmissionRecipe::Ordinary { entry_label } => {
            writer.u8(1);
            writer.reserved_u24();
            writer.u32(*entry_label);
        }
        NativeEmissionRecipe::ListFilterRemNeZero {
            entry_label,
            cost_pack,
        } => {
            writer.u8(2);
            writer.reserved_u24();
            writer.u32(*entry_label);
            writer.u64(*cost_pack);
        }
        NativeEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            calling_convention,
        } => {
            writer.u8(3);
            writer.u8(*calling_convention as u8);
            writer.u16(0);
            encode_members(writer, members);
            writer.u32(*selected_entry);
        }
        NativeEmissionRecipe::TailEntryWrapper { body } => {
            writer.u8(4);
            writer.reserved_u24();
            encode_function(writer, *body);
        }
        NativeEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            writer.u8(5);
            writer.reserved_u24();
            encode_members(writer, members);
            writer.u32(*selected_entry);
        }
        NativeEmissionRecipe::FusedSharedBody { members } => {
            writer.u8(6);
            writer.reserved_u24();
            encode_members(writer, members);
        }
        NativeEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            writer.u8(7);
            writer.reserved_u24();
            writer.u32(*entry_label);
            encode_function(writer, *body);
        }
        NativeEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            writer.u8(8);
            writer.reserved_u24();
            encode_members(writer, members);
            writer.u32(*selected_entry);
        }
    }
}

fn encode_members(writer: &mut LeWriter, members: &[u32]) {
    writer.u64(members.len() as u64);
    for member in members {
        writer.u32(*member);
    }
}

fn encode_source_site(writer: &mut LeWriter, site: NativeSourceSite) {
    writer.u32(site.id.cranelift_bits());
    encode_source_location(writer, site.origin);
}

fn encode_source_location(writer: &mut LeWriter, location: NativeSourceLocation) {
    match location {
        NativeSourceLocation::BeamInstruction { offset } => {
            writer.u8(1);
            writer.reserved_u24();
            writer.u64(offset);
        }
        NativeSourceLocation::Synthetic {
            kind,
            nearest_beam_offset,
        } => {
            writer.u8(2);
            writer.u8(kind as u8);
            writer.u16(0);
            match nearest_beam_offset {
                Some(offset) => {
                    writer.u8(1);
                    writer.reserved_u56();
                    writer.u64(offset);
                }
                None => {
                    writer.u8(0);
                    writer.reserved_u56();
                }
            }
        }
    }
}

fn encode_decision(writer: &mut LeWriter, decision: &NativeSemanticDecision) {
    match decision {
        NativeSemanticDecision::TypeFactAvailable {
            fact_id,
            source,
            value,
            fact,
        } => {
            writer.u8(1);
            writer.u8(*fact as u8);
            writer.u16(0);
            writer.u32(fact_id.index() as u32);
            writer.u32(source.cranelift_bits());
            encode_value(writer, *value);
        }
        NativeSemanticDecision::TypeFactConsumed { fact_id, source } => {
            writer.u8(2);
            writer.reserved_u24();
            writer.u32(source.cranelift_bits());
            writer.u32(fact_id.index() as u32);
        }
        NativeSemanticDecision::Guard {
            source,
            kind,
            disposition,
        } => {
            writer.u8(3);
            writer.u8(*kind as u8);
            writer.u8(*disposition as u8);
            writer.u8(0);
            writer.u32(source.cranelift_bits());
        }
        NativeSemanticDecision::HelperCall { source, helper } => {
            writer.u8(4);
            writer.reserved_u24();
            writer.u32(source.cranelift_bits());
            writer.u32(helper.ordinal().get());
        }
        NativeSemanticDecision::Materialization {
            source,
            kind,
            ordinal,
        } => {
            writer.u8(5);
            writer.u8(*kind as u8);
            writer.u16(0);
            writer.u32(source.cranelift_bits());
            writer.u32(*ordinal);
        }
        NativeSemanticDecision::Exit { source, kind } => {
            writer.u8(6);
            writer.u8(*kind as u8);
            writer.u16(0);
            writer.u32(source.cranelift_bits());
        }
    }
}

fn encode_value(writer: &mut LeWriter, value: NativeDiagnosticValue) {
    match value {
        NativeDiagnosticValue::X(index) => {
            writer.u8(1);
            writer.reserved_u24();
            writer.u32(index);
        }
        NativeDiagnosticValue::Y(index) => {
            writer.u8(2);
            writer.reserved_u24();
            writer.u32(index);
        }
        NativeDiagnosticValue::Temporary(index) => {
            writer.u8(3);
            writer.reserved_u24();
            writer.u32(index);
        }
        NativeDiagnosticValue::Result => {
            writer.u8(4);
            writer.reserved_u24();
        }
    }
}

fn encode_evidence(writer: &mut LeWriter, evidence: &NativeCompilerEvidence) {
    encode_text(writer, &evidence.raw_clif);
    encode_text(writer, &evidence.canonical_clif);
    match &evidence.vcode {
        Some(vcode) => {
            writer.u8(1);
            writer.reserved_u24();
            encode_text(writer, vcode);
        }
        None => {
            writer.u8(0);
            writer.reserved_u24();
        }
    }
    encode_bytes(writer, &evidence.machine_code);
    match &evidence.placement {
        NativeCodePlacement::LiveAddress(address) => {
            writer.u8(1);
            writer.reserved_u24();
            writer.u64(*address);
        }
        NativeCodePlacement::ObjectSection { section, offset } => {
            writer.u8(2);
            writer.reserved_u24();
            writer.string(section);
            writer.u64(*offset);
        }
    }
    writer.u64(evidence.source_ranges.len() as u64);
    for range in &evidence.source_ranges {
        writer.u32(range.start);
        writer.u32(range.end);
        writer.u32(range.source.cranelift_bits());
    }
    writer.u32(evidence.frame_to_fp_offset);
    writer.u32(evidence.alignment);
    writer.u64(evidence.relocations.len() as u64);
    for relocation in &evidence.relocations {
        writer.u32(relocation.offset);
        writer.u8(relocation.width);
        writer.u8(relocation.kind as u8);
        writer.u16(0);
        writer.string(&relocation.backend_kind);
        encode_relocation_target(writer, &relocation.target);
        writer.i64(relocation.addend);
    }
}

fn encode_relocation_target(writer: &mut LeWriter, target: &NativeDiagnosticRelocationTarget) {
    match target {
        NativeDiagnosticRelocationTarget::Definition(function) => {
            writer.u8(1);
            writer.reserved_u24();
            encode_function(writer, *function);
        }
        NativeDiagnosticRelocationTarget::Helper(helper) => {
            writer.u8(2);
            writer.reserved_u24();
            writer.u32(helper.ordinal().get());
        }
        NativeDiagnosticRelocationTarget::Symbol(symbol) => {
            writer.u8(3);
            writer.reserved_u24();
            writer.string(symbol);
        }
    }
}

fn encode_text(writer: &mut LeWriter, text: &NativeDiagnosticText) {
    writer.string(&text.value);
    writer.fixed(text.sha256.as_bytes());
}

fn encode_bytes(writer: &mut LeWriter, bytes: &NativeDiagnosticBytes) {
    writer.bytes(&bytes.value);
    writer.fixed(bytes.sha256.as_bytes());
}

#[cfg(test)]
pub(crate) fn put_u8(output: &mut Vec<u8>, value: u8) {
    output.push(value);
}

#[cfg(test)]
pub(crate) fn put_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
pub(crate) fn put_u24_reserved(output: &mut Vec<u8>) {
    output.extend_from_slice(&[0; 3]);
}

fn decode_definition(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDefinitionDiagnostic, NativeDiagnosticError> {
    let raw = RawBeamSha256::new(input.array32()?);
    let function = decode_function(input)?;
    let product = match input.u8()? {
        1 => NativeDiagnosticProduct::LiveJit,
        2 => NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new(input.array32()?)),
        tag => return Err(unknown_tag("product", tag)),
    };
    input.reserved_u24()?;
    let navigation = decode_navigation(input)?;
    let definition = match product {
        NativeDiagnosticProduct::LiveJit => NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(raw),
            function,
            navigation,
        ),
        NativeDiagnosticProduct::StaticArtifact(artifact) => {
            NativeDiagnosticDefinition::static_artifact(raw, artifact, function, navigation)
        }
    };
    let producer = decode_producer(input)?;
    let comparison_artifact = decode_optional_artifact(input)?;
    let backend = decode_backend(input.u8()?)?;
    input.reserved_u24()?;
    let recipe = decode_recipe(input)?;
    let symbol = input.string("symbol")?;
    let catalog_entry = decode_optional_u32(input)?;
    let source_count = input.count("sources", input.limits.max_source_entries)?;
    let mut sources = Vec::new();
    for _ in 0..source_count {
        sources.push(decode_source_site(input)?);
    }
    let decision_count = input.count("decisions", input.limits.max_decisions)?;
    let mut decisions = Vec::new();
    for _ in 0..decision_count {
        decisions.push(decode_decision(input)?);
    }
    let evidence = decode_evidence(input)?;
    Ok(NativeDefinitionDiagnostic {
        definition,
        producer,
        comparison_artifact,
        backend,
        recipe,
        symbol,
        catalog_entry,
        sources,
        decisions,
        evidence: Box::new(evidence),
    })
}

fn decode_rejection(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeRejectionDiagnostic, NativeDiagnosticError> {
    let raw_beam = RawBeamSha256::new(input.array32()?);
    let producer = decode_producer(input)?;
    let comparison_artifact = decode_optional_artifact(input)?;
    let backend = decode_backend(input.u8()?)?;
    let product = match input.u8()? {
        1 => NativeDiagnosticProduct::LiveJit,
        2 => NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new(input.array32()?)),
        tag => return Err(unknown_tag("product", tag)),
    };
    input.reserved_u16()?;
    let entry_label = input.u32()?;
    let navigation = decode_navigation(input)?;
    let phase = decode_rejection_phase(input.u8()?)?;
    let reason = decode_rejection_reason(input.u8()?)?;
    input.reserved_u16()?;
    let detail = input.string("rejection detail")?;
    let source = match input.u8()? {
        0 => {
            input.reserved_u24()?;
            None
        }
        1 => {
            input.reserved_u24()?;
            Some(decode_source_location(input)?)
        }
        tag => return Err(unknown_tag("rejection source option", tag)),
    };
    Ok(NativeRejectionDiagnostic {
        raw_beam,
        producer,
        comparison_artifact,
        backend,
        product,
        entry_label,
        navigation,
        phase,
        reason,
        detail,
        source,
    })
}

fn decode_navigation(
    input: &mut DiagnosticReader<'_>,
) -> Result<Vec<NativeDiagnosticMfa>, NativeDiagnosticError> {
    let count = input.count("navigation", input.limits.max_navigation_entries)?;
    let mut navigation = Vec::new();
    for _ in 0..count {
        navigation.push(NativeDiagnosticMfa::new(
            input.string("module")?,
            input.string("function")?,
            input.u32()?,
            input.u32()?,
        ));
    }
    Ok(navigation)
}

fn decode_backend(tag: u8) -> Result<NativeDiagnosticBackend, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeDiagnosticBackend::Cranelift),
        tag => Err(unknown_tag("backend", tag)),
    }
}

fn decode_function(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeFunctionIdentity, NativeDiagnosticError> {
    let entry_label = input.u32()?;
    let role = decode_role(input.u8()?)?;
    input.reserved_u24()?;
    Ok(NativeFunctionIdentity::new(entry_label, role))
}

pub(crate) fn decode_role(tag: u8) -> Result<NativeFunctionRole, NativeDiagnosticError> {
    NativeFunctionRole::from_code(tag).ok_or_else(|| unknown_tag("function role", tag))
}

fn decode_artifact_key(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticArtifactKey, NativeDiagnosticError> {
    let len = input.count("artifact key", input.limits.max_artifact_key_bytes)?;
    NativeDiagnosticArtifactKey::decode(input.take(len)?.to_vec())
}

fn decode_producer(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticProducerIdentity, NativeDiagnosticError> {
    let len = input.count("producer identity", input.limits.max_artifact_key_bytes)?;
    NativeDiagnosticProducerIdentity::decode(input.take(len)?.to_vec())
}

fn decode_optional_artifact(
    input: &mut DiagnosticReader<'_>,
) -> Result<Option<NativeDiagnosticArtifactKey>, NativeDiagnosticError> {
    match input.u8()? {
        0 => {
            input.reserved_u24()?;
            Ok(None)
        }
        1 => {
            input.reserved_u24()?;
            Ok(Some(decode_artifact_key(input)?))
        }
        tag => Err(unknown_tag("comparison artifact option", tag)),
    }
}

fn decode_optional_u32(
    input: &mut DiagnosticReader<'_>,
) -> Result<Option<u32>, NativeDiagnosticError> {
    match input.u8()? {
        0 => {
            input.reserved_u24()?;
            Ok(None)
        }
        1 => {
            input.reserved_u24()?;
            Ok(Some(input.u32()?))
        }
        tag => Err(unknown_tag("integer option", tag)),
    }
}

fn decode_recipe(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeEmissionRecipe, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::Ordinary {
                entry_label: input.u32()?,
            })
        }
        2 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::ListFilterRemNeZero {
                entry_label: input.u32()?,
                cost_pack: input.u64()?,
            })
        }
        3 => {
            let calling_convention = decode_calling_convention(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeEmissionRecipe::RecursionBody {
                members: decode_members(input)?,
                selected_entry: input.u32()?,
                calling_convention,
            })
        }
        4 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::TailEntryWrapper {
                body: decode_function(input)?,
            })
        }
        5 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedCall {
                members: decode_members(input)?,
                selected_entry: input.u32()?,
            })
        }
        6 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedSharedBody {
                members: decode_members(input)?,
            })
        }
        7 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedEntryWrapper {
                entry_label: input.u32()?,
                body: decode_function(input)?,
            })
        }
        8 => {
            input.reserved_u24()?;
            Ok(NativeEmissionRecipe::FusedTail {
                members: decode_members(input)?,
                selected_entry: input.u32()?,
            })
        }
        tag => Err(unknown_tag("recipe", tag)),
    }
}

fn decode_calling_convention(
    tag: u8,
) -> Result<NativeDiagnosticCallingConvention, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeDiagnosticCallingConvention::SystemV),
        2 => Ok(NativeDiagnosticCallingConvention::Tail),
        tag => Err(unknown_tag("calling convention", tag)),
    }
}

fn decode_members(input: &mut DiagnosticReader<'_>) -> Result<Vec<u32>, NativeDiagnosticError> {
    let count = input.count("recipe members", input.limits.max_recipe_members)?;
    let mut members = Vec::new();
    for _ in 0..count {
        members.push(input.u32()?);
    }
    Ok(members)
}

fn decode_source_site(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSourceSite, NativeDiagnosticError> {
    let id = NativeSourceId::from_cranelift_bits(input.u32()?)
        .ok_or_else(|| noncanonical("reserved source ID"))?;
    Ok(NativeSourceSite::new(id, decode_source_location(input)?))
}

fn decode_source_location(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSourceLocation, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeSourceLocation::BeamInstruction {
                offset: input.u64()?,
            })
        }
        2 => {
            let kind = decode_synthetic_source(input.u8()?)?;
            input.reserved_u16()?;
            let nearest_beam_offset = match input.u8()? {
                0 => {
                    input.reserved_u56()?;
                    None
                }
                1 => {
                    input.reserved_u56()?;
                    Some(input.u64()?)
                }
                tag => return Err(unknown_tag("source offset option", tag)),
            };
            Ok(NativeSourceLocation::Synthetic {
                kind,
                nearest_beam_offset,
            })
        }
        tag => Err(unknown_tag("source location", tag)),
    }
}

fn decode_synthetic_source(tag: u8) -> Result<SyntheticSourceKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(SyntheticSourceKind::EntrySetup),
        2 => Ok(SyntheticSourceKind::WrapperSetup),
        3 => Ok(SyntheticSourceKind::Prologue),
        4 => Ok(SyntheticSourceKind::Epilogue),
        5 => Ok(SyntheticSourceKind::Guard),
        6 => Ok(SyntheticSourceKind::Reduction),
        7 => Ok(SyntheticSourceKind::Yield),
        8 => Ok(SyntheticSourceKind::Error),
        9 => Ok(SyntheticSourceKind::Deopt),
        10 => Ok(SyntheticSourceKind::Material),
        11 => Ok(SyntheticSourceKind::LocalContext),
        tag => Err(unknown_tag("synthetic source", tag)),
    }
}

fn decode_decision(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSemanticDecision, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            let fact = decode_type_fact(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeSemanticDecision::TypeFactAvailable {
                fact_id: decode_type_fact_id(input)?,
                source: decode_source_id(input)?,
                value: decode_value(input)?,
                fact,
            })
        }
        2 => {
            input.reserved_u24()?;
            Ok(NativeSemanticDecision::TypeFactConsumed {
                source: decode_source_id(input)?,
                fact_id: decode_type_fact_id(input)?,
            })
        }
        3 => {
            let kind = decode_guard_kind(input.u8()?)?;
            let disposition = decode_guard_disposition(input.u8()?)?;
            input.reserved_u8()?;
            Ok(NativeSemanticDecision::Guard {
                source: decode_source_id(input)?,
                kind,
                disposition,
            })
        }
        4 => {
            input.reserved_u24()?;
            let source = decode_source_id(input)?;
            let ordinal = HelperOrdinal::new(input.u32()?);
            let helper = NativeHelper::try_from(ordinal)
                .map_err(|_| unknown_tag("helper ordinal", ordinal.get()))?;
            Ok(NativeSemanticDecision::HelperCall { source, helper })
        }
        5 => {
            let kind = decode_material_kind(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeSemanticDecision::Materialization {
                source: decode_source_id(input)?,
                kind,
                ordinal: input.u32()?,
            })
        }
        6 => {
            let kind = decode_exit_kind(input.u8()?)?;
            input.reserved_u16()?;
            Ok(NativeSemanticDecision::Exit {
                source: decode_source_id(input)?,
                kind,
            })
        }
        tag => Err(unknown_tag("semantic decision", tag)),
    }
}

fn decode_source_id(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeSourceId, NativeDiagnosticError> {
    NativeSourceId::from_cranelift_bits(input.u32()?)
        .ok_or_else(|| noncanonical("reserved source ID"))
}

fn decode_type_fact_id(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeTypeFactId, NativeDiagnosticError> {
    NativeTypeFactId::from_index(input.u32()? as usize)
        .ok_or_else(|| noncanonical("reserved type fact ID"))
}

fn decode_value(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticValue, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::X(input.u32()?))
        }
        2 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::Y(input.u32()?))
        }
        3 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::Temporary(input.u32()?))
        }
        4 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticValue::Result)
        }
        tag => Err(unknown_tag("diagnostic value", tag)),
    }
}

fn decode_type_fact(tag: u8) -> Result<NativeTypeFact, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeTypeFact::Atom),
        2 => Ok(NativeTypeFact::Boolean),
        3 => Ok(NativeTypeFact::Integer),
        4 => Ok(NativeTypeFact::SmallInteger),
        5 => Ok(NativeTypeFact::NonZeroInteger),
        6 => Ok(NativeTypeFact::Float),
        7 => Ok(NativeTypeFact::Number),
        8 => Ok(NativeTypeFact::List),
        9 => Ok(NativeTypeFact::NonEmptyList),
        10 => Ok(NativeTypeFact::Tuple),
        11 => Ok(NativeTypeFact::Map),
        12 => Ok(NativeTypeFact::Bitstring),
        13 => Ok(NativeTypeFact::Binary),
        tag => Err(unknown_tag("type fact", tag)),
    }
}

fn decode_guard_kind(tag: u8) -> Result<NativeGuardKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeGuardKind::Type),
        2 => Ok(NativeGuardKind::SmallInteger),
        3 => Ok(NativeGuardKind::Overflow),
        4 => Ok(NativeGuardKind::NonZero),
        5 => Ok(NativeGuardKind::Bounds),
        6 => Ok(NativeGuardKind::Shape),
        tag => Err(unknown_tag("guard kind", tag)),
    }
}

fn decode_guard_disposition(tag: u8) -> Result<NativeGuardDisposition, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeGuardDisposition::Emitted),
        2 => Ok(NativeGuardDisposition::Elided),
        tag => Err(unknown_tag("guard disposition", tag)),
    }
}

pub(crate) fn decode_material_kind(tag: u8) -> Result<ArtifactMaterialKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(ArtifactMaterialKind::LiteralEtf),
        2 => Ok(ArtifactMaterialKind::SelectCases),
        3 => Ok(ArtifactMaterialKind::OperandEncoding),
        4 => Ok(ArtifactMaterialKind::BitSyntaxCommands),
        5 => Ok(ArtifactMaterialKind::ModuleValueCoordinate),
        6 => Ok(ArtifactMaterialKind::ModuleSelectCases),
        tag => Err(unknown_tag("material kind", tag)),
    }
}

fn decode_exit_kind(tag: u8) -> Result<NativeExitKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeExitKind::Return),
        2 => Ok(NativeExitKind::Reduction),
        3 => Ok(NativeExitKind::Yield),
        4 => Ok(NativeExitKind::Error),
        5 => Ok(NativeExitKind::Deopt),
        tag => Err(unknown_tag("exit kind", tag)),
    }
}

fn decode_evidence(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeCompilerEvidence, NativeDiagnosticError> {
    let raw_clif = decode_text(input, "raw CLIF")?;
    let canonical_clif = decode_text(input, "canonical CLIF")?;
    let vcode = match input.u8()? {
        0 => {
            input.reserved_u24()?;
            None
        }
        1 => {
            input.reserved_u24()?;
            Some(decode_text(input, "VCode")?)
        }
        tag => return Err(unknown_tag("VCode option", tag)),
    };
    let machine_code = decode_bytes(input, "machine code", input.limits.max_machine_code_bytes)?;
    let placement = match input.u8()? {
        1 => {
            input.reserved_u24()?;
            NativeCodePlacement::LiveAddress(input.u64()?)
        }
        2 => {
            input.reserved_u24()?;
            NativeCodePlacement::ObjectSection {
                section: input.string("object section")?,
                offset: input.u64()?,
            }
        }
        tag => return Err(unknown_tag("code placement", tag)),
    };
    let range_count = input.count("source ranges", input.limits.max_source_ranges)?;
    let mut source_ranges = Vec::new();
    for _ in 0..range_count {
        source_ranges.push(NativeMachineSourceRange {
            start: input.u32()?,
            end: input.u32()?,
            source: decode_source_id(input)?,
        });
    }
    let frame_to_fp_offset = input.u32()?;
    let alignment = input.u32()?;
    let relocation_count = input.count("relocations", input.limits.max_relocations)?;
    let mut relocations = Vec::new();
    for _ in 0..relocation_count {
        let offset = input.u32()?;
        let width = input.u8()?;
        let kind = decode_relocation_kind(input.u8()?)?;
        input.reserved_u16()?;
        let backend_kind = input.string("relocation backend kind")?;
        let target = decode_relocation_target(input)?;
        let addend = input.i64()?;
        relocations.push(NativeDiagnosticRelocation {
            offset,
            width,
            kind,
            backend_kind,
            target,
            addend,
        });
    }
    Ok(NativeCompilerEvidence {
        raw_clif,
        canonical_clif,
        vcode,
        machine_code,
        placement,
        source_ranges,
        frame_to_fp_offset,
        alignment,
        relocations,
    })
}

fn decode_relocation_kind(
    tag: u8,
) -> Result<NativeDiagnosticRelocationKind, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeDiagnosticRelocationKind::Call),
        2 => Ok(NativeDiagnosticRelocationKind::Absolute),
        3 => Ok(NativeDiagnosticRelocationKind::PcRelative),
        4 => Ok(NativeDiagnosticRelocationKind::GotRelative),
        tag => Err(unknown_tag("relocation kind", tag)),
    }
}

fn decode_relocation_target(
    input: &mut DiagnosticReader<'_>,
) -> Result<NativeDiagnosticRelocationTarget, NativeDiagnosticError> {
    match input.u8()? {
        1 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticRelocationTarget::Definition(
                decode_function(input)?,
            ))
        }
        2 => {
            input.reserved_u24()?;
            let ordinal = HelperOrdinal::new(input.u32()?);
            let helper = NativeHelper::try_from(ordinal)
                .map_err(|_| unknown_tag("helper ordinal", ordinal.get()))?;
            Ok(NativeDiagnosticRelocationTarget::Helper(helper))
        }
        3 => {
            input.reserved_u24()?;
            Ok(NativeDiagnosticRelocationTarget::Symbol(
                input.string("relocation symbol")?,
            ))
        }
        tag => Err(unknown_tag("relocation target", tag)),
    }
}

fn decode_text(
    input: &mut DiagnosticReader<'_>,
    field: &'static str,
) -> Result<NativeDiagnosticText, NativeDiagnosticError> {
    let value = input.string(field)?;
    let encoded_digest = input.array32()?;
    let text = NativeDiagnosticText::new(value);
    if text.sha256.as_bytes() != &encoded_digest {
        return Err(NativeDiagnosticError::DigestMismatch { field });
    }
    Ok(text)
}

fn decode_bytes(
    input: &mut DiagnosticReader<'_>,
    field: &'static str,
    maximum: usize,
) -> Result<NativeDiagnosticBytes, NativeDiagnosticError> {
    let len = input.count(field, maximum)?;
    let value = input.take(len)?.to_vec();
    let encoded_digest = input.array32()?;
    let bytes = NativeDiagnosticBytes::new(value);
    if bytes.sha256.as_bytes() != &encoded_digest {
        return Err(NativeDiagnosticError::DigestMismatch { field });
    }
    Ok(bytes)
}

fn decode_rejection_phase(tag: u8) -> Result<NativeRejectionPhase, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeRejectionPhase::Admission),
        2 => Ok(NativeRejectionPhase::Planning),
        3 => Ok(NativeRejectionPhase::Lowering),
        4 => Ok(NativeRejectionPhase::Verification),
        5 => Ok(NativeRejectionPhase::Definition),
        6 => Ok(NativeRejectionPhase::Compilation),
        7 => Ok(NativeRejectionPhase::Finalization),
        tag => Err(unknown_tag("rejection phase", tag)),
    }
}

fn decode_rejection_reason(tag: u8) -> Result<NativeRejectionReason, NativeDiagnosticError> {
    match tag {
        1 => Ok(NativeRejectionReason::UnsupportedOpcode),
        2 => Ok(NativeRejectionReason::UnsupportedShape),
        3 => Ok(NativeRejectionReason::MissingTypeFact),
        4 => Ok(NativeRejectionReason::InvalidTypeFact),
        5 => Ok(NativeRejectionReason::UnavailableHelper),
        6 => Ok(NativeRejectionReason::UnsupportedTarget),
        7 => Ok(NativeRejectionReason::BackendFailure),
        8 => Ok(NativeRejectionReason::VerificationFailure),
        9 => Ok(NativeRejectionReason::ResourceLimit),
        tag => Err(unknown_tag("rejection reason", tag)),
    }
}

struct DiagnosticReader<'a> {
    reader: LeReader<'a>,
    limits: NativeDiagnosticDecodeLimits,
}

impl<'a> DiagnosticReader<'a> {
    fn new(bytes: &'a [u8], limits: NativeDiagnosticDecodeLimits) -> Self {
        Self {
            reader: LeReader::new(bytes),
            limits,
        }
    }

    fn is_empty(&self) -> bool {
        self.reader.is_empty()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], NativeDiagnosticError> {
        Ok(self.reader.take(len)?)
    }

    fn u8(&mut self) -> Result<u8, NativeDiagnosticError> {
        Ok(self.reader.u8()?)
    }

    fn u32(&mut self) -> Result<u32, NativeDiagnosticError> {
        Ok(self.reader.u32()?)
    }

    fn u64(&mut self) -> Result<u64, NativeDiagnosticError> {
        Ok(self.reader.u64()?)
    }

    fn i64(&mut self) -> Result<i64, NativeDiagnosticError> {
        Ok(self.reader.i64()?)
    }

    fn array32(&mut self) -> Result<[u8; 32], NativeDiagnosticError> {
        Ok(self.reader.array()?)
    }

    fn count(
        &mut self,
        field: &'static str,
        maximum: usize,
    ) -> Result<usize, NativeDiagnosticError> {
        Ok(self.reader.bounded_len(field, maximum)?)
    }

    fn string(&mut self, field: &'static str) -> Result<String, NativeDiagnosticError> {
        let len = self.count(field, self.limits.max_string_bytes)?;
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| NativeDiagnosticError::InvalidUtf8)
    }

    fn reserved_u8(&mut self) -> Result<(), NativeDiagnosticError> {
        if !self.reader.reserved_u8()? {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u16(&mut self) -> Result<(), NativeDiagnosticError> {
        if !self.reader.reserved_u16()? {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u24(&mut self) -> Result<(), NativeDiagnosticError> {
        if !self.reader.reserved_u24()? {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u32(&mut self) -> Result<(), NativeDiagnosticError> {
        if !self.reader.reserved_u32()? {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }

    fn reserved_u56(&mut self) -> Result<(), NativeDiagnosticError> {
        if !self.reader.reserved_u56()? {
            return Err(NativeDiagnosticError::NonzeroReserved);
        }
        Ok(())
    }
}
