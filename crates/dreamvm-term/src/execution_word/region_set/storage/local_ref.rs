//! Raw local-reference payloads under an existing RegionSet VM authority.

use super::*;
use crate::vm_identity::ValidatedLocalIdentityPayload;

#[derive(Clone, Copy, Debug)]
pub(super) struct LocalRefPayload {
    ids: [u32; erly_symbols::REF_MAX_IDS],
    len: u8,
}

impl LocalRefPayload {
    pub(super) const EMPTY: Self = Self {
        ids: [0; erly_symbols::REF_MAX_IDS],
        len: 0,
    };

    pub(super) fn for_owner(
        identity: &Ref,
        vm: &VmIdentityDomain,
    ) -> Result<Option<Self>, RegionSetTermBuildRejection> {
        if !identity.is_internal() {
            return Ok(None);
        }
        let ValidatedLocalIdentityPayload::Reference { words, len } =
            ValidatedLocalIdentityPayload::from_same_vm_reference(identity, vm)
                .map_err(|_| RegionSetTermBuildRejection::RefIdentity)?
        else {
            unreachable!("a reference projection returns reference words")
        };
        Ok(Some(Self { ids: words, len }))
    }

    pub(super) fn from_validated(
        payload: ValidatedLocalIdentityPayload,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let ValidatedLocalIdentityPayload::Reference { words, len } = payload else {
            return Err(RegionSetTermBuildRejection::RefIdentity);
        };
        Ok(Self { ids: words, len })
    }

    pub(super) fn ids(&self) -> &[u32] {
        &self.ids[..usize::from(self.len)]
    }

    pub(super) fn physical_words(self) -> usize {
        if self.len > 3 { 4 } else { 3 }
    }

    pub(super) fn semantic_words(self) -> usize {
        // Preserve canonical Ref accounting independently of packed extent.
        if self.len == 5 { 4 } else { 3 }
    }

    pub(super) fn object_words(
        self,
    ) -> Result<[ObjectStorageWord; 4], RegionSetTermBuildRejection> {
        let payload = self.packed_words();
        Ok([
            ObjectStorageWord::header(ObjectKind::Ref, (self.physical_words() - 1) as u64)
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
            ObjectStorageWord::from_raw(payload[0]),
            ObjectStorageWord::from_raw(payload[1]),
            ObjectStorageWord::from_raw(payload[2]),
        ])
    }

    fn packed_words(self) -> [u64; 3] {
        let first = u64::from(self.ids[0]) | (u64::from(self.ids[1]) << 32);
        let len = u64::from(self.len) << 56;
        if self.len > 3 {
            [
                first,
                u64::from(self.ids[2]) | (u64::from(self.ids[3]) << 32),
                u64::from(self.ids[4]) | len,
            ]
        } else {
            [first, u64::from(self.ids[2]) | len, 0]
        }
    }
}

impl LiveB5Source<'_> {
    pub(super) fn direct_ref_payload(
        &self,
        space: DirectSpace,
        index: usize,
        header: crate::execution_word::ObjectHeader,
    ) -> Result<LocalRefPayload, B5RelocationRejection> {
        let invalid = || B5RelocationRejection::InvalidDirectRef { space, index };
        if self.start(space, index)? != DirectStartShape::Boxed
            || header.kind() != ObjectKind::Ref
            || !matches!(header.payload_words(), 2 | 3)
        {
            return Err(invalid());
        }
        let payload_words = header.payload_words() as usize;
        let end = index
            .checked_add(payload_words + 1)
            .filter(|end| *end <= collection::direct_live_len(self, space))
            .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
        self.core
            .direct(space)
            .validate_interior_range(space, index + 1, end)?;
        let first = self.word(space, index + 1)?.raw();
        let last = self.word(space, end - 1)?.raw();
        let len = (last >> 56) as u8;
        if last & 0x00ff_ffff_0000_0000 != 0
            || !matches!((payload_words, len), (2, 1..=3) | (3, 4..=5))
        {
            return Err(invalid());
        }
        let mut ids = [0; erly_symbols::REF_MAX_IDS];
        ids[0] = first as u32;
        ids[1] = (first >> 32) as u32;
        if payload_words == 3 {
            let middle = self.word(space, index + 2)?.raw();
            ids[2] = middle as u32;
            ids[3] = (middle >> 32) as u32;
            ids[4] = last as u32;
        } else {
            ids[2] = last as u32;
        }
        if ids[usize::from(len)..].iter().any(|word| *word != 0) {
            return Err(invalid());
        }
        let scalars = ids.map(u64::from);
        ValidatedLocalIdentityPayload::reference(&scalars[..usize::from(len)])
            .map_err(|_| invalid())?;
        Ok(LocalRefPayload { ids, len })
    }
}

pub(super) fn initialize_term_build_local_ref(
    draft: &mut B5Draft,
    first_direct_index: usize,
    placement: TermBuildNodePlacement,
    identity: &Ref,
    faults: &RelocationFaultSelector,
) -> Result<(), RegionSetTermBuildRejection> {
    let TermBuildNodePlacement::Direct {
        offset,
        kind: DirectKind::Boxed,
    } = placement
    else {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    };
    let payload = LocalRefPayload::for_owner(identity, &draft.core().vm)?
        .ok_or(RegionSetTermBuildRejection::RefIdentity)?;
    let start = first_direct_index
        .checked_add(offset)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    for (offset, word) in payload.object_words()?[..payload.physical_words()]
        .iter()
        .copied()
        .enumerate()
    {
        write_relocated_direct_word(draft, DirectSpace::Young, start + offset, word, faults)
            .map_err(map_term_build_relocation_rejection)?;
    }
    Ok(())
}
