#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use dreamvm_core_word::erly_bridge::{
    BridgeError, EXT_ID_KIND_PID, EXT_ID_KIND_PORT, EXT_ID_KIND_REF, MAX_ATOM_CHARACTERS, RawMfa,
    atom_index_to_raw_word, erly_mfa_to_raw, erly_pid_to_external_words, erly_pid_to_identity,
    erly_pid_to_local_raw_word, erly_port_to_external_words, erly_port_to_identity,
    erly_port_to_local_raw_word, erly_ref_to_external_identity, erly_ref_to_identity,
    identity_to_erly_pid, identity_to_erly_port, identity_to_erly_ref, intern_atom_checked,
    intern_erly_atom, intern_erly_node, local_pid_to_raw_word, local_port_to_raw_word,
    local_raw_word_to_erly_pid, local_raw_word_to_erly_port, raw_to_erly_mfa,
    raw_word_to_atom_index, raw_word_to_local_pid, raw_word_to_local_port, resolve_erly_atom,
    resolve_erly_node,
};
use dreamvm_core_word::{
    ATOM_ERLANG, ATOM_OK, AtomTable, HDR_EXTERNAL_ID, HDR_LOCAL_REF, HeaderSubtag, HeaderWord,
    IsolateAtomDeltaPolicy, NodeIdentityTable, NodeSlot, RawWord,
};
use erly_symbols::{Atom, Mfa, NodeName, Pid, Port, Ref};

#[test]
fn atom_bridge_roundtrips_bootstrap_unicode_and_enforces_otp_cap() {
    let atoms = AtomTable::with_bootstrap();

    // Bootstrap atoms resolve to identical canonical erly_symbols::Atom values.
    let ok = resolve_erly_atom(&atoms, RawWord::atom(ATOM_OK)).expect("bootstrap ok");
    assert_eq!(ok, Atom::known("ok"));
    assert_eq!(
        intern_erly_atom(&atoms, &ok).unwrap(),
        RawWord::atom(ATOM_OK)
    );

    let erlang = resolve_erly_atom(&atoms, RawWord::atom(ATOM_ERLANG)).expect("bootstrap erlang");
    assert_eq!(erlang, Atom::known("erlang"));
    assert_eq!(
        intern_erly_atom(&atoms, &erlang).unwrap(),
        RawWord::atom(ATOM_ERLANG)
    );

    // Multi-byte UTF-8 atoms count Unicode scalar values, not UTF-8 bytes, per OTP.
    let multi_byte_255: String = "é".repeat(MAX_ATOM_CHARACTERS);
    assert_eq!(multi_byte_255.len(), 510);
    assert_eq!(multi_byte_255.chars().count(), 255);
    let erly_255 = Atom::from_utf8(multi_byte_255.as_bytes()).expect("255 unicode chars fits");
    let word_255 = intern_erly_atom(&atoms, &erly_255).expect("interns 255-char atom");
    // Repeat intern returns the exact same O(1) cached slot.
    assert_eq!(intern_erly_atom(&atoms, &erly_255).unwrap(), word_255);
    assert_eq!(resolve_erly_atom(&atoms, word_255).unwrap(), erly_255);

    // 256 characters fails OTP MAX_ATOM_CHARACTERS validation.
    let too_long_256: String = "a".repeat(MAX_ATOM_CHARACTERS + 1);
    assert_eq!(
        intern_atom_checked(&atoms, &too_long_256),
        Err(BridgeError::AtomTooLong)
    );

    // Non-atom RawWord and reserved index 0 / unknown indices fail cleanly.
    assert_eq!(
        resolve_erly_atom(&atoms, RawWord::small(7)),
        Err(BridgeError::ExpectedAtom)
    );
    assert_eq!(
        resolve_erly_atom(&atoms, RawWord::atom(0)),
        Err(BridgeError::UnknownAtomId)
    );
    assert_eq!(
        resolve_erly_atom(&atoms, RawWord::atom(999_999)),
        Err(BridgeError::UnknownAtomId)
    );

    // Register-only index helpers preserve u32 indices losslessly.
    let w = atom_index_to_raw_word(0xABCD_1234);
    assert_eq!(raw_word_to_atom_index(w), Some(0xABCD_1234));
    assert_eq!(raw_word_to_atom_index(RawWord::NIL), None);
}

