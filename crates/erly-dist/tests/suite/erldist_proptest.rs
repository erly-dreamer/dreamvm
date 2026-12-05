// Round-trip property tests: arbitrary DistMessage -> encode -> decode == original.
//
// The encode/decode pair under test is:
//   Connection::send(msg)       -- produces a 4-byte-prefixed dist frame
//   Connection::feed_bytes(...)  -- parses it back to DistEvent::Message
//
// Both ends use a Connection::establish'd state with all relevant dflags
// negotiated so every DistMessage variant is permitted.  Two paths are
// covered in parallel:
//
//   'p' PASS_THROUGH path (DFLAG_DIST_HDR_ATOM_CACHE cleared):
//     The natural test vehicle for control-message encode/decode.  Used by
//     OTP when the atom cache is not negotiated.  Matches what
//     connection_unit.rs uses throughout the unit-test infrastructure.
//
//   'D' atom-cache path (DFLAG_DIST_HDR_ATOM_CACHE set):
//     Exercises the encoder's intra-batch deduplication, new-entry /
//     cached-ref classification, and the decoder's per-message new-entry
//     tracking.  The recently-fixed intra-batch collision bug was in this
//     path; without proptest coverage, future regressions would go
//     undetected.
//
//     Each atom-cache test sends the same message TWICE through the same
//     Connection pair.  The first send teaches
//     atoms via new-entry records; the second send exercises the
//     cached-ref path because the encoder finds those atoms in its
//     outbound table.  Both round-trips must decode to the original
//     message.
//
// Lossless variants (all of them in v0.1): Link, Send (with/without trace
// token), Exit, Exit2, RegSend, GroupLeader, MonitorP, DemonitorP,
// MonitorPExit, SendSender, PayloadExit, PayloadExit2, PayloadMonitorPExit,
// UnlinkId, UnlinkIdAck, AliasSend, SpawnRequest, SpawnReply, AltactSigSend.
//
// No variants are skipped: every DistMessage variant in v0.1 round-trips
// losslessly.  The SpawnReplyFlags::reserved field is kept zero in the
// generator (bits 2+ are zero) so that the encode_u64_as_term /
// extract_u64 path stays in the SmallInteger range.
//
// Precedent: erly-etf/tests/roundtrip.rs -- the Term proptest idiom.
// The arb_pid / arb_ref / arb_atom generators below are adapted from that
// file; they are not imported via #[path] because the erly-etf generators
// return Term variants (Term::Pid, Term::Reference) while we need erly-symbols
// value types (Pid, Ref, Atom) for identity fields.

use erly_dist::{
    AltactTarget, Connection, DFlag, DFlags, DistEvent, DistMessage, MonitorTarget, SpawnOptList,
    SpawnOption, SpawnReplyFlags, SpawnResult,
};
use erly_etf::Term;
use erly_symbols::{Atom, Pid, Ref};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Connection factories
// ---------------------------------------------------------------------------

/// A Connection with all dflags needed for every DistMessage variant.
///
/// DFLAG_DIST_HDR_ATOM_CACHE is cleared so the encoder uses the 'p'
/// PASS_THROUGH path.  Renamed from full_flags_connection to distinguish
/// the two paths now that we have parallel coverage.
fn pass_through_connection() -> Connection {
    let flags = DFlags::default().clear(DFlag::DistHdrAtomCache);
    // Verify all required flags are included.
    assert!(flags.contains(DFlag::Spawn));
    assert!(flags.contains(DFlag::AltactSig));
    assert!(flags.contains(DFlag::SendSender));
    assert!(flags.contains(DFlag::Alias));
    assert!(flags.contains(DFlag::ExitPayload));
    assert!(flags.contains(DFlag::NativeRecords));
    Connection::establish(flags, 1, 1)
}

