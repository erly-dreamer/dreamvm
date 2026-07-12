//! Build script for `dreamvm-cli`.
//!
//! Packs two build-time archives, each behind a default-on feature:
//!
//!   - `embedded-otp`: the pinned OTP `lib/` tree (`.beam` / `.app` / `.boot`),
//!     written to `$OUT_DIR/embedded_otp.zip`.
//!   - `embedded-elixir`: the pinned Elixir stdlib
//!     (`lib/{elixir,eex,ex_unit,iex,logger,mix}/ebin` + each app's `priv`),
//!     written to `$OUT_DIR/embedded_elixir.zip`.
//!   - `embedded-source`: the DREAM and erly Cargo workspaces needed by
//!     `dreamvm build`, written to `$OUT_DIR/embedded_source.zip`.
//!
//! The crate `include_bytes!`s each file so the resulting `dreamvm` binary is
//! self-contained: it boots with no OTP install on disk and no `DREAM_OTP_ROOT`
//! set, and runs `elixir`/`iex`/`mix` with no Elixir install on disk and no
//! `DREAM_ELIXIR_ROOT` set (see `src/embedded_otp.rs`, `src/embedded_elixir.rs`,
//! and the runtime wiring in `daemon_cmd.rs`). Elixir ships as a set of OTP
//! applications under the same `lib/<app>/ebin` layout, so the Elixir archive
//! reuses the OTP packer verbatim -- it differs only in source root, the
//! `mise.toml` pin it guards against, and the virtual root it is served under.
//!
//! When a feature is OFF (`--no-default-features`), this skips that read
//! entirely -- no build-time dependency, no embed -- and writes an empty
//! placeholder so `include_bytes!` still resolves.
//!
//! ## Incrementality
//!
//! Packing tens of MB is not free, so each archive is cached: it is rebuilt
//! only when the resolved source root, the build-time env that selects it, or
//! this script itself changes. A sidecar `.stamp` records the `(build-script
//! hash, root, version, licenses-mtime)` the cached zip was built from; a
//! matching stamp short-circuits the repack. The build-script hash is the key
//! that makes a change to the PACKING LOGIC self-invalidate -- edit this file
//! and the stamp no longer matches, so the zip is repacked.
//! `cargo:rerun-if-env-changed` covers the env knobs; we deliberately do NOT
//! emit a `rerun-if-changed` over the source trees' thousands of files (that
//! would re-stat the whole install every build) -- an install is immutable per
//! version, so the version stamp is the correctness key. Bump a pinned version
//! (a new root/version) and the stamp mismatch forces a repack.
//!
//! ## Version guard
//!
//! Each embedded archive MUST be the version pinned in the workspace
//! `mise.toml` (`erlang = "X.Y.Z"` / `elixir = "X.Y.Z-otp-N"`) -- a mismatched
//! stdlib would not match the differential oracle's reference. The script reads
//! that pin and fails the build loud on mismatch, so a wrong `erl`/`elixir` on
//! PATH or a stale `DREAM_EMBED_*_ROOT` cannot silently ship a wrong-version
//! binary. (mise names Elixir versions with an `-otp-<major>` suffix the
//! install's own `VERSION` file omits; the guard strips it before comparing.)

use std::io::Write;
use std::path::{Path, PathBuf};

fn main() {
    // Re-run when this script, the pins, or the license dirs change.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../mise.toml");
    println!("cargo:rerun-if-changed=../../licenses/otp");
    println!("cargo:rerun-if-changed=../../licenses/elixir");
    println!("cargo:rerun-if-env-changed=PATH");

    embed_otp();
    embed_elixir();
    embed_source();
}

/// Static description of one embedded archive (the bits that differ between the
/// OTP and Elixir packs; discovery + version reading stay per-source).
struct EmbedConfig {
    /// `$OUT_DIR`-relative zip name (`include_bytes!`'d by the runtime module).
    zip_name: &'static str,
    /// `$OUT_DIR`-relative stamp name (the incremental cache key sidecar).
    stamp_name: &'static str,
    /// In-repo `licenses/<subdir>` attribution dir, always embedded.
    license_subdir: &'static str,
    /// Human label for the size / diagnostic notes.
    kind: &'static str,
}

