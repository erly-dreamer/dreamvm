//! Unit tests for erly-crashdump.
//!
//! Per-error-variant tests with hand-constructed invalid inputs,
//! and per-typed-projection happy-path tests with hand-crafted
//! minimal dump fragments.

use erly_crashdump::{
    CrashDumpError, TermValue, WarningTag, from_bytes, parse_heap_entry, parse_inline_term,
};

// ===========================================================================
// Error variant: InvalidUtf8
// ===========================================================================

#[test]
fn invalid_utf8_returns_error() {
    let mut bytes = b"=erl_crash_dump:0.5\n".to_vec();
    bytes.push(0xFF); // invalid UTF-8 start byte
    bytes.extend_from_slice(b"rest\n");
    match from_bytes(&bytes) {
        Err(CrashDumpError::InvalidUtf8 { offset }) => {
            assert_eq!(
                offset, 20,
                "UTF-8 error should be at byte 20 (after the header line)"
            );
        }
        other => panic!("expected InvalidUtf8, got: {:?}", other),
    }
}

// ===========================================================================
// Error variant: MissingHeader
// ===========================================================================

#[test]
fn missing_header_when_no_crash_dump_tag() {
    let bytes = b"This is not a crash dump\n=end\n";
    match from_bytes(bytes) {
        Err(CrashDumpError::MissingHeader) => {}
        other => panic!("expected MissingHeader, got: {:?}", other),
    }
}

#[test]
fn empty_input_returns_missing_header() {
    match from_bytes(b"") {
        Err(CrashDumpError::MissingHeader) => {}
        other => panic!("expected MissingHeader on empty input, got: {:?}", other),
    }
}

#[test]
fn newer_dump_version_returns_unsupported_version() {
    let dump = b"=erl_crash_dump:0.6\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 1\n\
                 Calling Thread: scheduler:1\n\
                 =atoms\n\
                 nonode@nohost\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::UnsupportedVersion {
            version,
            max_supported,
        }) => {
            assert_eq!(version, "0.6");
            assert_eq!(max_supported, "0.5");
        }
        other => panic!("expected UnsupportedVersion, got: {:?}", other),
    }
}

// ===========================================================================
// Error variant: MissingHeaderField
// ===========================================================================

#[test]
fn missing_created_returns_error() {
    // The header body's first line is the creation timestamp; an empty
    // first line is an absent timestamp. On a complete (non-truncated)
    // dump that yields `MissingHeaderField { field: "created" }` rather
    // than the truncation variant.
    let dump = b"=erl_crash_dump:0.5\n\
                 \n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 5\n\
                 Calling Thread: scheduler:1\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::MissingHeaderField { field: "created" }) => {}
        other => panic!("expected MissingHeaderField{{created}}, got: {:?}", other),
    }
}

#[test]
fn missing_slogan_returns_error() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 System version: Erlang/OTP 28 [erts-16.2]\n\
                 Atoms: 5\n\
                 Calling Thread: scheduler:1\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::MissingHeaderField { field: "slogan" }) => {}
        other => panic!("expected MissingHeaderField{{slogan}}, got: {:?}", other),
    }
}

/// Pinned OTP's `erlang:halt("")` writes `Slogan: ` with an empty value; the
/// field is present, so the dump reads with an empty slogan.
#[test]
fn empty_slogan_from_otp_halt_is_present() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Mon Nov 30 19:35:40 2026\n\
                 Slogan: \n\
                 System version: Erlang/OTP 29 [erts-17.1.1] [source] [64-bit]\n\
                 Taints: \n\
                 Atoms: 0\n\
                 Calling Thread: scheduler:7\n\
                 =end\n";
    let parsed = from_bytes(dump).expect("an empty slogan is still a slogan");
    assert_eq!(parsed.header.slogan, "");
}

/// Pids and ports are built on the node the distribution summary reports, so
/// a `=node` name that summary rejects leaves both at `nonode@nohost`.
#[test]
fn local_node_follows_the_distribution_summary() {
    let dump = |node: &str| {
        format!(
            "=erl_crash_dump:0.5\n\
             Mon Nov 30 19:35:40 2026\n\
             Slogan: x\n\
             System version: Erlang/OTP 29 [erts-17.1.1]\n\
             Atoms: 0\n\
             Calling Thread: scheduler:1\n\
             =node:{node}\n\
             =end\n"
        )
    };
    let valid = dump("'a@host'");
    let parsed = from_bytes(valid.as_bytes()).unwrap();
    assert_eq!(parsed.local_node().as_str(), "a@host");
    assert_eq!(
        parsed.distribution.local_node.as_ref().map(|n| n.as_str()),
        Some("a@host")
    );

    let invalid = dump("no_at_sign");
    let parsed = from_bytes(invalid.as_bytes()).unwrap();
    assert_eq!(parsed.local_node().as_str(), "nonode@nohost");
    assert_eq!(parsed.distribution.local_node, None);
    assert_eq!(
        parsed.parse_warnings().len(),
        1,
        "{:?}",
        parsed.parse_warnings()
    );
}

#[test]
fn missing_system_version_returns_error() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 Atoms: 5\n\
                 Calling Thread: scheduler:1\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::MissingHeaderField {
            field: "system_version",
        }) => {}
        other => panic!(
            "expected MissingHeaderField{{system_version}}, got: {:?}",
            other
        ),
    }
}

/// `crashdump_viewer` reads a dump without `Atoms:` as an unknown atom
/// count, so the reader keeps the count absent instead of failing.
#[test]
fn missing_atom_count_reads_as_unknown() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Calling Thread: scheduler:1\n\
                 =end\n";
    let cd = from_bytes(dump).expect("a dump without Atoms: parses");
    assert_eq!(cd.header.atom_count, None);
}

/// An ETS section without `Objects:` or `Words:` leaves both statistics
/// absent rather than reading them as zero.
#[test]
fn ets_section_without_statistics_reads_as_unknown() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 0\n\
                 Calling Thread: scheduler:1\n\
                 =ets:<0.1.0>\n\
                 Name: tab\n\
                 Type: set\n\
                 =end\n";
    let cd = from_bytes(dump).expect("dump parses");
    let table = &cd.ets_tables.tables[0];
    assert_eq!(table.size, None);
    assert_eq!(table.memory_bytes, None);
}

#[test]
fn missing_triggering_thread_returns_error() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 5\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::MissingHeaderField {
            field: "triggering_thread",
        }) => {}
        other => panic!(
            "expected MissingHeaderField{{triggering_thread}}, got: {:?}",
            other
        ),
    }
}