/// A Connection with DFLAG_DIST_HDR_ATOM_CACHE set (the default).
///
/// The encoder uses the 'D' distribution-header / atom-cache path.
/// All other relevant dflags from DFlags::default() are included.
fn atom_cache_connection() -> Connection {
    let flags = DFlags::default();
    assert!(flags.contains(DFlag::DistHdrAtomCache));
    assert!(flags.contains(DFlag::Spawn));
    assert!(flags.contains(DFlag::AltactSig));
    assert!(flags.contains(DFlag::SendSender));
    assert!(flags.contains(DFlag::Alias));
    assert!(flags.contains(DFlag::ExitPayload));
    assert!(flags.contains(DFlag::NativeRecords));
    Connection::establish(flags, 1, 1)
}

// ---------------------------------------------------------------------------
// Identity generators (erly-symbols types)
// ---------------------------------------------------------------------------
//
// These generators sample bounded domains: short lowercase ASCII atoms, pid
// ids and serials within 16 bits, creations in 0..=100, and depth-limited
// payload terms built from small integers, `i32` integers, short binaries,
// atoms, pids, refs, tuples, and proper lists. The properties establish
// round trips over these samples, not over every identity or term shape.

fn arb_atom_name() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z_][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom"))
}

fn arb_pid() -> impl Strategy<Value = Pid> {
    (arb_atom_name(), 0u32..=0xFFFF, 0u32..=0xFFFF, 0u32..=100)
        .prop_map(|(node, id, serial, creation)| Pid::new(node, id, serial, creation))
}

fn arb_ref() -> impl Strategy<Value = Ref> {
    (
        arb_atom_name(),
        0u32..=100,
        prop::collection::vec(any::<u32>(), 1usize..=3usize),
    )
        .prop_map(|(node, creation, ids)| Ref::new(node, creation, &ids).expect("valid ref"))
}

// ---------------------------------------------------------------------------
// Term generator (depth-limited, for payload fields)
// ---------------------------------------------------------------------------

fn arb_term(depth: u32) -> BoxedStrategy<Term> {
    let leaf = prop_oneof![
        any::<u8>().prop_map(Term::SmallInteger),
        any::<i32>().prop_map(Term::Integer),
        Just(Term::Nil),
        prop::collection::vec(any::<u8>(), 0..=32).prop_map(Term::Binary),
        arb_atom_name().prop_map(Term::Atom),
        arb_pid().prop_map(Term::Pid),
        arb_ref().prop_map(Term::Reference),
    ];

    if depth == 0 {
        return leaf.boxed();
    }

    let child = depth - 1;

    let tuple_strat = prop::collection::vec(arb_term(child), 0..=4usize)
        .prop_map(Term::Tuple)
        .boxed();

    let list_strat = prop::collection::vec(arb_term(child), 1..=4usize)
        .prop_map(|elems| Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        })
        .boxed();

    prop_oneof![
        3 => leaf,
        1 => tuple_strat,
        1 => list_strat,
    ]
    .boxed()
}

// ---------------------------------------------------------------------------
// SpawnOption generator
// ---------------------------------------------------------------------------

fn arb_spawn_option() -> impl Strategy<Value = SpawnOption> {
    prop_oneof![
        Just(SpawnOption::Link),
        Just(SpawnOption::Monitor),
        arb_atom_name().prop_map(SpawnOption::Priority),
        any::<u64>().prop_map(SpawnOption::MaxHeapSize),
        // SpawnOption::Other: a bare atom. `link` / `monitor` are excluded
        // because those decode to their named variants, not to `Other`.
        arb_atom_name()
            .prop_filter("link / monitor decode to named variants", |a| {
                a.as_str() != "link" && a.as_str() != "monitor"
            })
            .prop_map(|a| SpawnOption::Other(Term::Atom(a))),
        // `{max_heap_size, #{size => N, ...}}` -- a real OTP option whose map
        // value form this crate does not model (`erts_max_heap_size`,
        // `erts/emulator/beam/erl_gc.c:3794`). It must survive as `Other`
        // rather than failing the decode.
        (any::<u8>(), any::<bool>()).prop_map(|(size, kill)| {
            SpawnOption::Other(Term::Tuple(vec![
                Term::Atom(Atom::known("max_heap_size")),
                Term::Map(vec![
                    (Term::Atom(Atom::known("size")), Term::SmallInteger(size)),
                    (
                        Term::Atom(Atom::known("kill")),
                        Term::Atom(Atom::known(if kill { "true" } else { "false" })),
                    ),
                ]),
            ]))
        }),
        // `{priority, V}` with a non-atom `V`: a modelled key with an
        // unmodelled value shape. Also `Other`, not an error.
        any::<u8>().prop_map(|n| {
            SpawnOption::Other(Term::Tuple(vec![
                Term::Atom(Atom::known("priority")),
                Term::SmallInteger(n),
            ]))
        }),
    ]
}

