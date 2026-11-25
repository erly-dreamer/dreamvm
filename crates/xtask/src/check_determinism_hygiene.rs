//! `cargo xtask check-determinism-hygiene`: mechanical guard preventing ambient
//! wall-clock reads (`Instant::now`, `SystemTime::now`) and unseeded OS randomness
//! (`RandomState`, `thread_rng`, `OsRng`) from creeping into the seven
//! `dreamvm-core-*` micro-core crates outside explicit real-time driver boundaries.

use crate::workspace::{rust_files_where, workspace_root};

const FORBIDDEN_CALLS: &[&str] = &[
    "Instant::now",
    "SystemTime::now",
    "RandomState::new",
    "thread_rng(",
    "OsRng",
];

/// Audited real-time driver, host-shutdown deadline, and bundle-stat files in
/// `dreamvm-core-*` that legitimately touch wall clocks when NOT executing a
/// `SimDriver` / `VirtualClockGuard` simulation turn.
///
/// Every entry is `(relative_path, max_allowed_hits)` so adding even ONE new
/// `Instant::now` or `SystemTime::now` call inside an allowlisted file fails
/// immediately unless audited.
const AUDITED_ALLOWLIST: &[(&str, usize)] = &[
    // `clock` real-clock fallback (`Instant::now`, `SystemTime::now`) and `EntropyRealmMode::HostOsRng` variant:
    ("crates/dreamvm-core-heap/src/lib.rs", 4),
    // `RealDriver::new()` wall-clock boot anchor:
    ("crates/dreamvm-core-exec/src/runtime.rs", 1),
    // Real-time scheduler parking, `msacc` wall sampling, and host sync deadlines:
    ("crates/dreamvm-core-actor/src/lib.rs", 1),
    ("crates/dreamvm-core-actor/src/kernel.rs", 4),
    ("crates/dreamvm-core-actor/src/homes.rs", 4),
    // Real-time `long_gc` / `msacc` sampling and `CoreVm` host shutdown timeouts:
    ("crates/dreamvm-core-exec/src/interp.rs", 2),
    ("crates/dreamvm-core-exec/src/cluster.rs", 5),
    // Off-simulation archive extraction timing:
    ("crates/dreamvm-core-code/src/bundle/embedded.rs", 4),
    ("crates/dreamvm-core-code/src/bundle/code_path.rs", 1),
    // Off-simulation host Linux `perf` `jitdump` record timestamp anchor:
    ("crates/dreamvm-core-jit/src/perf_jit.rs", 1),
    // Test-only warm-path wall-clock budget check on host validation (never runs in a simulation turn):
    (
        "crates/dreamvm-core-code/src/tests/type_table_reload_and_behaviours.rs",
        1,
    ),
];

/// Entry point for `cargo xtask check-determinism-hygiene`.
pub fn cmd_check_determinism_hygiene() -> Result<(), String> {
    let root = workspace_root()?;
    let core_dir = root.join("crates");
    let all_rs = rust_files_where(&core_dir, |_| true)?;
    let files: Vec<_> = all_rs
        .into_iter()
        .filter(|p| {
            let Ok(rel) = p.strip_prefix(&root) else {
                return false;
            };
            let mut comps = rel.components();
            let Some(c0) = comps.next().and_then(|c| c.as_os_str().to_str()) else {
                return false;
            };
            let Some(crate_name) = comps.next().and_then(|c| c.as_os_str().to_str()) else {
                return false;
            };
            let Some(sub) = comps.next().and_then(|c| c.as_os_str().to_str()) else {
                return false;
            };
            c0 == "crates" && crate_name.starts_with("dreamvm-core-") && sub == "src"
        })
        .collect();

    let mut violations: Vec<String> = Vec::new();
    let mut scanned = 0usize;

    for file in files {
        scanned += 1;
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let src = std::fs::read_to_string(&file)
            .map_err(|e| format!("failed reading {}: {e}", file.display()))?;

        let mut hits: Vec<(usize, &'static str)> = Vec::new();
        for (idx, raw_line) in src.lines().enumerate() {
            let code = strip_line_comment(raw_line);
            if code.trim().is_empty() {
                continue;
            }
            if raw_line.contains("determinism-hygiene: ok") {
                continue;
            }
            for &tok in FORBIDDEN_CALLS {
                if code.contains(tok) {
                    hits.push((idx + 1, tok));
                }
            }
        }

        if hits.is_empty() {
            continue;
        }

        let cap = AUDITED_ALLOWLIST
            .iter()
            .find(|&&(p, _)| p == rel)
            .map(|&(_, max_hits)| max_hits)
            .unwrap_or(0);

        if hits.len() > cap {
            for (line_no, tok) in &hits {
                violations.push(format!(
                    "{rel}:{line_no}: ambient nondeterminism call `{tok}` (file hits {} > audited cap {cap})",
                    hits.len()
                ));
            }
        }
    }

    if violations.is_empty() {
        eprintln!(
            "check-determinism-hygiene: ok ({scanned} dreamvm-core-*/src files scanned; 0 unapproved clock/RNG sites)"
        );
        Ok(())
    } else {
        for v in &violations {
            eprintln!("  {v}");
        }
        Err(format!(
            "check-determinism-hygiene failed with {} violation(s) in dreamvm-core-*/src",
            violations.len()
        ))
    }
}

fn strip_line_comment(line: &str) -> &str {
    match line.find("//") {
        Some(idx) => &line[..idx],
        None => line,
    }
}
