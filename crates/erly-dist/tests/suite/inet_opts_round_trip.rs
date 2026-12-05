// Round-trip and fail-loud property tests for the inet socket-option
// model.
//
// The codec is symmetric here (unlike a BIF reply decoder): every typed
// `InetOpt` encodes to a `{Name, Value}` term and decodes back. The
// round-trip discipline is `from_term(to_term(x)) == Ok(x)` for every
// variant, plus a suite asserting that malformed / unknown shapes fail
// loud with the right typed error rather than being coerced.

use erly_dist::inet_opts::{
    Active, Deliver, InetOpt, InetOptError, Linger, Mode, Packet, SendTimeout, opts_from_term,
    opts_to_term,
};
use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn arb_active() -> impl Strategy<Value = Active> {
    prop_oneof![
        Just(Active::False),
        Just(Active::True),
        Just(Active::Once),
        (i16::MIN..=i16::MAX).prop_map(Active::Count),
    ]
}

fn arb_packet() -> impl Strategy<Value = Packet> {
    prop_oneof![
        Just(Packet::Raw),
        Just(Packet::Size1),
        Just(Packet::Size2),
        Just(Packet::Size4),
        Just(Packet::Asn1),
        Just(Packet::Cdr),
        Just(Packet::Sunrm),
        Just(Packet::Fcgi),
        Just(Packet::Tpkt),
        Just(Packet::Line),
        Just(Packet::Http),
        Just(Packet::HttpH),
        Just(Packet::HttpBin),
        Just(Packet::HttpHBin),
        Just(Packet::SslTls),
    ]
}

fn arb_send_timeout() -> impl Strategy<Value = SendTimeout> {
    prop_oneof![
        Just(SendTimeout::Infinity),
        any::<u32>().prop_map(SendTimeout::Millis),
    ]
}

fn arb_linger() -> impl Strategy<Value = Linger> {
    (any::<bool>(), any::<u32>()).prop_map(|(on, seconds)| Linger { on, seconds })
}

fn arb_inet_opt() -> impl Strategy<Value = InetOpt> {
    prop_oneof![
        arb_active().prop_map(InetOpt::Active),
        any::<bool>().prop_map(InetOpt::NoDelay),
        any::<bool>().prop_map(InetOpt::KeepAlive),
        arb_packet().prop_map(InetOpt::Packet),
        any::<u32>().prop_map(InetOpt::PacketSize),
        any::<u32>().prop_map(InetOpt::Buffer),
        any::<u32>().prop_map(InetOpt::RecBuf),
        any::<u32>().prop_map(InetOpt::SndBuf),
        any::<bool>().prop_map(InetOpt::ReuseAddr),
        any::<bool>().prop_map(InetOpt::DelaySend),
        arb_send_timeout().prop_map(InetOpt::SendTimeout),
        any::<bool>().prop_map(InetOpt::SendTimeoutClose),
        any::<u32>().prop_map(InetOpt::HighWatermark),
        any::<u32>().prop_map(InetOpt::LowWatermark),
        arb_linger().prop_map(InetOpt::Linger),
        prop_oneof![Just(Mode::List), Just(Mode::Binary)].prop_map(InetOpt::Mode),
        prop_oneof![Just(Deliver::Port), Just(Deliver::Term)].prop_map(InetOpt::Deliver),
        any::<bool>().prop_map(InetOpt::ExitOnClose),
        any::<bool>().prop_map(InetOpt::DontRoute),
        any::<bool>().prop_map(InetOpt::Broadcast),
        any::<bool>().prop_map(InetOpt::RecvTos),
        any::<bool>().prop_map(InetOpt::RecvTClass),
        any::<bool>().prop_map(InetOpt::RecvTtl),
        any::<bool>().prop_map(InetOpt::NoPush),
        any::<bool>().prop_map(InetOpt::Ipv6V6Only),
        any::<bool>().prop_map(InetOpt::ShowEconnreset),
        any::<bool>().prop_map(InetOpt::ReadAhead),
        any::<bool>().prop_map(InetOpt::Debug),
        any::<u32>().prop_map(InetOpt::Tos),
        any::<u32>().prop_map(InetOpt::TClass),
        any::<u32>().prop_map(InetOpt::Ttl),
        any::<u32>().prop_map(InetOpt::Priority),
        any::<u32>().prop_map(InetOpt::LineDelimiter),
        any::<u32>().prop_map(InetOpt::HighMsgqWatermark),
        any::<u32>().prop_map(InetOpt::LowMsgqWatermark),
        any::<u32>().prop_map(InetOpt::KeepCnt),
        any::<u32>().prop_map(InetOpt::KeepIdle),
        any::<u32>().prop_map(InetOpt::KeepIntvl),
        any::<u32>().prop_map(InetOpt::Header),
        any::<u32>().prop_map(InetOpt::ReadPackets),
        any::<u32>().prop_map(InetOpt::UserTimeout),
    ]
}