#[test]
fn atom_bridge_respects_the_isolate_delta_cap() {
    let atoms = AtomTable::with_split_isolate(
        AtomTable::with_bootstrap().frozen_base().clone(),
        IsolateAtomDeltaPolicy {
            max_delta_atoms: 0,
            charge_bytes: None,
            on_exhausted: None,
        },
    );
    assert_eq!(
        intern_atom_checked(&atoms, "ok"),
        Ok(RawWord::atom(ATOM_OK))
    );
    assert_eq!(
        intern_atom_checked(&atoms, "new_bridge_atom"),
        Err(BridgeError::AtomTableOverflow)
    );
    assert_eq!(atoms.delta_len(), 0);
}

#[test]
fn atom_bridge_resolves_one_name_without_materializing_the_table() {
    let atoms = AtomTable::with_bootstrap();
    let id = atoms.intern("dynamic_atom");
    let before = atoms.delta_memory();
    assert_eq!(
        resolve_erly_atom(&atoms, RawWord::atom(id))
            .unwrap()
            .as_str(),
        "dynamic_atom"
    );
    assert_eq!(atoms.delta_memory(), before);
}

#[test]
fn external_identity_decoders_reject_reserved_header_bits() {
    use dreamvm_core_word::erly_bridge::external_ref_parts;
    use dreamvm_core_word::{HeaderSubtag, HeaderWord};

    let nodes = NodeIdentityTable::new();
    let local = Atom::from_utf8(b"local@host").unwrap();
    let slot = u64::from(nodes.intern("remote@host", 1).0);
    let record = |flags, payload| {
        [
            RawWord(HeaderWord::new(HeaderSubtag::ExternalId, flags, payload).0),
            RawWord(7),
            RawWord(0),
        ]
    };

    for words in [record(0x40, slot), record(0, slot | (1 << 32))] {
        assert_eq!(
            identity_to_erly_pid(&nodes, &local, 1, &words),
            Err(BridgeError::ExpectedPid)
        );
    }
    for words in [record(0x41, slot), record(1, slot | (1 << 32))] {
        assert_eq!(
            identity_to_erly_port(&nodes, &local, 1, &words),
            Err(BridgeError::ExpectedPort)
        );
    }
    for words in [record(0x42, slot), record(0x2e, slot | (1 << 32))] {
        assert!(external_ref_parts(&words).is_none());
        assert_eq!(
            identity_to_erly_ref(&nodes, &local, 1, &words),
            Err(BridgeError::ExpectedRef)
        );
    }
    for words in [record(0x12, slot), record(0x22, slot)] {
        assert!(external_ref_parts(&words).is_none());
        assert_eq!(
            identity_to_erly_ref(&nodes, &local, 1, &words),
            Err(BridgeError::InvalidRefLen)
        );
    }
}

#[test]
fn node_name_bridge_roundtrips_and_validates() {
    let nodes = NodeIdentityTable::new();
    let n1 = NodeName::parse("alpha@127.0.0.1").unwrap();
    let n2 = NodeName::parse("beta@[::1]").unwrap();

    let s1 = intern_erly_node(&nodes, &n1, 1);
    let s1_dup = intern_erly_node(&nodes, &n1, 1);
    let s1_new_creation = intern_erly_node(&nodes, &n1, 2);
    let s2 = intern_erly_node(&nodes, &n2, 0xFFFF_FFFF);

    assert_eq!(s1, s1_dup);
    assert_ne!(s1, s1_new_creation);
    assert_ne!(s1, s2);

    assert_eq!(resolve_erly_node(&nodes, s1).unwrap(), (n1.clone(), 1));
    assert_eq!(resolve_erly_node(&nodes, s1_new_creation).unwrap(), (n1, 2));
    assert_eq!(resolve_erly_node(&nodes, s2).unwrap(), (n2, 0xFFFF_FFFF));
    assert_eq!(
        resolve_erly_node(&nodes, NodeSlot(999)),
        Err(BridgeError::UnknownNodeSlot)
    );

    // A raw name stored through the unchecked table API maps to
    // `InvalidNodeName` on resolve.
    let raw = nodes.intern("not a node name", 1);
    assert_eq!(
        resolve_erly_node(&nodes, raw),
        Err(BridgeError::InvalidNodeName)
    );
}