// ===========================================================================
// Error variant: SectionShape
// ===========================================================================

#[test]
fn invalid_atom_count_returns_section_shape() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: not_a_number\n\
                 Calling Thread: scheduler:1\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::SectionShape {
            tag: "erl_crash_dump",
            ..
        }) => {}
        other => panic!("expected SectionShape, got: {:?}", other),
    }
}

#[test]
fn invalid_dump_version_returns_section_shape() {
    let dump = b"=erl_crash_dump:future\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 1\n\
                 Calling Thread: scheduler:1\n\
                 =atoms\n\
                 nonode@nohost\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::SectionShape {
            tag: "erl_crash_dump",
            ..
        }) => {}
        other => panic!("expected SectionShape, got: {:?}", other),
    }
}

// Atom-count cap stays a hard error: an over-cap declaration signals
// "this is not a crash dump" rather than routine truncation.
#[test]
fn atom_count_over_cap_returns_section_shape() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 4294967295\n\
                 Calling Thread: scheduler:1\n\
                 =atoms\n\
                 nonode@nohost\n\
                 =end\n";
    match from_bytes(dump) {
        Err(CrashDumpError::SectionShape { tag: "atoms", .. }) => {}
        other => panic!(
            "expected SectionShape{{atoms}} for over-cap atom_count, got: {:?}",
            other
        ),
    }
}

// ===========================================================================
// Soft degradation: per-line malformed values record a ParseWarning rather
// than rejecting the whole dump. The fixtures below are complete,
// end-marked fragments with mangled rows; physical cutoffs (missing `=end`,
// missing required metadata) are covered in the TruncatedAtRequiredField
// section. Crash dumps in the wild carry both damage shapes (OOM and
// disk-full cut the tail mid-write; corrupted lines mangle values in the
// middle), and matching `crashdump_viewer`'s "show what is readable" beats
// fail-hard for both.
// ===========================================================================

#[test]
fn malformed_memory_line_records_warning_and_skips() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 5\n\
                 Calling Thread: scheduler:1\n\
                 =memory\n\
                 total: not_a_number\n\
                 processes: 12345\n\
                 =end\n";
    let cd = from_bytes(dump).expect("malformed memory line must not reject the dump");
    assert_eq!(
        cd.memory.total, None,
        "malformed total line should be skipped"
    );
    assert_eq!(
        cd.memory.processes,
        Some(12345),
        "valid line after the bad one still populates"
    );
    let warnings = cd.parse_warnings();
    assert!(
        warnings.iter().any(|w| w.tag == WarningTag::Memory),
        "expected a memory ParseWarning, got: {:?}",
        warnings,
    );
}

#[test]
fn malformed_atom_line_records_warning_and_skips() {
    // OTP caps atoms at 255 bytes; a longer line fails `Atom::from_str`.
    let too_long = "x".repeat(300);
    let dump = format!(
        "=erl_crash_dump:0.5\n\
         Wed Jan  1 00:00:00 2025\n\
         Slogan: test\n\
         System version: Erlang/OTP 28\n\
         Atoms: 3\n\
         Calling Thread: scheduler:1\n\
         =atoms\n\
         nonode@nohost\n\
         {too_long}\n\
         erlang\n\
         =end\n",
    );
    let cd = from_bytes(dump.as_bytes()).expect("malformed atom line must not reject the dump");
    // The valid atoms still load; the bad one is skipped.
    assert!(
        cd.atoms.atoms.iter().any(|a| a.as_str() == "nonode@nohost"),
        "valid atom before the bad line should be loaded",
    );
    assert!(
        cd.atoms.atoms.iter().any(|a| a.as_str() == "erlang"),
        "valid atom after the bad line should be loaded",
    );
    let warnings = cd.parse_warnings();
    assert!(
        warnings.iter().any(|w| w.tag == WarningTag::Atoms),
        "expected an atoms ParseWarning, got: {:?}",
        warnings,
    );
}

#[test]
fn malformed_module_id_records_warning_and_skips() {
    // A `=mod:` section whose id exceeds the atom length cap is skipped.
    let too_long = "x".repeat(300);
    let dump = format!(
        "=erl_crash_dump:0.5\n\
         Wed Jan  1 00:00:00 2025\n\
         Slogan: test\n\
         System version: Erlang/OTP 28\n\
         Atoms: 2\n\
         Calling Thread: scheduler:1\n\
         =mod:{too_long}\n\
         Current size: 100\n\
         =mod:erlang\n\
         Current size: 200\n\
         =atoms\n\
         nonode@nohost\n\
         erlang\n\
         =end\n",
    );
    let cd = from_bytes(dump.as_bytes()).expect("malformed mod section must not reject the dump");
    assert_eq!(
        cd.loaded_modules.modules.len(),
        1,
        "only the valid `=mod:erlang` should load: {:?}",
        cd.loaded_modules.modules,
    );
    let warnings = cd.parse_warnings();
    assert!(
        warnings.iter().any(|w| w.tag == WarningTag::LoadedModule),
        "expected a mod ParseWarning, got: {:?}",
        warnings,
    );
}

#[test]
fn malformed_distribution_node_records_warning_and_skips() {
    // A `=visible_node:N` body with a malformed Name: line is skipped.
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =visible_node:1\n\
                 Name: not_a_valid_node_name_no_at_sign\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 =end\n";
    let cd = from_bytes(dump).expect("malformed dist node must not reject the dump");
    assert_eq!(cd.distribution.visible_nodes.len(), 0);
    let warnings = cd.parse_warnings();
    assert!(
        warnings.iter().any(|w| w.tag == WarningTag::VisibleNode),
        "expected a visible_node ParseWarning, got: {:?}",
        warnings,
    );
}

#[test]
fn malformed_proc_id_records_warning_and_skips() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =proc:not_a_pid\n\
                 State: Running\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 =end\n";
    let cd = from_bytes(dump).expect("malformed proc id must not reject the dump");
    assert_eq!(cd.processes.processes.len(), 0);
    let warnings = cd.parse_warnings();
    assert!(
        warnings.iter().any(|w| w.tag == WarningTag::Process),
        "expected a proc ParseWarning, got: {:?}",
        warnings,
    );
}

