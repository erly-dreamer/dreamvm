//! Replays the committed BIF oracles of `dreamvm-bif-erlang` on DREAM.
//!
//! `tests/oracles/bif_oracle.toml` and `counters_oracle.toml` hold values that
//! `cargo xtask gen-bif-oracle` and `gen-counters-oracle` author from the pinned
//! OTP. This test runs every drivable entry, the call `apply(erlang, F, Args)` or
//! the entry's `otp_expr`, under both the pinned OTP and DREAM, formats each
//! result with the generators' own `dream_oracle_fmt`, and requires both to
//! give the committed value or exception class.
//!
//! Entries the generators read through verbatim are not drivable and are
//! counted, not run: the process BIFs whose arguments are placeholders, and the
//! counters entries without an `otp_expr`.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

const ORACLES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../dreamvm-bif-erlang/tests/oracles"
);
const FORMATTER: &str = include_str!("../../../xtask/src/oracle/dream_oracle_fmt.erl");

#[derive(serde::Deserialize)]
struct OracleFile {
    provenance: Provenance,
    entries: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Provenance {
    otp_version: String,
}

#[derive(serde::Deserialize)]
struct Entry {
    name: String,
    function: String,
    /// Term-notation arguments in the BIF oracle; a prose summary in the counters one.
    args: Option<toml::Value>,
    #[serde(default)]
    otp_expr: Option<String>,
    #[serde(default)]
    oracle_tag: Option<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
}

impl Entry {
    /// What the result line of this entry must read.
    fn expected(&self) -> String {
        match (&self.expected_value, &self.expected_exception) {
            (Some(value), None) => format!("{}|value:{value}", self.name),
            (None, Some(class)) => format!("{}|raise:{class}", self.name),
            _ => panic!(
                "oracle entry {}: expected a value or an exception",
                self.name
            ),
        }
    }
}

fn load(file: &str) -> OracleFile {
    let path = format!("{ORACLES}/{file}");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    let oracle: OracleFile = toml::from_str(&text).unwrap_or_else(|e| panic!("parse {path}: {e}"));
    assert_eq!(oracle.provenance.otp_version, "29.0.5", "{file} provenance");
    oracle
}

/// The Erlang expression an entry runs, or `None` when the generator reads the
/// entry through verbatim.
fn bif_call(entry: &Entry) -> Option<String> {
    if entry.oracle_tag.is_some() {
        return None;
    }
    let args = entry
        .args
        .as_ref()
        .and_then(toml::Value::as_array)
        .unwrap_or_else(|| panic!("bif oracle entry {}: args is a list", entry.name))
        .iter()
        .map(|arg| arg.as_str().expect("an argument in term notation"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("apply(erlang, '{}', [{args}])", entry.function))
}

/// One escript with the shared formatter that prints a `Name|value:V` or
/// `Name|raise:Class` line per entry.
fn replay_script(rows: &[(&Entry, String)]) -> String {
    let formatter: String = FORMATTER
        .lines()
        .filter(|line| !line.starts_with("-module(") && !line.starts_with("-export("))
        .map(|line| format!("{line}\n"))
        .collect();
    let calls: String = rows
        .iter()
        .map(|(entry, expr)| format!("    row(\"{}\", fun() -> {expr} end),\n", entry.name))
        .collect();
    format!(
        "#!/usr/bin/env escript\n%%! -noshell\n\
         main(_) ->\n{calls}    ok.\n\n\
         row(Name, F) ->\n\
         \x20   Line = try F() of V -> \"value:\" ++ fmt(V) catch Class:_ -> \"raise:\" ++ atom_to_list(Class) end,\n\
         \x20   io:format(\"~s|~s~n\", [Name, Line]).\n\n{formatter}"
    )
}

#[test]
fn committed_bif_and_counters_oracles_hold_on_dream() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let bif = load("bif_oracle.toml");
    let counters = load("counters_oracle.toml");

    let mut rows = Vec::new();
    let mut curated = 0;
    for entry in &bif.entries {
        match bif_call(entry) {
            Some(call) => rows.push((entry, call)),
            None => curated += 1,
        }
    }
    for entry in &counters.entries {
        match &entry.otp_expr {
            Some(expr) => rows.push((entry, expr.clone())),
            None => curated += 1,
        }
    }
    // 14 process BIFs with placeholder arguments, and 6 counters entries without
    // an `otp_expr`. A new entry must be drivable or join this count knowingly.
    assert_eq!(curated, 20, "curated oracle entries");
    let expected: Vec<String> = rows.iter().map(|(entry, _)| entry.expected()).collect();

    let script =
        support::executable_tempfile("bif-oracle-replay", ".escript", replay_script(&rows));
    let otp = result_lines(&run_otp_escript(&otp_root, &script, &[]));
    assert_eq!(
        otp, expected,
        "the committed oracle no longer matches pinned OTP; regenerate it with cargo xtask"
    );
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    support::assert_result_lines_match(
        &result_lines(&dream_out),
        &expected,
        &dream_out,
        "committed BIF and counters oracles",
    );
}
