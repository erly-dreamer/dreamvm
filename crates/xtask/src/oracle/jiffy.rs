//! `gen-jiffy-oracle` subcommand: FULL regenerator for the committed jiffy
//! oracle. Drives every driveable entry's `jiffy_expr` through the real jiffy
//! NIF (built from source at the pinned tag) and authors `expected_value` from
//! the NIF's actual output; reads curated entries through verbatim.
//!
//! # Why the jiffy NIF, not stock OTP
//!
//! jiffy is NOT OTP-bundled. The pinned *reference toolchain* for this oracle is
//! therefore the real jiffy NIF built from `davisp/jiffy` at tag `2.0.1` (SHA
//! `b74c78357478237b6eae2c60df3938c71e0cee3e`) -- the same role the pinned OTP
//! plays for the OTP-bundled oracles (ADR 0008). The generator clones + builds
//! jiffy at that exact tag, so the reference output is deterministic.
//!
//! # The `jiffy_expr` harness
//!
//! Each driveable entry carries a self-contained Erlang expression `jiffy_expr`
//! that calls `jiffy:encode/1` or `jiffy:decode/1` on a literal input and
//! projects a deterministic scalar:
//!
//! - **encode** entries evaluate to the encoded JSON *binary*; the driver prints
//!   it with `~s` and the entry's `expected_value` is that raw JSON text.
//! - **decode** entries wrap the result in `dream_oracle_fmt:fmt/1`, which
//!   renders binaries as `<<B1,B2,...>>` (numeric bytes, no printable-string
//!   heuristic) and ints / floats / atoms via `~p`; the driver prints that flat
//!   string and `expected_value` is the canonical numeric term notation the
//!   consuming test parses with `parse_term_notation`.
//!
//! A single `~s` driver handles both because decode entries embed the `fmt/1`
//! call inside their own `jiffy_expr`.
//!
//! # The curated carve-outs (no `jiffy_expr`)
//!
//! Curated entries are read through verbatim. Two reasons (see the oracle TOML
//! header + each entry's `curated_reason`):
//!
//! 1. **DREAM intentionally diverges from real jiffy.** The committed value pins
//!    DREAM's behavior, not jiffy's; authoring from the NIF would change the
//!    oracle to disagree with DREAM (the ADR 0008 trap). These are the
//!    decode-object-to-map entries and the lenient-encode entries.
//! 2. **The value-only harness cannot represent a raise.** Every
//!    `expected_exception` entry is curated -- the same carve-out the ets /
//!    counters regenerators use.
//!
//! # Toolchain-less skip
//!
//! Building the NIF needs git + cc + mise/erl. When any is missing, both the
//! writing generator and the read-only verify path (the one `gen-all-oracles`
//! runs) skip gracefully -- they cannot build the reference, so they decline to
//! assert rather than producing a false failure.
//!
//! # What is preserved vs authored
//!
//! - **Authored from the jiffy NIF**: every driveable entry's `expected_value`.
//! - **Read through verbatim**: the file header, every per-entry comment block,
//!   the entry skeletons (`name` / `function` / `args` / `jiffy_expr` /
//!   `curated` / `curated_reason`), `[provenance]`, and every curated entry.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    compile_term_formatter, mise_available, mise_in_workspace, render_expected_values,
    sync_provenance_otp_version, verify_resolved_otp_version, workspace_root,
};

// ---------------------------------------------------------------------------
// Pinned jiffy version
// ---------------------------------------------------------------------------

/// The jiffy git tag this generator clones. Change deliberately (verify the
/// SHA at <https://github.com/davisp/jiffy/releases>, regenerate, review the
/// diff).
///
/// Tag 2.0.1 SHA: b74c78357478237b6eae2c60df3938c71e0cee3e
const JIFFY_PINNED_TAG: &str = "2.0.1";

/// The committed jiffy oracle path, relative to the workspace root.
const JIFFY_ORACLE_REL: &str = "crates/dreamvm-bif-stdlib/tests/oracles/jiffy_oracle.toml";

// ---------------------------------------------------------------------------
// Parsed entry model
// ---------------------------------------------------------------------------

/// A parsed oracle entry (the fields the generator needs to drive the NIF +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct JiffyEntry {
    name: String,
    /// The canonical jiffy expression: calls the BIF under test on a literal and
    /// projects a deterministic scalar. `None` for curated entries (no
    /// `jiffy_expr` field in the TOML).
    jiffy_expr: Option<String>,
}

impl JiffyEntry {
    /// True if this entry has no `jiffy_expr` (curated; read through verbatim).
    fn curated(&self) -> bool {
        self.jiffy_expr.is_none()
    }
}