#[test]
fn malformed_port_id_records_warning_and_skips() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =port:not_a_port\n\
                 State: CONNECTED\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 =end\n";
    let cd = from_bytes(dump).expect("malformed port id must not reject the dump");
    assert_eq!(cd.ports.ports.len(), 0);
    let warnings = cd.parse_warnings();
    assert!(
        warnings.iter().any(|w| w.tag == WarningTag::Port),
        "expected a port ParseWarning, got: {:?}",
        warnings,
    );
}

#[test]
fn clean_dump_has_no_parse_warnings() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =memory\n\
                 total: 100\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 =end\n";
    let cd = from_bytes(dump).expect("clean dump should parse");
    assert!(
        cd.parse_warnings().is_empty(),
        "clean dump should produce no warnings, got: {:?}",
        cd.parse_warnings(),
    );
}

// ===========================================================================
// Error variant: TruncatedAtRequiredField
// ===========================================================================

#[test]
fn truncated_dump_missing_slogan_returns_truncated_error() {
    // Truncated: no =end marker, and slogan is absent.
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 5\n\
                 Calling Thread: scheduler:1\n";
    match from_bytes(dump) {
        Err(CrashDumpError::TruncatedAtRequiredField { field: "slogan" }) => {}
        other => panic!(
            "expected TruncatedAtRequiredField{{slogan}}, got: {:?}",
            other
        ),
    }
}

// ===========================================================================
// Happy-path: minimal valid dump
// ===========================================================================

fn minimal_dump() -> Vec<u8> {
    b"=erl_crash_dump:0.5\n\
      Wed Jan  1 00:00:00 2025\n\
      Slogan: test crash\n\
      System version: Erlang/OTP 28 [erts-16.2]\n\
      Taints: \n\
      Atoms: 5\n\
      Calling Thread: scheduler:1\n\
      =no_distribution\n\
      =memory\n\
      total: 100000\n\
      processes: 20000\n\
      system: 80000\n\
      atom: 1000\n\
      binary: 500\n\
      code: 5000\n\
      ets: 2000\n\
      =atoms\n\
      nonode@nohost\n\
      erlang\n\
      init\n\
      test\n\
      crash\n\
      =end\n"
        .to_vec()
}

#[test]
fn minimal_dump_parses_header() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    assert_eq!(cd.header.slogan, "test crash");
    assert!(cd.header.system_version.contains("Erlang/OTP 28"));
    assert_eq!(cd.header.atom_count, Some(5));
    assert_eq!(cd.header.triggering_thread, "scheduler:1");
    assert!(!cd.header.created.is_empty());
}

#[test]
fn minimal_dump_is_not_truncated() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    assert!(!cd.is_truncated());
}

#[test]
fn dump_without_end_marker_is_truncated() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 1\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =atoms\n\
                 nonode@nohost\n";
    let cd = from_bytes(dump).expect("truncated dump should still parse if header complete");
    assert!(cd.is_truncated());
}

#[test]
fn minimal_dump_memory_info() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    assert_eq!(cd.memory.total, Some(100000));
    assert_eq!(cd.memory.processes, Some(20000));
    assert_eq!(cd.memory.system, Some(80000));
    assert_eq!(cd.memory.atom, Some(1000));
    assert_eq!(cd.memory.binary, Some(500));
    assert_eq!(cd.memory.code, Some(5000));
    assert_eq!(cd.memory.ets, Some(2000));
}

#[test]
fn memory_processes_used_and_atom_used_populate() {
    // processes_used and atom_used are always emitted by OTP's
    // erts_memory() (erl_alloc.c:2243-2257). Both must map to typed
    // fields rather than falling through to MemoryInfo::other.
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =memory\n\
                 total: 100000\n\
                 processes: 20000\n\
                 processes_used: 18000\n\
                 atom: 1000\n\
                 atom_used: 900\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 =end\n";
    let cd = from_bytes(dump).expect("dump with processes_used/atom_used should parse");
    assert_eq!(
        cd.memory.processes_used,
        Some(18000),
        "processes_used must map to a typed field"
    );
    assert_eq!(
        cd.memory.atom_used,
        Some(900),
        "atom_used must map to a typed field"
    );
    // Verify neither key fell through to the catch-all bucket.
    assert!(
        cd.memory
            .other
            .iter()
            .all(|(k, _)| k != "processes_used" && k != "atom_used"),
        "processes_used / atom_used must not appear in other: {:?}",
        cd.memory.other,
    );
}

#[test]
fn minimal_dump_atoms() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    assert_eq!(cd.atoms.atoms.len(), 5);
    assert_eq!(cd.atoms.atoms[0].as_str(), "nonode@nohost");
    assert_eq!(cd.atoms.atoms[1].as_str(), "erlang");
}

#[test]
fn quoted_atom_lines_decode_otp_crashdump_escapes() {
    let dump = "=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: quoted atoms\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 13\n\
                 Calling Thread: scheduler:1\n\
                 =atoms\n\
                 ''\n\
                 'X'\n\
                 'quote\\'inside'\n\
                 'back\\\\slash'\n\
                 'line\\nfeed'\n\
                 'form\\ffeed'\n\
                 'tab\\tstop'\n\
                 'return\\rstop'\n\
                 'back\\bspace'\n\
                 'vertical\\vtab'\n\
                 'control\\001byte'\n\
                 'c1\\200byte'\n\
                 'héllo 世界'\n\
                 =end\n";

    let cd = from_bytes(dump.as_bytes()).expect("quoted atom dump should parse");
    let names: Vec<_> = cd.atoms.atoms.iter().map(|atom| atom.as_str()).collect();
    assert_eq!(
        names,
        [
            "",
            "X",
            "quote'inside",
            "back\\slash",
            "line\nfeed",
            "form\u{c}feed",
            "tab\tstop",
            "return\rstop",
            "back\u{8}space",
            "vertical\u{b}tab",
            "control\u{1}byte",
            "c1\u{80}byte",
            "héllo 世界",
        ]
    );
    assert!(cd.parse_warnings().is_empty());
}

#[test]
fn malformed_quoted_atom_lines_warn_and_do_not_fabricate_names() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: malformed quoted atoms\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 5\n\
                 Calling Thread: scheduler:1\n\
                 =atoms\n\
                 valid\n\
                 'unterminated\n\
                 'bad\\q'\n\
                 'bad\\12'\n\
                 'bad'quote'\n\
                 =end\n";

    let cd = from_bytes(dump).expect("malformed atom rows should degrade to warnings");
    let names: Vec<_> = cd.atoms.atoms.iter().map(|atom| atom.as_str()).collect();
    assert_eq!(names, ["valid"]);
    assert_eq!(cd.parse_warnings().len(), 4);
    assert!(
        cd.parse_warnings()
            .iter()
            .all(|warning| warning.tag == WarningTag::Atoms)
    );
}