#[test]
fn pid_local_and_remote_roundtrips_losslessly() {
    let nodes = NodeIdentityTable::new();
    let local_node = Atom::known("dream@localhost");
    let local_creation = 7;

    // Immediate local PID with sched_home, generation, local_id.
    let imm_pid = local_pid_to_raw_word(19, 1234, 0xDEAD_BEEF);
    let parts = raw_word_to_local_pid(imm_pid).unwrap();
    assert_eq!(parts.sched_home(), 19);
    assert_eq!(parts.generation(), 1234);
    assert_eq!(parts.local_id(), 0xDEAD_BEEF);

    let erly_local = local_raw_word_to_erly_pid(imm_pid, &local_node, local_creation).unwrap();
    assert_eq!(erly_local.node(), &local_node);
    assert_eq!(erly_local.id(), 0xDEAD_BEEF);
    assert_eq!(erly_local.creation(), local_creation);
    assert_eq!(
        erly_pid_to_local_raw_word(&erly_local, local_node.as_str(), local_creation),
        Some(imm_pid)
    );

    let enc_local = erly_pid_to_identity(&nodes, local_node.as_str(), local_creation, &erly_local);
    assert!(enc_local.is_immediate());
    assert_eq!(enc_local.as_immediate(), Some(imm_pid));
    assert_eq!(
        identity_to_erly_pid(&nodes, &local_node, local_creation, enc_local.as_words()).unwrap(),
        erly_local
    );

    // Remote PID with full 32-bit id, 32-bit serial, 32-bit creation, and peer node name.
    let remote_node = Atom::known("peer@10.0.0.42");
    let remote_pid = Pid::new(remote_node, 0xCAFE_BABE, 0x8000_1234, 0xFEDC_BA98);
    assert_eq!(
        erly_pid_to_local_raw_word(&remote_pid, local_node.as_str(), local_creation),
        None
    );
    let enc_remote = erly_pid_to_identity(&nodes, local_node.as_str(), local_creation, &remote_pid);
    assert!(!enc_remote.is_immediate());
    assert_eq!(enc_remote.as_words().len(), 2);
    let hdr = HeaderWord(enc_remote.as_words()[0].0);
    assert_eq!(hdr.subtag_raw(), HDR_EXTERNAL_ID);
    assert_eq!(hdr.flags() & 0b11, EXT_ID_KIND_PID);

    let decoded_remote =
        identity_to_erly_pid(&nodes, &local_node, local_creation, enc_remote.as_words()).unwrap();
    assert_eq!(decoded_remote, remote_pid);

    // Local node PID whose serial exceeds 24 bits also falls back to boxed representation losslessly.
    let wide_serial_local = Pid::new(local_node.clone(), 42, 0x1234_5678, local_creation);
    let enc_wide = erly_pid_to_identity(
        &nodes,
        local_node.as_str(),
        local_creation,
        &wide_serial_local,
    );
    assert!(!enc_wide.is_immediate());
    assert_eq!(
        identity_to_erly_pid(&nodes, &local_node, local_creation, enc_wide.as_words()).unwrap(),
        wide_serial_local
    );

    let ext_words = erly_pid_to_external_words(&nodes, &remote_pid);
    assert_eq!(
        identity_to_erly_pid(&nodes, &local_node, local_creation, &ext_words).unwrap(),
        remote_pid
    );
}