const OTP: EmbedConfig = EmbedConfig {
    zip_name: "embedded_otp.zip",
    stamp_name: "embedded_otp.stamp",
    license_subdir: "otp",
    kind: "embedded-otp",
};

const ELIXIR: EmbedConfig = EmbedConfig {
    zip_name: "embedded_elixir.zip",
    stamp_name: "embedded_elixir.stamp",
    license_subdir: "elixir",
    kind: "embedded-elixir",
};

/// Pack the OTP tree when `embedded-otp` is on, else write a placeholder.
fn embed_otp() {
    println!("cargo:rerun-if-env-changed=DREAM_OTP_ROOT");
    println!("cargo:rerun-if-env-changed=DREAM_EMBED_OTP_ROOT");

    if std::env::var_os("CARGO_FEATURE_EMBEDDED_OTP").is_none() {
        write_placeholder(&OTP);
        return;
    }

    let root = match discover_otp_root() {
        Some(r) => r,
        None => panic!(
            "dreamvm-cli: the `embedded-otp` feature is ON but no OTP install \
             was found at build time. Set DREAM_OTP_ROOT (or DREAM_EMBED_OTP_ROOT) \
             to an OTP install root, or ensure a working `erl` is on PATH. \
             To build without embedding OTP, pass `--no-default-features`."
        ),
    };
    let version = otp_version(&root);

    // Version guard: a wrong-OTP embed is a correctness violation, not a cache
    // miss -- it would ship a binary whose stdlib does not match the differential
    // oracle's pinned reference. A missing/unreadable pin downgrades to a warning.
    match pinned_tool_version("erlang") {
        Some(pinned) if version != pinned => panic!(
            "dreamvm-cli: embedded OTP version mismatch -- mise.toml pins \
             erlang = \"{pinned}\" but the OTP root at {root} reports \"{version}\". \
             A wrong-version embedded OTP will not match the differential oracle. \
             Point DREAM_OTP_ROOT / DREAM_EMBED_OTP_ROOT at the pinned {pinned} \
             install (run `mise install`), or bump mise.toml deliberately.",
            root = root.display()
        ),
        Some(_) => {}
        None => println!(
            "cargo:warning=embedded-otp: could not read the pinned erlang version \
             from mise.toml; skipping the version guard (embedding {version})"
        ),
    }

    write_embed(&OTP, &root, &version);
}

/// Pack the Elixir stdlib when `embedded-elixir` is on, else write a
/// placeholder. Mirrors [`embed_otp`]; Elixir's `lib/<app>/ebin` layout matches
/// OTP's, so the only differences are discovery, the version source, and the
/// pin (whose mise `-otp-<major>` suffix is stripped before comparing).
fn embed_elixir() {
    println!("cargo:rerun-if-env-changed=DREAM_ELIXIR_ROOT");
    println!("cargo:rerun-if-env-changed=DREAM_EMBED_ELIXIR_ROOT");

    if std::env::var_os("CARGO_FEATURE_EMBEDDED_ELIXIR").is_none() {
        write_placeholder(&ELIXIR);
        return;
    }

    let root = match discover_elixir_root() {
        Some(r) => r,
        None => panic!(
            "dreamvm-cli: the `embedded-elixir` feature is ON but no Elixir \
             install was found at build time. Set DREAM_ELIXIR_ROOT (or \
             DREAM_EMBED_ELIXIR_ROOT) to an Elixir install root, or ensure \
             `elixir`/`iex`/`mix` is on PATH. To build without embedding Elixir, \
             pass `--no-default-features` (or drop the `embedded-elixir` feature)."
        ),
    };
    let version = elixir_version(&root);

    match pinned_tool_version("elixir").map(|p| normalize_elixir_pin(&p)) {
        Some(pinned) if version != pinned => panic!(
            "dreamvm-cli: embedded Elixir version mismatch -- mise.toml pins \
             elixir = \"{pinned}\" (normalized) but the Elixir root at {root} \
             reports \"{version}\". A wrong-version embedded Elixir will not match \
             the differential oracle. Point DREAM_ELIXIR_ROOT / \
             DREAM_EMBED_ELIXIR_ROOT at the pinned {pinned} install (run \
             `mise install`), or bump mise.toml deliberately.",
            root = root.display()
        ),
        Some(_) => {}
        None => println!(
            "cargo:warning=embedded-elixir: could not read the pinned elixir \
             version from mise.toml; skipping the version guard (embedding {version})"
        ),
    }

    write_embed(&ELIXIR, &root, &version);
}