/// A tail term for an improper `Opts` list.
///
/// Non-list and non-nil by construction: a `Nil` tail is a proper list, and
/// a list tail is not what an improper list has. Both would be a generator
/// bug rather than a shape any peer can send.
fn arb_improper_tail() -> impl Strategy<Value = Term> {
    prop_oneof![
        any::<u8>().prop_map(Term::SmallInteger),
        any::<i32>().prop_map(Term::Integer),
        arb_atom_name().prop_map(Term::Atom),
        prop::collection::vec(any::<u8>(), 0..=8).prop_map(Term::Binary),
        arb_pid().prop_map(Term::Pid),
    ]
}

/// The `Opts` field: usually a proper list, sometimes the improper form a
/// real peer can legitimately send and OTP answers `badopt` to.
fn arb_spawn_opt_list() -> impl Strategy<Value = SpawnOptList> {
    prop_oneof![
        4 => prop::collection::vec(arb_spawn_option(), 0..=3usize)
            .prop_map(SpawnOptList::proper),
        1 => (
            prop::collection::vec(arb_spawn_option(), 0..=3usize),
            arb_improper_tail(),
        )
            .prop_map(|(opts, tail)| SpawnOptList::improper(opts, tail)),
    ]
}

// ---------------------------------------------------------------------------
// Round-trip helpers
// ---------------------------------------------------------------------------

/// Encode msg via Connection::send on the given encoder, decode via
/// Connection::feed_bytes on the given decoder, assert the decoded
/// DistMessage equals the original.
///
/// Both connections must have been established with compatible flag sets.
fn assert_roundtrip_with(encoder: &mut Connection, decoder: &mut Connection, msg: &DistMessage) {
    let frame = encoder
        .send(msg.clone())
        .unwrap_or_else(|e| panic!("encode failed for {:?}: {e}", msg));

    let events = decoder.feed_bytes(&frame);
    assert_eq!(
        events.len(),
        1,
        "expected exactly one event, got {:?}",
        events
    );

    let decoded = match events.into_iter().next().unwrap() {
        DistEvent::Message(m) => *m,
        other => panic!("expected Message event, got {:?}", other),
    };

    assert_eq!(decoded, *msg, "DistMessage did not round-trip cleanly");
}

/// Round-trip via the 'p' PASS_THROUGH path.
fn assert_pass_through_roundtrip(msg: DistMessage) {
    let mut encoder = pass_through_connection();
    let mut decoder = pass_through_connection();
    assert_roundtrip_with(&mut encoder, &mut decoder, &msg);
}

