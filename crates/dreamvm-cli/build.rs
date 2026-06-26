//! Build script for `dreamvm-cli`.
//!
//! When the `embedded-otp` feature is ON (the default), this reads the pinned
//! OTP `lib/` tree at build time, packs the `.beam` / `.app` / `.boot` set into
//! a single deflate ZIP, and writes it to `$OUT_DIR/embedded_otp.zip`. The
//! crate `include_bytes!`s that file so the resulting `dreamvm` binary is
//! self-contained: it boots with no OTP install on disk and no `DREAM_OTP_ROOT`
//! set (see `src/embedded_otp.rs` and the runtime wiring in `daemon_cmd.rs`).
//!
//! When the feature is OFF (`--no-default-features`), this skips the OTP read
//! entirely -- no build-time OTP dependency, no embed -- and writes an empty
//! placeholder so `include_bytes!` still resolves.
//!
//! ## Incrementality
//!
//! Packing ~50 MB is not free, so the archive is cached: it is rebuilt only
//! when the resolved OTP root, the build-time env that selects it, or this
//! script itself changes. A sidecar `$OUT_DIR/embedded_otp.stamp` records the
//! `(build-script hash, otp_root, otp_version, licenses-mtime)` the cached zip
//! was built from; a matching stamp short-circuits the repack. The build-script
//! hash is the key that makes a change to the PACKING LOGIC self-invalidate --
//! edit this file and the stamp no longer matches, so the zip is repacked.
//! `cargo:rerun-if-env-changed` covers the env knobs; we deliberately do NOT
//! emit a `rerun-if-changed` over the OTP tree's thousands of files (that would
//! re-stat the whole install every build) -- the OTP install is immutable per
//! version, so the version stamp is the correctness key. Bump the pinned OTP (a
//! new root/version) and the stamp mismatch forces a repack.
//!
//! ## Version guard
//!
//! The embedded OTP MUST be the version pinned in the workspace `mise.toml`
//! (`erlang = "X.Y.Z"`) -- a mismatched stdlib would not match the differential
//! oracle's reference. The script reads that pin and fails the build loud on
//! mismatch, so a wrong `erl` on PATH or a stale `DREAM_EMBED_OTP_ROOT` cannot
//! silently ship a wrong-version binary.

use std::io::Write;
use std::path::{Path, PathBuf};

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let zip_out = out_dir.join("embedded_otp.zip");
    let stamp_out = out_dir.join("embedded_otp.stamp");

    // Re-run when the OTP-selecting env changes.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../licenses/otp");
    println!("cargo:rerun-if-changed=../../mise.toml");
    println!("cargo:rerun-if-env-changed=DREAM_OTP_ROOT");
    println!("cargo:rerun-if-env-changed=DREAM_EMBED_OTP_ROOT");
    println!("cargo:rerun-if-env-changed=PATH");

    let embedding = std::env::var_os("CARGO_FEATURE_EMBEDDED_OTP").is_some();
    if !embedding {
        // Feature OFF: no build-time OTP dependency. Write an empty placeholder
        // so `include_bytes!("embedded_otp.zip")` still resolves at compile time
        // (the runtime never consults it -- the embed module is feature-gated).
        write_if_changed(&zip_out, &[]);
        let _ = std::fs::remove_file(&stamp_out);
        return;
    }

    let root = match discover_otp_root() {
        Some(r) => r,
        None => {
            // Feature ON but OTP unfindable: hard fail with actionable guidance.
            // (A silent empty embed would defeat the whole "self-contained"
            // promise and surface as "module not found" at runtime instead.)
            panic!(
                "dreamvm-cli: the `embedded-otp` feature is ON but no OTP install \
                 was found at build time. Set DREAM_OTP_ROOT (or DREAM_EMBED_OTP_ROOT) \
                 to an OTP install root, or ensure a working `erl` is on PATH. \
                 To build without embedding OTP, pass `--no-default-features`."
            );
        }
    };
    let version = otp_version(&root);

    // Version guard: a wrong-OTP embed is a correctness violation, not a cache
    // miss -- it would ship a binary whose stdlib does not match the differential
    // oracle's pinned reference. The pin lives in the workspace `mise.toml`
    // (`erlang = "X.Y.Z"`); if the discovered OTP root reports a different
    // version, fail the build LOUD rather than silently bake in the wrong one.
    // A missing/unreadable pin (or a root we cannot version) downgrades to a
    // warning -- we cannot assert against a reference we cannot read.
    match pinned_otp_version() {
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

    // Cache check: a matching stamp means the existing zip is current. The stamp
    // keys on the OTP root + version, the in-repo license dir's newest mtime
    // (so a license update repacks), AND a hash of THIS build script's source.
    // The script-source hash is what makes a packing-LOGIC change (e.g. adding
    // include/ + priv/) self-invalidate: any edit to `build.rs` changes the hash,
    // so the stamp mismatches and forces a repack even when the OTP root/version
    // is unchanged. This replaces the old hand-bumped `PACK_FORMAT_VERSION`
    // constant, which silently shipped a stale blob whenever someone changed the
    // packing set but forgot to bump it. No `rerun-if-changed` over the OTP tree.
    let script_hash = build_script_hash();
    let licenses_mtime =
        newest_mtime(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../licenses/otp"));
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
        emit_size_note(&zip_out);
        return;
    }

    let zip_bytes = pack_otp(&root).unwrap_or_else(|e| {
        panic!(
            "dreamvm-cli: failed to pack embedded OTP from {}: {e}",
            root.display()
        )
    });
    std::fs::write(&zip_out, &zip_bytes).expect("write embedded_otp.zip");
    std::fs::write(&stamp_out, want_stamp).expect("write embedded_otp.stamp");
    emit_size_note(&zip_out);
}