#[test]
fn port_local_and_remote_roundtrips_losslessly() {
    let nodes = NodeIdentityTable::new();
    let local_node = Atom::known("dream@localhost");
    let local_creation = 3;

    let imm_port = local_port_to_raw_word(0x1357_2468, 4095);
    let parts = raw_word_to_local_port(imm_port).unwrap();
    assert_eq!(parts.local_id(), 0x1357_2468);
    assert_eq!(parts.generation(), 4095);

    let erly_local = local_raw_word_to_erly_port(imm_port, &local_node, local_creation).unwrap();
    assert_eq!(
        erly_port_to_local_raw_word(&erly_local, local_node.as_str(), local_creation),
        Some(imm_port)
    );
    let enc_local = erly_port_to_identity(&nodes, local_node.as_str(), local_creation, &erly_local);
    assert!(enc_local.is_immediate());
    assert_eq!(
        identity_to_erly_port(&nodes, &local_node, local_creation, enc_local.as_words()).unwrap(),
        erly_local
    );

    // Remote V4_PORT_EXT with full 64-bit id and 32-bit creation.
    let remote_port = Port::new(
        Atom::known("remote@cluster.internal"),
        0xFEDC_BA98_7654_3210,
        0x0102_0304,
    );
    assert_eq!(
        erly_port_to_local_raw_word(&remote_port, local_node.as_str(), local_creation),
        None
    );
    let enc_remote =
        erly_port_to_identity(&nodes, local_node.as_str(), local_creation, &remote_port);
    assert!(!enc_remote.is_immediate());
    assert_eq!(enc_remote.as_words().len(), 2);
    let hdr = HeaderWord(enc_remote.as_words()[0].0);
    assert_eq!(hdr.subtag_raw(), HDR_EXTERNAL_ID);
    assert_eq!(hdr.flags() & 0b11, EXT_ID_KIND_PORT);

    assert_eq!(
        identity_to_erly_port(&nodes, &local_node, local_creation, enc_remote.as_words()).unwrap(),
        remote_port
    );

    let ext_words = erly_port_to_external_words(&nodes, &remote_port);
    assert_eq!(
        identity_to_erly_port(&nodes, &local_node, local_creation, &ext_words).unwrap(),
        remote_port
    );
}