/// The whole committed oracle, used only to enumerate entries for the NIF drive.
struct JiffyFile {
    entries: Vec<JiffyEntry>,
}

/// Parse the committed oracle's `[[entries]]` into the fields the generator
/// needs. A malformed entry is a hard error (the committed file is the
/// generator's own input).
fn parse_entries(committed: &str) -> Result<JiffyFile, String> {
    let value: toml::Value =
        toml::from_str(committed).map_err(|e| format!("parsing committed jiffy oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed jiffy oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or("entry missing string field \"name\"")?;
        let jiffy_expr = raw
            .get("jiffy_expr")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        // A curated entry must justify itself; a driveable entry must not also
        // claim to be curated. Catch a malformed committed file early.
        let has_curated_flag = raw
            .get("curated")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if jiffy_expr.is_some() && has_curated_flag {
            return Err(format!(
                "entry {name:?}: has both jiffy_expr and curated = true -- an entry is either \
                 driveable (jiffy_expr) or curated, not both"
            ));
        }
        if jiffy_expr.is_none() && !has_curated_flag {
            return Err(format!(
                "entry {name:?}: has neither jiffy_expr nor curated = true -- every entry must \
                 be driveable or explicitly curated (ADR 0008)"
            ));
        }
        entries.push(JiffyEntry { name, jiffy_expr });
    }
    Ok(JiffyFile { entries })
}

// ---------------------------------------------------------------------------
// Build prerequisites
// ---------------------------------------------------------------------------