#[test]
fn minimal_dump_no_distribution() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    assert!(cd.distribution.no_distribution);
    assert!(cd.distribution.visible_nodes.is_empty());
    assert!(cd.distribution.hidden_nodes.is_empty());
}

// ===========================================================================
// Happy-path: distribution sections
// ===========================================================================

#[test]
fn distribution_dump_parses_nodes() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: dist test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =node:mynode@host1\n\
                 =visible_node:peer1@host2\n\
                 =visible_node:peer2@host3\n\
                 =hidden_node:hidden1@host4\n\
                 =not_connected:old1@host5\n\
                 =atoms\n\
                 mynode@host1\n\
                 peer1@host2\n\
                 =end\n";
    let cd = from_bytes(dump).expect("distribution dump should parse");
    assert!(!cd.distribution.no_distribution);
    assert!(cd.distribution.local_node.is_some());
    assert_eq!(cd.distribution.visible_nodes.len(), 2);
    assert_eq!(cd.distribution.hidden_nodes.len(), 1);
    assert_eq!(cd.distribution.not_connected_nodes.len(), 1);
    assert_eq!(
        cd.distribution.local_node.as_ref().unwrap().as_str(),
        "mynode@host1"
    );
}

// ===========================================================================
// Happy-path: process section
// ===========================================================================

#[test]
fn single_process_parses() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =proc:<0.0.0>\n\
                 State: Waiting\n\
                 Name: init\n\
                 Spawned as: erl_init:start/2\n\
                 Last scheduled in for: erlang:apply/2\n\
                 Current call: init:loop/1\n\
                 Last calls: send\n\
                 'receive'\n\
                 timeout\n\
                 lists:map/2\n\
                 Message queue length: 0\n\
                 Number of heap fragments: 2\n\
                 Heap fragment data: 128\n\
                 Reductions: 1234\n\
                 Stack+heap: 987\n\
                 OldHeap: 233\n\
                 BinVHeap: 5\n\
                 OldBinVHeap: 7\n\
                 BinVHeap unused: 11\n\
                 OldBinVHeap unused: overflow\n\
                 =atoms\n\
                 nonode@nohost\n\
                 init\n\
                 =end\n";
    let cd = from_bytes(dump).expect("process dump should parse");
    assert_eq!(cd.processes.processes.len(), 1);
    let proc = &cd.processes.processes[0];
    use erly_crashdump::{MfaArgsKind, ProcessState, SavedCall, VHeapUnused};

    assert_eq!(
        proc.registered_name.as_ref().map(|a| a.as_str()),
        Some("init")
    );
    assert_eq!(proc.reductions, Some(1234));
    assert_eq!(proc.heap_total_words, Some(987));
    assert_eq!(proc.old_heap_words, Some(233));
    assert_eq!(proc.message_queue_length, Some(0));
    assert_eq!(proc.state, ProcessState::Waiting);
    let scheduled = proc
        .last_scheduled_in_for
        .as_ref()
        .expect("last_scheduled_in_for parses");
    assert_eq!(scheduled.module.as_str(), "erlang");
    assert_eq!(scheduled.function.as_str(), "apply");
    assert!(
        matches!(scheduled.args, MfaArgsKind::Arity(2)),
        "supplied arity pins: {:?}",
        scheduled.args
    );
    let current = proc.current_call.as_ref().expect("current_call parses");
    assert_eq!(current.module.as_str(), "init");
    assert_eq!(current.function.as_str(), "loop");
    assert!(
        matches!(current.args, MfaArgsKind::Arity(1)),
        "supplied arity pins: {:?}",
        current.args
    );
    assert_eq!(proc.heap_fragment_count, Some(2));
    assert_eq!(proc.heap_fragment_data, Some(128));
    assert_eq!(proc.bin_vheap, Some(5));
    assert_eq!(proc.old_bin_vheap, Some(7));
    assert_eq!(proc.bin_vheap_unused, Some(VHeapUnused::Words(11)));
    assert_eq!(proc.old_bin_vheap_unused, Some(VHeapUnused::Overflow));
    assert_eq!(proc.last_calls.len(), 4);
    assert!(matches!(proc.last_calls[0], SavedCall::Send));
    assert!(matches!(proc.last_calls[1], SavedCall::Receive));
    assert!(matches!(proc.last_calls[2], SavedCall::Timeout));
    match &proc.last_calls[3] {
        SavedCall::Mfa(mfa) => {
            assert_eq!(mfa.module.as_str(), "lists");
            assert_eq!(mfa.function.as_str(), "map");
            assert!(
                matches!(mfa.args, MfaArgsKind::Arity(2)),
                "supplied arity pins: {:?}",
                mfa.args
            );
        }
        other => panic!("expected MFA saved call, got {other:?}"),
    }
    // The spawned-as field carries the `M:F/arity` shape end-to-end.
    let spawned = proc.spawned_as.as_ref().expect("spawned_as parses");
    assert_eq!(spawned.module.as_str(), "erl_init");
    assert_eq!(spawned.function.as_str(), "start");
    assert!(matches!(spawned.args, MfaArgsKind::Arity(2)));
}

/// `Spawned as: M:F([args...])` produces `MfaArgsKind::Source`;
/// `single_process_parses` pins the `Arity(n)` shape via
/// `erl_init:start/2`. Pin the Source variant end-to-end through
/// `from_bytes`.
#[test]
fn single_process_spawned_as_source_variant() {
    use erly_crashdump::MfaArgsKind;
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =proc:<0.0.0>\n\
                 State: Waiting\n\
                 Name: init\n\
                 Spawned as: erl_init:start([1,2,3])\n\
                 Message queue length: 0\n\
                 Reductions: 1\n\
                 Stack+heap: 1\n\
                 OldHeap: 0\n\
                 =atoms\n\
                 nonode@nohost\n\
                 init\n\
                 =end\n";
    let cd = from_bytes(dump).expect("source-spawn dump should parse");
    let proc = &cd.processes.processes[0];
    let spawned = proc
        .spawned_as
        .as_ref()
        .expect("spawned_as must be populated");
    assert_eq!(spawned.module.as_str(), "erl_init");
    assert_eq!(spawned.function.as_str(), "start");
    match &spawned.args {
        MfaArgsKind::Source(s) => {
            // The parser retains the raw argument text after `M:F`,
            // including the opening parenthesis.
            assert_eq!(
                *s, "([1,2,3])",
                "Source variant should carry the args text verbatim"
            );
        }
        MfaArgsKind::Arity(n) => {
            panic!("expected MfaArgsKind::Source for non-arity spawn, got Arity({n})");
        }
    }
}