/// Round-trip via the 'D' atom-cache path.
///
/// Sends the same message TWICE through the same Connection pair:
///   - Round 1: teaches atoms as new-entry records; decoder learns them.
///   - Round 2: encoder finds atoms in its outbound table (cached-ref path);
///     decoder resolves them from its inbound table.
///
/// Both rounds must decode to the original message, and the second round
/// must reuse round 1's entries instead of teaching new ones.
fn assert_atom_cache_roundtrip(msg: DistMessage) {
    let mut encoder = atom_cache_connection();
    let mut decoder = atom_cache_connection();
    let stats = |conn: &Connection| conn.atom_cache_stats().expect("atom cache negotiated");

    // Round 1: new-entry path.
    assert_roundtrip_with(&mut encoder, &mut decoder, &msg);
    let (enc1, dec1) = (stats(&encoder), stats(&decoder));

    // Round 2: cached-ref path (encoder sees outbound hits; decoder resolves
    // inbound entries populated by round 1).
    assert_roundtrip_with(&mut encoder, &mut decoder, &msg);
    let (enc2, dec2) = (stats(&encoder), stats(&decoder));

    // Every generated message carries atoms (at least its pid or ref node
    // names), so round 1 must teach the cache, and the decoder must learn
    // exactly what the encoder installed.
    assert!(
        enc1.outbound_entries > 0,
        "round 1 must teach atom-cache entries"
    );
    assert_eq!(
        dec1.inbound_entries, enc1.outbound_entries,
        "decoder learns exactly the taught entries"
    );
    assert_eq!(
        enc2.outbound_entries, enc1.outbound_entries,
        "round 2 must not install new outbound entries"
    );
    assert_eq!(
        dec2.inbound_entries, dec1.inbound_entries,
        "round 2 must not teach new inbound entries"
    );
    // Each taught entry is referenced once in round 2's header as a cached
    // ref; a re-teach into an occupied slot would not count as a hit.
    assert_eq!(
        dec2.inbound_hits - dec1.inbound_hits,
        u64::from(dec1.inbound_entries),
        "round 2 must resolve every taught entry as a cached ref"
    );
}

// ---------------------------------------------------------------------------
// DistMessage variant generators
// ---------------------------------------------------------------------------

fn arb_link() -> impl Strategy<Value = DistMessage> {
    (arb_pid(), arb_pid()).prop_map(|(from, to)| DistMessage::Link { from, to })
}

fn arb_send() -> impl Strategy<Value = DistMessage> {
    (arb_pid(), arb_term(3), proptest::option::of(arb_term(2))).prop_map(
        |(to, message, trace_token)| DistMessage::Send {
            to,
            message,
            trace_token,
        },
    )
}

fn arb_exit() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_pid(),
        arb_term(2),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(|(from, to, reason, trace_token)| DistMessage::Exit {
            from,
            to,
            reason,
            trace_token,
        })
}

fn arb_exit2() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_pid(),
        arb_term(2),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(|(from, to, reason, trace_token)| DistMessage::Exit2 {
            from,
            to,
            reason,
            trace_token,
        })
}

fn arb_reg_send() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_atom_name(),
        arb_term(3),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(
            |(from, to_name, message, trace_token)| DistMessage::RegSend {
                from,
                to_name,
                message,
                trace_token,
            },
        )
}

fn arb_group_leader() -> impl Strategy<Value = DistMessage> {
    (arb_pid(), arb_pid()).prop_map(|(from, to)| DistMessage::GroupLeader { from, to })
}

fn arb_monitor_target() -> impl Strategy<Value = MonitorTarget> {
    prop_oneof![
        arb_pid().prop_map(MonitorTarget::Pid),
        arb_atom_name().prop_map(MonitorTarget::Name),
    ]
}

fn arb_monitor_p() -> impl Strategy<Value = DistMessage> {
    (arb_pid(), arb_monitor_target(), arb_ref())
        .prop_map(|(from, to, ref_)| DistMessage::MonitorP { from, to, ref_ })
}

fn arb_demonitor_p() -> impl Strategy<Value = DistMessage> {
    (arb_pid(), arb_monitor_target(), arb_ref())
        .prop_map(|(from, to, ref_)| DistMessage::DemonitorP { from, to, ref_ })
}

fn arb_monitor_p_exit() -> impl Strategy<Value = DistMessage> {
    (arb_monitor_target(), arb_pid(), arb_ref(), arb_term(2)).prop_map(
        |(from, to, ref_, reason)| DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        },
    )
}

fn arb_send_sender() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_pid(),
        arb_term(3),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(|(from, to, message, trace_token)| DistMessage::SendSender {
            from,
            to,
            message,
            trace_token,
        })
}

fn arb_payload_exit() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_pid(),
        arb_term(2),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(|(from, to, reason, trace_token)| DistMessage::PayloadExit {
            from,
            to,
            reason,
            trace_token,
        })
}

fn arb_payload_exit2() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_pid(),
        arb_term(2),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(
            |(from, to, reason, trace_token)| DistMessage::PayloadExit2 {
                from,
                to,
                reason,
                trace_token,
            },
        )
}