#[test]
fn reference_bridge_canonicalizes_local_ids_and_preserves_remote_ids() {
    let nodes = NodeIdentityTable::new();
    let local_node = Atom::known("dream@localhost");
    let local_creation = 9;

    // 1. A local OTP reference's three numbers (the first below 2^18, as OTP
    // creates them) fit in the canonical 2-word GC layout.
    let local_ref96 = Ref::new(
        local_node.clone(),
        local_creation,
        &[0x2_2222, 0x3333_4444, 0x5555_6666],
    )
    .unwrap();
    let enc_local96 =
        erly_ref_to_identity(&nodes, local_node.as_str(), local_creation, &local_ref96).unwrap();
    assert_eq!(enc_local96.as_words().len(), 2);
    let local_hdr = HeaderWord(enc_local96.as_words()[0].0);
    assert_eq!(local_hdr.subtag_raw(), HDR_LOCAL_REF);
    assert_eq!(local_hdr.flags(), 0);
    assert_eq!(
        (local_hdr.payload() as u64, enc_local96.as_words()[1].0),
        dreamvm_core_word::local_ref_from_numbers([0x2_2222, 0x3333_4444, 0x5555_6666]).unwrap()
    );
    let dec_local96 =
        identity_to_erly_ref(&nodes, &local_node, local_creation, enc_local96.as_words()).unwrap();
    assert_eq!(dec_local96, local_ref96);
    assert_eq!(dec_local96.ids(), &[0x2_2222, 0x3333_4444, 0x5555_6666]);

    // OTP never creates, and its decoder rejects, a reference of its own node whose
    // first number is 2^18 or more.
    let out_of_range = Ref::new(
        local_node.clone(),
        local_creation,
        &[0x1111_2222, 0x3333_4444, 0x5555_6666],
    )
    .unwrap();
    assert!(matches!(
        erly_ref_to_identity(&nodes, local_node.as_str(), local_creation, &out_of_range),
        Err(dreamvm_core_word::erly_bridge::BridgeError::LocalRefOutOfRange)
    ));

    // Missing IDs are zero-filled and IDs after the third are ignored.
    for ids in [
        &[42][..],
        &[42, 0],
        &[42, 0, 0],
        &[42, 0, 0, 68],
        &[42, 0, 0, 68, 1],
    ] {
        let reference = Ref::new(local_node.clone(), local_creation, ids).unwrap();
        let encoded =
            erly_ref_to_identity(&nodes, local_node.as_str(), local_creation, &reference).unwrap();
        assert_eq!(
            encoded.as_words(),
            &[RawWord::local_ref_header(), RawWord(42)]
        );
        let decoded =
            identity_to_erly_ref(&nodes, &local_node, local_creation, encoded.as_words()).unwrap();
        assert_eq!(decoded.ids(), &[42, 0, 0]);
    }

    // 2. Full 96-bit remote OTP reference [id0, id1, id2] + creation + NodeName in 2 RawWords!
    let remote_node = NodeName::parse("beam@node-2.example").unwrap();
    let remote_ref96 = Ref::new(
        remote_node.as_atom().clone(),
        0xCAFE_1234,
        &[0xAAAA_BBBB, 0xCCCC_DDDD, 0xEEEE_FFFF],
    )
    .unwrap();
    let enc_remote96 =
        erly_ref_to_identity(&nodes, local_node.as_str(), local_creation, &remote_ref96).unwrap();
    assert_eq!(enc_remote96.as_words().len(), 2);
    let hdr = HeaderWord(enc_remote96.as_words()[0].0);
    assert_eq!(hdr.subtag_raw(), HDR_EXTERNAL_ID);
    assert_eq!(hdr.flags() & 0b11, EXT_ID_KIND_REF);

    let dec_remote96 =
        identity_to_erly_ref(&nodes, &local_node, local_creation, enc_remote96.as_words()).unwrap();
    assert_eq!(dec_remote96, remote_ref96);
    assert_eq!(dec_remote96.node(), remote_node.as_atom());
    assert_eq!(dec_remote96.creation(), 0xCAFE_1234);
    assert_eq!(dec_remote96.ids(), &[0xAAAA_BBBB, 0xCCCC_DDDD, 0xEEEE_FFFF]);

    // 3. A remote five-number alias-pid reference preserves its trailing zero.
    let remote_alias_ref = Ref::new(
        remote_node.as_atom().clone(),
        42,
        &[0x10, 0x20, 0x30, 0x40, 0],
    )
    .unwrap();
    let enc_alias = erly_ref_to_external_identity(&nodes, &remote_alias_ref).unwrap();
    assert_eq!(enc_alias.as_words().len(), 4);
    let dec_alias =
        identity_to_erly_ref(&nodes, &local_node, local_creation, enc_alias.as_words()).unwrap();
    assert_eq!(dec_alias, remote_alias_ref);
    assert_eq!(dec_alias.ids(), &[0x10, 0x20, 0x30, 0x40, 0]);

    // 4. `etf_wire` 2-word `HDR_LOCAL_REF` (`flags == 0`, OTP numbers in payload and body
    // word) & `HDR_EXTERNAL_ID` (`flags == EXT_ID_KIND_REF`, `payload == (id2 << 17) | slot`)
    // never truncate 96-bit refs!
    let numbers = [0x3_FFEE, 0x5544_3322, 0x9988_7766];
    let (payload, word1) = dreamvm_core_word::local_ref_from_numbers(numbers).unwrap();
    let etf_local_96 = [
        RawWord(HeaderWord::new(HeaderSubtag::LocalRef, 0, payload).0),
        RawWord(word1),
    ];
    let dec_etf_local =
        identity_to_erly_ref(&nodes, &local_node, local_creation, &etf_local_96).unwrap();
    assert_eq!(dec_etf_local.ids(), &numbers);

    let etf_slot = intern_erly_node(&nodes, &remote_node, 77);
    let etf_remote_96 = [
        RawWord(
            HeaderWord::new(
                HeaderSubtag::ExternalId,
                EXT_ID_KIND_REF,
                (0xDEAD_BEEF_u64 << 17) | u64::from(etf_slot.0),
            )
            .0,
        ),
        RawWord(0x0000_0004_0000_0003_u64),
    ];
    let dec_etf_remote =
        identity_to_erly_ref(&nodes, &local_node, local_creation, &etf_remote_96).unwrap();
    assert_eq!(dec_etf_remote.node(), remote_node.as_atom());
    assert_eq!(dec_etf_remote.creation(), 77);
    assert_eq!(dec_etf_remote.ids(), &[3, 4, 0xDEAD_BEEF]);

    // 5. A flag-zero two-word local reference (`RawWord::local_ref_header()`, payload 0)
    // decodes to three numbers: its first 18 bits, the next 32, and a zero third.
    let legacy_words = [RawWord::local_ref_header(), RawWord((2 << 18) | 1)];
    let dec_legacy =
        identity_to_erly_ref(&nodes, &local_node, local_creation, &legacy_words).unwrap();
    assert_eq!(dec_legacy.ids(), &[1, 2, 0]);
    assert_eq!(dec_legacy.node(), &local_node);
    assert_eq!(dec_legacy.creation(), local_creation);
}

