//! Contract evidence for the hidden Term-free BER document boundary.

use std::ops::Range;

use dreamvm_bif_asn1::ber_document::{
    BerDocument, BerFailureReason, BerForm, BerLengthEncoding, BerTagClass, BerTagEncoding,
};

fn ranges_equal(actual: Range<usize>, expected: Range<usize>) {
    assert_eq!(actual, expected);
}

fn nested_indefinite_ber(depth: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(depth * 4 + 3);
    for _ in 0..depth {
        bytes.extend_from_slice(&[0xa0, 0x80]);
    }
    bytes.extend_from_slice(&[0x02, 0x01, 0x00]);
    for _ in 0..depth {
        bytes.extend_from_slice(&[0x00, 0x00]);
    }
    bytes
}

#[test]
fn definite_tree_retains_preorder_children_ranges_and_rest() {
    let document = BerDocument::decode(vec![
        0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x02, 0xde, 0xad,
    ])
    .expect("definite sequence must decode");
    let root = document.root();
    let root_node = document.node(root).expect("root must resolve");

    assert_eq!(root_node.class(), BerTagClass::Universal);
    assert_eq!(root_node.number(), 16);
    assert_eq!(root_node.form(), BerForm::Constructed);
    assert_eq!(root_node.tag_encoding(), BerTagEncoding::Short);
    assert_eq!(root_node.length_encoding(), BerLengthEncoding::Short);
    ranges_equal(root_node.tag_range(), 0..1);
    ranges_equal(root_node.length_range(), 1..2);
    ranges_equal(root_node.content_range(), 2..8);
    ranges_equal(root_node.source_range(), 0..8);
    assert_eq!(root_node.end_of_contents_range(), None);
    assert_eq!(root_node.children().len(), 2);
    assert_eq!(document.rest_range(), 8..10);
    assert_eq!(document.rest(), [0xde, 0xad]);

    let first = document
        .node(root_node.children()[0])
        .expect("first child must resolve");
    let second = document
        .node(root_node.children()[1])
        .expect("second child must resolve");
    ranges_equal(first.source_range(), 2..5);
    ranges_equal(second.source_range(), 5..8);
    assert_eq!(document.content(root_node.children()[0]), Some(&[1][..]));
    assert_eq!(document.content(root_node.children()[1]), Some(&[2][..]));
}

#[test]
fn indefinite_tree_retains_content_and_eoc_boundaries() {
    let document = BerDocument::decode(vec![0xa0, 0x80, 0x02, 0x01, 0x07, 0x00, 0x00, 0xaa])
        .expect("indefinite constructed element must decode");
    let root = document.node(document.root()).expect("root must resolve");

    assert_eq!(root.class(), BerTagClass::ContextSpecific);
    assert_eq!(root.form(), BerForm::Constructed);
    assert_eq!(root.length_encoding(), BerLengthEncoding::Indefinite);
    ranges_equal(root.tag_range(), 0..1);
    ranges_equal(root.length_range(), 1..2);
    ranges_equal(root.content_range(), 2..5);
    ranges_equal(root.end_of_contents_range().expect("EOC range"), 5..7);
    ranges_equal(root.source_range(), 0..7);
    assert_eq!(
        &document.source()[root.source_range()],
        &document.source()[0..7]
    );
    assert_eq!(document.rest(), [0xaa]);
}

#[test]
fn long_tag_and_long_length_forms_retain_exact_source_fields() {
    let long_tag = BerDocument::decode(vec![0x9f, 0x81, 0x01, 0x01, 0xaa])
        .expect("two-octet long tag number must decode");
    let node = long_tag.node(long_tag.root()).expect("root must resolve");
    assert_eq!(node.class(), BerTagClass::ContextSpecific);
    assert_eq!(node.number(), 129);
    assert_eq!(node.tag_encoding(), BerTagEncoding::Long { octets: 2 });
    ranges_equal(node.tag_range(), 0..3);
    ranges_equal(node.length_range(), 3..4);
    ranges_equal(node.content_range(), 4..5);

    let long_length = BerDocument::decode(vec![0x04, 0x81, 0x01, 0xff])
        .expect("long definite length must decode");
    let node = long_length
        .node(long_length.root())
        .expect("root must resolve");
    assert_eq!(
        node.length_encoding(),
        BerLengthEncoding::Long { octets: 1 }
    );
    ranges_equal(node.length_range(), 1..3);
    ranges_equal(node.content_range(), 3..4);
}

#[test]
fn malformed_inputs_keep_the_existing_reason_and_position_contract() {
    let cases = [
        (
            vec![0x02],
            BerFailureReason::InvalidValue,
            0,
            "truncated TLV",
        ),
        (
            vec![0x02, 0x05, 0x00],
            BerFailureReason::InvalidValue,
            1,
            "value overrun",
        ),
        (
            vec![0x02, 0x80, 0x00, 0x00],
            BerFailureReason::InvalidLength,
            2,
            "primitive indefinite length",
        ),
        (
            vec![0x1f, 0xff, 0xff, 0xff],
            BerFailureReason::InvalidTag,
            2,
            "oversized long tag",
        ),
        (
            vec![0x02, 0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            BerFailureReason::InvalidLength,
            6,
            "length accumulator overflow",
        ),
        (
            vec![0xa0, 0x80, 0x02, 0x01, 0x01],
            BerFailureReason::InvalidLength,
            5,
            "missing indefinite EOC",
        ),
    ];

    for (bytes, expected_reason, expected_position, label) in cases {
        let failure = BerDocument::decode(bytes).expect_err(label);
        assert_eq!(failure.reason(), expected_reason, "{label}");
        assert_eq!(failure.position(), expected_position, "{label}");
    }
}

#[test]
fn pinned_otp_decode_depth_boundary_is_exact() {
    BerDocument::decode(nested_indefinite_ber(511))
        .expect("pinned OTP accepts 511 constructed wrappers");
    let failure = BerDocument::decode(nested_indefinite_ber(512))
        .expect_err("pinned OTP rejects the next recursive child");
    assert_eq!(failure.reason(), BerFailureReason::Unknown);
    assert_eq!(failure.position(), 1_025);
}

#[test]
fn decoder_and_bif_sources_keep_one_term_free_authority() {
    let bif_source = include_str!("../src/ber.rs");
    let document_source = include_str!("../src/ber_document.rs");
    let crate_source = include_str!("../src/lib.rs");

    assert_eq!(
        bif_source.matches("BerDocument::decode(bytes)").count(),
        2,
        "each cfg-selected decode_ber_tlv/1 must call the Term-free decoder exactly once"
    );
    for removed_parser in [
        "fn decode_tlv(",
        "fn decode_value(",
        "fn decode_definite(",
        "fn decode_tag(buf",
    ] {
        assert!(
            !bif_source.contains(removed_parser),
            "the BIF source must not retain a second BER parser: {removed_parser}"
        );
    }
    for forbidden_term_authority in ["dreamvm_term", "ReprView", "Term::"] {
        assert!(
            !document_source.contains(forbidden_term_authority),
            "the BER document must stay Term-free: {forbidden_term_authority}"
        );
    }
    assert_eq!(
        crate_source.matches("pub mod ber_document;").count(),
        1,
        "the hidden workspace module must have one crate-root exposure"
    );
}
