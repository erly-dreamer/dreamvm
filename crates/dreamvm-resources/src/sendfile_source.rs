#![forbid(unsafe_code)]

//! Purpose-specific sendfile input source shared across the file and socket BIFs in
//! `dreamvm-bif-io`.

use std::sync::Arc;

use dreamvm_core_heap::cold_resources::{ColdHandleId, ColdKind};

/// Magic prefix distinguishing an immutable-backing `prim_file:get_handle_nif/1`
/// token (`12` bytes: `b"DRMF"` + `slot_idx:32/be` + `generation:32/be`) from
/// a native `4`-byte OS file descriptor `<<Fd:32/native>>`.
pub const IMMUTABLE_SENDFILE_HANDLE_MAGIC: &[u8; 4] = b"DRMF";

/// Selected input backing for an admitted `socket:sendfile/5` or classic
/// `file:sendfile/5` transfer.
#[derive(Debug)]
pub enum SendfileSource {
    /// Duplicated OS file descriptor owned by the active transfer.
    #[cfg(unix)]
    OsFd(std::os::fd::OwnedFd),
    /// Shared immutable archive bytes surviving `file:close/1` without host extraction.
    ImmutableBytes(Arc<[u8]>),
}

/// Callback duplicating or sharing the open file named by `ColdHandleId`.
pub type SendfileSourceLookup = Arc<dyn Fn(ColdHandleId) -> Option<SendfileSource> + Send + Sync>;

/// Encodes `id` as a `12`-byte immutable handle token for `prim_file:get_handle_nif/1`.
///
/// `id` must name a file resource (`ColdKind::Resource`): the token carries
/// only the slot and generation, and
/// [`decode_immutable_sendfile_handle`] answers a resource handle.
#[must_use]
pub fn encode_immutable_sendfile_handle(id: ColdHandleId) -> [u8; 12] {
    debug_assert_eq!(
        id.kind,
        ColdKind::Resource,
        "sendfile token names a file resource"
    );
    let mut out = [0u8; 12];
    out[0..4].copy_from_slice(IMMUTABLE_SENDFILE_HANDLE_MAGIC);
    out[4..8].copy_from_slice(&id.slot_idx.to_be_bytes());
    out[8..12].copy_from_slice(&id.generation.to_be_bytes());
    out
}

/// Decodes a `12`-byte immutable handle token back into its [`ColdHandleId`].
#[must_use]
pub fn decode_immutable_sendfile_handle(bytes: &[u8]) -> Option<ColdHandleId> {
    if bytes.len() != 12 || &bytes[0..4] != IMMUTABLE_SENDFILE_HANDLE_MAGIC {
        return None;
    }
    let slot_idx = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let generation = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    Some(ColdHandleId {
        slot_idx,
        generation,
        kind: ColdKind::Resource,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resource_token_round_trips() {
        let id = ColdHandleId {
            slot_idx: 7,
            generation: 3,
            kind: ColdKind::Resource,
        };
        let token = encode_immutable_sendfile_handle(id);
        assert_eq!(decode_immutable_sendfile_handle(&token), Some(id));
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "sendfile token names a file resource")]
    fn a_non_resource_handle_is_refused() {
        let _ = encode_immutable_sendfile_handle(ColdHandleId {
            slot_idx: 7,
            generation: 3,
            kind: ColdKind::MagicRef,
        });
    }
}