#[test]
fn mfa_bridge_roundtrips_and_validates_arity() {
    let atoms = AtomTable::with_bootstrap();
    let mfa = Mfa::new(Atom::known("lists"), Atom::known("reverse"), 2);
    let raw = erly_mfa_to_raw(&atoms, &mfa).unwrap();
    let roundtrip = raw_to_erly_mfa(&atoms, raw).unwrap();
    assert_eq!(roundtrip, mfa);

    let bad_arity = RawMfa {
        module: raw.module,
        function: raw.function,
        arity: RawWord::small(-1),
    };
    assert_eq!(
        raw_to_erly_mfa(&atoms, bad_arity),
        Err(BridgeError::ExpectedSmallArity)
    );

    // A non-small arity word and a small above `u32`'s range refuse too.
    for arity in [RawWord::atom(0), RawWord::small(1 << 32)] {
        assert_eq!(
            raw_to_erly_mfa(
                &atoms,
                RawMfa {
                    module: raw.module,
                    function: raw.function,
                    arity,
                }
            ),
            Err(BridgeError::ExpectedSmallArity)
        );
    }
}

/// OTP pid references (aliases) carry five ids; the wide layout keeps all of them,
/// and references equal by OTP's rule (missing ids are zero) decode to equal parts.
/// This test asserts the word-layout projections directly.
#[test]
fn external_reference_layouts_keep_every_id_and_equal_parts_decode_equal() {
    use dreamvm_core_word::NodeSlot;
    use dreamvm_core_word::erly_bridge::{
        external_id_words, external_ref_parts, external_ref_words,
    };

    let slot = NodeSlot(7);
    let alias = [0x0001_0283, 0xA644_6F95, 0xA318_0001, 157_072, 0];
    let wide = external_ref_words(slot, &alias).unwrap();
    assert_eq!(wide.as_words().len(), 4);
    assert_eq!(external_id_words(wide.as_words()[0].0), 4);
    assert_eq!(external_ref_parts(wide.as_words()), Some((slot, alias, 5)));

    let three = external_ref_words(slot, &alias[..3]).unwrap();
    assert_eq!(three.as_words().len(), 2);
    assert_eq!(external_id_words(three.as_words()[0].0), 2);
    let (s3, ids3, len3) = external_ref_parts(three.as_words()).unwrap();
    assert_eq!((s3, len3), (slot, 3));
    assert_eq!(ids3, [alias[0], alias[1], alias[2], 0, 0]);

    // A five-id reference whose extra ids are zero equals its three-id form.
    let padded = external_ref_words(slot, &[alias[0], alias[1], alias[2], 0, 0]).unwrap();
    assert_eq!(external_ref_parts(padded.as_words()).unwrap().1, ids3);
}
