use dreamvm_native_code::{ArtifactMaterial, ArtifactMaterialKind};
use dreamvm_term::Term;

const MATERIAL_MAGIC: &[u8; 8] = b"DREAMMAT";
const MATERIAL_ENCODING_VERSION: u16 = 1;
const MATERIAL_HEADER_LEN: usize = 20;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ArtifactMaterialEncodingError {
    #[error("material kind {kind:?} has no canonical object serialization")]
    UnsupportedKind { kind: ArtifactMaterialKind },
    #[error("literal cannot be encoded as portable ETF: {0}")]
    LiteralEtf(#[from] dreamvm_etf::EtfError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SerializedArtifactMaterial {
    kind: ArtifactMaterialKind,
    bytes: Vec<u8>,
}

impl SerializedArtifactMaterial {
    pub(crate) fn literal_etf(value: &Term) -> Result<Self, ArtifactMaterialEncodingError> {
        let payload = dreamvm_etf::term_to_binary(value)?;
        Ok(Self::from_payload(
            ArtifactMaterialKind::LiteralEtf,
            &payload,
        ))
    }

    fn from_payload(kind: ArtifactMaterialKind, payload: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(MATERIAL_HEADER_LEN + payload.len());
        bytes.extend_from_slice(MATERIAL_MAGIC);
        bytes.extend_from_slice(&MATERIAL_ENCODING_VERSION.to_le_bytes());
        bytes.push(kind as u8);
        bytes.push(0);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(payload);
        Self { kind, bytes }
    }

    pub(crate) const fn kind(&self) -> ArtifactMaterialKind {
        self.kind
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn identity(&self) -> ArtifactMaterial {
        ArtifactMaterial::from_bytes(self.kind, &self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_native_code::ArtifactMaterialKind;
    use dreamvm_term::Term;

    use super::{
        MATERIAL_ENCODING_VERSION, MATERIAL_HEADER_LEN, MATERIAL_MAGIC, SerializedArtifactMaterial,
    };

    #[test]
    fn literal_blob_has_canonical_typed_envelope_and_etf_payload() {
        let value = Term::tuple(vec![Term::from(7_i64), Term::from(255_i64)]);
        let material =
            SerializedArtifactMaterial::literal_etf(&value).expect("portable literal ETF");
        let bytes = material.bytes();

        assert_eq!(&bytes[..8], MATERIAL_MAGIC);
        assert_eq!(
            u16::from_le_bytes(bytes[8..10].try_into().unwrap()),
            MATERIAL_ENCODING_VERSION
        );
        assert_eq!(bytes[10], ArtifactMaterialKind::LiteralEtf as u8);
        assert_eq!(bytes[11], 0);
        assert_eq!(
            u64::from_le_bytes(bytes[12..20].try_into().unwrap()),
            (bytes.len() - MATERIAL_HEADER_LEN) as u64
        );
        assert_eq!(
            dreamvm_etf::binary_to_term(&bytes[MATERIAL_HEADER_LEN..])
                .expect("canonical ETF payload"),
            value
        );
        material
            .identity()
            .validate_bytes(bytes)
            .expect("identity covers the complete typed blob");
    }
}
