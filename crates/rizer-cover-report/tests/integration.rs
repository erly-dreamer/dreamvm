//! Integration tests for rizer-cover-report.
//!
//! Test strategy per scope doc:
//!   - Golden-file regression over real .coverdata fixtures.
//!   - Independent-fact assertions (non-circular cross-checks against the
//!     raw CoverData rather than the rendered output itself).
//!   - Validity checks (Coveralls round-trips through serde_json; XML/HTML
//!     well-formedness and escaping).
//!   - Snapshot adapter unit tests with constructed CoverageSnapshot.
//!   - Edge cases: empty report, large counts, special-char names.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;

use rizer_cover_report::{CoverageReport, to_cobertura, to_coveralls, to_html, to_lcov};
use rizer_cover_types::{
    BranchCoverage, BranchKind, BranchLabel, ClauseCoverage, CoverPath, CoverageMode,
    CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage,
};
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/golden")
}

fn atom(s: &str) -> Atom {
    Atom::from_str(s).expect("valid atom")
}

fn load_cover_data(fixture: &str) -> rizer_cover::CoverData {
    let path = fixtures_dir().join(fixture).join("cover.coverdata");
    rizer_cover::open(&path).unwrap_or_else(|e| panic!("opening {fixture}/cover.coverdata: {e}"))
}

// ---------------------------------------------------------------------------
// Golden-file helpers
// ---------------------------------------------------------------------------

/// Compare `rendered` against the committed golden `name`. Set
/// `REGEN_GOLDEN=1` to (re)write the golden from `rendered` instead of
/// asserting -- the deliberate regeneration path after an intentional
/// format change. Without the env var this is a strict equality check.
fn assert_golden(name: &str, rendered: &str) {
    let path = golden_dir().join(name);
    if std::env::var_os("REGEN_GOLDEN").is_some() {
        std::fs::write(&path, rendered).unwrap_or_else(|e| panic!("writing golden {name}: {e}"));
        return;
    }
    let golden =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading golden {name}: {e}"));
    assert_eq!(
        rendered, &golden,
        "output does not match golden file {name}"
    );
}

// ---------------------------------------------------------------------------
// Golden-file tests: single-module fixture
// ---------------------------------------------------------------------------

/// Render all four formats for a fixture and golden-compare each.
fn assert_all_goldens(fixture: &str, stem: &str) {
    let data = load_cover_data(fixture);
    let report = CoverageReport::from_cover_data(&data);
    assert_golden(&format!("{stem}.info"), &to_lcov(&report));
    assert_golden(&format!("{stem}.cobertura.xml"), &to_cobertura(&report));
    assert_golden(&format!("{stem}.coveralls.json"), &to_coveralls(&report));
    assert_golden(&format!("{stem}.html"), &to_html(&report));
}

#[test]
fn golden_single_module_all_formats() {
    assert_all_goldens("single-module", "single_module");
}

#[test]
fn golden_multi_module_all_formats() {
    assert_all_goldens("multi-module", "multi_module");
}

// ---------------------------------------------------------------------------
// Independent-fact assertions for lcov (non-circular cross-checks)
//
// We compute facts directly from the raw CoverData -- counting instrumented
// lines and hits independently of the renderer -- then assert the renderer's
// output matches those independently derived numbers. This proves the
// renderer reflects the input, not just itself.
// ---------------------------------------------------------------------------

#[test]
fn lcov_lf_lh_match_independently_derived_facts() {
    // Load raw data and compute facts directly from the bump iterator.
    let data = load_cover_data("single-module");

    // From the oracle: worker_a has 5 bumps at lines 3, 5, 6, 7, 8.
    // Line 3 count=5 (hit), lines 5/6/7 count=15 each (hit), line 8 count=30 (hit).
    // Expected: LF=5 (5 distinct instrumented lines), LH=5 (all hit).
    let mut line_counts: std::collections::BTreeMap<u32, u64> = std::collections::BTreeMap::new();
    for bump in data.bumps() {
        *line_counts.entry(bump.line).or_insert(0) += bump.count;
    }
    let expected_lf = line_counts.len();
    let expected_lh = line_counts.values().filter(|&&c| c > 0).count();

    // Build the report and render lcov.
    let report = CoverageReport::from_cover_data(&data);
    let lcov = to_lcov(&report);

    // Extract LF and LH from the rendered output.
    let lf_line = lcov.lines().find(|l| l.starts_with("LF:")).unwrap();
    let lh_line = lcov.lines().find(|l| l.starts_with("LH:")).unwrap();
    let rendered_lf: usize = lf_line.trim_start_matches("LF:").parse().unwrap();
    let rendered_lh: usize = lh_line.trim_start_matches("LH:").parse().unwrap();

    assert_eq!(
        rendered_lf, expected_lf,
        "LF (lines found) mismatch: rendered={rendered_lf} independently_derived={expected_lf}"
    );
    assert_eq!(
        rendered_lh, expected_lh,
        "LH (lines hit) mismatch: rendered={rendered_lh} independently_derived={expected_lh}"
    );
}