// ===========================================================================
// Happy-path: ETS section
// ===========================================================================

#[test]
fn ets_table_parses() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =ets:<0.10.0>\n\
                 Slot: 1234\n\
                 Table: 28001\n\
                 Name: my_table\n\
                 Objects: 42\n\
                 Words: 1000\n\
                 Type: set\n\
                 Protection: public\n\
                 =atoms\n\
                 nonode@nohost\n\
                 my_table\n\
                 =end\n";
    let cd = from_bytes(dump).expect("ETS dump should parse");
    assert_eq!(cd.ets_tables.tables.len(), 1);
    let tbl = &cd.ets_tables.tables[0];
    // Identity fields supplied by the fixture. `Table:` and `Name:`
    // carry distinct values so swapped projections cannot pass.
    let owner = tbl.owner.as_ref().expect("owner pid parses");
    assert_eq!(owner.id(), 10);
    assert_eq!(owner.serial(), 0);
    assert_eq!(tbl.table_id, Some("28001"));
    assert_eq!(
        tbl.registered_name.as_ref().map(|a| a.as_str()),
        Some("my_table")
    );
    assert_eq!(tbl.size, Some(42));
    assert_eq!(tbl.memory_bytes, Some(8000)); // 1000 words * 8
    assert_eq!(tbl.table_type, "set");
    assert_eq!(tbl.protection, "public");
}

// ===========================================================================
// Happy-path: loaded modules
// ===========================================================================

#[test]
fn loaded_modules_parse() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =loaded_modules\n\
                 Current code: 99999\n\
                 Old code: 0\n\
                 =mod:kernel\n\
                 Current size: 50000\n\
                 =mod:stdlib\n\
                 Current size: 49999\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 =end\n";
    let cd = from_bytes(dump).expect("loaded modules dump should parse");
    assert_eq!(cd.loaded_modules.total_bytes, 99999);
    assert_eq!(cd.loaded_modules.old_total_bytes, Some(0));
    assert_eq!(cd.loaded_modules.modules.len(), 2);
    assert_eq!(cd.loaded_modules.modules[0].module.as_str(), "kernel");
    assert_eq!(cd.loaded_modules.modules[0].current_code_size, 50000);
    assert_eq!(cd.loaded_modules.modules[0].old_code_size, None);
    // The second module's supplied name and size pin too, so a dropped
    // or swapped row cannot pass.
    assert_eq!(cd.loaded_modules.modules[1].module.as_str(), "stdlib");
    assert_eq!(cd.loaded_modules.modules[1].current_code_size, 49999);
    assert_eq!(cd.loaded_modules.modules[1].old_code_size, None);
}

// ===========================================================================
// Happy-path: port section
// ===========================================================================

#[test]
fn port_parses() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =port:#Port<0.5>\n\
                 State: CONNECTED\n\
                 Connected: <0.0.0>\n\
                 Port controls forker process: forker\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 =end\n";
    let cd = from_bytes(dump).expect("port dump should parse");
    assert_eq!(cd.ports.ports.len(), 1);
    let port = &cd.ports.ports[0];
    use erly_crashdump::PortFlag;
    assert!(
        port.state.flags.contains(&PortFlag::Connected),
        "expected Connected flag, got {:?}",
        port.state
    );
    // The fixture's port and connected-pid identities and driver label.
    assert_eq!(port.port.id(), 5);
    let connected = port.connected_pid.as_ref().expect("connected pid parses");
    assert_eq!(connected.id(), 0);
    assert_eq!(connected.serial(), 0);
    assert_eq!(port.driver, "forker");
}

#[test]
fn port_typed_fields_parse() {
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 3\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =port:#Port<0.7>\n\
                 State: CONNECTED\n\
                 Connected: <0.0.0>\n\
                 Links: \n\
                 Task Flags: 0x42\n\
                 Slot: 3\n\
                 Monitors: <0.20.3> <0.21.7>\n\
                 Suspended: <0.30.9>\n\
                 Registered as: my_port\n\
                 Input: 1024\n\
                 Output: 2048\n\
                 Queue: 0\n\
                 Port Data: some_term\n\
                 Port controls forker process: forker\n\
                 =atoms\n\
                 nonode@nohost\n\
                 erlang\n\
                 my_port\n\
                 =end\n";
    let cd = from_bytes(dump).expect("port typed fields dump should parse");
    assert_eq!(cd.ports.ports.len(), 1);
    let port = &cd.ports.ports[0];
    assert_eq!(port.task_flags, Some("0x42"), "task_flags");
    assert_eq!(port.slot, Some(3), "slot");
    // Monitor and suspended pids carry ordered (id, serial) identities;
    // the fixture serials are nonzero so a serial drop cannot pass.
    assert_eq!(port.monitors.len(), 2, "monitors count");
    assert_eq!(
        (port.monitors[0].id(), port.monitors[0].serial()),
        (20, 3),
        "monitors[0] pid identity"
    );
    assert_eq!(
        (port.monitors[1].id(), port.monitors[1].serial()),
        (21, 7),
        "monitors[1] pid identity"
    );
    assert_eq!(port.suspended.len(), 1, "suspended count");
    assert_eq!(
        (port.suspended[0].id(), port.suspended[0].serial()),
        (30, 9),
        "suspended[0] pid identity"
    );
    assert_eq!(
        port.registered_name.as_ref().map(|a| a.as_str()),
        Some("my_port"),
        "registered_name"
    );
    assert_eq!(port.input_bytes, Some(1024), "input_bytes");
    assert_eq!(port.output_bytes, Some(2048), "output_bytes");
    assert_eq!(port.queue_bytes, Some(0), "queue_bytes");
    assert_eq!(port.port_data, Some("some_term"), "port_data");
}

// ===========================================================================
// Section index
// ===========================================================================

#[test]
fn section_index_covers_all_tags() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    // The exact source-order sequence: header, no_distribution, memory,
    // atoms. `=end` is the termination sentinel and is intentionally
    // excluded from the section list; `is_truncated()` is the consumer
    // surface for it.
    let tags: Vec<&str> = cd.sections.sections.iter().map(|s| s.tag).collect();
    assert_eq!(
        tags,
        ["erl_crash_dump", "no_distribution", "memory", "atoms"],
        "minimal dump section sequence"
    );
}