fn arb_payload_monitor_p_exit() -> impl Strategy<Value = DistMessage> {
    (arb_monitor_target(), arb_pid(), arb_ref(), arb_term(2)).prop_map(
        |(from, to, ref_, reason)| DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        },
    )
}

fn arb_unlink_id() -> impl Strategy<Value = DistMessage> {
    (any::<u64>(), arb_pid(), arb_pid()).prop_map(|(id, from, to)| DistMessage::UnlinkId {
        id,
        from,
        to,
    })
}

fn arb_unlink_id_ack() -> impl Strategy<Value = DistMessage> {
    (any::<u64>(), arb_pid(), arb_pid()).prop_map(|(id, from, to)| DistMessage::UnlinkIdAck {
        id,
        from,
        to,
    })
}

fn arb_alias_send() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_ref(),
        arb_term(3),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(
            |(from, alias, message, trace_token)| DistMessage::AliasSend {
                from,
                alias,
                message,
                trace_token,
            },
        )
}

fn arb_spawn_reply_flags() -> impl Strategy<Value = SpawnReplyFlags> {
    // `reserved` covers the full opaque bit 2..=63 range, including values
    // that encode as a bignum on the wire.
    (any::<bool>(), any::<bool>(), any::<u64>()).prop_map(|(link_setup, monitor_setup, high)| {
        SpawnReplyFlags {
            link_setup,
            monitor_setup,
            reserved: high & !0x3,
        }
    })
}

fn arb_spawn_result() -> impl Strategy<Value = SpawnResult> {
    prop_oneof![
        arb_pid().prop_map(SpawnResult::Spawned),
        arb_atom_name().prop_map(SpawnResult::Error),
    ]
}

fn arb_spawn_request() -> impl Strategy<Value = DistMessage> {
    (
        arb_ref(),
        arb_pid(),
        arb_pid(),
        arb_atom_name(),
        arb_atom_name(),
        0u32..=255u32,
        // arg_list: a proper list of terms (the arg list to spawn with)
        prop::collection::vec(arb_term(1), 0..=4usize).prop_map(|elems| {
            if elems.is_empty() {
                Term::Nil
            } else {
                Term::List {
                    elements: elems,
                    tail: Box::new(Term::Nil),
                }
            }
        }),
        arb_spawn_opt_list(),
        proptest::option::of(arb_term(1)),
    )
        .prop_map(
            |(
                request_id,
                from,
                group_leader,
                module,
                function,
                arity,
                arg_list,
                options,
                trace_token,
            )| {
                DistMessage::SpawnRequest {
                    request_id,
                    from,
                    group_leader,
                    module,
                    function,
                    arity,
                    arg_list,
                    options,
                    trace_token,
                }
            },
        )
}

fn arb_spawn_reply() -> impl Strategy<Value = DistMessage> {
    (
        arb_ref(),
        arb_pid(),
        arb_spawn_reply_flags(),
        arb_spawn_result(),
        proptest::option::of(arb_term(1)),
    )
        .prop_map(
            |(request_id, to, flags, result, trace_token)| DistMessage::SpawnReply {
                request_id,
                to,
                flags,
                result,
                trace_token,
            },
        )
}

fn arb_altact_target() -> impl Strategy<Value = AltactTarget> {
    prop_oneof![
        arb_pid().prop_map(AltactTarget::Pid),
        arb_ref().prop_map(AltactTarget::Alias),
        arb_atom_name().prop_map(AltactTarget::Name),
    ]
}

fn arb_altact_sig_send() -> impl Strategy<Value = DistMessage> {
    (
        arb_pid(),
        arb_altact_target(),
        any::<bool>(),
        any::<bool>(),
        arb_term(3),
        proptest::option::of(arb_term(2)),
    )
        .prop_map(|(from, to, is_exit, prio, payload, trace_token)| {
            DistMessage::AltactSigSend {
                from,
                to,
                is_exit,
                prio,
                payload,
                trace_token,
            }
        })
}

