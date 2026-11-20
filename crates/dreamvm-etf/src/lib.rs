#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Erlang External Term Format (ETF, version `131`) wire encoding and decoding
//! directly on `dreamvm-core-heap` and `dreamvm-core-word`.
//!
//! [`term_to_binary`] and [`binary_to_term_to_heap_with_opts`] translate
//! between live or detached `RawWord` heaps and version-131 ETF byte streams
//! without allocating an intermediate AST. Optional zlib compression (`tag 80`),
//! `LOCAL_EXT` (`tag 121`) lookup2 block hashing, safe atom/pid/port/reference
//! admission, `used` byte-offset reporting, and `erts_internal:term_to_string/2`
//! size bounds are supported directly on the wire codec.
//!
//! # Example
//!
//! ```
//! use dreamvm_core_heap::etf_wire::{EtfContext, VmIdentity};
//! use dreamvm_core_heap::region::RegionOwner;
//! use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
//! use dreamvm_etf::{CoreTermToBinaryOpts, binary_to_term_to_heap, term_to_binary_with_opts};
//!
//! let atoms = AtomTable::with_bootstrap();
//! let nodes = NodeIdentityTable::new();
//! let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
//! let ctx = EtfContext {
//!     atoms: &atoms,
//!     nodes: &nodes,
//!     local_id: &local_id,
//!     cold_table: None,
//! };
//!
//! let mut owner = RegionOwner::with_capacity(1024, 256);
//! let bytes = owner
//!     .with_turn_read(RawWord::small(42), |read, root| {
//!         term_to_binary_with_opts(read, root.raw(), ctx, CoreTermToBinaryOpts::default())
//!     })
//!     .expect("turn read")
//!     .expect("encode small integer");
//! let (decoded, _) = owner
//!     .with_heap_mut(|h| binary_to_term_to_heap(&bytes, h, ctx).expect("decode small integer"))
//!     .expect("heap mut");
//! assert_eq!(decoded.root, RawWord::small(42));
//! ```

pub mod core_wire;

pub use core_wire::*;
/// Re-exported from `erly-etf`: the ETF `minor_version` selector.
pub use erly_etf::MinorVersion;

struct SelectedBlockHash {
    total_len: usize,
    seen: usize,
    a: u32,
    b: u32,
    c: u32,
    buffer: [u8; 12],
    buffered: usize,
}

impl SelectedBlockHash {
    fn new(seed: u32, total_len: usize) -> Self {
        Self {
            total_len,
            seen: 0,
            a: 0x9e37_79b9,
            b: 0x9e37_79b9,
            c: seed,
            buffer: [0; 12],
            buffered: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.seen = self.seen.saturating_add(bytes.len());
        for byte in bytes {
            self.buffer[self.buffered] = *byte;
            self.buffered += 1;
            if self.buffered == self.buffer.len() {
                self.a = self.a.wrapping_add(u32::from_le_bytes(
                    self.buffer[0..4]
                        .try_into()
                        .expect("lookup2 word has exact width"),
                ));
                self.b = self.b.wrapping_add(u32::from_le_bytes(
                    self.buffer[4..8]
                        .try_into()
                        .expect("lookup2 word has exact width"),
                ));
                self.c = self.c.wrapping_add(u32::from_le_bytes(
                    self.buffer[8..12]
                        .try_into()
                        .expect("lookup2 word has exact width"),
                ));
                (self.a, self.b, self.c) = selected_lookup2_mix(self.a, self.b, self.c);
                self.buffered = 0;
            }
        }
    }

    fn finish(self) -> Option<u32> {
        self.finish_with_last_iov_segment_len(None)
    }

    /// Reproduce the pinned OTP local iovec terminal. In
    /// `erl_term_hashing.c::erts_iov_block_hash`, a final partial 12-byte
    /// block assembled from multiple vectors is passed to
    /// `block_hash_final_bytes` with the last copied fragment's length,
    /// while the hash length still covers every byte. An unsplit tail uses
    /// the ordinary flat hash.
    fn finish_with_last_iov_segment_len(
        mut self,
        last_iov_segment_len: Option<usize>,
    ) -> Option<u32> {
        if self.seen != self.total_len {
            return None;
        }
        self.c = self.c.wrapping_add(self.total_len as u32);
        let tail_len = last_iov_segment_len
            .map(|segment_len| segment_len.min(self.buffered))
            .unwrap_or(self.buffered);
        let tail = &self.buffer[..tail_len];
        if tail.len() >= 11 {
            self.c = self.c.wrapping_add((u32::from(tail[10])) << 24);
        }
        if tail.len() >= 10 {
            self.c = self.c.wrapping_add((u32::from(tail[9])) << 16);
        }
        if tail.len() >= 9 {
            self.c = self.c.wrapping_add((u32::from(tail[8])) << 8);
        }
        if tail.len() >= 8 {
            self.b = self.b.wrapping_add((u32::from(tail[7])) << 24);
        }
        if tail.len() >= 7 {
            self.b = self.b.wrapping_add((u32::from(tail[6])) << 16);
        }
        if tail.len() >= 6 {
            self.b = self.b.wrapping_add((u32::from(tail[5])) << 8);
        }
        if tail.len() >= 5 {
            self.b = self.b.wrapping_add(u32::from(tail[4]));
        }
        if tail.len() >= 4 {
            self.a = self.a.wrapping_add((u32::from(tail[3])) << 24);
        }
        if tail.len() >= 3 {
            self.a = self.a.wrapping_add((u32::from(tail[2])) << 16);
        }
        if tail.len() >= 2 {
            self.a = self.a.wrapping_add((u32::from(tail[1])) << 8);
        }
        if let Some(first) = tail.first() {
            self.a = self.a.wrapping_add(u32::from(*first));
        }
        Some(selected_lookup2_mix(self.a, self.b, self.c).2)
    }
}

#[allow(clippy::many_single_char_names)]
fn selected_lookup2_mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 13;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 8;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 13;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 12;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 16;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 5;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 3;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 10;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 15;
    (a, b, c)
}