#[test]
fn lcov_da_line8_count_matches_independently_derived_fact() {
    // The oracle confirms worker_a double/1 clause 1 line 8 count=30.
    // We independently sum all bumps at line 8 from the raw data and
    // assert the renderer's DA:8,count matches.
    let data = load_cover_data("single-module");
    let expected_count: u64 = data.bumps().filter(|b| b.line == 8).map(|b| b.count).sum();
    assert_eq!(
        expected_count, 30,
        "test precondition: line 8 should have count 30 in single-module fixture"
    );

    let report = CoverageReport::from_cover_data(&data);
    let lcov = to_lcov(&report);

    // Find DA:8,<count>.
    let da8 = lcov
        .lines()
        .find(|l| l.starts_with("DA:8,"))
        .unwrap_or_else(|| panic!("DA:8,... not found in lcov output"));
    let rendered_count: u64 = da8.trim_start_matches("DA:8,").parse().unwrap();

    assert_eq!(
        rendered_count, expected_count,
        "DA:8 count mismatch: rendered={rendered_count} independently_derived={expected_count}"
    );
}

#[test]
fn lcov_fn_counts_match_independently_derived_facts() {
    // From the oracle: run/1 has bumps at lines 3(5), 5(15), 6(15), 7(15).
    // Sum = 50. double/1 has bump at line 8 (count=30). Sum = 30.
    let data = load_cover_data("single-module");
    let mut fn_totals: std::collections::HashMap<(String, u32), u64> =
        std::collections::HashMap::new();
    for bump in data.bumps() {
        *fn_totals
            .entry((bump.function.as_str().to_string(), bump.arity))
            .or_insert(0) += bump.count;
    }

    let report = CoverageReport::from_cover_data(&data);
    let lcov = to_lcov(&report);

    // Collect FNDA lines and build a map of fn_label -> count.
    let fnda_map: std::collections::HashMap<String, u64> = lcov
        .lines()
        .filter(|l| l.starts_with("FNDA:"))
        .map(|l| {
            let rest = l.trim_start_matches("FNDA:");
            let comma = rest.find(',').unwrap();
            let count: u64 = rest[..comma].parse().unwrap();
            let name = rest[comma + 1..].to_string();
            (name, count)
        })
        .collect();

    for ((fn_name, arity), expected_count) in &fn_totals {
        let label = format!("{fn_name}/{arity}");
        let rendered = fnda_map
            .get(&label)
            .copied()
            .unwrap_or_else(|| panic!("FNDA for {label} not found in lcov output"));
        assert_eq!(
            rendered, *expected_count,
            "FNDA:{label} count mismatch: rendered={rendered} independently_derived={expected_count}"
        );
    }
}

// ---------------------------------------------------------------------------
// Independent-fact assertions for Coveralls (non-circular)
// ---------------------------------------------------------------------------

#[test]
fn coveralls_coverage_array_length_and_specific_index() {
    // The coverage array must be dense to max_line.
    // single-module: worker_a lines are 3, 5, 6, 7, 8 -> max=8.
    // Array length must be 8 (indices 0..7).
    // Index 7 (line 8, count=30) must be Some(30).
    let data = load_cover_data("single-module");

    let mut max_line = 0u32;
    let mut line_counts: std::collections::BTreeMap<u32, u64> = std::collections::BTreeMap::new();
    for bump in data.bumps() {
        let c = line_counts.entry(bump.line).or_insert(0);
        *c += bump.count;
        max_line = max_line.max(bump.line);
    }

    assert_eq!(
        max_line, 8,
        "test precondition: max instrumented line should be 8"
    );

    let report = CoverageReport::from_cover_data(&data);
    let json_str = to_coveralls(&report);

    // Parse back through serde_json to get the coverage array.
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("Coveralls output must parse through serde_json");

    let file = &parsed["source_files"][0];
    let coverage = file["coverage"].as_array().unwrap();

    // Length == max_line.
    assert_eq!(
        coverage.len(),
        max_line as usize,
        "coverage array length mismatch: got {} expected {max_line}",
        coverage.len()
    );

    // Line 8 is index 7; count must be 30.
    let expected_line8_count: u64 = *line_counts.get(&8).unwrap();
    let rendered_line8 = coverage[7].as_u64().unwrap_or_else(|| {
        panic!(
            "coverage[7] (line 8) should be Some(30), got {:?}",
            coverage[7]
        )
    });
    assert_eq!(
        rendered_line8, expected_line8_count,
        "coverage[7] (line 8) mismatch: rendered={rendered_line8} expected={expected_line8_count}"
    );

    // Line 2 (index 1) is not instrumented -> null.
    assert!(
        coverage[1].is_null(),
        "coverage[1] (line 2) should be null (not instrumented), got {:?}",
        coverage[1]
    );
}

// ---------------------------------------------------------------------------
// Validity checks
// ---------------------------------------------------------------------------

