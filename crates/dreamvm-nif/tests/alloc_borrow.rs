//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! Gate B2/B3: decoding the borrowing set (`&[u8]` / `&str`) is zero-copy --
//! asserted mechanically, not eyeballed.
//!
//! The workspace forbids `unsafe` (`unsafe_code = "forbid"`, ADR 0009), which
//! rules out a hand-rolled counting global allocator. Instead of counting
//! allocations (a proxy: zero allocs is necessary but not sufficient for
//! zero-copy) we assert the **stronger** property directly: the decoded slice
//! must ALIAS the source term's own byte backing -- same pointer, same length.
//! A borrow that pointed at a fresh copy would allocate AND fail this check, so
//! pointer identity subsumes the allocation-count assertion.

use dreamvm_nif::{Bytes, Decode, DecodeRef, EncodeExt, TermRef};

#[test]
fn u8_slice_decode_aliases_the_source_backing() {
    let term = Bytes::from(b"the quick brown fox jumps".to_vec()).to_term();
    let backing = term.as_binary().expect("binary term");

    let decoded = <&[u8]>::decode_ref(TermRef::new(&term)).expect("binary decodes as &[u8]");

    assert_eq!(
        decoded.as_ptr(),
        backing.as_ptr(),
        "&[u8] decode must borrow the term's backing, not copy it"
    );
    assert_eq!(decoded.len(), backing.len());
}

#[test]
fn str_decode_aliases_the_source_backing() {
    let term = Bytes::from("utf8 payload with no copy".as_bytes().to_vec()).to_term();
    let backing = term.as_binary().expect("binary term");

    let decoded = <&str>::decode_ref(TermRef::new(&term)).expect("binary decodes as &str");

    assert_eq!(
        decoded.as_bytes().as_ptr(),
        backing.as_ptr(),
        "&str decode must borrow the term's backing, not copy it"
    );
    assert_eq!(decoded.len(), backing.len());
}

#[test]
fn owned_decode_copies_out_a_distinct_buffer() {
    // The contrast: the owned counterpart (`Bytes`) DOES allocate a fresh buffer
    // (it is not part of the zero-copy set), so its pointer differs from the
    // source.
    let term = Bytes::from(b"distinct backing".to_vec()).to_term();
    let backing = term.as_binary().expect("binary term");

    let owned = Bytes::decode(TermRef::new(&term)).expect("binary decodes as Bytes");

    assert_eq!(owned.as_slice(), backing);
    assert_ne!(
        owned.as_ptr(),
        backing.as_ptr(),
        "Bytes decode is an owning copy, distinct from the source backing"
    );
}