#[test]
fn iter_sections_by_tag() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    assert_eq!(cd.sections.iter_sections("memory").count(), 1);
}

#[test]
fn sections_by_tag_returns_matching_sections() {
    // sections_by_tag should return the same sections as iter_sections.
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    let by_tag = cd.sections_by_tag("memory");
    assert!(
        !by_tag.is_empty(),
        "at least one memory section in minimal dump"
    );
    // count must match iter_sections
    let iter_count = cd.sections.iter_sections("memory").count();
    assert_eq!(by_tag.len(), iter_count);
}

#[test]
fn sections_by_tag_unknown_tag_returns_empty() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    let result = cd.sections_by_tag("nonexistent_tag_xyz");
    assert!(
        result.is_empty(),
        "unknown tag should return empty slice, got {} sections",
        result.len()
    );
}

#[test]
fn sections_by_tag_matches_iter_entries_for_a_repeated_tag() {
    // The O(1) tag index must return the same entries, in the same
    // source order as the O(n) iterator, including for a tag that
    // appears more than once.
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 1\n\
                 Calling Thread: scheduler:1\n\
                 =memory\n\
                 total: 1\n\
                 =memory\n\
                 total: 2\n\
                 =atoms\n\
                 nonode@nohost\n\
                 =end\n";
    let cd = from_bytes(dump).expect("repeated-tag dump should parse");
    let via_index: Vec<_> = cd
        .sections_by_tag("memory")
        .iter()
        .map(|s| (s.tag, s.id, s.body_offset, s.body_len))
        .collect();
    let via_iter: Vec<_> = cd
        .sections
        .iter_sections("memory")
        .map(|s| (s.tag, s.id, s.body_offset, s.body_len))
        .collect();
    assert_eq!(via_index.len(), 2, "both memory sections are indexed");
    assert_eq!(
        via_index, via_iter,
        "sections_by_tag and iter_sections must agree on entries and order"
    );
    // Source order: the first indexed section carries the first body.
    let first_body = std::str::from_utf8(cd.sections.body_at(&cd.sections_by_tag("memory")[0]))
        .expect("memory body is UTF-8");
    assert_eq!(first_body, "total: 1\n");
}

#[test]
fn body_at_returns_correct_bytes() {
    let dump = minimal_dump();
    let cd = from_bytes(&dump).expect("minimal dump should parse");
    let mem_section = cd.sections.iter_sections("memory").next().unwrap();
    let body = cd.sections.body_at(mem_section);
    let body_str = std::str::from_utf8(body).unwrap();
    // The body runs exactly from the line after `=memory` to the line
    // before the next `=tag` line.
    assert_eq!(
        body_str,
        "total: 100000\n\
         processes: 20000\n\
         system: 80000\n\
         atom: 1000\n\
         binary: 500\n\
         code: 5000\n\
         ets: 2000\n",
        "memory section body boundaries"
    );
}

// ===========================================================================
// Process state mapping
// ===========================================================================

#[test]
fn process_state_running() {
    use erly_crashdump::ProcessState;
    let dump = build_proc_dump("Running");
    let cd = from_bytes(&dump).expect("should parse");
    assert_eq!(cd.processes.processes[0].state, ProcessState::Running);
}

#[test]
fn process_state_scheduled() {
    use erly_crashdump::ProcessState;
    let dump = build_proc_dump("Scheduled");
    let cd = from_bytes(&dump).expect("should parse");
    assert_eq!(
        cd.processes.processes[0].state,
        ProcessState::Scheduled,
        "OTP emits 'Scheduled' for am_runnable; must map to ProcessState::Scheduled"
    );
}

#[test]
fn process_state_garbing() {
    use erly_crashdump::ProcessState;
    let dump = build_proc_dump("Garbing");
    let cd = from_bytes(&dump).expect("should parse");
    assert_eq!(cd.processes.processes[0].state, ProcessState::Garbing);
}

#[test]
fn process_state_non_existing() {
    use erly_crashdump::ProcessState;
    let dump = build_proc_dump("Non Existing");
    let cd = from_bytes(&dump).expect("should parse");
    assert_eq!(cd.processes.processes[0].state, ProcessState::NonExisting);
}

#[test]
fn process_state_undefined() {
    use erly_crashdump::ProcessState;
    let dump = build_proc_dump("Undefined");
    let cd = from_bytes(&dump).expect("should parse");
    assert_eq!(cd.processes.processes[0].state, ProcessState::Undefined);
}

#[test]
fn process_state_other() {
    use erly_crashdump::ProcessState;
    let dump = build_proc_dump("Futuristic");
    let cd = from_bytes(&dump).expect("should parse");
    match &cd.processes.processes[0].state {
        ProcessState::Other(s) => assert_eq!(s, "Futuristic"),
        other => panic!("expected Other, got {:?}", other),
    }
}

fn build_proc_dump(state: &str) -> Vec<u8> {
    format!(
        "=erl_crash_dump:0.5\n\
         Wed Jan  1 00:00:00 2025\n\
         Slogan: test\n\
         System version: Erlang/OTP 28\n\
         Atoms: 1\n\
         Calling Thread: scheduler:1\n\
         =no_distribution\n\
         =proc:<0.0.0>\n\
         State: {state}\n\
         =atoms\n\
         nonode@nohost\n\
         =end\n"
    )
    .into_bytes()
}

// ===========================================================================
// Truncation guard paths: base64 heap-entry payloads
//
// OTP crash dumps are routinely truncated mid-value by OOM / disk-full.
// The parsers must return None cleanly rather than panicking. The hex
// payload paths (Yc/Ys colon-delimited hex fields) are exercised by the
// constructed-input tests in `src/parse/term.rs`;
// this section covers the base64 length guards.
// ===========================================================================

// Yh (heap binary): declared size = 4 bytes -> payload needs 8 b64 chars.
// Supply only 4 chars -> truncated.
#[test]
fn heap_binary_truncated_base64_returns_none() {
    // Yh4: declares 4 bytes; 4 bytes need 8 base64 chars ("AAAAAA==");
    // "AAAA" is only 4 chars (3 bytes).
    let result = parse_heap_entry("AAAA:Yh4:AAAA");
    assert!(
        result.is_none(),
        "truncated Yh base64 must return None, got {:?}",
        result
    );
}

