//! API tests for `rizer-companion-beams`.
//!
//! These tests exercise the Rust API -- `all()`, `for_otp_major`, struct
//! fields, and the `COMPANION_PROTOCOL_VSN` constant -- plus BEAM-file
//! structural validation (chunk layout, `vsn` attribute parse) against
//! each bundled `.beam`.  `rizer-beam-format` is already in
//! `[dependencies]` so no additional dep is required.

use rizer_beam_format::ParsedBeam;
use rizer_companion_beams::{COMPANION_PROTOCOL_VSN, all, for_otp_major};

#[test]
fn all_nonempty() {
    assert!(all().len() >= 3, "expected at least three bundled .beams");
}

#[test]
fn all_sorted_ascending() {
    let entries = all();
    for w in entries.windows(2) {
        assert!(
            w[0].otp_major < w[1].otp_major,
            "otp_major not strictly ascending: {} then {}",
            w[0].otp_major,
            w[1].otp_major
        );
    }
}

#[test]
fn entries_have_expected_majors() {
    let majors: Vec<u32> = all().iter().map(|b| b.otp_major).collect();
    assert!(majors.contains(&26), "missing OTP 26");
    assert!(majors.contains(&27), "missing OTP 27");
    assert!(majors.contains(&28), "missing OTP 28");
}

#[test]
fn bytes_nonempty() {
    for entry in all() {
        assert!(
            !entry.bytes.is_empty(),
            "OTP {}: bytes is empty",
            entry.otp_major
        );
    }
}

#[test]
fn module_is_rizer_companion() {
    for entry in all() {
        assert_eq!(
            entry.module.as_str(),
            "rizer_companion",
            "OTP {}: unexpected module name {:?}",
            entry.otp_major,
            entry.module.as_str()
        );
    }
}

#[test]
fn vsn_matches_protocol() {
    for entry in all() {
        assert_eq!(
            entry.companion_vsn, COMPANION_PROTOCOL_VSN,
            "OTP {}: companion_vsn {} != COMPANION_PROTOCOL_VSN {}",
            entry.otp_major, entry.companion_vsn, COMPANION_PROTOCOL_VSN
        );
    }
}

#[test]
fn for_otp_major_hits() {
    assert!(for_otp_major(26).is_some(), "expected Some for OTP 26");
    assert!(for_otp_major(27).is_some(), "expected Some for OTP 27");
    assert!(for_otp_major(28).is_some(), "expected Some for OTP 28");
    assert!(for_otp_major(99).is_none(), "expected None for OTP 99");
}

// --- F-0016: boundary values for for_otp_major ---

#[test]
fn for_otp_major_below_range_returns_none() {
    // 0 and the version just below the lowest bundled major should both
    // return None.  If the supported range is ever extended downward this
    // test will fail loudly, which is the right signal.
    assert!(for_otp_major(0).is_none(), "expected None for OTP 0");
    let lowest = all().iter().map(|b| b.otp_major).min().unwrap();
    if lowest > 0 {
        assert!(
            for_otp_major(lowest - 1).is_none(),
            "expected None for OTP {} (one below lowest bundled {})",
            lowest - 1,
            lowest
        );
    }
}

#[test]
fn for_otp_major_above_range_returns_none() {
    // One above the highest bundled major should return None.
    let highest = all().iter().map(|b| b.otp_major).max().unwrap();
    assert!(
        for_otp_major(highest + 1).is_none(),
        "expected None for OTP {} (one above highest bundled {})",
        highest + 1,
        highest
    );
}

// --- F-0010: BEAM-file structural validation ---

/// Each bundled `.beam` must parse cleanly through `rizer-beam-format`
/// and expose an `Attr` chunk whose `vsn` attribute matches the API's
/// `companion_vsn` field.  This is the integration bridge between the
/// bundled blobs and the format-crate stack: a blob that `all()` accepts
/// but that `rizer-beam-format` rejects (e.g. due to a corrupt IFF
/// header or malformed ETF payload) would go undetected without this
/// test.
#[test]
fn bundled_beams_parse_cleanly() {
    for entry in all() {
        let parsed = ParsedBeam::parse(entry.bytes).unwrap_or_else(|e| {
            panic!(
                "OTP {}: ParsedBeam::parse failed: {e}",
                entry.otp_major
            )
        });

        // Atom table must contain the module name.
        let atom_names: Vec<&str> = parsed.atoms().iter().map(|a| a.as_str()).collect();
        assert!(
            atom_names.contains(&"rizer_companion"),
            "OTP {}: atom table does not contain 'rizer_companion'; atoms: {:?}",
            entry.otp_major,
            atom_names
        );

        // Attr chunk must be present and decode cleanly.
        let attr_term = parsed
            .attributes()
            .unwrap_or_else(|| {
                panic!("OTP {}: Attr chunk absent", entry.otp_major)
            })
            .unwrap_or_else(|e| {
                panic!("OTP {}: Attr chunk ETF decode failed: {e}", entry.otp_major)
            });

        // The decoded Attr term must be a non-empty proplist containing a
        // `vsn` key whose value matches `entry.companion_vsn`.
        let rizer_etf::Term::List { elements, tail } = &attr_term else {
            panic!(
                "OTP {}: Attr chunk is not a list: {:?}",
                entry.otp_major, attr_term
            );
        };
        assert!(
            matches!(**tail, rizer_etf::Term::Nil),
            "OTP {}: Attr list is not a proper list",
            entry.otp_major
        );
        let vsn_entry = elements.iter().find(|t| {
            matches!(t, rizer_etf::Term::Tuple(fields)
                if fields.len() == 2
                    && matches!(&fields[0], rizer_etf::Term::Atom(a) if a.as_str() == "vsn"))
        });
        let vsn_term = vsn_entry.unwrap_or_else(|| {
            panic!(
                "OTP {}: no vsn key in Attr proplist: {:?}",
                entry.otp_major, elements
            )
        });
        let rizer_etf::Term::Tuple(fields) = vsn_term else {
            unreachable!()
        };
        // OTP stores -vsn(N) as {vsn, [N]}.
        let rizer_etf::Term::List {
            elements: vsn_elements,
            tail: vsn_tail,
        } = &fields[1]
        else {
            panic!(
                "OTP {}: vsn value is not a list: {:?}",
                entry.otp_major, fields[1]
            );
        };
        assert!(
            matches!(**vsn_tail, rizer_etf::Term::Nil) && vsn_elements.len() == 1,
            "OTP {}: vsn value is not a one-element proper list: {:?}",
            entry.otp_major,
            fields[1]
        );
        let vsn_n = match &vsn_elements[0] {
            rizer_etf::Term::SmallInteger(n) => u32::from(*n),
            rizer_etf::Term::Integer(n) if *n >= 0 => *n as u32,
            other => panic!(
                "OTP {}: vsn element is not a non-negative integer: {:?}",
                entry.otp_major, other
            ),
        };
        assert_eq!(
            vsn_n, entry.companion_vsn,
            "OTP {}: vsn from Attr chunk ({vsn_n}) != companion_vsn field ({})",
            entry.otp_major, entry.companion_vsn
        );
    }
}
