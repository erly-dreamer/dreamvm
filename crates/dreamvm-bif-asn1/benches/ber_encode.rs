//! Allocation-sensitive BER encoder comparison.
//!
//! The former encoder recursively built one content `Vec` per constructed
//! node, copied every encoded descendant into each ancestor, and collected
//! every constructed list into another `Vec<Term>`. The production encoder
//! uses one flat heap-backed plan and one exactly sized output allocation.
//!
//! `nested_256/payload_4096` exposes repeated subtree copying. The wide row is
//! a certificate-like counterweight where most children sit directly under
//! one constructed value. The certificate row decodes a committed DER leaf
//! certificate before timing and then re-encodes its real TLV shape. The former
//! rows reproduce the shim's owned argument and returned binary around the
//! removed body; the production rows use ordinary BIF dispatch.
//!
//! Run with:
//!
//! ```text
//! cargo bench -p dreamvm-bif-asn1 --bench ber_encode
//! ```

#![allow(missing_docs)]

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::hint::black_box;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use criterion::{Criterion, criterion_group, criterion_main};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_asn1::BifTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::NativeOutcome;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{BifRef, ReprView, Term};

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn primitive(bytes: Vec<u8>) -> Term {
    Term::tuple(vec![Term::int(4), Term::binary(bytes)])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn nested(depth: usize, payload_len: usize) -> Term {
    let mut tlv = primitive(vec![0x5a; payload_len]);
    for _ in 0..depth {
        tlv = Term::tuple(vec![Term::int(16), list(vec![tlv])]);
    }
    tlv
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn wide(children: usize, payload_len: usize) -> Term {
    let children = (0..children)
        .map(|index| primitive(vec![index as u8; payload_len]))
        .collect();
    Term::tuple(vec![Term::int(16), list(children)])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn production_encode(table: &BifTable, bif: BifRef, tlv: &Term) -> Term {
    match table
        .dispatch(bif, std::slice::from_ref(tlv))
        .expect("well-formed input must not raise")
    {
        NativeOutcome::Return(term) => term,
        other => panic!("BER encoder returned unexpected outcome: {other:?}"),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_fixture(table: &BifTable, bif: BifRef, bytes: &[u8]) -> Term {
    let input = Term::binary(bytes.to_vec());
    let decoded = match table
        .dispatch(bif, std::slice::from_ref(&input))
        .expect("committed DER fixture must decode")
    {
        NativeOutcome::Return(term) => term,
        other => panic!("BER decoder returned unexpected outcome: {other:?}"),
    };
    let ReprView::Tuple(elements) = decoded.view() else {
        panic!("BER decoder must return {{TLV, Rest}}");
    };
    assert!(matches!(elements[1].view(), ReprView::Binary(rest) if rest.is_empty()));
    elements[0].clone()
}

/// Reproduction of the encoder removed by the iterative-plan change.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn former_encode(tlv: &Term) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    former_encode_into(tlv, &mut out).expect("benchmark input must be valid");
    out
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn former_dispatch(tlv: &Term) -> Term {
    let owned_arg = tlv.clone();
    Term::binary(former_encode(&owned_arg))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn former_encode_into(tlv: &Term, out: &mut Vec<u8>) -> Result<(), ()> {
    let (tag_term, value_term) = match tlv.view() {
        ReprView::Tuple(elements) if elements.len() == 2 => (&elements[0], &elements[1]),
        _ => return Err(()),
    };
    let tag = match tag_term.view() {
        ReprView::Int(value) if (0..=u32::MAX as i64).contains(&value) => value as u32,
        _ => return Err(()),
    };

    let mut content = Vec::new();
    let form = match value_term.view() {
        ReprView::Binary(bytes) => {
            content.extend_from_slice(bytes);
            0
        }
        ReprView::Nil => 0x20,
        ReprView::Cons(_, _) => {
            for child in collect_list(value_term)? {
                former_encode_into(&child, &mut content)?;
            }
            0x20
        }
        _ => return Err(()),
    };

    let class_bits = ((tag & 0x3_0000) >> 10) as u8;
    let tag_number = tag & 0xFFFF;
    let head = form | class_bits;
    if tag_number <= 30 {
        out.push(head | tag_number as u8);
    } else {
        out.push(head | 0x1F);
        let mut remaining = tag_number;
        let mut segments = vec![(remaining & 0x7F) as u8];
        remaining >>= 7;
        while remaining > 0 {
            segments.push(((remaining & 0x7F) | 0x80) as u8);
            remaining >>= 7;
        }
        segments.reverse();
        out.extend_from_slice(&segments);
    }
    former_encode_length(content.len(), out);
    out.extend_from_slice(&content);
    Ok(())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn collect_list(value: &Term) -> Result<Vec<Term>, ()> {
    let mut result = Vec::new();
    let mut cursor = value;
    loop {
        match cursor.view() {
            ReprView::Nil => return Ok(result),
            ReprView::Cons(head, tail) => {
                result.push(head.clone());
                cursor = tail;
            }
            _ => return Err(()),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn former_encode_length(len: usize, out: &mut Vec<u8>) {
    if len < 128 {
        out.push(len as u8);
        return;
    }
    let mut remaining = len;
    let mut bytes = Vec::new();
    while remaining > 0 {
        bytes.push((remaining & 0xFF) as u8);
        remaining >>= 8;
    }
    out.push(bytes.len() as u8 | 0x80);
    bytes.reverse();
    out.extend_from_slice(&bytes);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ber_encode(c: &mut Criterion) {
    let table = BifTable::new();
    let bif = table
        .lookup("asn1rt_nif", "encode_ber_tlv", 1)
        .expect("BER encoder must be registered");
    let decode_bif = table
        .lookup("asn1rt_nif", "decode_ber_tlv", 1)
        .expect("BER decoder must be registered");
    let nested = nested(256, 4_096);
    let wide = wide(256, 32);
    let certificate = decode_fixture(
        &table,
        decode_bif,
        include_bytes!("../../dreamvm-bif-crypto/tests/fixtures/ocsp/leaf.der"),
    );

    let mut group = c.benchmark_group("ber_encode");
    group.bench_function("nested_256_payload_4096/former_recursive", |b| {
        b.iter(|| black_box(former_dispatch(black_box(&nested))));
    });
    group.bench_function("nested_256_payload_4096/production_iterative", |b| {
        b.iter(|| black_box(production_encode(&table, bif, black_box(&nested))));
    });
    group.bench_function("wide_256_payload_32/former_recursive", |b| {
        b.iter(|| black_box(former_dispatch(black_box(&wide))));
    });
    group.bench_function("wide_256_payload_32/production_iterative", |b| {
        b.iter(|| black_box(production_encode(&table, bif, black_box(&wide))));
    });
    group.bench_function("leaf_certificate_der/former_recursive", |b| {
        b.iter(|| black_box(former_dispatch(black_box(&certificate))));
    });
    group.bench_function("leaf_certificate_der/production_iterative", |b| {
        b.iter(|| black_box(production_encode(&table, bif, black_box(&certificate))));
    });
    group.finish();
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_group!(benches, ber_encode);
#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_main!(benches);

#[cfg(feature = "term-heap-kernel-migration")]
fn main() {}