/// Pack the unpublished DREAM + erly workspaces used by `dreamvm build`.
///
/// The generated application points Cargo at this extracted bundle with a
/// relative path. That keeps an ejected project buildable after it is copied
/// away from the checkout where the generator binary was compiled.
fn embed_source() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let output = out_dir.join("embedded_source.zip");
    if std::env::var_os("CARGO_FEATURE_EMBEDDED_SOURCE").is_none() {
        write_if_changed(&output, &[]);
        return;
    }

    let dream_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("dreamvm-cli: cannot resolve the DREAM workspace root");
    let erly_root = dream_root
        .parent()
        .expect("DREAM workspace has a parent")
        .join("erly")
        .canonicalize()
        .unwrap_or_else(|error| {
            panic!(
                "dreamvm-cli: embedded-source requires the erly workspace beside DREAM: {} ({error})",
                dream_root.parent().unwrap().join("erly").display()
            )
        });

    let bytes = pack_source_workspaces(&dream_root, &erly_root).unwrap_or_else(|error| {
        panic!("dreamvm-cli: failed to package distributable runtime sources: {error}")
    });
    write_if_changed(&output, &bytes);
    emit_size_note("embedded-source", &output);
}

fn pack_source_workspaces(dream_root: &Path, erly_root: &Path) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        add_source_workspace(&mut zip, dream_root, "dreamvm", opts)?;
        add_source_workspace(&mut zip, erly_root, "erly", opts)?;
        zip.finish()?;
    }
    Ok(buf)
}

fn add_source_workspace<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "LICENSE",
        "NOTICE",
        "rust-toolchain.toml",
    ] {
        let path = root.join(name);
        if path.is_file() {
            add_source_file(zip, root, archive_root, &path, opts)?;
        }
    }
    for name in ["mise.toml", "licenses", "crates"] {
        let path = root.join(name);
        if path.is_dir() {
            add_source_tree(zip, root, archive_root, &path, opts)?;
        } else if path.is_file() {
            add_source_file(zip, root, archive_root, &path, opts)?;
        }
    }
    Ok(())
}

fn add_source_tree<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    dir: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    for entry in sorted_dir(dir)? {
        if entry.is_dir() {
            if is_crate_development_dir(root, &entry) {
                continue;
            }
            add_source_tree(zip, root, archive_root, &entry, opts)?;
        } else if entry.is_file()
            && entry.file_name().and_then(|name| name.to_str()) != Some("erl_crash.dump")
        {
            add_source_file(zip, root, archive_root, &entry, opts)?;
        }
    }
    Ok(())
}

/// The embedded bundle is a compilation source distribution, not a developer
/// checkout. Test suites, benches, examples, and fuzz corpora are intentionally
/// left out; normal crate sources, fixtures, licenses, and build-script inputs
/// remain.
fn is_crate_development_dir(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<_> = relative.components().collect();
    if parts.len() != 3 || parts[0].as_os_str() != "crates" {
        return false;
    }
    matches!(
        parts[2].as_os_str().to_str(),
        Some("tests" | "benches" | "examples" | "fuzz")
    )
}

fn add_source_file<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    file: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", file.display());
    let rel = file
        .strip_prefix(root)
        .expect("source file is under workspace root")
        .to_string_lossy()
        .replace('\\', "/");
    zip.start_file(format!("{archive_root}/{rel}"), opts)?;
    zip.write_all(&std::fs::read(file)?)?;
    Ok(())
}