// Yh with completely missing base64 payload.
#[test]
fn heap_binary_empty_base64_returns_none() {
    // Yh1: declares 1 byte -> b64 must be 4 chars; give none.
    let result = parse_heap_entry("AAAA:Yh1:");
    assert!(
        result.is_none(),
        "empty Yh base64 must return None, got {:?}",
        result
    );
}

// E (external format): declared size = 3 bytes -> b64 must be 4 chars.
// Supply only 2 chars -> truncated.
#[test]
fn external_format_truncated_base64_returns_none() {
    // E3: declares 3 bytes; b64 must be 4 chars; give only "AA".
    let result = parse_heap_entry("AAAA:E3:AA");
    assert!(
        result.is_none(),
        "truncated E base64 must return None, got {:?}",
        result
    );
}

// E with size declared but no payload at all.
#[test]
fn external_format_missing_base64_returns_none() {
    let result = parse_heap_entry("AAAA:E4:");
    assert!(
        result.is_none(),
        "missing E base64 payload must return None, got {:?}",
        result
    );
}

// ===========================================================================
// D (distributed external term) tag: happy path and truncation
//
// Wire shape: D<hex_attab_size>:<A-atom-tokens>E<hex_data_size>:<b64>
// `parse_distributed_external_term` is dispatched from `parse_inline_term`.
// ===========================================================================

// Happy path: D with zero atoms and a 1-byte payload (0x83 = ETF magic).
// base64("\x83") = "gw=="
#[test]
fn distributed_external_term_zero_atoms_happy_path() {
    // D0: (empty atom table) E1:gw== (1 byte: 0x83)
    let (term, rest) = parse_inline_term("D0:E1:gw==").expect("D0: should parse");
    assert_eq!(
        term,
        TermValue::ExternalFormat(vec![0x83]),
        "D0: should produce ExternalFormat([0x83])"
    );
    assert_eq!(rest, "", "parser should consume entire input");
}

// Happy path: D with two atoms in the atom table, 2-byte payload.
// base64("\x83\x61") = "g2E=" (2 bytes)
#[test]
fn distributed_external_term_with_atoms_happy_path() {
    // D2:A3:fooA3:bar  -- two atoms: "foo", "bar"
    // E2:g2E=          -- 2 bytes: 0x83 0x61
    let input = "D2:A3:fooA3:barE2:g2E=";
    let (term, rest) = parse_inline_term(input).expect("D with two atoms should parse");
    assert_eq!(
        term,
        TermValue::ExternalFormat(vec![0x83, 0x61]),
        "D with atoms should produce ExternalFormat([0x83, 0x61])"
    );
    assert_eq!(rest, "");
}

// Truncation: D declares 1 atom but no atom follows -> parse_atom_term fails.
#[test]
fn distributed_external_term_truncated_atom_table_returns_none() {
    let result = parse_inline_term("D1:E1:gw==");
    assert!(
        result.is_none(),
        "D with missing atom in atom table must return None, got {:?}",
        result
    );
}

// Truncation: empty atom table (D0) and no payload at all.
// D0:E4: declares 4 bytes (b64 must be 8 chars); provide none.
#[test]
fn distributed_external_term_truncated_payload_returns_none() {
    let result = parse_inline_term("D0:E4:");
    assert!(
        result.is_none(),
        "D with truncated base64 payload must return None, got {:?}",
        result
    );
}

// Truncation: D tag present but everything after is empty.
#[test]
fn distributed_external_term_empty_returns_none() {
    let result = parse_inline_term("D");
    assert!(
        result.is_none(),
        "bare D with no content must return None, got {:?}",
        result
    );
}

// ===========================================================================
// CrashDumpError Display
// ===========================================================================

#[test]
fn error_display_is_non_empty_and_carries_context() {
    let errs = [
        CrashDumpError::InvalidUtf8 { offset: 42 },
        CrashDumpError::MissingHeader,
        CrashDumpError::UnsupportedVersion {
            version: "0.6".to_string(),
            max_supported: "0.5",
        },
        CrashDumpError::MissingHeaderField { field: "slogan" },
        CrashDumpError::SectionShape {
            tag: "memory",
            line: 3,
            detail: "bad value".to_string(),
        },
        CrashDumpError::TruncatedAtRequiredField { field: "slogan" },
    ];
    for err in &errs {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "Display for {:?} should be non-empty", err);
        // The Display impl interpolates the structured fields, not just
        // a variant label, so the rendered text carries the actionable
        // context.
        match err {
            CrashDumpError::InvalidUtf8 { offset } => {
                assert!(msg.contains(&offset.to_string()), "{msg}");
            }
            CrashDumpError::MissingHeader => {}
            CrashDumpError::UnsupportedVersion {
                version,
                max_supported,
            } => {
                assert!(msg.contains(version.as_str()), "{msg}");
                assert!(msg.contains(max_supported), "{msg}");
            }
            CrashDumpError::MissingHeaderField { field } => {
                assert!(msg.contains(field), "{msg}");
            }
            CrashDumpError::SectionShape { tag, line, detail } => {
                assert!(msg.contains(tag), "{msg}");
                assert!(msg.contains(&line.to_string()), "{msg}");
                assert!(msg.contains(detail.as_str()), "{msg}");
            }
            CrashDumpError::TruncatedAtRequiredField { field } => {
                assert!(msg.contains(field), "{msg}");
            }
        }
    }
}

// ===========================================================================
// ParseWarning: persistent_terms malformed line
// ===========================================================================

#[test]
fn parse_persistent_terms_warns_on_malformed_line() {
    // Construct a minimal dump with a =persistent_terms section that puts
    // one malformed line (not a parseable key|value pair) BEFORE one valid
    // entry, so parsing provably continues after the failure.
    let dump = b"=erl_crash_dump:0.5\n\
                 Mon Nov 30 19:35:40 2026\n\
                 Slogan: test crash\n\
                 System version: Erlang/OTP 28 [erts-16.2]\n\
                 Taints: \n\
                 Atoms: 3\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =atoms\n\
                 nonode@nohost\n\
                 ok\n\
                 crash\n\
                 =persistent_terms\n\
                 not-a-valid-term-entry\n\
                 I5|I10\n\
                 =end\n";
    let cd = from_bytes(dump).expect("dump with malformed persistent_term line should parse");
    let (entries, warnings) = cd.parse_persistent_terms();
    // The valid line after the failure is still parsed.
    assert_eq!(entries.len(), 1, "one valid persistent_term entry expected");
    assert_eq!(entries[0].key, TermValue::SmallInt(5), "surviving key");
    assert_eq!(entries[0].value, TermValue::SmallInt(10), "surviving value");
    // The malformed line produced a warning pointing at its own row.
    assert_eq!(
        warnings.len(),
        1,
        "the malformed line should produce exactly one ParseWarning"
    );
    assert_eq!(
        warnings[0].tag,
        WarningTag::PersistentTerms,
        "warning tag should be PersistentTerms"
    );
    assert_eq!(warnings[0].line, 0, "warning points at the malformed row");
    assert!(
        warnings[0].detail.contains("not-a-valid-term-entry"),
        "warning names the rejected line, got {:?}",
        warnings[0].detail
    );
}