#[test]
fn coveralls_round_trips_through_serde_json() {
    let data = load_cover_data("single-module");
    let report = CoverageReport::from_cover_data(&data);
    let json_str = to_coveralls(&report);

    // Must parse without error.
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("Coveralls JSON must parse through serde_json");

    // Round-trip: re-serialize and compare.
    let re_serialized = serde_json::to_string(&parsed).unwrap();
    let re_parsed: serde_json::Value = serde_json::from_str(&re_serialized).unwrap();
    assert_eq!(
        parsed, re_parsed,
        "Coveralls JSON does not round-trip stably through serde_json"
    );
}

#[test]
fn coveralls_multi_module_round_trips() {
    let data = load_cover_data("multi-module");
    let report = CoverageReport::from_cover_data(&data);
    let json_str = to_coveralls(&report);
    let _: serde_json::Value =
        serde_json::from_str(&json_str).expect("multi-module Coveralls JSON must parse");
}

#[test]
fn cobertura_output_has_balanced_tags() {
    // Check that the Cobertura XML output contains matching open/close tags
    // for the key structural elements.
    let data = load_cover_data("single-module");
    let report = CoverageReport::from_cover_data(&data);
    let xml = to_cobertura(&report);

    // Must contain the key structural tags (well-formedness spot-check).
    assert!(xml.contains("<coverage "), "missing <coverage> open tag");
    assert!(xml.contains("</coverage>"), "missing </coverage> close tag");
    assert!(xml.contains("<packages>"), "missing <packages> open tag");
    assert!(xml.contains("</packages>"), "missing </packages> close tag");
    assert!(xml.contains("<classes>"), "missing <classes> open tag");
    assert!(xml.contains("</classes>"), "missing </classes> close tag");
    assert!(xml.contains("<lines>"), "missing <lines> open tag");
    assert!(xml.contains("</lines>"), "missing </lines> close tag");

    // No unescaped & or < in attribute positions (rough check).
    // Remove known tag contexts and check the rest.
    let tag_contents: Vec<&str> = xml.split('>').collect();
    for chunk in &tag_contents {
        // Each chunk is text before a '>'. Inside a tag, attributes are
        // already processed. We check that no raw '&' appears outside
        // of a '&xxx;' entity reference.
        if chunk.contains('<') {
            // We're inside a tag context; verify no bare '&' in attr values.
            // A bare '&' is one not followed by a word and ';'.
            let after_lt = &chunk[chunk.rfind('<').unwrap() + 1..];
            for (i, ch) in after_lt.char_indices() {
                if ch == '&' {
                    let rest = &after_lt[i..];
                    assert!(
                        rest.starts_with("&amp;")
                            || rest.starts_with("&lt;")
                            || rest.starts_with("&gt;")
                            || rest.starts_with("&quot;")
                            || rest.starts_with("&apos;"),
                        "bare '&' in attribute value: {rest:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn html_output_has_balanced_tags() {
    let data = load_cover_data("single-module");
    let report = CoverageReport::from_cover_data(&data);
    let html = to_html(&report);

    assert!(html.contains("<html"), "missing <html> open tag");
    assert!(html.contains("</html>"), "missing </html> close tag");
    assert!(html.contains("<table>"), "missing <table> open tag");
    assert!(html.contains("</table>"), "missing </table> close tag");
    assert!(html.contains("<thead>"), "missing <thead> open tag");
    assert!(html.contains("</thead>"), "missing </thead> close tag");
    assert!(html.contains("<tbody>"), "missing <tbody> open tag");
    assert!(html.contains("</tbody>"), "missing </tbody> close tag");

    // Self-contained: no external refs.
    assert!(
        !html.contains("src="),
        "HTML must not reference external scripts"
    );
    assert!(
        !html.contains("href="),
        "HTML must not reference external stylesheets"
    );
}

// ---------------------------------------------------------------------------
// Edge cases
// ---------------------------------------------------------------------------

#[test]
fn empty_report_lcov_is_valid_empty() {
    let report = CoverageReport {
        files: vec![],
        mode: None,
        path_used: None,
        at: None,
    };
    let lcov = to_lcov(&report);
    // Empty report -> empty string (no records).
    assert!(
        lcov.is_empty(),
        "empty report should produce empty lcov output"
    );
}

#[test]
fn empty_report_cobertura_is_valid_xml() {
    let report = CoverageReport {
        files: vec![],
        mode: None,
        path_used: None,
        at: None,
    };
    let xml = to_cobertura(&report);
    assert!(xml.contains("<?xml"), "must have XML declaration");
    assert!(xml.contains("<coverage "), "must have <coverage> element");
    assert!(xml.contains("</coverage>"), "must close <coverage>");
    // line-rate should be 0.0000 for empty.
    assert!(
        xml.contains("line-rate=\"0.0000\""),
        "empty report line-rate should be 0.0000"
    );
}

#[test]
fn empty_report_coveralls_is_valid_json() {
    let report = CoverageReport {
        files: vec![],
        mode: None,
        path_used: None,
        at: None,
    };
    let json_str = to_coveralls(&report);
    let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
    assert_eq!(
        parsed["source_files"].as_array().unwrap().len(),
        0,
        "empty report should produce empty source_files array"
    );
}

#[test]
fn empty_report_html_is_valid() {
    let report = CoverageReport {
        files: vec![],
        mode: None,
        path_used: None,
        at: None,
    };
    let html = to_html(&report);
    assert!(html.contains("</html>"), "must produce valid HTML");
    assert!(html.contains("<tbody>"), "must have tbody");
}

#[test]
fn empty_fixture_renders_all_formats() {
    // The empty fixture has no modules/bumps: 0 instrumented lines.
    let data = load_cover_data("empty");
    let report = CoverageReport::from_cover_data(&data);
    assert!(
        report.files.is_empty(),
        "empty fixture should produce 0 files"
    );

    let lcov = to_lcov(&report);
    assert!(lcov.is_empty());

    let xml = to_cobertura(&report);
    serde_json::from_str::<serde_json::Value>(&to_coveralls(&report))
        .expect("empty Coveralls must parse");
    assert!(xml.contains("</coverage>"));

    let html = to_html(&report);
    assert!(html.contains("</html>"));
}

#[test]
fn large_count_does_not_overflow() {
    use rizer_cover::{Bump, CoverData, CoverItem};
    let module = atom("bigmod");
    let items = vec![
        CoverItem::FileDecl {
            module: module.clone(),
            source_path: "big.erl".to_string(),
        },
        CoverItem::Bump(Bump {
            module: module.clone(),
            function: atom("f"),
            arity: 0,
            clause: 1,
            line: 1,
            count: u64::MAX,
        }),
    ];
    let data = CoverData::from_items(items);
    let report = CoverageReport::from_cover_data(&data);
    let lcov = to_lcov(&report);
    assert!(
        lcov.contains(&format!("DA:1,{}", u64::MAX)),
        "large count should appear verbatim in DA line"
    );
    let xml = to_cobertura(&report);
    assert!(xml.contains("</coverage>"));
}

#[test]
fn xml_special_chars_in_filename_are_escaped() {
    use rizer_cover::{Bump, CoverData, CoverItem};
    let module = atom("escmod");
    let special_path = r#"path/with <tag> & "quotes" and 'apos'.erl"#;
    let items = vec![
        CoverItem::FileDecl {
            module: module.clone(),
            source_path: special_path.to_string(),
        },
        CoverItem::Bump(Bump {
            module: module.clone(),
            function: atom("f"),
            arity: 0,
            clause: 1,
            line: 1,
            count: 1,
        }),
    ];
    let data = CoverData::from_items(items);
    let report = CoverageReport::from_cover_data(&data);

    let xml = to_cobertura(&report);
    // The raw special characters must not appear unescaped in attributes.
    assert!(
        !xml.contains(r#"filename="path/with <tag>"#),
        "< must be escaped"
    );
    assert!(xml.contains("&lt;tag&gt;"), "< and > must be &lt; &gt;");
    assert!(xml.contains("&amp;"), "& must be &amp;");
    assert!(xml.contains("&quot;"), "\" must be &quot;");
    assert!(xml.contains("&apos;"), "' must be &apos;");

    let html = to_html(&report);
    assert!(!html.contains("<tag>"), "< must be escaped in HTML");
    assert!(html.contains("&lt;tag&gt;"), "< must be &lt; in HTML");
}

// ---------------------------------------------------------------------------
// Snapshot adapter unit tests
// ---------------------------------------------------------------------------

fn make_snapshot(mode: CoverageMode, modules: Vec<ModuleCoverage>) -> CoverageSnapshot {
    CoverageSnapshot {
        modules,
        mode,
        path_used: CoverPath::FormPatch,
        at: std::time::Instant::now(),
    }
}

#[test]
fn snapshot_function_mode_uses_clause_hit_as_count() {
    // Function mode: no line_coverage, clauses carry hit=true/false only.
    let snap = make_snapshot(
        CoverageMode::Function,
        vec![ModuleCoverage {
            module: atom("mymod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("f"),
                arity: 1,
                hit: None,
                call_count: None,
                clauses: vec![
                    ClauseCoverage {
                        clause_index: 0,
                        hit: true,
                        call_count: None,
                    },
                    ClauseCoverage {
                        clause_index: 1,
                        hit: false,
                        call_count: None,
                    },
                ],
                line_coverage: vec![],
                branch_coverage: vec![],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    assert_eq!(report.files.len(), 1);
    let file = &report.files[0];

    // No line data -> lines is empty.
    assert!(file.lines.is_empty(), "function mode: no line data");

    // Function count: 1 hit clause + 0 miss = 1.
    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].count, 1);
    assert_eq!(file.functions[0].name.as_str(), "f");
    assert_eq!(file.functions[0].arity, 1);
    // Line is 0 (no line data in function mode).
    assert_eq!(file.functions[0].line, 0);
}

#[test]
fn snapshot_function_counters_mode_uses_call_count() {
    // FunctionCounters mode: clauses carry call_count.
    let snap = make_snapshot(
        CoverageMode::FunctionCounters,
        vec![ModuleCoverage {
            module: atom("mymod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("g"),
                arity: 2,
                hit: None,
                call_count: None,
                clauses: vec![
                    ClauseCoverage {
                        clause_index: 0,
                        hit: true,
                        call_count: Some(42),
                    },
                    ClauseCoverage {
                        clause_index: 1,
                        hit: false,
                        call_count: Some(0),
                    },
                ],
                line_coverage: vec![],
                branch_coverage: vec![],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let file = &report.files[0];
    // Function count: 42 + 0 = 42.
    assert_eq!(file.functions[0].count, 42);
}

#[test]
fn snapshot_line_mode_hit_maps_to_1() {
    // Line mode: no call_count, hit=true/false -> 1/0.
    let snap = make_snapshot(
        CoverageMode::Line,
        vec![ModuleCoverage {
            module: atom("linemod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("h"),
                arity: 0,
                hit: None,
                call_count: None,
                clauses: vec![ClauseCoverage {
                    clause_index: 0,
                    hit: true,
                    call_count: None,
                }],
                line_coverage: vec![
                    LineCoverage {
                        line: 10,
                        hit: true,
                        call_count: None,
                    },
                    LineCoverage {
                        line: 12,
                        hit: false,
                        call_count: None,
                    },
                ],
                branch_coverage: vec![],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let file = &report.files[0];
    assert_eq!(file.lines.len(), 2);

    let line10 = file.lines.iter().find(|l| l.line == 10).unwrap();
    assert_eq!(line10.count, 1, "hit=true, no call_count -> count=1");

    let line12 = file.lines.iter().find(|l| l.line == 12).unwrap();
    assert_eq!(line12.count, 0, "hit=false, no call_count -> count=0");
}

#[test]
fn snapshot_line_counters_mode_uses_call_count() {
    // LineCounters mode: call_count present -> use it directly.
    let snap = make_snapshot(
        CoverageMode::LineCounters,
        vec![ModuleCoverage {
            module: atom("ctrmod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("k"),
                arity: 1,
                hit: None,
                call_count: None,
                clauses: vec![ClauseCoverage {
                    clause_index: 0,
                    hit: true,
                    call_count: Some(99),
                }],
                line_coverage: vec![LineCoverage {
                    line: 5,
                    hit: true,
                    call_count: Some(99),
                }],
                branch_coverage: vec![],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let file = &report.files[0];
    let line5 = file.lines.iter().find(|l| l.line == 5).unwrap();
    assert_eq!(line5.count, 99, "call_count present -> use that value");
}

#[test]
fn snapshot_from_snapshot_uses_module_name_as_filename() {
    let snap = make_snapshot(
        CoverageMode::Function,
        vec![ModuleCoverage {
            module: atom("my_app"),
            file: None,
            functions: vec![],
        }],
    );
    let report = CoverageReport::from_snapshot(&snap);
    assert_eq!(report.files[0].name, "my_app");
}

#[test]
fn snapshot_with_paths_uses_supplied_path() {
    let snap = make_snapshot(
        CoverageMode::Function,
        vec![ModuleCoverage {
            module: atom("my_app"),
            file: None,
            functions: vec![],
        }],
    );
    let mut paths = BTreeMap::new();
    paths.insert(atom("my_app"), "src/my_app.erl".to_string());
    let report = CoverageReport::from_snapshot_with_paths(&snap, &paths);
    assert_eq!(report.files[0].name, "src/my_app.erl");
}

#[test]
fn snapshot_with_paths_falls_back_to_module_name_for_missing_entry() {
    let snap = make_snapshot(
        CoverageMode::Function,
        vec![ModuleCoverage {
            module: atom("unknown_mod"),
            file: None,
            functions: vec![],
        }],
    );
    let paths = BTreeMap::new(); // empty map
    let report = CoverageReport::from_snapshot_with_paths(&snap, &paths);
    assert_eq!(report.files[0].name, "unknown_mod");
}

#[test]
fn snapshot_branch_mode_maps_branch_label_to_block_branch() {
    // Branch mode: BranchCoverage with BranchLabel::Clause { index, total }.
    // node_line=10, index=0: block=0, branch=0.
    // node_line=10, index=1: block=0, branch=1.
    let snap = make_snapshot(
        CoverageMode::Branch,
        vec![ModuleCoverage {
            module: atom("branchmod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("p"),
                arity: 1,
                hit: None,
                call_count: None,
                clauses: vec![ClauseCoverage {
                    clause_index: 0,
                    hit: true,
                    call_count: None,
                }],
                line_coverage: vec![],
                branch_coverage: vec![
                    BranchCoverage {
                        node_line: 10,
                        label: BranchLabel::Clause { index: 0, total: 2 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: true,
                        call_count: Some(3),
                    },
                    BranchCoverage {
                        node_line: 10,
                        label: BranchLabel::Clause { index: 1, total: 2 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: false,
                        call_count: Some(0),
                    },
                ],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let file = &report.files[0];
    assert_eq!(file.branches.len(), 2);

    let b0 = &file.branches[0];
    assert_eq!(b0.line, 10);
    assert_eq!(b0.block, 0);
    assert_eq!(b0.branch, 0); // arm index 0
    assert_eq!(b0.taken, 3); // call_count present -> use it

    let b1 = &file.branches[1];
    assert_eq!(b1.line, 10);
    assert_eq!(b1.block, 0); // same node -> same block
    assert_eq!(b1.branch, 1); // arm index 1
    assert_eq!(b1.taken, 0); // call_count=0
}

#[test]
fn cobertura_branch_line_gets_condition_coverage() {
    // A branch-mode snapshot with line coverage on the branch node line:
    // line 10 has two arms, one taken -> branch="true" condition-coverage
    // "50% (1/2)"; a non-branch line (11) -> branch="false", no condition.
    let snap = make_snapshot(
        CoverageMode::Branch,
        vec![ModuleCoverage {
            module: atom("brmod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("p"),
                arity: 1,
                hit: None,
                call_count: None,
                clauses: vec![],
                line_coverage: vec![
                    LineCoverage {
                        line: 10,
                        hit: true,
                        call_count: Some(5),
                    },
                    LineCoverage {
                        line: 11,
                        hit: true,
                        call_count: Some(5),
                    },
                ],
                branch_coverage: vec![
                    BranchCoverage {
                        node_line: 10,
                        label: BranchLabel::Clause { index: 0, total: 2 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: true,
                        call_count: Some(3),
                    },
                    BranchCoverage {
                        node_line: 10,
                        label: BranchLabel::Clause { index: 1, total: 2 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: false,
                        call_count: Some(0),
                    },
                ],
            }],
        }],
    );
    let report = CoverageReport::from_snapshot(&snap);
    let xml = to_cobertura(&report);
    assert!(
        xml.contains(
            "<line number=\"10\" hits=\"5\" branch=\"true\" condition-coverage=\"50% (1/2)\"/>"
        ),
        "branch line 10 missing condition-coverage:\n{xml}"
    );
    assert!(
        xml.contains("<line number=\"11\" hits=\"5\" branch=\"false\"/>"),
        "non-branch line 11 should be branch=\"false\":\n{xml}"
    );
    // Top-level branch totals reflect the one-of-two covered arm.
    assert!(
        xml.contains("branches-covered=\"1\" branches-valid=\"2\""),
        "branch totals wrong:\n{xml}"
    );
}

#[test]
fn snapshot_branch_hit_without_call_count_maps_to_1_or_0() {
    let snap = make_snapshot(
        CoverageMode::Branch,
        vec![ModuleCoverage {
            module: atom("bhmod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("q"),
                arity: 0,
                hit: None,
                call_count: None,
                clauses: vec![ClauseCoverage {
                    clause_index: 0,
                    hit: true,
                    call_count: None,
                }],
                line_coverage: vec![],
                branch_coverage: vec![
                    BranchCoverage {
                        node_line: 5,
                        label: BranchLabel::Clause { index: 0, total: 2 },
                        branch_kind: BranchKind::If,
                        generated: false,
                        hit: true,
                        call_count: None, // no counter -> 1 for hit
                    },
                    BranchCoverage {
                        node_line: 5,
                        label: BranchLabel::Clause { index: 1, total: 2 },
                        branch_kind: BranchKind::If,
                        generated: false,
                        hit: false,
                        call_count: None, // no counter -> 0 for miss
                    },
                ],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let file = &report.files[0];
    assert_eq!(file.branches[0].taken, 1, "hit=true, no call_count -> 1");
    assert_eq!(file.branches[1].taken, 0, "hit=false, no call_count -> 0");
}

// ---------------------------------------------------------------------------
// F-0002: BranchLabel::Clause.total round-trips through BranchCount
// ---------------------------------------------------------------------------

#[test]
fn branch_count_total_round_trips_from_clause_label() {
    // A BranchLabel::Clause { index: 0, total: 3 } must produce a BranchCount
    // with total == 3. This exercises the fix for the previously-dropped `total`
    // field from the destructure in from_snapshot_impl.
    let snap = make_snapshot(
        CoverageMode::Branch,
        vec![ModuleCoverage {
            module: atom("tmod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("t"),
                arity: 0,
                hit: None,
                call_count: None,
                clauses: vec![ClauseCoverage {
                    clause_index: 0,
                    hit: true,
                    call_count: None,
                }],
                line_coverage: vec![],
                branch_coverage: vec![
                    BranchCoverage {
                        node_line: 20,
                        label: BranchLabel::Clause { index: 0, total: 3 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: true,
                        call_count: Some(5),
                    },
                    BranchCoverage {
                        node_line: 20,
                        label: BranchLabel::Clause { index: 1, total: 3 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: false,
                        call_count: Some(0),
                    },
                    BranchCoverage {
                        node_line: 20,
                        label: BranchLabel::Clause { index: 2, total: 3 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: false,
                        call_count: Some(0),
                    },
                ],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let file = &report.files[0];
    assert_eq!(file.branches.len(), 3);
    // Every arm must carry total == 3.
    for bc in &file.branches {
        assert_eq!(
            bc.total, 3,
            "total must round-trip from BranchLabel::Clause"
        );
    }
}

#[test]
fn cobertura_uses_total_from_branch_count_as_denominator() {
    // total=3 from BranchLabel must appear as the denominator in
    // condition-coverage, not the arm-count of 3 encountered arms (which
    // would give the same number here, but the point is the source).
    // Verify by checking that only 1-of-3 is covered.
    let snap = make_snapshot(
        CoverageMode::Branch,
        vec![ModuleCoverage {
            module: atom("dmod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("d"),
                arity: 0,
                hit: None,
                call_count: None,
                clauses: vec![ClauseCoverage {
                    clause_index: 0,
                    hit: true,
                    call_count: None,
                }],
                line_coverage: vec![LineCoverage {
                    line: 30,
                    hit: true,
                    call_count: Some(1),
                }],
                branch_coverage: vec![
                    BranchCoverage {
                        node_line: 30,
                        label: BranchLabel::Clause { index: 0, total: 3 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: true,
                        call_count: Some(1),
                    },
                    BranchCoverage {
                        node_line: 30,
                        label: BranchLabel::Clause { index: 1, total: 3 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: false,
                        call_count: Some(0),
                    },
                    BranchCoverage {
                        node_line: 30,
                        label: BranchLabel::Clause { index: 2, total: 3 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: false,
                        call_count: Some(0),
                    },
                ],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let xml = to_cobertura(&report);
    // 1-of-3 covered -> 33%.
    assert!(
        xml.contains("condition-coverage=\"33% (1/3)\""),
        "cobertura condition-coverage must use total from BranchLabel:\n{xml}"
    );
}

// ---------------------------------------------------------------------------
// F-0004: CoverageSnapshot metadata (mode, path_used, at) round-trips
// ---------------------------------------------------------------------------

#[test]
fn snapshot_module_file_populates_filecoverage_name_without_paths_map() {
    // When ModuleCoverage.file is Some, from_snapshot (no paths map) must
    // use it for FileCoverage.name rather than synthesising <module>.erl.
    // Precedence: caller-supplied paths > module.file > <module>.erl.
    let snap = make_snapshot(
        CoverageMode::Function,
        vec![ModuleCoverage {
            module: atom("mymod"),
            file: Some("src/foo.erl".to_string()),
            functions: vec![FunctionCoverage {
                function: atom("f"),
                arity: 0,
                hit: Some(true),
                call_count: None,
                clauses: vec![],
                line_coverage: vec![],
                branch_coverage: vec![],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    assert_eq!(report.files.len(), 1);
    assert_eq!(
        report.files[0].name, "src/foo.erl",
        "ModuleCoverage.file must populate FileCoverage.name when paths map absent"
    );
}

#[test]
fn snapshot_paths_map_overrides_module_file_when_both_present() {
    // Precedence sanity: an explicit paths-map entry wins over ModuleCoverage.file.
    let snap = make_snapshot(
        CoverageMode::Function,
        vec![ModuleCoverage {
            module: atom("mymod"),
            file: Some("src/wrong.erl".to_string()),
            functions: vec![FunctionCoverage {
                function: atom("f"),
                arity: 0,
                hit: Some(true),
                call_count: None,
                clauses: vec![],
                line_coverage: vec![],
                branch_coverage: vec![],
            }],
        }],
    );

    let mut paths = std::collections::BTreeMap::new();
    paths.insert(atom("mymod"), "src/right.erl".to_string());
    let report = CoverageReport::from_snapshot_with_paths(&snap, &paths);
    assert_eq!(report.files.len(), 1);
    assert_eq!(
        report.files[0].name, "src/right.erl",
        "caller-supplied paths map must win over ModuleCoverage.file"
    );
}

#[test]
fn snapshot_metadata_round_trips_into_coverage_report() {
    // A snapshot with mode=Branch, path_used=FormPatch, and a known `at`
    // must have those values present in the report returned by from_snapshot.
    let before = std::time::Instant::now();
    let snap = CoverageSnapshot {
        modules: vec![],
        mode: CoverageMode::Branch,
        path_used: CoverPath::FormPatch,
        at: std::time::Instant::now(),
    };
    let after = std::time::Instant::now();

    let report = CoverageReport::from_snapshot(&snap);

    assert_eq!(
        report.mode,
        Some(CoverageMode::Branch),
        "mode must round-trip"
    );
    assert_eq!(
        report.path_used,
        Some(CoverPath::FormPatch),
        "path_used must round-trip"
    );
    let at = report
        .at
        .expect("at must be Some for snapshot-sourced reports");
    assert!(
        at >= before && at <= after,
        "at must be within the snapshot creation window"
    );
}

#[test]
fn cover_data_report_has_none_metadata() {
    // The from_cover_data path has no snapshot metadata; all three fields
    // must be None.
    use rizer_cover::CoverData;
    let data = CoverData::from_items(vec![]);
    let report = CoverageReport::from_cover_data(&data);
    assert!(
        report.mode.is_none(),
        "mode must be None for coverdata reports"
    );
    assert!(
        report.path_used.is_none(),
        "path_used must be None for coverdata reports"
    );
    assert!(report.at.is_none(), "at must be None for coverdata reports");
}

// ---------------------------------------------------------------------------
// F-0003: BranchCoverage.generated and branch_kind round-trip through BranchCount
// ---------------------------------------------------------------------------

#[test]
fn branch_count_carries_generated_and_branch_kind() {
    // A synthetic snapshot with generated=true, branch_kind=Case must produce
    // a BranchCount with those fields preserved.
    let snap = make_snapshot(
        CoverageMode::Branch,
        vec![ModuleCoverage {
            module: atom("gmod"),
            file: None,
            functions: vec![FunctionCoverage {
                function: atom("g"),
                arity: 0,
                hit: None,
                call_count: None,
                clauses: vec![ClauseCoverage {
                    clause_index: 0,
                    hit: true,
                    call_count: None,
                }],
                line_coverage: vec![],
                branch_coverage: vec![
                    BranchCoverage {
                        node_line: 15,
                        label: BranchLabel::Clause { index: 0, total: 2 },
                        branch_kind: BranchKind::Case,
                        generated: false,
                        hit: true,
                        call_count: Some(2),
                    },
                    BranchCoverage {
                        node_line: 15,
                        label: BranchLabel::Clause { index: 1, total: 2 },
                        branch_kind: BranchKind::Case,
                        generated: true, // compiler-synthesised else-arm
                        hit: false,
                        call_count: Some(0),
                    },
                ],
            }],
        }],
    );

    let report = CoverageReport::from_snapshot(&snap);
    let file = &report.files[0];
    assert_eq!(file.branches.len(), 2);

    let b0 = &file.branches[0];
    assert_eq!(b0.branch_kind, BranchKind::Case);
    assert!(!b0.generated, "first arm is not generated");

    let b1 = &file.branches[1];
    assert_eq!(b1.branch_kind, BranchKind::Case);
    assert!(
        b1.generated,
        "second arm is compiler-synthesised (generated=true)"
    );
}

// ---------------------------------------------------------------------------
// F-0001: orphan bumps (no FileDecl) synthesise <module>.erl path
// ---------------------------------------------------------------------------

#[test]
fn orphan_bumps_without_file_decl_appear_in_report() {
    use rizer_cover::{Bump, CoverData, CoverItem};
    // Construct CoverData with a Bump for module `m` but NO FileDecl for it.
    let module = atom("m");
    let items = vec![CoverItem::Bump(Bump {
        module: module.clone(),
        function: atom("f"),
        arity: 1,
        clause: 1,
        line: 5,
        count: 7,
    })];
    let data = CoverData::from_items(items);
    let report = CoverageReport::from_cover_data(&data);

    // The report must include a FileCoverage for module `m`.
    assert_eq!(report.files.len(), 1, "orphan module must produce one file");
    let file = &report.files[0];

    // Path is synthesised as `m.erl` per OTP convention.
    assert_eq!(file.name, "m.erl", "synthesised path must be <module>.erl");
    assert_eq!(file.module.as_str(), "m");

    // The bump's counts must be present.
    assert_eq!(file.lines.len(), 1);
    assert_eq!(file.lines[0].line, 5);
    assert_eq!(file.lines[0].count, 7);

    assert_eq!(file.functions.len(), 1);
    assert_eq!(file.functions[0].name.as_str(), "f");
    assert_eq!(file.functions[0].arity, 1);
    assert_eq!(file.functions[0].count, 7);
}

// ---------------------------------------------------------------------------
// Multi-module independent-fact assertion
// ---------------------------------------------------------------------------

#[test]
fn multi_module_coveralls_has_two_source_files() {
    let data = load_cover_data("multi-module");
    let report = CoverageReport::from_cover_data(&data);
    let json_str = to_coveralls(&report);
    let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
    let source_files = parsed["source_files"].as_array().unwrap();
    assert_eq!(
        source_files.len(),
        2,
        "multi-module fixture should produce 2 source_files"
    );
}

#[test]
fn multi_module_worker_b_line4_is_zero() {
    // From the oracle: worker_b greet/1 clause 2 line 4 count=0.
    // That means line 4 IS instrumented but has count=0.
    // Coveralls must emit Some(0) for it (not null).
    let data = load_cover_data("multi-module");
    // Independently verify from raw data.
    let wb_line4_count: u64 = data
        .bumps()
        .filter(|b| b.module.as_str() == "worker_b" && b.line == 4)
        .map(|b| b.count)
        .sum();
    assert_eq!(
        wb_line4_count, 0,
        "test precondition: worker_b line 4 count=0"
    );

    let report = CoverageReport::from_cover_data(&data);
    let json_str = to_coveralls(&report);
    let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
    let source_files = parsed["source_files"].as_array().unwrap();

    // Find worker_b in source_files.
    let wb = source_files
        .iter()
        .find(|sf| sf["name"].as_str().is_some_and(|n| n.contains("worker_b")))
        .unwrap_or_else(|| panic!("worker_b not found in source_files"));

    let coverage = wb["coverage"].as_array().unwrap();
    // Line 4 -> index 3; must be Some(0), not null.
    let line4 = &coverage[3];
    assert!(
        !line4.is_null(),
        "worker_b line 4 is instrumented (count=0), not null"
    );
    assert_eq!(
        line4.as_u64().unwrap(),
        0,
        "worker_b line 4 count should be 0"
    );
}