/// Pack `root` into `cfg`'s archive, short-circuiting when the cached zip's
/// stamp still matches `(build-script hash, root, version, licenses-mtime)`.
///
/// The script-source hash makes a packing-LOGIC change self-invalidate: any
/// edit to `build.rs` changes the hash, so the stamp mismatches and forces a
/// repack even when the source root/version is unchanged. No `rerun-if-changed`
/// over the source tree.
fn write_embed(cfg: &EmbedConfig, root: &Path, version: &str) {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let zip_out = out_dir.join(cfg.zip_name);
    let stamp_out = out_dir.join(cfg.stamp_name);

    let script_hash = build_script_hash();
    let licenses_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../licenses/{}", cfg.license_subdir));
    let licenses_mtime = newest_mtime(&licenses_dir);
    let want_stamp = format!(
        "h{:016x}\n{}\n{}\n{}\n",
        script_hash,
        root.display(),
        version,
        licenses_mtime
    );
    if zip_out.is_file()
        && std::fs::read_to_string(&stamp_out).ok().as_deref() == Some(want_stamp.as_str())
    {
        emit_size_note(cfg.kind, &zip_out);
        return;
    }

    let zip_bytes = pack_tree(root, cfg.license_subdir).unwrap_or_else(|e| {
        panic!(
            "dreamvm-cli: failed to pack {} from {}: {e}",
            cfg.kind,
            root.display()
        )
    });
    std::fs::write(&zip_out, &zip_bytes).unwrap_or_else(|e| panic!("write {}: {e}", cfg.zip_name));
    std::fs::write(&stamp_out, want_stamp)
        .unwrap_or_else(|e| panic!("write {}: {e}", cfg.stamp_name));
    emit_size_note(cfg.kind, &zip_out);
}

/// Feature OFF: no build-time dependency. Write an empty placeholder so
/// `include_bytes!` still resolves at compile time (the runtime never consults
/// it -- the embed module is feature-gated).
fn write_placeholder(cfg: &EmbedConfig) {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    write_if_changed(&out_dir.join(cfg.zip_name), &[]);
    let _ = std::fs::remove_file(out_dir.join(cfg.stamp_name));
}

fn emit_size_note(kind: &str, zip: &Path) {
    if let Ok(meta) = std::fs::metadata(zip) {
        println!(
            "cargo:warning={kind}: packed archive is {:.1} MB",
            meta.len() as f64 / 1024.0 / 1024.0
        );
    }
}