// ---------------------------------------------------------------------------
// 'p' PASS_THROUGH proptest suite (19 tests)
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        max_shrink_iters: 256,
        ..Default::default()
    })]

    // Op 1: LINK
    #[test]
    fn roundtrip_link(msg in arb_link()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 2 / 12: SEND / SEND_TT
    #[test]
    fn roundtrip_send(msg in arb_send()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 3 / 13: EXIT / EXIT_TT
    #[test]
    fn roundtrip_exit(msg in arb_exit()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 8 / 18: EXIT2 / EXIT2_TT
    #[test]
    fn roundtrip_exit2(msg in arb_exit2()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 6 / 16: REG_SEND / REG_SEND_TT
    #[test]
    fn roundtrip_reg_send(msg in arb_reg_send()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 7: GROUP_LEADER
    #[test]
    fn roundtrip_group_leader(msg in arb_group_leader()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 19: MONITOR_P
    #[test]
    fn roundtrip_monitor_p(msg in arb_monitor_p()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 20: DEMONITOR_P
    #[test]
    fn roundtrip_demonitor_p(msg in arb_demonitor_p()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 21: MONITOR_P_EXIT
    #[test]
    fn roundtrip_monitor_p_exit(msg in arb_monitor_p_exit()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 22 / 23: SEND_SENDER / SEND_SENDER_TT
    #[test]
    fn roundtrip_send_sender(msg in arb_send_sender()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 24 / 25: PAYLOAD_EXIT / PAYLOAD_EXIT_TT
    #[test]
    fn roundtrip_payload_exit(msg in arb_payload_exit()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 26 / 27: PAYLOAD_EXIT2 / PAYLOAD_EXIT2_TT
    #[test]
    fn roundtrip_payload_exit2(msg in arb_payload_exit2()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 28: PAYLOAD_MONITOR_P_EXIT
    #[test]
    fn roundtrip_payload_monitor_p_exit(msg in arb_payload_monitor_p_exit()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 35: UNLINK_ID
    #[test]
    fn roundtrip_unlink_id(msg in arb_unlink_id()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 36: UNLINK_ID_ACK
    #[test]
    fn roundtrip_unlink_id_ack(msg in arb_unlink_id_ack()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 33 / 34: ALIAS_SEND / ALIAS_SEND_TT
    #[test]
    fn roundtrip_alias_send(msg in arb_alias_send()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 29 / 30: SPAWN_REQUEST / SPAWN_REQUEST_TT
    #[test]
    fn roundtrip_spawn_request(msg in arb_spawn_request()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 31 / 32: SPAWN_REPLY / SPAWN_REPLY_TT
    #[test]
    fn roundtrip_spawn_reply(msg in arb_spawn_reply()) {
        assert_pass_through_roundtrip(msg);
    }

    // Op 37: ALTACT_SIG_SEND
    #[test]
    fn roundtrip_altact_sig_send(msg in arb_altact_sig_send()) {
        assert_pass_through_roundtrip(msg);
    }
}

// ---------------------------------------------------------------------------
// 'D' atom-cache proptest suite (19 tests, parallel to PASS_THROUGH)
// ---------------------------------------------------------------------------
//
// Each test sends the same proptest message twice:
//   Round 1: atoms taught as new-entry records (encoder outbound miss path).
//   Round 2: atoms resolved from cache (encoder outbound hit path, decoder
//            inbound resolve path).
// Both rounds are asserted to decode to the original message.

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        max_shrink_iters: 256,
        ..Default::default()
    })]

    // Op 1: LINK
    #[test]
    fn roundtrip_link_atom_cache(msg in arb_link()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 2 / 12: SEND / SEND_TT
    #[test]
    fn roundtrip_send_atom_cache(msg in arb_send()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 3 / 13: EXIT / EXIT_TT
    #[test]
    fn roundtrip_exit_atom_cache(msg in arb_exit()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 8 / 18: EXIT2 / EXIT2_TT
    #[test]
    fn roundtrip_exit2_atom_cache(msg in arb_exit2()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 6 / 16: REG_SEND / REG_SEND_TT
    #[test]
    fn roundtrip_reg_send_atom_cache(msg in arb_reg_send()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 7: GROUP_LEADER
    #[test]
    fn roundtrip_group_leader_atom_cache(msg in arb_group_leader()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 19: MONITOR_P
    #[test]
    fn roundtrip_monitor_p_atom_cache(msg in arb_monitor_p()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 20: DEMONITOR_P
    #[test]
    fn roundtrip_demonitor_p_atom_cache(msg in arb_demonitor_p()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 21: MONITOR_P_EXIT
    #[test]
    fn roundtrip_monitor_p_exit_atom_cache(msg in arb_monitor_p_exit()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 22 / 23: SEND_SENDER / SEND_SENDER_TT
    #[test]
    fn roundtrip_send_sender_atom_cache(msg in arb_send_sender()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 24 / 25: PAYLOAD_EXIT / PAYLOAD_EXIT_TT
    #[test]
    fn roundtrip_payload_exit_atom_cache(msg in arb_payload_exit()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 26 / 27: PAYLOAD_EXIT2 / PAYLOAD_EXIT2_TT
    #[test]
    fn roundtrip_payload_exit2_atom_cache(msg in arb_payload_exit2()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 28: PAYLOAD_MONITOR_P_EXIT
    #[test]
    fn roundtrip_payload_monitor_p_exit_atom_cache(msg in arb_payload_monitor_p_exit()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 35: UNLINK_ID
    #[test]
    fn roundtrip_unlink_id_atom_cache(msg in arb_unlink_id()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 36: UNLINK_ID_ACK
    #[test]
    fn roundtrip_unlink_id_ack_atom_cache(msg in arb_unlink_id_ack()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 33 / 34: ALIAS_SEND / ALIAS_SEND_TT
    #[test]
    fn roundtrip_alias_send_atom_cache(msg in arb_alias_send()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 29 / 30: SPAWN_REQUEST / SPAWN_REQUEST_TT
    #[test]
    fn roundtrip_spawn_request_atom_cache(msg in arb_spawn_request()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 31 / 32: SPAWN_REPLY / SPAWN_REPLY_TT
    #[test]
    fn roundtrip_spawn_reply_atom_cache(msg in arb_spawn_reply()) {
        assert_atom_cache_roundtrip(msg);
    }

    // Op 37: ALTACT_SIG_SEND
    #[test]
    fn roundtrip_altact_sig_send_atom_cache(msg in arb_altact_sig_send()) {
        assert_atom_cache_roundtrip(msg);
    }
}

// ---------------------------------------------------------------------------
// Explicit unit test: intra-batch collision round-trip via the 'D' path
// ---------------------------------------------------------------------------
//
// This verifies the specific SpawnRequest shape that triggered the intra-
// batch collision bug (y_t_29c774 + a + _ as atoms with overlapping cache
// slots).  The regression seed in
// `tests/proptest-regressions/erldist_proptest.txt` (proptest's default
// persistence location for this file) auto-replays the shrunk form; this
// explicit test ensures a reader sees
// the case and that it round-trips correctly via the atom-cache path too.

#[test]
fn atom_cache_spawn_request_intra_batch_collision_roundtrip() {
    let module = Atom::from_utf8(b"y_t_29c774").expect("valid atom");
    let function = Atom::from_utf8(b"a").expect("valid atom");
    let node_a = Atom::from_utf8(b"a").expect("valid atom");
    let node_underscore = Atom::from_utf8(b"_").expect("valid atom");

    let request_id = Ref::new(node_a.clone(), 0, &[0]).expect("valid ref");
    let from = Pid::new(node_a.clone(), 0, 0, 0);
    let group_leader = Pid::new(node_a.clone(), 0, 0, 0);

    let msg = DistMessage::SpawnRequest {
        request_id,
        from,
        group_leader,
        module,
        function,
        arity: 0,
        arg_list: Term::Nil,
        options: vec![SpawnOption::Priority(node_underscore)].into(),
        trace_token: Some(Term::SmallInteger(48)),
    };

    // PASS_THROUGH path: baseline.
    assert_pass_through_roundtrip(msg.clone());

    // Atom-cache path: two rounds (new-entry then cached-ref).
    assert_atom_cache_roundtrip(msg);
}