// ---------------------------------------------------------------------------
// Round-trip properties
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn single_opt_round_trips(opt in arb_inet_opt()) {
        let term = opt.to_term();
        prop_assert_eq!(InetOpt::from_term(&term), Ok(opt));
    }

    #[test]
    fn opt_list_round_trips(opts in prop::collection::vec(arb_inet_opt(), 0..12)) {
        let term = opts_to_term(&opts);
        prop_assert_eq!(opts_from_term(&term), Ok(opts));
    }
}

// ---------------------------------------------------------------------------
// Encoded shape assertions -- lock the wire shape for representative opts
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn opt_tuple(name: &str, value: Term) -> Term {
    Term::Tuple(vec![atom(name), value])
}

#[test]
fn active_once_encodes_to_name_value_tuple() {
    assert_eq!(
        InetOpt::Active(Active::Once).to_term(),
        opt_tuple("active", atom("once"))
    );
}

#[test]
fn active_count_encodes_as_integer() {
    assert_eq!(
        InetOpt::Active(Active::Count(1000)).to_term(),
        opt_tuple("active", Term::Integer(1000))
    );
    // Negative counts fit i32.
    assert_eq!(
        InetOpt::Active(Active::Count(-1)).to_term(),
        opt_tuple("active", Term::Integer(-1))
    );
    // Small non-negative counts narrow to SmallInteger.
    assert_eq!(
        InetOpt::Active(Active::Count(5)).to_term(),
        opt_tuple("active", Term::SmallInteger(5))
    );
}

#[test]
fn packet_size_and_raw_encode_distinctly() {
    assert_eq!(
        InetOpt::Packet(Packet::Size4).to_term(),
        opt_tuple("packet", Term::SmallInteger(4))
    );
    assert_eq!(
        InetOpt::Packet(Packet::Raw).to_term(),
        opt_tuple("packet", atom("raw"))
    );
}

#[test]
fn linger_encodes_as_bool_int_tuple() {
    assert_eq!(
        InetOpt::Linger(Linger {
            on: true,
            seconds: 30
        })
        .to_term(),
        opt_tuple(
            "linger",
            Term::Tuple(vec![atom("true"), Term::SmallInteger(30)])
        )
    );
}

#[test]
fn send_timeout_infinity_encodes_as_atom() {
    assert_eq!(
        InetOpt::SendTimeout(SendTimeout::Infinity).to_term(),
        opt_tuple("send_timeout", atom("infinity"))
    );
}

#[test]
fn large_buffer_encodes_as_bigint_and_round_trips() {
    // A buffer beyond i32::MAX must encode as a positive BigInt and
    // decode back to the same u32 (no truncation).
    let opt = InetOpt::Buffer(u32::MAX);
    let term = opt.to_term();
    assert!(
        matches!(
            &term,
            Term::Tuple(fields) if matches!(
                fields.as_slice(),
                [_, Term::BigInt(BigInt { sign: Sign::Positive, digits })]
                    if digits == &u32::MAX.to_le_bytes()
            )
        ),
        "u32::MAX must encode as a positive BigInt; got {term:?}"
    );
    assert_eq!(InetOpt::from_term(&term), Ok(opt));
}

// ---------------------------------------------------------------------------
// Decode aliases OTP accepts
// ---------------------------------------------------------------------------

#[test]
fn packet_integer_zero_decodes_to_raw() {
    // OTP treats {packet, 0} and {packet, raw} as synonyms.
    let term = opt_tuple("packet", Term::SmallInteger(0));
    assert_eq!(InetOpt::from_term(&term), Ok(InetOpt::Packet(Packet::Raw)));
}

#[test]
fn packet_obsolete_ssl_decodes_to_ssl_tls() {
    let term = opt_tuple("packet", atom("ssl"));
    assert_eq!(
        InetOpt::from_term(&term),
        Ok(InetOpt::Packet(Packet::SslTls))
    );
}

// ---------------------------------------------------------------------------
// Fail-loud assertions
// ---------------------------------------------------------------------------

#[test]
fn unknown_option_name_is_err() {
    let term = opt_tuple("multicast_loop", atom("true"));
    assert_eq!(
        InetOpt::from_term(&term),
        Err(InetOptError::UnknownOption {
            name: "multicast_loop".to_owned()
        })
    );
}

#[test]
fn non_tuple_is_err() {
    let term = atom("binary");
    assert!(matches!(
        InetOpt::from_term(&term),
        Err(InetOptError::NotOptionTuple { .. })
    ));
}

#[test]
fn wrong_arity_tuple_is_err() {
    let term = Term::Tuple(vec![atom("active"), atom("once"), atom("extra")]);
    assert!(matches!(
        InetOpt::from_term(&term),
        Err(InetOptError::NotOptionTuple { .. })
    ));
}

