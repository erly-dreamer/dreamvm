//! API tests for the companion `.beam` bundle shipped in `erly-beam`.
//!
//! These tests exercise the Rust API -- `all()`, `for_otp_major`, struct
//! fields, and the `COMPANION_PROTOCOL_VSN` constant -- plus BEAM-file
//! structural validation (chunk layout, `vsn` attribute parse) against
//! each bundled `.beam`.  `erly-beam` is already in
//! `[dependencies]` so no additional dep is required.

use erly_beam::ParsedBeam;
use erly_beam::companion::{COMPANION_PROTOCOL_VSN, all, for_otp_major};

fn matrix_erlang_majors() -> Vec<u32> {
    let matrix = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crate lives under <workspace>/crates")
        .join("otp-matrix.toml");
    let text = std::fs::read_to_string(&matrix).expect("read otp-matrix.toml");
    let mut majors = Vec::new();
    let mut in_erlang_row = false;
    for line in text.lines().map(str::trim) {
        match line {
            "[[erlang]]" => in_erlang_row = true,
            "[[elixir]]" | "[canonical]" => in_erlang_row = false,
            _ if in_erlang_row && line.starts_with("major = ") => {
                let major = line
                    .trim_start_matches("major = ")
                    .parse::<u32>()
                    .expect("matrix major is integer");
                majors.push(major);
            }
            _ => {}
        }
    }
    majors
}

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
fn entries_match_otp_matrix_erlang_rows() {
    let expected = matrix_erlang_majors();
    let actual: Vec<u32> = all().iter().map(|b| b.otp_major).collect();
    assert_eq!(
        actual, expected,
        "bundled companion beams must match otp-matrix.toml [[erlang]] rows"
    );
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
fn module_is_erly_companion() {
    for entry in all() {
        assert_eq!(
            entry.module.as_str(),
            "erly_companion",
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
    for major in matrix_erlang_majors() {
        assert!(
            for_otp_major(major).is_some(),
            "expected Some for OTP {major}"
        );
    }
    assert!(for_otp_major(99).is_none(), "expected None for OTP 99");
}

// --- boundary values for for_otp_major ---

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

// --- BEAM-file structural validation ---

/// Each bundled `.beam` must parse cleanly through `erly-beam`
/// and expose an `Attr` chunk whose `vsn` attribute matches the API's
/// `companion_vsn` field.  This is the integration bridge between the
/// bundled blobs and the format-crate stack: a blob that `all()` accepts
/// but that `erly-beam` rejects (e.g. due to a corrupt IFF
/// header or malformed ETF payload) would go undetected without this
/// test.
#[test]
fn bundled_beams_parse_cleanly() {
    for entry in all() {
        let parsed = ParsedBeam::parse(entry.bytes)
            .unwrap_or_else(|e| panic!("OTP {}: ParsedBeam::parse failed: {e}", entry.otp_major));

        // The declared module atom (BEAM convention: atom-table index 1)
        // must equal the bundle's `module` field.
        let Some(declared_module) = parsed.atoms().first() else {
            panic!("OTP {}: atom table is empty", entry.otp_major);
        };
        assert_eq!(
            declared_module,
            &entry.module,
            "OTP {}: declared module atom {:?} != bundle module field {:?}",
            entry.otp_major,
            declared_module.as_str(),
            entry.module.as_str()
        );
        assert_eq!(
            declared_module.as_str(),
            "erly_companion",
            "OTP {}: unexpected module name {:?}",
            entry.otp_major,
            declared_module.as_str()
        );

        // Attr chunk must be present and decode cleanly.
        let attr_term = parsed
            .attributes()
            .unwrap_or_else(|| panic!("OTP {}: Attr chunk absent", entry.otp_major))
            .unwrap_or_else(|e| {
                panic!("OTP {}: Attr chunk ETF decode failed: {e}", entry.otp_major)
            });

        // The decoded Attr term must be a non-empty proplist containing a
        // `vsn` key whose value matches `entry.companion_vsn`.
        let erly_etf::Term::List { elements, tail } = &attr_term else {
            panic!(
                "OTP {}: Attr chunk is not a list: {:?}",
                entry.otp_major, attr_term
            );
        };
        assert!(
            matches!(**tail, erly_etf::Term::Nil),
            "OTP {}: Attr list is not a proper list",
            entry.otp_major
        );
        let vsn_entry = elements.iter().find(|t| {
            matches!(t, erly_etf::Term::Tuple(fields)
                if fields.len() == 2
                    && matches!(&fields[0], erly_etf::Term::Atom(a) if a.as_str() == "vsn"))
        });
        let vsn_term = vsn_entry.unwrap_or_else(|| {
            panic!(
                "OTP {}: no vsn key in Attr proplist: {:?}",
                entry.otp_major, elements
            )
        });
        let erly_etf::Term::Tuple(fields) = vsn_term else {
            unreachable!()
        };
        // OTP stores -vsn(N) as {vsn, [N]}.
        let erly_etf::Term::List {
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
            matches!(**vsn_tail, erly_etf::Term::Nil) && vsn_elements.len() == 1,
            "OTP {}: vsn value is not a one-element proper list: {:?}",
            entry.otp_major,
            fields[1]
        );
        let vsn_n = match &vsn_elements[0] {
            erly_etf::Term::SmallInteger(n) => u32::from(*n),
            erly_etf::Term::Integer(n) if *n >= 0 => *n as u32,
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