/// Resolve the OTP root at build time, mirroring (a subset of) the runtime
/// `discover_otp_root` precedence: explicit env first, else query the `erl` on
/// PATH for `code:root_dir()`.
fn discover_otp_root() -> Option<PathBuf> {
    for key in ["DREAM_EMBED_OTP_ROOT", "DREAM_OTP_ROOT"] {
        if let Some(v) = std::env::var_os(key) {
            let p = PathBuf::from(v);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    // PATH `erl` -> code:root_dir().
    let out = std::process::Command::new("erl")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let root = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim().to_string());
    root.is_dir().then_some(root)
}

/// Resolve the Elixir install root (the directory containing `lib/elixir/ebin`)
/// at build time, mirroring the runtime `discover_elixir_root`: explicit env
/// first, else `elixir`/`iex`/`mix` on PATH resolved to its real path and walked
/// up two levels (`<root>/bin/elixir` -> `<root>`).
fn discover_elixir_root() -> Option<PathBuf> {
    for key in ["DREAM_EMBED_ELIXIR_ROOT", "DREAM_ELIXIR_ROOT"] {
        if let Some(v) = std::env::var_os(key) {
            let p = PathBuf::from(v);
            if p.join("lib").join("elixir").join("ebin").is_dir() {
                return Some(p);
            }
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for name in ["elixir", "iex", "mix"] {
        for dir in std::env::split_paths(&path_var) {
            let bin = dir.join(name);
            if !bin.is_file() {
                continue;
            }
            let Ok(real) = bin.canonicalize() else {
                continue;
            };
            if let Some(root) = real.parent().and_then(Path::parent)
                && root.join("lib").join("elixir").join("ebin").is_dir()
            {
                return Some(root.to_path_buf());
            }
        }
    }
    None
}

/// Read the OTP version string from the install root. Prefers the precise
/// `releases/<rel>/OTP_VERSION` (e.g. `"29.0.1"`), where `<rel>` is the release
/// directory named in `start_erl.data`'s second field; falls back to a
/// top-level `OTP_VERSION` (full-install layout), then to that second field
/// (which on a mise/kerl layout is often just the major, e.g. `"29"`), then to
/// the root basename. The precise value matters: it feeds the version guard,
/// which must compare against the full `mise.toml` pin, not the major alone.
fn otp_version(root: &Path) -> String {
    let releases = root.join("releases");
    // start_erl.data: "<erts-vsn> <release-vsn>"; the second field names the
    // release dir (and, on older layouts, is itself the version).
    let rel_field = std::fs::read_to_string(releases.join("start_erl.data"))
        .ok()
        .and_then(|d| d.split_whitespace().nth(1).map(str::to_string));
    // releases/<rel>/OTP_VERSION carries the full patch version (OTP appends a
    // trailing "**" on a patched build; strip it).
    if let Some(rel) = &rel_field
        && let Some(v) = read_version_file(&releases.join(rel).join("OTP_VERSION"))
    {
        return v;
    }
    if let Some(v) = read_version_file(&root.join("OTP_VERSION")) {
        return v;
    }
    if let Some(rel) = rel_field {
        return rel;
    }
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Read the Elixir version from `<root>/VERSION` (e.g. `"1.20.0-rc.6"`). This is
/// the value the install's own `elixir.app` carries as `vsn`, and what the mise
/// pin reduces to once its `-otp-<major>` suffix is stripped.
fn elixir_version(root: &Path) -> String {
    read_version_file(&root.join("VERSION")).unwrap_or_else(|| "unknown".to_string())
}

/// Read and normalize a version file: trim whitespace and the trailing `**`
/// patch marker (OTP's `OTP_VERSION` convention; harmless for Elixir's plain
/// `VERSION`). Returns `None` when the file is absent or empty.
fn read_version_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let v = raw.trim().trim_end_matches('*').trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// Strip a trailing `-otp-<digits>` from a mise Elixir pin so it compares to the
/// install's own `VERSION`. mise names Elixir versions `<x.y.z[-rc.N]>-otp-<N>`
/// (e.g. `1.20.0-rc.6-otp-29`); the install carries only `1.20.0-rc.6`. A pin
/// without the suffix passes through unchanged.
fn normalize_elixir_pin(pin: &str) -> String {
    if let Some(idx) = pin.rfind("-otp-") {
        let (head, tail) = pin.split_at(idx);
        let suffix = &tail["-otp-".len()..];
        if !head.is_empty() && !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            return head.to_string();
        }
    }
    pin.to_string()
}

/// Read a pinned tool version from the workspace `mise.toml` (`<key> = "X.Y.Z"`
/// under `[tools]`). Returns `None` when the file or key is absent/unreadable,
/// in which case the version guard downgrades to a warning. Simple line scan
/// rather than a TOML dep -- the pin is a flat `key = "value"` entry; a trailing
/// `# comment` is tolerated by reading the first quoted run.
fn pinned_tool_version(key: &str) -> Option<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mise.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    for line in text.lines() {
        // Require an actual `<key> = ...` assignment (not `<key>_foo = ...`).
        let Some(rest) = line.trim().strip_prefix(key) else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        // The first quoted run is the version; ignores any trailing comment.
        if let Some(v) = rest.split('"').nth(1)
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
    }
    None
}

/// A stable hash of this build script's own source bytes, folded into the
/// archive stamp so any change to the packing logic forces a repack.
/// `DefaultHasher` is not portable across toolchains, but the stamp is
/// per-`OUT_DIR` build state -- it never travels -- so a same-host hash is
/// exactly the right granularity: it only has to detect "this script changed
/// since the cached zip was packed."
fn build_script_hash() -> u64 {
    use std::hash::{Hash, Hasher};
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs");
    let bytes = std::fs::read(&path).unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Pack an OTP-shaped `lib/` tree (OTP or Elixir) into a deflate ZIP keyed by
/// path-relative-to-root.
///
/// Included:
///   - `lib/*/ebin/*`            -- every app's `.beam` + `.app` + siblings
///     (for OTP this also covers `lib/erts-*/ebin`, the preloaded sources).
///   - `lib/*/include/**`        -- `.hrl` headers (`-include_lib(...)`).
///   - `lib/*/priv/**`           -- app data read via `code:priv_dir(App)`,
///     EXCLUDING native NIF libs.
///   - `releases/*/*.boot|.script` + `bin/*.boot` -- named-boot scripts (OTP
///     only; Elixir ships none, so these dirs are simply absent).
///   - `LICENSE*` / `NOTICE*`    -- the install's own license/attribution.
///   - in-repo `licenses/<subdir>/` -- the Apache-2.0 attribution that travels
///     with the bundle even from a mise/kerl layout with no top-level LICENSE.
fn pack_tree(root: &Path, license_subdir: &str) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        // Per app, pack ebin/* (flat) + include/** + priv/** (recursed).
        let lib = root.join("lib");
        if lib.is_dir() {
            for app in sorted_dir(&lib)? {
                let ebin = app.join("ebin");
                if ebin.is_dir() {
                    for file in sorted_dir(&ebin)? {
                        if file.is_file() {
                            add_file(&mut zip, root, &file, opts)?;
                        }
                    }
                }
                for sub in ["include", "priv"] {
                    let dir = app.join(sub);
                    if dir.is_dir() {
                        add_tree(&mut zip, root, &dir, opts)?;
                    }
                }
            }
        }

        // releases/*/{*.boot,*.script}
        let releases = root.join("releases");
        if releases.is_dir() {
            for rel in sorted_dir(&releases)? {
                if !rel.is_dir() {
                    continue;
                }
                for file in sorted_dir(&rel)? {
                    if is_boot_artifact(&file) {
                        add_file(&mut zip, root, &file, opts)?;
                    }
                }
            }
        }

        // bin/*.boot
        let bin = root.join("bin");
        if bin.is_dir() {
            for file in sorted_dir(&bin)? {
                if file.extension().is_some_and(|e| e == "boot") {
                    add_file(&mut zip, root, &file, opts)?;
                }
            }
        }

        // The install's own LICENSE / NOTICE (Apache-2.0 sec.4 attribution
        // travels with the bundle when the upstream install ships it).
        for name in ["LICENSE.txt", "LICENSE", "NOTICE", "NOTICE.md"] {
            let p = root.join(name);
            if p.is_file() {
                add_file(&mut zip, root, &p, opts)?;
            }
        }

        // Always embed the in-repo attribution (`licenses/<subdir>/`) so the
        // binary carries the Apache-2.0 LICENSE + NOTICE even when the upstream
        // install root (e.g. a mise/kerl layout) ships no top-level LICENSE.
        let repo_licenses =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../licenses/{license_subdir}"));
        if repo_licenses.is_dir() {
            for file in sorted_dir(&repo_licenses)? {
                if file.is_file() {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    zip.start_file(format!("licenses/{license_subdir}/{name}"), opts)?;
                    zip.write_all(&std::fs::read(&file)?)?;
                }
            }
        }

        zip.finish()?;
    }
    Ok(buf)
}

fn is_boot_artifact(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()),
        Some("boot") | Some("script")
    )
}