// ===========================================================================
// ParseWarning: binary malformed body
// ===========================================================================

#[test]
fn iter_binaries_warns_on_malformed_section() {
    // Construct a minimal dump with a =binary:addr section whose body
    // is not the expected <hex_size>:<base64> format.
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test crash\n\
                 System version: Erlang/OTP 28 [erts-16.2]\n\
                 Taints: \n\
                 Atoms: 2\n\
                 Calling Thread: scheduler:1\n\
                 =no_distribution\n\
                 =atoms\n\
                 nonode@nohost\n\
                 ok\n\
                 =binary:DEADBEEF\n\
                 this-is-not-valid-binary-body\n\
                 =end\n";
    let cd = from_bytes(dump).expect("dump with malformed binary section should parse");
    // The callback contract pairs a decode failure with its warning in
    // the same invocation, and every section is visited exactly once.
    let mut visits = 0;
    let mut paired_failures = 0;
    cd.iter_binaries(|data, warnings| {
        visits += 1;
        match (data, warnings.first()) {
            (None, Some(warning)) => {
                paired_failures += 1;
                assert_eq!(
                    warning.tag,
                    WarningTag::Binary,
                    "warning tag should be Binary"
                );
            }
            (None, None) => panic!("a missing decode must arrive with its warning"),
            (Some(_), Some(_)) => panic!("a decoded section must not carry warnings"),
            (Some(_), None) => {}
        }
    });
    assert_eq!(visits, 1, "exactly one binary section is visited");
    assert_eq!(
        paired_failures, 1,
        "the malformed section yields missing data and its warning together"
    );
}

#[test]
fn process_counters_distinguish_absent_malformed_and_zero() {
    for (body, expected, warning_count) in [
        ("", None, 0),
        (
            "Reductions: 0\nMessage queue length: 0\nStack+heap: 0\n",
            Some(0),
            0,
        ),
        (
            "Reductions: invalid\nMessage queue length: invalid\nStack+heap: invalid\n",
            None,
            3,
        ),
    ] {
        let text = format!(
            "=erl_crash_dump:0.5\nnow\nSlogan: test\nSystem version: test\nAtoms: 0\nCalling Thread: test\n=proc:<0.1.0>\nState: Waiting\n{body}=end\n"
        );
        let dump = from_bytes(text.as_bytes()).unwrap();
        let process = &dump.processes.processes[0];
        assert_eq!(process.reductions, expected, "{body:?}");
        assert_eq!(process.heap_total_words, expected, "{body:?}");
        assert_eq!(
            process.message_queue_length,
            expected.map(|n| n as u32),
            "{body:?}"
        );
        assert_eq!(dump.parse_warnings().len(), warning_count, "{body:?}");
        let warnings = dump.parse_warnings();
        for warning in warnings {
            assert_eq!(warning.tag, erly_crashdump::WarningTag::Process);
            assert!(warning.detail.contains("invalid"));
        }
        if warning_count == 3 {
            // Each malformed counter row carries its own warning, named
            // for that field and pointing at its own body line (the
            // `State:` line occupies body line 0).
            for (line, field) in [
                (1, "Reductions"),
                (2, "Message queue length"),
                (3, "Stack+heap"),
            ] {
                let warning = warnings
                    .iter()
                    .find(|w| w.line == line && w.detail.contains(field))
                    .unwrap_or_else(|| {
                        panic!("no warning for {field} at line {line}: {warnings:?}")
                    });
                assert_eq!(warning.line, line, "{warnings:?}");
            }
        }
    }
}

// ===========================================================================
// Scheduler / dirty run-queue absence
// ===========================================================================

#[test]
fn scheduler_missing_queue_lines_are_absent_and_corrupt_warn() {
    // A `=scheduler:1` section with only `Run Queue Normal Length: 0`
    // and a `=dirty_cpu_run_queue` with `Run Queue High Length: bad`:
    // missing lines are `None` (no warning), the zero is `Some(0)`,
    // and the malformed value is `None` with one Scheduler warning.
    let dump = b"=erl_crash_dump:0.5\n\
                 Wed Jan  1 00:00:00 2025\n\
                 Slogan: test\n\
                 System version: Erlang/OTP 28\n\
                 Atoms: 1\n\
                 Calling Thread: scheduler:1\n\
                 =scheduler:1\n\
                 Scheduler Sleep Info Flags: \n\
                 Run Queue Normal Length: 0\n\
                 Run Queue Flags: OUT_OF_WORK\n\
                 =dirty_cpu_run_queue\n\
                 Run Queue High Length: bad\n\
                 Run Queue Flags: OUT_OF_WORK\n\
                 =atoms\n\
                 nonode@nohost\n\
                 =end\n";
    let cd = from_bytes(dump).expect("dump with scheduler sections should parse");
    let sched = cd.schedulers.first().expect("scheduler section parsed");
    assert_eq!(sched.run_queue_normal_length, Some(0));
    assert_eq!(sched.run_queue_max_length, None);
    assert_eq!(sched.run_queue_high_length, None);
    assert_eq!(sched.run_queue_low_length, None);
    assert_eq!(sched.run_queue_port_length, None);

    let rq = cd.dirty_cpu_run_queue.as_ref().expect("dirty cpu queue");
    assert_eq!(rq.run_queue_high_length, None);
    assert_eq!(cd.parse_warnings().len(), 1);
    let warning = &cd.parse_warnings()[0];
    assert_eq!(warning.tag, WarningTag::Scheduler);
    // The warning identifies the dirty-queue field and its row.
    assert_eq!(warning.line, 0, "the malformed value is on the first row");
    assert!(
        warning.detail.contains("Run Queue High Length"),
        "warning must name the dirty-queue field, got {:?}",
        warning.detail
    );
}
