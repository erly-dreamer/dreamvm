//! The inline CHAMP lookup decodes headers the way the heap encodes them.

#![forbid(unsafe_code)]

use dreamvm_core_heap::hamt::{champ_header, champ_meta_word};

use super::*;

#[test]
fn champ_header_layout_matches_the_inline_lookup() {
    for (datamap, nodemap) in [
        (0b1u32, 0u32),
        (0xF0F0_0001, 0),
        (u32::MAX, 0),
        (0b101, 0b1_0010),
        (0x8000_0000, 0x0000_0001),
        (0, 0b110),
    ] {
        let hdr = champ_header(true, datamap, nodemap).0 as i64;
        let ctx = format!("datamap {datamap:#x}, nodemap {nodemap:#x}");
        assert_eq!(hdr & CHAMP_HEADER_LOW9_MASK, CHAMP_HEAD_LOW9, "{ctx}");
        assert_eq!(
            ((hdr as u64) >> CHAMP_DATAMAP_SHIFT) as u32,
            datamap,
            "{ctx}"
        );
        // A node with branches carries one metadata word before its key-value pairs.
        let payload_len = ((hdr as u64) >> CHAMP_PAYLOAD_LEN_SHIFT) as i64 & CHAMP_PAYLOAD_LEN_MASK;
        let has_meta = payload_len != 2 * i64::from(datamap.count_ones());
        assert_eq!(has_meta, nodemap != 0, "{ctx}");
        if has_meta {
            // The lookup reads the node bitmap from that word's value.
            let meta = champ_meta_word(nodemap).0 as i64 >> 3;
            assert_eq!(meta & i64::from(u32::MAX), i64::from(nodemap), "{ctx}");
        }
        // Inner nodes and collision nodes are not roots: the lookup sends them to the fallback.
        assert_ne!(
            champ_header(false, datamap, nodemap).0 as i64 & CHAMP_HEADER_LOW9_MASK,
            CHAMP_HEAD_LOW9
        );
    }
}