#[test]
fn non_atom_name_is_err() {
    let term = Term::Tuple(vec![Term::SmallInteger(1), atom("true")]);
    assert!(matches!(
        InetOpt::from_term(&term),
        Err(InetOptError::NonAtomName { .. })
    ));
}

#[test]
fn bool_option_with_integer_value_is_err() {
    let term = opt_tuple("nodelay", Term::SmallInteger(1));
    assert!(matches!(
        InetOpt::from_term(&term),
        Err(InetOptError::BadValue {
            option: "nodelay",
            ..
        })
    ));
}

#[test]
fn active_count_out_of_range_is_err() {
    // 40000 exceeds i16::MAX (32767).
    let term = opt_tuple("active", Term::Integer(40_000));
    assert_eq!(
        InetOpt::from_term(&term),
        Err(InetOptError::ValueOutOfRange {
            option: "active",
            value: 40_000
        })
    );
}

#[test]
fn active_unknown_atom_is_err() {
    let term = opt_tuple("active", atom("sometimes"));
    assert!(matches!(
        InetOpt::from_term(&term),
        Err(InetOptError::BadValue {
            option: "active",
            ..
        })
    ));
}

#[test]
fn linger_non_tuple_value_is_err() {
    let term = opt_tuple("linger", atom("true"));
    assert!(matches!(
        InetOpt::from_term(&term),
        Err(InetOptError::BadValue {
            option: "linger",
            ..
        })
    ));
}

#[test]
fn improper_option_list_is_err() {
    let term = Term::List {
        elements: vec![opt_tuple("nodelay", atom("true"))],
        tail: Box::new(atom("bad")),
    };
    assert!(matches!(
        opts_from_term(&term),
        Err(InetOptError::NotOptionList { .. })
    ));
}

#[test]
fn proper_option_list_propagates_first_entry_error() {
    let term = Term::List {
        elements: vec![
            opt_tuple("nodelay", atom("true")),
            opt_tuple("no_such_option", atom("true")),
            opt_tuple("another_unknown", atom("true")),
        ],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(
        opts_from_term(&term),
        Err(InetOptError::UnknownOption {
            name: "no_such_option".to_owned()
        })
    );
}

#[test]
fn empty_list_encodes_to_nil_and_round_trips() {
    let opts: Vec<InetOpt> = vec![];
    assert_eq!(opts_to_term(&opts), Term::Nil);
    assert_eq!(opts_from_term(&Term::Nil), Ok(opts));
}

// ---------------------------------------------------------------------------
// Integer-kind preservation: an integer of any magnitude keeps the range
// classification; only a non-integer term is a shape error
// ---------------------------------------------------------------------------

/// A positive bigint whose magnitude exceeds `u64` (SMALL_BIG_EXT shape).
fn bigint_beyond_u64() -> Term {
    use erly_etf::{BigInt, Sign};
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0xFF; 9],
    })
}

#[test]
fn buffer_integer_beyond_u64_reports_range_not_shape() {
    let term = opt_tuple("buffer", bigint_beyond_u64());
    assert_eq!(
        InetOpt::from_term(&term),
        Err(InetOptError::ValueOutOfRange {
            option: "buffer",
            value: i64::MAX,
        })
    );
}

#[test]
fn active_integer_beyond_i64_reports_range_not_shape() {
    let term = opt_tuple("active", bigint_beyond_u64());
    assert_eq!(
        InetOpt::from_term(&term),
        Err(InetOptError::ValueOutOfRange {
            option: "active",
            value: i64::MAX,
        })
    );
}

#[test]
fn send_timeout_integer_beyond_u64_reports_range_not_shape() {
    let term = opt_tuple("send_timeout", bigint_beyond_u64());
    assert_eq!(
        InetOpt::from_term(&term),
        Err(InetOptError::ValueOutOfRange {
            option: "send_timeout",
            value: i64::MAX,
        })
    );
}

#[test]
fn linger_seconds_beyond_u32_reports_range_not_shape() {
    use erly_etf::{BigInt, Sign};
    let term = opt_tuple(
        "linger",
        Term::Tuple(vec![
            atom("true"),
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits: vec![0xFF; 9],
            }),
        ]),
    );
    assert_eq!(
        InetOpt::from_term(&term),
        Err(InetOptError::ValueOutOfRange {
            option: "linger",
            value: i64::MAX,
        })
    );
}

#[test]
fn negative_integer_is_a_range_failure_not_a_shape_failure() {
    let term = opt_tuple("buffer", Term::Integer(-1));
    assert_eq!(
        InetOpt::from_term(&term),
        Err(InetOptError::ValueOutOfRange {
            option: "buffer",
            value: -1,
        })
    );
}

#[test]
fn non_integer_value_is_still_a_shape_failure() {
    let term = opt_tuple("buffer", atom("lots"));
    assert!(matches!(
        InetOpt::from_term(&term),
        Err(InetOptError::BadValue {
            option: "buffer",
            ..
        })
    ));
}