/// Native NIF / linked-object extensions excluded from the embed: arch-specific
/// and out of v0.6 scope (no NIF ABI), so embedding them only bloats the blob.
fn is_native_lib(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()),
        Some("so") | Some("dll") | Some("dylib") | Some("a")
    )
}

/// Recursively add every file under `dir` to `zip` (paths relative to `root`),
/// skipping native NIF libraries. Used for `include/` and `priv/` trees.
fn add_tree<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    dir: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    for entry in sorted_dir(dir)? {
        if entry.is_dir() {
            add_tree(zip, root, &entry, opts)?;
        } else if entry.is_file() && !is_native_lib(&entry) {
            add_file(zip, root, &entry, opts)?;
        }
    }
    Ok(())
}

/// Add `file` to `zip` under its path relative to `root` (forward slashes).
fn add_file<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    file: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    let rel = file
        .strip_prefix(root)
        .expect("file is under root")
        .to_string_lossy()
        .replace('\\', "/");
    let bytes = std::fs::read(file)?;
    zip.start_file(rel, opts)?;
    zip.write_all(&bytes)?;
    Ok(())
}

/// The newest file mtime (as nanos since the epoch) under `dir`, or `0` when
/// the directory is absent/empty. A cheap cache key for the small licenses dir.
fn newest_mtime(dir: &Path) -> u128 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter_map(|m| m.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .max()
        .unwrap_or(0)
}

/// Directory entries as paths, sorted for a deterministic archive layout.
fn sorted_dir(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    v.sort();
    Ok(v)
}

/// Write `bytes` to `path` only if the content differs, to avoid touching the
/// file's mtime (and thus a needless `include_bytes!` recompile) when nothing
/// changed.
fn write_if_changed(path: &Path, bytes: &[u8]) {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return;
    }
    std::fs::write(path, bytes).expect("write build output");
}
