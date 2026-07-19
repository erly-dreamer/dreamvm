//! Deterministic build-time production of the OTP BootImage sibling artifact.

use dreamvm_atom_table::AtomTable;
use dreamvm_boot_image::{
    ArchiveSha256, BootImage, BootImageHeader, DecodeLimits, EntryPath, ModuleInput,
    SchemaVersions, SourceIdentity, SourceLocator, SourceRole, VirtualRoot,
};
use dreamvm_ir::{AtomLowerer, RecordingAtomLowerer, encode_relocatable_module, lower};
use dreamvm_loader::{RawBeamSha256, parse_beam};
use dreamvm_term::{AtomIndex, BifResolver, BifSymbolizer};
use erly_symbols::Atom;

use crate::build_support::select_otp_boot_image_source;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("build-time OTP atom table has default capacity")
    }

    fn try_lower_atom(&self, atom: &Atom) -> Result<AtomIndex, dreamvm_ir::IrError> {
        self.0
            .intern(atom.as_str())
            .map_err(|error| dreamvm_ir::IrError::AtomLowering {
                atom: atom.as_str().to_owned(),
                reason: error.to_string(),
            })
    }
}

/// Produce one canonical BootImage from the exact finalized OTP ZIP bytes.
pub(crate) fn produce_otp_boot_image<B>(archive_bytes: &[u8], bifs: &B) -> Result<Vec<u8>, String>
where
    B: BifResolver + BifSymbolizer,
{
    let selected = select_otp_boot_image_source(archive_bytes)?;
    let source = SourceIdentity::new(
        SourceLocator::new(
            SourceRole::OtpRuntime,
            VirtualRoot::new(dreamvm_code_server::EMBEDDED_OTP_ROOT.to_owned())
                .expect("embedded OTP root is canonical"),
        ),
        ArchiveSha256::digest(archive_bytes),
    );
    let mut modules = Vec::with_capacity(selected.modules.len());

    for selected_module in selected.modules {
        let entry = selected_module.entry;
        let repr = parse_beam(&selected_module.bytes)
            .map_err(|error| format!("cannot parse selected boot module {entry:?}: {error}"))?;
        let loaded = repr.loaded_info();
        let type_chunk_version = repr.type_chunk_version;
        let raw_beam_sha256 = RawBeamSha256::digest(&selected_module.bytes);
        let atoms = AtomTable::default();
        let lowerer = TableLowerer(&atoms);
        let recorder = RecordingAtomLowerer::new(&lowerer);
        let module = lower(&repr, &recorder, bifs)
            .map_err(|error| format!("cannot lower selected boot module {entry:?}: {error}"))?;
        let atom_plan = recorder.plan();
        let payload = encode_relocatable_module(&module, &atom_plan, bifs)
            .map_err(|error| format!("cannot encode selected boot module {entry:?}: {error}"))?;
        modules.push(ModuleInput {
            source: source.clone(),
            entry: EntryPath::new(entry.clone()).map_err(|error| {
                format!("invalid selected boot module entry {entry:?}: {error}")
            })?,
            raw_beam_sha256,
            loaded,
            type_chunk_version,
            atom_plan,
            payload,
        });
    }

    let image = BootImage::build(
        BootImageHeader {
            schemas: SchemaVersions::CURRENT,
            otp_release: selected.otp_release,
        },
        vec![source],
        modules,
        DecodeLimits::default(),
    )
    .map_err(|error| format!("cannot encode canonical OTP boot image: {error}"))?;
    Ok(image.canonical_bytes().to_vec())
}
