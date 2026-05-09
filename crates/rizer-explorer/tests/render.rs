//! Renderer output tests.
//!
//! Each test feeds a constructed value to a renderer function, captures
//! output to `Vec<u8>`, and asserts on the result.

// ---------------------------------------------------------------------------
// KeyValueTable
// ---------------------------------------------------------------------------

#[test]
fn kv_table_single_row() {
    use rizer_explorer::render::KeyValueTable;
    let mut t = KeyValueTable::new();
    t.push("key", "value");
    let mut out: Vec<u8> = Vec::new();
    t.render(&mut out).expect("render");
    let s = String::from_utf8(out).expect("utf8");
    assert!(s.contains("key"));
    assert!(s.contains("value"));
    assert!(s.contains(':'));
}

#[test]
fn kv_table_colon_aligned() {
    use rizer_explorer::render::KeyValueTable;
    let mut t = KeyValueTable::new();
    t.push("short", "v1");
    t.push("much_longer_key", "v2");
    let mut out: Vec<u8> = Vec::new();
    t.render(&mut out).expect("render");
    let s = String::from_utf8(out).expect("utf8");
    let lines: Vec<&str> = s.lines().collect();
    assert_eq!(lines.len(), 2);
    let col0 = lines[0].find(':').expect("colon0");
    let col1 = lines[1].find(':').expect("colon1");
    assert_eq!(col0, col1, "colon columns should match: {lines:?}");
}

#[test]
fn kv_table_empty() {
    use rizer_explorer::render::KeyValueTable;
    let t = KeyValueTable::new();
    let mut out: Vec<u8> = Vec::new();
    t.render(&mut out).expect("render empty");
    assert!(out.is_empty());
}

// ---------------------------------------------------------------------------
// Tabular
// ---------------------------------------------------------------------------

#[test]
fn tabular_header_and_one_row() {
    use rizer_explorer::render::Tabular;
    let mut t = Tabular::new(vec!["Name".into(), "Port".into()]);
    t.push_row(vec!["my_node".into(), "1234".into()]);
    let mut out: Vec<u8> = Vec::new();
    t.render(&mut out).expect("render");
    let s = String::from_utf8(out).expect("utf8");
    let lines: Vec<&str> = s.lines().collect();
    assert!(lines.len() >= 3, "header + sep + row: {s}");
    assert!(lines[0].contains("Name"));
    assert!(lines[0].contains("Port"));
    assert!(lines[1].chars().all(|c| c == '-' || c == ' '));
    assert!(lines[2].contains("my_node"));
    assert!(lines[2].contains("1234"));
}

#[test]
fn tabular_wide_rows_pad_header() {
    use rizer_explorer::render::Tabular;
    let mut t = Tabular::new(vec!["N".into()]);
    t.push_row(vec!["very_long_value_here".into()]);
    let mut out: Vec<u8> = Vec::new();
    t.render(&mut out).expect("render wide");
    let s = String::from_utf8(out).expect("utf8");
    let lines: Vec<&str> = s.lines().collect();
    // The separator should be at least as long as the data row.
    assert!(
        lines[1].trim().len() >= "very_long_value_here".len(),
        "sep should cover data width: {lines:?}"
    );
}

// ---------------------------------------------------------------------------
// format_bytes
// ---------------------------------------------------------------------------

#[test]
fn format_bytes_zero() {
    let s = rizer_explorer::render::format_bytes(0);
    assert_eq!(s, "0 bytes");
}

#[test]
fn format_bytes_exact_mib() {
    let s = rizer_explorer::render::format_bytes(1024 * 1024);
    assert!(s.starts_with("1.0 MiB"), "got: {s}");
}

#[test]
fn format_bytes_exact_gib() {
    let s = rizer_explorer::render::format_bytes(1024 * 1024 * 1024);
    assert!(s.starts_with("1.0 GiB"), "got: {s}");
}

#[test]
fn format_bytes_raw_raw() {
    let s = rizer_explorer::render::format_bytes(999);
    assert_eq!(s, "999 bytes");
}

#[test]
fn format_bytes_contains_raw_count() {
    let bytes: u64 = 2_097_152; // 2 MiB exactly
    let s = rizer_explorer::render::format_bytes(bytes);
    assert!(s.contains(&bytes.to_string()), "raw count missing: {s}");
}