/// Check that `cc` (a C compiler) is on PATH.
fn cc_available() -> bool {
    Command::new("cc")
        .args(["--version"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Check that `git` is on PATH.
fn git_available() -> bool {
    Command::new("git")
        .args(["--version"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// True if the full NIF-build toolchain (git + cc + mise/erl) is available.
fn toolchain_available(workspace_root: &Path) -> bool {
    git_available() && cc_available() && mise_available(workspace_root)
}

// ---------------------------------------------------------------------------
// NIF build steps
// ---------------------------------------------------------------------------

/// Clone jiffy from GitHub at the pinned tag into `dest` (idempotent: a no-op if
/// the tree already exists, so repeated runs reuse the cached checkout).
fn clone_jiffy(dest: &Path) -> Result<(), String> {
    if dest.exists() {
        return Ok(());
    }
    let status = Command::new("git")
        .args([
            "clone",
            "--branch",
            JIFFY_PINNED_TAG,
            "--depth=1",
            "--quiet",
            "https://github.com/davisp/jiffy.git",
            dest.to_str().unwrap_or("?"),
        ])
        .status()
        .map_err(|e| format!("spawning git clone: {e}"))?;
    if !status.success() {
        return Err(format!(
            "git clone davisp/jiffy@{JIFFY_PINNED_TAG} failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

/// Compile the jiffy NIF `.so` from the unity build (`jiffy.c` includes all
/// other `.c` files). Returns the path to the compiled `.so`.
fn compile_jiffy_nif(jiffy_src: &Path, erl_include: &Path, priv_dir: &Path) -> Result<(), String> {
    let jiffy_c = jiffy_src.join("c_src").join("jiffy.c");
    let erl_nif_h = erl_include.join("erl_nif.h");
    let so_path = priv_dir.join("jiffy.so");

    let is_newer = |out: &Path, src: &Path| -> bool {
        let Ok(out_meta) = std::fs::metadata(out) else {
            return false;
        };
        let Ok(src_meta) = std::fs::metadata(src) else {
            return false;
        };
        let (Ok(out_mtime), Ok(src_mtime)) = (out_meta.modified(), src_meta.modified()) else {
            return false;
        };
        out_mtime >= src_mtime
    };

    if is_newer(&so_path, &jiffy_c) && is_newer(&so_path, &erl_nif_h) {
        return Ok(());
    }

    let status = Command::new("cc")
        .args([
            "-O2",
            "-fPIC",
            "-shared",
            &format!("-I{}", erl_include.display()),
            &format!("-I{}", jiffy_src.join("c_src").display()),
            &format!("-I{}", jiffy_src.join("c_src").join("ryu").display()),
            jiffy_c.to_str().unwrap_or("?"),
            "-o",
            so_path.to_str().unwrap_or("?"),
        ])
        .status()
        .map_err(|e| format!("spawning cc for jiffy NIF: {e}"))?;
    if !status.success() {
        return Err(format!(
            "cc jiffy.c failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

/// Compile the jiffy Erlang modules into `ebin_dir`.
fn compile_jiffy_erl(
    workspace_root: &Path,
    jiffy_src: &Path,
    ebin_dir: &Path,
) -> Result<(), String> {
    let jiffy_beam = ebin_dir.join("jiffy.beam");
    let jiffy_utf8_beam = ebin_dir.join("jiffy_utf8.beam");
    let jiffy_erl = jiffy_src.join("src").join("jiffy.erl");
    let jiffy_utf8_erl = jiffy_src.join("src").join("jiffy_utf8.erl");

    let is_newer = |out: &Path, src: &Path| -> bool {
        let Ok(out_meta) = std::fs::metadata(out) else {
            return false;
        };
        let Ok(src_meta) = std::fs::metadata(src) else {
            return false;
        };
        let (Ok(out_mtime), Ok(src_mtime)) = (out_meta.modified(), src_meta.modified()) else {
            return false;
        };
        out_mtime >= src_mtime
    };

    if is_newer(&jiffy_beam, &jiffy_erl) && is_newer(&jiffy_utf8_beam, &jiffy_utf8_erl) {
        return Ok(());
    }

    let status = mise_in_workspace(workspace_root)
        .args([
            "exec",
            "--",
            "erlc",
            "-o",
            ebin_dir.to_str().unwrap_or("?"),
            jiffy_erl.to_str().unwrap_or("?"),
            jiffy_utf8_erl.to_str().unwrap_or("?"),
        ])
        .status()
        .map_err(|e| format!("spawning erlc for jiffy: {e}"))?;
    if !status.success() {
        return Err(format!(
            "erlc jiffy failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

/// Resolve `code:root_dir()` for the pinned OTP via `mise exec -- erl`.
fn erlang_root_dir(workspace_root: &Path) -> Result<String, String> {
    let out = mise_in_workspace(workspace_root)
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [code:root_dir()]), halt(0).",
        ])
        .output()
        .map_err(|e| format!("spawning erl to find root dir: {e}"))?;
    if !out.status.success() {
        return Err("erl -noshell for root_dir failed".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Build the jiffy NIF + Erlang modules at the pinned tag into a cached temp
/// tree and return the `ebin` dir to put on the code path. The NIF `.so` lands
/// in the sibling `priv/` dir (where jiffy's `on_load` looks for it).
fn build_jiffy(workspace_root: &Path, erl_include: &Path) -> Result<PathBuf, String> {
    let tmp = std::env::temp_dir().join(format!("dream-jiffy-oracle-build-{JIFFY_PINNED_TAG}"));
    let jiffy_src = tmp.join("jiffy-src");
    clone_jiffy(&jiffy_src)?;

    let priv_dir = tmp.join("jiffy").join("priv");
    std::fs::create_dir_all(&priv_dir)
        .map_err(|e| format!("creating {}: {e}", priv_dir.display()))?;
    compile_jiffy_nif(&jiffy_src, erl_include, &priv_dir)?;

    let ebin_dir = tmp.join("jiffy").join("ebin");
    std::fs::create_dir_all(&ebin_dir)
        .map_err(|e| format!("creating {}: {e}", ebin_dir.display()))?;
    compile_jiffy_erl(workspace_root, &jiffy_src, &ebin_dir)?;

    Ok(ebin_dir)
}

// ---------------------------------------------------------------------------
// Drive the NIF + render the TOML
// ---------------------------------------------------------------------------

/// Drive every driveable entry's `jiffy_expr` through a single `erl -noshell`
/// program (jiffy ebin + the oracle formatter on the code path) and record the
/// NIF's output keyed by the entry's *position* in the full entry list.
/// Positional keying keeps the renderer in lock-step and is robust to duplicate
/// `name` values.
fn drive_entries(
    workspace_root: &Path,
    jiffy_ebin: &Path,
    fmt_dir: &Path,
    parsed: &JiffyFile,
) -> Result<std::collections::HashMap<usize, String>, String> {
    // Capture with `~ts` (not `~s`): `~s` treats a binary as latin1 chardata,
    // so on the default unicode device it transcodes high bytes (treating them
    // as latin1 code points and re-encoding to UTF-8), which double-encodes
    // non-ASCII JSON output (e.g. `<<"café"/utf8>>` -> `"cafÃ©"`) depending on
    // host locale. `~ts` treats the binary as UTF-8 and writes its bytes
    // verbatim, so the capture is host- and locale-independent. (For an
    // arbitrary non-UTF-8 binary, a `~w` byte-list would be the escape hatch;
    // jiffy output is JSON text, so `~ts` covers every entry.)
    let mut prog = String::new();
    for (idx, e) in parsed.entries.iter().enumerate() {
        if e.curated() {
            continue;
        }
        let expr = e.jiffy_expr.as_deref().ok_or_else(|| {
            format!(
                "entry {:?}: non-curated entry has no jiffy_expr (the harness requires a \
                 canonical jiffy expression for every driveable entry; ADR 0008)",
                e.name
            )
        })?;
        // encode exprs evaluate to a JSON binary; decode exprs to a flat fmt/1
        // string. ~ts prints both verbatim (see the note above on why ~ts, not
        // ~s). The leading index keys the capture.
        prog.push_str(&format!("io:format(\"{idx}|~ts~n\", [{expr}]), "));
    }
    prog.push_str("halt(0).");

    let out = mise_in_workspace(workspace_root)
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-pa",
            &jiffy_ebin.display().to_string(),
            "-pa",
            &fmt_dir.display().to_string(),
            "-eval",
            &prog,
        ])
        .output()
        .map_err(|e| format!("spawning erl -noshell for jiffy oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    let mut captured: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (idx_str, term) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        let idx: usize = idx_str
            .parse()
            .map_err(|_| format!("transcript line {line:?} has a non-numeric index"))?;
        captured.insert(idx, term.to_string());
    }
    Ok(captured)
}

/// Drive the pinned jiffy NIF over every driveable entry and render the oracle
/// TOML in memory. Returns `Ok(Some((toml, n)))` on success, or `Ok(None)` when
/// the NIF-build toolchain is unavailable (the caller skips gracefully). Builds
/// jiffy + spawns `erl` once but writes nothing -- both the write and verify
/// paths build on this.
fn build_jiffy_oracle_toml() -> Result<Option<(String, usize)>, String> {
    let workspace_root = workspace_root()?;
    if !toolchain_available(&workspace_root) {
        return Ok(None);
    }
    let _otp_version = verify_resolved_otp_version(&workspace_root)?;

    let oracle_path = workspace_root.join(JIFFY_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    let parsed = parse_entries(&committed)?;

    // Locate the Erlang NIF headers; some installs omit them.
    let erl_root = erlang_root_dir(&workspace_root)?;
    let erl_include = PathBuf::from(&erl_root).join("usr").join("include");
    if !erl_include.join("erl_nif.h").exists() {
        eprintln!(
            "gen-jiffy-oracle: erl_nif.h not found under {erl_root}/usr/include; \
             cannot build the jiffy NIF -- skipping"
        );
        return Ok(None);
    }

    let jiffy_ebin = build_jiffy(&workspace_root, &erl_include)?;
    let fmt_dir = compile_term_formatter(&workspace_root)?;

    let captured = drive_entries(&workspace_root, &jiffy_ebin, fmt_dir.path(), &parsed)?;
    let toml = render_expected_values(
        &committed,
        &parsed.entries,
        |e| e.name.as_str(),
        JiffyEntry::curated,
        &captured,
    )?;
    Ok(Some((toml, parsed.entries.len())))
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Regenerate the driveable subset of the jiffy oracle TOML from the pinned
/// jiffy NIF and write it. Curated entries are read through. Skips gracefully
/// (no write) when the NIF-build toolchain is unavailable.
pub fn gen_jiffy_oracle() -> Result<(), String> {
    let Some((toml, n)) = build_jiffy_oracle_toml()? else {
        eprintln!(
            "gen-jiffy-oracle: NIF-build toolchain (git + cc + mise/erl + erl_nif.h) \
             unavailable; skipping regeneration. The committed oracle is unchanged."
        );
        return Ok(());
    };

    let workspace_root = workspace_root()?;
    let otp_version = verify_resolved_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(JIFFY_ORACLE_REL);
    let stamped = sync_provenance_otp_version(&toml, &otp_version);
    std::fs::write(&oracle_path, stamped)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;

    eprintln!(
        "gen-jiffy-oracle: regenerated {} from jiffy {JIFFY_PINNED_TAG} ({n} entries)",
        oracle_path.display(),
    );
    Ok(())
}

/// Verify the committed jiffy oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned jiffy NIF and compares
/// it byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. Skips (Ok) when the NIF-build
/// toolchain is unavailable. This is the mode `gen-all-oracles` uses so the
/// aggregate sweep leaves the worktree clean (ADR 0008).
pub(crate) fn verify_jiffy_oracle() -> Result<(), String> {
    let Some((regenerated, _n)) = build_jiffy_oracle_toml()? else {
        eprintln!(
            "gen-jiffy-oracle (verify): NIF-build toolchain unavailable; skipping \
             (cannot build the jiffy reference NIF on this machine)"
        );
        return Ok(());
    };

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(JIFFY_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-jiffy-oracle (verify): {} matches jiffy {JIFFY_PINNED_TAG} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "jiffy oracle drift: regenerating from jiffy {JIFFY_PINNED_TAG} produces a file \
             that differs from the committed {}. Run `cargo xtask gen-jiffy-oracle` to refresh \
             it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}