fn emit_size_note(zip: &Path) {
    if let Ok(meta) = std::fs::metadata(zip) {
        println!(
            "cargo:warning=embedded-otp: packed OTP archive is {:.1} MB",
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
        && let Some(v) = read_otp_version_file(&releases.join(rel).join("OTP_VERSION"))
    {
        return v;
    }
    if let Some(v) = read_otp_version_file(&root.join("OTP_VERSION")) {
        return v;
    }
    if let Some(rel) = rel_field {
        return rel;
    }
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Read and normalize an `OTP_VERSION` file: trim whitespace and the trailing
/// `**` patch marker. Returns `None` when the file is absent or empty.
fn read_otp_version_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let v = raw.trim().trim_end_matches('*').trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// Read the pinned Erlang/OTP version from the workspace `mise.toml`
/// (`erlang = "X.Y.Z"` under `[tools]`). Returns `None` when the file or key
/// is absent/unreadable, in which case the version guard downgrades to a
/// warning. Simple line scan rather than a TOML dep -- the pin is a flat
/// `key = "value"` entry; a trailing `# comment` is tolerated by reading the
/// first quoted run.
fn pinned_otp_version() -> Option<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mise.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    for line in text.lines() {
        // Require an actual `erlang = ...` assignment (not `erlang_foo = ...`).
        let Some(rest) = line.trim().strip_prefix("erlang") else {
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
/// archive stamp so any change to the packing logic forces a repack (replaces
/// the former hand-bumped `PACK_FORMAT_VERSION`). `DefaultHasher` is not
/// portable across toolchains, but the stamp is per-`OUT_DIR` build state -- it
/// never travels -- so a same-host hash is exactly the right granularity: it
/// only has to detect "this script changed since the cached zip was packed."
fn build_script_hash() -> u64 {
    use std::hash::{Hash, Hasher};
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs");
    let bytes = std::fs::read(&path).unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Pack the OTP set into a deflate ZIP keyed by path-relative-to-root.
///
/// Included:
///   - `lib/*/ebin/*`            -- every app's `.beam` + `.app` + siblings
///     (this also covers `lib/erts-*/ebin`, the preloaded module sources).
///   - `releases/*/*.boot|.script` -- named-boot scripts (`no_dot_erlang`, ...).
///   - `bin/*.boot`              -- the install-root boot copies.
///   - `LICENSE.txt` / `NOTICE*` -- OTP's own license/attribution, if present.
fn pack_otp(root: &Path) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        // Per OTP app, pack:
        //   - ebin/*        : the `.beam` + `.app` set (flat in practice).
        //   - include/**    : `.hrl` headers (`-include_lib(...)` -- epp opens
        //                     these via `code:lib_dir(App)` + `file:open`).
        //   - priv/**       : app data files read via `code:priv_dir(App)`,
        //                     EXCLUDING native NIF libs (`.so`/`.dll`/`.dylib`/
        //                     `.a`) -- NIFs are out of v0.6 scope and arch-
        //                     specific, no point embedding non-portable blobs.
        // include/ and priv/ are recursed (they can nest); ebin stays flat.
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

        // OTP LICENSE / NOTICE (Apache-2.0 sec.4 attribution travels with the
        // bundle when the upstream install ships it).
        for name in ["LICENSE.txt", "LICENSE", "NOTICE", "NOTICE.md"] {
            let p = root.join(name);
            if p.is_file() {
                add_file(&mut zip, root, &p, opts)?;
            }
        }

        // Always embed the in-repo OTP attribution (`licenses/otp/`) so the
        // binary carries the Apache-2.0 LICENSE + NOTICE even when the upstream
        // OTP install root (e.g. a mise/kerl layout) ships no top-level LICENSE.
        // Path: `<crate>/../../licenses/otp`.
        let repo_licenses = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../licenses/otp");
        if repo_licenses.is_dir() {
            for file in sorted_dir(&repo_licenses)? {
                if file.is_file() {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    zip.start_file(format!("licenses/otp/{name}"), opts)?;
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
