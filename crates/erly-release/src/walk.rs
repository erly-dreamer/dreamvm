//! Tarball walker: `from_tarball_bytes`.
//!
//! Accepts **already-decompressed** (or natively uncompressed) tar bytes,
//! walks every tar entry, classifies each by its canonical OTP layout role,
//! and assembles a [`Release`] value whose slice fields borrow from the
//! caller-supplied bytes. It does NOT auto-decompress -- the returned
//! `Release` borrows the input slice, leaving no owned buffer to hold a
//! locally-decompressed copy. Still-gzipped input (detected via the gzip
//! magic bytes `\x1f\x8b`) is rejected with
//! [`ReleaseError::GzipNotDecompressed`]; call [`decompress_if_gzip`] first.
//!
//! # Lifetime design
//!
//! `Release<'a>` borrows from the `&[u8]` passed to `from_tarball_bytes`.
//! Callers must keep the decompressed byte slice alive for as long as they
//! hold any [`Release`] or its inner slices.  Call [`decompress_if_gzip`]
//! first and keep its result alive alongside the [`Release`].
//!
//! # Path classification
//!
//! The tarball layout (from `systools_make.erl`):
//!
//! ```text
//! lib/<App>-<Vsn>/ebin/<Mod>.beam           -> beams entry
//! lib/<App>-<Vsn>/ebin/<App>.app            -> app_file_bytes
//! lib/<App>-<Vsn>/ebin/<App>.appup          -> appup_bytes
//! lib/<App>-<Vsn>/<other>                   -> extras (per app)
//! releases/<RelName>.rel                    -> extras (top-level .rel copy)
//! releases/<RelVsn>/<Name>.rel              -> parsed .rel
//! releases/<RelVsn>/start.boot              -> boot_bytes (any <name>.boot
//!                                              occupies the slot)
//! releases/<RelVsn>/relup                   -> relup_bytes
//! releases/<RelVsn>/sys.config              -> sys_config_bytes
//! releases/<RelVsn>/sys.config.src          -> sys_config_bytes
//! releases/<RelVsn>/vm.args                 -> vm_args_bytes
//! (anything else)                           -> extras (release level)
//! ```
//!
//! OTP's `systools_make.erl` writes the `.rel` file to two places:
//! `releases/<RelName>.rel` (top level) and `releases/<RelVsn>/<RelName>.rel`
//! (under the version directory).  The top-level copy goes to `extras` so the
//! versioned copy is the canonical parsed `.rel`.
//!
//! `sys.config.src` is a first-class OTP concept: `systools_make.erl` checks
//! for `sys.config.src` FIRST and ships it in the tarball when present; the
//! crate treats both names as occupying the same `sys_config_bytes` slot
//! (the runtime sees one or the other, never both).
//!
//! The `script_bytes` field accepts a `.script` entry if a non-OTP tool
//! includes one, but `systools:make_tar` does NOT write `.script` files to the
//! tarball -- only the binary `start.boot` is included.  Callers using the
//! standard OTP toolchain should expect `script_bytes` to always be `None`.
//!
//! Path traversal (`..` segments or absolute paths) is rejected for every
//! classified data entry. Bare directory entries carry no data and are
//! skipped before path validation and classification.
//! The release descriptor identifies matching application directories.
//! Separate directories that claim the same application name are rejected.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::Read;

use erly_symbols::Atom;
use flate2::read::MultiGzDecoder;

use crate::error::ReleaseError;
use crate::rel::from_rel_source_term;
use crate::types::{ApplicationDir, Release};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Decompress gzip bytes, or return the input borrowed if it is not gzipped.
///
/// Auto-detects the gzip magic bytes (`\x1f\x8b`) and decompresses if needed.
/// The non-gzip path returns `Cow::Borrowed(bytes)` and allocates nothing;
/// the gzip path returns all members in order as `Cow::Owned(decompressed)`.
/// Callers that need an
/// owned `Vec<u8>` can call `.into_owned()` on the result.
///
/// # Two-step pattern
///
/// ```no_run
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let raw_bytes = std::fs::read("myapp-1.0.tar.gz")?;
/// let decompressed = erly_release::decompress_if_gzip(&raw_bytes)?;
/// let release = erly_release::from_tarball_bytes(&decompressed)?;
/// # Ok(())
/// # }
/// ```
pub fn decompress_if_gzip(bytes: &[u8]) -> Result<Cow<'_, [u8]>, ReleaseError> {
    decompress_if_gzip_limited(bytes, usize::MAX)
}

/// Decompress gzip bytes under a caller-supplied output ceiling.
///
/// Identical to [`decompress_if_gzip`] except that decompression stops and
/// returns [`ReleaseError::GzipOutputTooLarge`] once the output would exceed
/// `max_output_bytes`. Non-gzip input is returned borrowed and is never
/// measured against the limit -- it is already in the caller's memory.
///
/// # Choosing a limit
///
/// The gzip format carries no trustworthy uncompressed size: the `ISIZE`
/// trailer is modulo 2^32 and sits after the data, so it cannot bound an
/// allocation made before reading. That leaves the ceiling as a caller
/// policy, which is why this crate does not pick one. A release built by the
/// caller's own toolchain is the trust model this crate documents, and real
/// releases decompress to hundreds of megabytes -- any constant erly picked
/// would either reject legitimate releases or fail to bound a hostile one.
///
/// Callers that accept a tarball from somewhere else should use this
/// function with a ceiling drawn from their own budget; callers unpacking a
/// release they built can use [`decompress_if_gzip`].
///
/// # Errors
///
/// - [`ReleaseError::Gzip`] if the stream is not valid gzip.
/// - [`ReleaseError::GzipOutputTooLarge`] if the output exceeds
///   `max_output_bytes`.
pub fn decompress_if_gzip_limited(
    bytes: &[u8],
    max_output_bytes: usize,
) -> Result<Cow<'_, [u8]>, ReleaseError> {
    if !bytes.starts_with(b"\x1f\x8b") {
        return Ok(Cow::Borrowed(bytes));
    }

    // Read one byte past the ceiling so overshoot is detectable rather than
    // silently truncating the archive into a `Tar` parse failure.
    let read_bound = max_output_bytes.saturating_add(1) as u64;
    let mut decoder = MultiGzDecoder::new(bytes).take(read_bound);

    // Seed the buffer with the compressed length (capped at the ceiling) as
    // a capacity heuristic: it is a first approximation of the decompressed
    // size, and `read_to_end` otherwise grows from zero, doubling its way
    // through a multi-megabyte archive. Gzip framing overhead and the
    // compression ratio make this only a guess -- it is initial capacity,
    // not a bound; the actual output length is checked against the limit
    // below.
    let mut out = Vec::with_capacity(bytes.len().min(max_output_bytes));
    decoder
        .read_to_end(&mut out)
        .map_err(|e| ReleaseError::Gzip { source: e })?;

    if out.len() > max_output_bytes {
        return Err(ReleaseError::GzipOutputTooLarge {
            limit: max_output_bytes,
        });
    }
    Ok(Cow::Owned(out))
}

/// Walk a tar archive (uncompressed) and assemble a typed [`Release`].
///
/// The input must be the **decompressed** (or natively uncompressed) bytes
/// of a tar archive. This function does NOT auto-decompress: the returned
/// [`Release`] borrows the input slice, so there is no owned buffer to hold
/// a locally-decompressed copy. If the bytes might be gzip-compressed, call
/// [`decompress_if_gzip`] first and pass its result.
///
/// Still-gzipped input is detected up front (via the gzip magic header
/// `\x1f\x8b`) and rejected with [`ReleaseError::GzipNotDecompressed`],
/// rather than falling through to the tar walker and surfacing as a cryptic
/// [`ReleaseError::Tar`] parse failure.
///
/// Two archive shapes are refused rather than silently misread: GNU sparse
/// entries (whose logical content is chunked archive data a single raw
/// byte range cannot represent) surface [`ReleaseError::Tar`], and two
/// entries whose normalized paths collide (for a singleton slot or in the
/// release or application extras) surface [`ReleaseError::DuplicatePath`]
/// instead of one entry silently replacing the other.
///
/// All `&'a [u8]` fields in the returned [`Release`] borrow from the
/// input slice `'a`; callers must keep the decompressed bytes alive.
pub fn from_tarball_bytes(bytes: &[u8]) -> Result<Release<'_>, ReleaseError> {
    if bytes.starts_with(b"\x1f\x8b") {
        return Err(ReleaseError::GzipNotDecompressed);
    }
    let mut walker = TarWalker::new();
    walker.walk(bytes)?;
    walker.assemble(bytes)
}

// ---------------------------------------------------------------------------
// Internal walker state
// ---------------------------------------------------------------------------

/// Offsets into the decompressed byte slice, stored during the walk.
/// Each is a (start, len) pair identifying a slice of the input.
#[derive(Default)]
struct TarWalker {
    // releases/ level
    rel_vsn: Option<String>,
    // candidate .rel file: (path, offset, len)
    rel_candidates: Vec<(String, usize, usize)>,
    // Single-role entries: (path, offset, len) -- path retained so DuplicatePath
    // can report both the first and the conflicting entry.
    script_entry: Option<(String, usize, usize)>,
    boot_entry: Option<(String, usize, usize)>,
    relup_entry: Option<(String, usize, usize)>,
    sys_config_entry: Option<(String, usize, usize)>,
    vm_args_entry: Option<(String, usize, usize)>,

    // Library paths are classified once the release descriptor is available.
    lib_entries: Vec<(String, usize, usize)>,

    // Catch-all extras: (path, offset, len)
    extras: Vec<(String, usize, usize)>,
}

#[derive(Default)]
struct AppAccumulator {
    name_str: String,
    vsn: String,
    dir_path: String,
    // Single-role entries: (path, offset, len) -- path retained for DuplicatePath reporting.
    app_file: Option<(String, usize, usize)>,
    appup_file: Option<(String, usize, usize)>,
    // module atom -> (offset, len). The module name is converted at classify
    // time, where the real entry path is still in hand for the error, rather
    // than held as a `String` per module until `assemble`.
    beams: BTreeMap<Atom, (usize, usize)>,
    extras: Vec<(String, usize, usize)>, // (path, offset, len)
}

impl TarWalker {
    fn new() -> Self {
        Self::default()
    }

    /// Walk the tar archive and record byte ranges for each classified entry.
    fn walk(&mut self, bytes: &[u8]) -> Result<(), ReleaseError> {
        let mut archive = tar::Archive::new(bytes);
        let entries = archive
            .entries()
            .map_err(|e| ReleaseError::Tar { source: e })?;

        for entry_result in entries {
            let mut entry = entry_result.map_err(|e| ReleaseError::Tar { source: e })?;

            // Skip directory entries (no data, just structural).
            if entry.header().entry_type().is_dir() {
                continue;
            }

            // GNU sparse entries store their logical content as a sequence
            // of data chunks interleaved with hole padding, so a single raw
            // `(offset, len)` slice cannot represent the entry's bytes.
            // Refuse them loudly rather than expose unrelated raw bytes.
            // A GNU sparse 1.0 entry stays a regular entry but describes its
            // holes through PAX `GNU.sparse.*` headers. `pax_extensions`
            // needs the entry mutably, so the checks run before the path
            // (an immutable borrow) is taken.
            let mut sparse_via_pax = false;
            let pax = entry
                .pax_extensions()
                .map_err(|e| ReleaseError::Tar { source: e })?;
            if let Some(exts) = pax {
                for ext in exts {
                    let ext = ext.map_err(|e| ReleaseError::Tar { source: e })?;
                    // A non-UTF-8 key cannot spell `GNU.sparse`.
                    if let Ok(key) = ext.key()
                        && key.starts_with("GNU.sparse")
                    {
                        sparse_via_pax = true;
                        break;
                    }
                }
            }
            if sparse_via_pax || entry.header().entry_type() == tar::EntryType::GNUSparse {
                let path = entry.path().map_err(|e| ReleaseError::Tar { source: e })?;
                return Err(sparse_entry_error(&path.to_string_lossy()));
            }

            let path = entry.path().map_err(|e| ReleaseError::Tar { source: e })?;
            let path_str = path.to_str().ok_or_else(|| ReleaseError::NonUtf8Path {
                detail: path.to_string_lossy().into_owned(),
            })?;

            // Validate and normalize: reject `..` / absolute paths; strip `.`
            // components and leading `./` so paths are canonical before
            // classification and duplicate-path detection.
            let path_str = reject_path_traversal(path_str)?;

            // Record the byte offset of this entry's data in the archive.
            let data_offset = entry.raw_file_position() as usize;
            let data_len = entry.size() as usize;

            self.classify_entry(&path_str, data_offset, data_len)?;
        }

        Ok(())
    }

    fn classify_entry(
        &mut self,
        path: &str,
        offset: usize,
        len: usize,
    ) -> Result<(), ReleaseError> {
        // Four components is all the classifier discriminates on, so the
        // split lands in a fixed-size array rather than a per-entry `Vec`.
        let mut buf = [""; 4];
        let mut n = 0;
        for (slot, component) in buf.iter_mut().zip(path.splitn(4, '/')) {
            *slot = component;
            n += 1;
        }

        match &buf[..n] {
            ["lib", _, ..] => {
                self.lib_entries.push((path.to_owned(), offset, len));
            }
            ["releases", vsn, rest @ ..] => {
                self.classify_releases_entry(path, vsn, rest, offset, len)?;
            }
            _ => {
                // Catch-all extras (erts-<Vsn>/..., top-level files, etc.)
                self.extras.push((path.to_owned(), offset, len));
            }
        }

        Ok(())
    }

    fn classify_lib_entry(
        applications: &mut BTreeMap<String, AppAccumulator>,
        identities: &BTreeMap<String, (&str, &str)>,
        full_path: String,
        offset: usize,
        len: usize,
    ) -> Result<(), ReleaseError> {
        let mut parts = full_path.splitn(4, '/').skip(1);
        let app_vsn = parts.next().expect("classified lib entry has a directory");
        let (app_name, app_vsn_str) = identities
            .get(app_vsn)
            .copied()
            .or_else(|| parse_app_vsn_dir(app_vsn))
            .ok_or_else(|| ReleaseError::BadLibPath {
                path: full_path.clone(),
                detail: format!("directory name {app_vsn:?} does not match <App>-<Vsn> pattern"),
            })?;

        // Only a first sight of an application allocates: the owned map key
        // and the accumulator are built together when it is created, and
        // every later entry in the same directory borrows the lookup.
        let acc = if applications.contains_key(app_name) {
            applications
                .get_mut(app_name)
                .expect("key checked by contains_key above")
        } else {
            applications
                .entry(app_name.to_owned())
                .or_insert_with(|| AppAccumulator {
                    name_str: app_name.to_owned(),
                    vsn: app_vsn_str.to_owned(),
                    dir_path: format!("lib/{app_vsn}"),
                    ..Default::default()
                })
        };
        if acc.vsn != app_vsn_str {
            return Err(ReleaseError::DuplicatePath {
                role: "application directory",
                paths: vec![acc.dir_path.clone(), format!("lib/{app_vsn}")],
            });
        }

        match (parts.next(), parts.next()) {
            (Some("ebin"), Some(filename)) => {
                if let Some(module_name) = filename.strip_suffix(".beam") {
                    // Validate the module name is non-empty.
                    if module_name.is_empty() {
                        return Err(ReleaseError::BadBeamPath {
                            path: full_path.to_owned(),
                            detail: "empty module name".into(),
                        });
                    }
                    let module = Atom::from_utf8(module_name.as_bytes()).map_err(|_| {
                        ReleaseError::BadBeamPath {
                            path: full_path.to_owned(),
                            detail: format!(
                                "module name {module_name:?} exceeds the 255-character atom length limit"
                            ),
                        }
                    })?;
                    if acc.beams.insert(module, (offset, len)).is_some() {
                        // Two entries with the same module name under the same
                        // application necessarily carry the same normalized
                        // path, so both slots report it.
                        return Err(ReleaseError::DuplicatePath {
                            role: "beam",
                            paths: vec![full_path.to_owned(), full_path.to_owned()],
                        });
                    }
                } else if filename.strip_suffix(".app") == Some(app_name) {
                    if let Some((ref prev_path, _, _)) = acc.app_file {
                        return Err(ReleaseError::DuplicatePath {
                            role: "app_file",
                            paths: vec![prev_path.clone(), full_path.to_owned()],
                        });
                    }
                    acc.app_file = Some((full_path, offset, len));
                } else if filename.strip_suffix(".appup") == Some(app_name) {
                    if let Some((ref prev_path, _, _)) = acc.appup_file {
                        return Err(ReleaseError::DuplicatePath {
                            role: "appup_file",
                            paths: vec![prev_path.clone(), full_path.to_owned()],
                        });
                    }
                    acc.appup_file = Some((full_path, offset, len));
                } else {
                    // ebin/<other> (e.g. .app.src, generated files)
                    acc.extras.push((full_path, offset, len));
                }
            }
            _ => {
                // priv/, src/, include/, doc/, etc.
                acc.extras.push((full_path, offset, len));
            }
        }

        Ok(())
    }

    fn classify_releases_entry(
        &mut self,
        full_path: &str,
        vsn: &str,
        rest: &[&str],
        offset: usize,
        len: usize,
    ) -> Result<(), ReleaseError> {
        if rest.is_empty() {
            // releases/<Name>.rel at the top of releases/ (systools puts it here too).
            // Surface as extras rather than the canonical .rel.
            self.extras.push((full_path.to_owned(), offset, len));
            return Ok(());
        }

        let is_release_artifact = matches!(
            rest,
            [filename]
                if filename.ends_with(".rel")
                    || filename.ends_with(".script")
                    || filename.ends_with(".boot")
                    || *filename == "relup"
                    || *filename == "sys.config"
                    || *filename == "sys.config.src"
                    || *filename == "vm.args"
        );
        if !is_release_artifact {
            self.extras.push((full_path.to_owned(), offset, len));
            return Ok(());
        }

        // Only canonical artifacts establish the release version. Auxiliary
        // directories such as releases/hooks remain extras.
        match &self.rel_vsn {
            None => {
                self.rel_vsn = Some(vsn.to_owned());
            }
            Some(existing) if existing == vsn => {}
            Some(existing) => {
                return Err(ReleaseError::AmbiguousReleaseVsn {
                    vsns: vec![existing.clone(), vsn.to_owned()],
                });
            }
        }

        match rest {
            [filename] if filename.ends_with(".rel") => {
                self.rel_candidates
                    .push((full_path.to_owned(), offset, len));
            }
            [filename] if filename.ends_with(".script") => {
                if let Some((ref prev_path, _, _)) = self.script_entry {
                    return Err(ReleaseError::DuplicatePath {
                        role: "script",
                        paths: vec![prev_path.clone(), full_path.to_owned()],
                    });
                }
                self.script_entry = Some((full_path.to_owned(), offset, len));
            }
            [filename] if filename.ends_with(".boot") => {
                if let Some((ref prev_path, _, _)) = self.boot_entry {
                    return Err(ReleaseError::DuplicatePath {
                        role: "boot",
                        paths: vec![prev_path.clone(), full_path.to_owned()],
                    });
                }
                self.boot_entry = Some((full_path.to_owned(), offset, len));
            }
            [filename] if *filename == "relup" => {
                if let Some((ref prev_path, _, _)) = self.relup_entry {
                    return Err(ReleaseError::DuplicatePath {
                        role: "relup",
                        paths: vec![prev_path.clone(), full_path.to_owned()],
                    });
                }
                self.relup_entry = Some((full_path.to_owned(), offset, len));
            }
            // `sys.config.src` is a first-class OTP concept: `systools_make.erl`
            // checks for `sys.config.src` FIRST (see `add_system_files/4`,
            // OTP's `lib/sasl/src/systools_make.erl`). Both names occupy the
            // same role in the release; treating them as the same slot matches
            // what callers expect (the runtime sees one or the other, never
            // both -- shipping both is a build misconfiguration that surfaces
            // here as DuplicatePath).
            [filename] if *filename == "sys.config" || *filename == "sys.config.src" => {
                if let Some((ref prev_path, _, _)) = self.sys_config_entry {
                    return Err(ReleaseError::DuplicatePath {
                        role: "sys.config",
                        paths: vec![prev_path.clone(), full_path.to_owned()],
                    });
                }
                self.sys_config_entry = Some((full_path.to_owned(), offset, len));
            }
            [filename] if *filename == "vm.args" => {
                if let Some((ref prev_path, _, _)) = self.vm_args_entry {
                    return Err(ReleaseError::DuplicatePath {
                        role: "vm.args",
                        paths: vec![prev_path.clone(), full_path.to_owned()],
                    });
                }
                self.vm_args_entry = Some((full_path.to_owned(), offset, len));
            }
            _ => unreachable!("release artifact classification is exhaustive"),
        }

        Ok(())
    }

    /// Assemble the final `Release<'a>` value, borrowing slices from `bytes`.
    fn assemble<'a>(self, bytes: &'a [u8]) -> Result<Release<'a>, ReleaseError> {
        // Must have exactly one .rel file.
        if self.rel_candidates.is_empty() {
            return Err(ReleaseError::RelFileMissing);
        }
        if self.rel_candidates.len() > 1 {
            let paths = self.rel_candidates.into_iter().map(|(p, _, _)| p).collect();
            return Err(ReleaseError::RelFileAmbiguous { paths });
        }

        let (rel_path, rel_offset, rel_len) = &self.rel_candidates[0];
        let rel_bytes = slice_of(bytes, *rel_offset, *rel_len, rel_path.as_str())?;

        // Parse the .rel file as Erlang source text.
        //
        // OTP's systools:make_tar copies the .rel file verbatim from disk into
        // the tarball.  .rel files on disk are Erlang source text in
        // file:consult/1 format (a period-terminated term), not ETF.  See
        // systools_make.erl:add_to_tar and systools_lib.erl:read_term_from_stream.
        let rel_etf_term = erly_etf::consult::parse_term(rel_bytes)
            .map_err(|e| ReleaseError::RelSourceDecode { source: e })?;

        // Parse the .rel term shape. Source text cannot carry a binary
        // release name or version: systools' string_p/1 rejects those.
        let rel = from_rel_source_term(&rel_etf_term)?;

        // Candidate classification (classify_releases_entry) establishes the
        // archive directory version before recording any `.rel` candidate,
        // and the missing/ambiguous checks above return otherwise, so the
        // directory version is always present here. The descriptor's own
        // version stays available separately as `rel.vsn`.
        let vsn = self
            .rel_vsn
            .expect("release version established by candidate classification");

        // systools packs the exact App-Vsn pair named in the .rel file.
        let mut identities = BTreeMap::new();
        for app in &rel.applications {
            let identity = (app.name.as_str(), app.vsn.as_str());
            let dir = format!("{}-{}", identity.0, identity.1);
            if let Some(previous) = identities.insert(dir.clone(), identity)
                && previous != identity
            {
                return Err(ReleaseError::BadLibPath {
                    path: format!("lib/{dir}"),
                    detail: "release descriptor assigns multiple applications to this directory"
                        .into(),
                });
            }
        }
        let mut app_accumulators = BTreeMap::new();
        for (path, offset, len) in self.lib_entries {
            Self::classify_lib_entry(&mut app_accumulators, &identities, path, offset, len)?;
        }

        // Build per-application map.
        let mut applications: BTreeMap<Atom, ApplicationDir<'a>> = BTreeMap::new();
        for (_, acc) in app_accumulators {
            let name_atom =
                Atom::from_utf8(acc.name_str.as_bytes()).map_err(|_| ReleaseError::BadLibPath {
                    path: acc.dir_path.clone(),
                    detail: format!(
                        "application name {:?} exceeds the 255-character atom length limit",
                        acc.name_str
                    ),
                })?;

            let app_file_bytes = acc
                .app_file
                .map(|(path, off, len)| slice_of(bytes, off, len, &path))
                .transpose()?;
            let appup_bytes = acc
                .appup_file
                .map(|(path, off, len)| slice_of(bytes, off, len, &path))
                .transpose()?;

            let mut beams: BTreeMap<Atom, &'a [u8]> = BTreeMap::new();
            for (mod_atom, (off, len)) in acc.beams {
                let beam_bytes = slice_of(bytes, off, len, &acc.dir_path)?;
                beams.insert(mod_atom, beam_bytes);
            }

            let mut extras: BTreeMap<String, &'a [u8]> = BTreeMap::new();
            for (path, off, len) in acc.extras {
                let extra_bytes = slice_of(bytes, off, len, &path)?;
                if extras.insert(path.clone(), extra_bytes).is_some() {
                    // Path normalization collapsed two entries onto one
                    // name; both slots report it, as the single-role slots
                    // do for their duplicates.
                    return Err(ReleaseError::DuplicatePath {
                        role: "application extra",
                        paths: vec![path.clone(), path],
                    });
                }
            }

            applications.insert(
                name_atom.clone(),
                ApplicationDir {
                    name: name_atom,
                    vsn: acc.vsn,
                    path: acc.dir_path,
                    app_file_bytes,
                    appup_bytes,
                    beams,
                    extras,
                },
            );
        }

        // Each slot's stored canonical path (not a role placeholder) goes
        // into the bounds check, so an out-of-range diagnostic names the
        // offending entry.
        let relup_bytes = self
            .relup_entry
            .map(|(path, off, len)| slice_of(bytes, off, len, &path))
            .transpose()?;
        let script_bytes = self
            .script_entry
            .map(|(path, off, len)| slice_of(bytes, off, len, &path))
            .transpose()?;
        let boot_bytes = self
            .boot_entry
            .map(|(path, off, len)| slice_of(bytes, off, len, &path))
            .transpose()?;
        let sys_config_bytes = self
            .sys_config_entry
            .map(|(path, off, len)| slice_of(bytes, off, len, &path))
            .transpose()?;
        let vm_args_bytes = self
            .vm_args_entry
            .map(|(path, off, len)| slice_of(bytes, off, len, &path))
            .transpose()?;

        let mut extras: BTreeMap<String, &'a [u8]> = BTreeMap::new();
        for (path, off, len) in self.extras {
            let extra_bytes = slice_of(bytes, off, len, &path)?;
            if extras.insert(path.clone(), extra_bytes).is_some() {
                // Path normalization collapsed two entries onto one name;
                // both slots report it, as the single-role slots do for
                // their duplicates.
                return Err(ReleaseError::DuplicatePath {
                    role: "extra",
                    paths: vec![path.clone(), path],
                });
            }
        }

        Ok(Release {
            name: rel.name.clone(),
            vsn,
            rel,
            applications,
            relup_bytes,
            script_bytes,
            boot_bytes,
            sys_config_bytes,
            vm_args_bytes,
            extras,
        })
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse a `<App>-<Vsn>` directory name into `(app_name, vsn)`.
///
/// For directories absent from the release descriptor, the split point is the
/// **last** `-` that is immediately followed by an ASCII digit.
/// This correctly handles app names that contain hyphens (like a future
/// `some-app-1.2.3`) and rejects entries where no digit-prefixed version
/// part exists (like `no-version-here`).
fn parse_app_vsn_dir(dir: &str) -> Option<(&str, &str)> {
    // Scan right-to-left; stop at the first `-` immediately followed by a digit.
    let bytes = dir.as_bytes();
    let mut split_pos = None;
    for i in (1..bytes.len()).rev() {
        if bytes[i - 1] == b'-' && bytes[i].is_ascii_digit() {
            split_pos = Some(i - 1);
            break;
        }
    }
    let pos = split_pos?;
    let app = &dir[..pos];
    let vsn = &dir[pos + 1..];
    if app.is_empty() || vsn.is_empty() {
        return None;
    }
    Some((app, vsn))
}

/// Reject a tarball path that contains `..` segments or is absolute.
///
/// Single-dot `.` components are normalized away (skipped) so that paths
/// like `lib/./kernel-9.0/./ebin/./kernel.beam` round-trip consistently
/// with `lib/kernel-9.0/ebin/kernel.beam` for duplicate-path detection.
/// Returns the normalized path on success.
fn reject_path_traversal(path: &str) -> Result<Cow<'_, str>, ReleaseError> {
    if path.starts_with('/') {
        return Err(ReleaseError::PathTraversal {
            path: path.to_owned(),
        });
    }

    // Scan first. A tar entry written by `systools:make_tar` is already
    // canonical, so the common case borrows and the rebuild below only runs
    // for the paths that actually carry `.` or a doubled separator.
    let mut needs_rebuild = false;
    for component in path.split('/') {
        if component == ".." {
            return Err(ReleaseError::PathTraversal {
                path: path.to_owned(),
            });
        }
        // `.` components and the empty components produced by leading,
        // trailing, or doubled separators are dropped.
        if component == "." || component.is_empty() {
            needs_rebuild = true;
        }
    }
    if !needs_rebuild {
        return Ok(Cow::Borrowed(path));
    }

    let mut normalized = String::with_capacity(path.len());
    for component in path.split('/') {
        if component == "." || component.is_empty() {
            continue;
        }
        if !normalized.is_empty() {
            normalized.push('/');
        }
        normalized.push_str(component);
    }
    Ok(Cow::Owned(normalized))
}

/// The error returned for a GNU sparse entry, which the walker cannot
/// represent as one contiguous raw byte range.
fn sparse_entry_error(path: &str) -> ReleaseError {
    let msg = format!(
        "entry {path:?}: GNU sparse entries are not supported; the walker \
         reads each entry as one contiguous raw byte range"
    );
    ReleaseError::Tar {
        source: std::io::Error::other(msg),
    }
}

/// Slice `bytes[offset..offset + len]`, returning a `ReleaseError::Tar`
/// if the range overflows or is out of bounds.
///
/// Both values come from tar header fields cast to machine width, so
/// `offset + len` is checked: a wrapped sum could otherwise land in
/// bounds and silently yield the wrong bytes.
fn slice_of<'a>(
    bytes: &'a [u8],
    offset: usize,
    len: usize,
    context: &str,
) -> Result<&'a [u8], ReleaseError> {
    let out_of_bounds = |end: Option<usize>| {
        let msg = match end {
            Some(end) => format!(
                "entry {context:?} byte range {offset}..{end} is out of bounds (tarball len {})",
                bytes.len()
            ),
            None => format!(
                "entry {context:?} byte range {offset} plus {len} overflows (tarball len {})",
                bytes.len()
            ),
        };
        ReleaseError::Tar {
            source: std::io::Error::other(msg),
        }
    };
    let end = offset.checked_add(len).ok_or_else(|| out_of_bounds(None))?;
    bytes
        .get(offset..end)
        .ok_or_else(|| out_of_bounds(Some(end)))
}

// ---------------------------------------------------------------------------
// Unit tests for helpers
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The end of the range is checked before the slice is formed: a header
    /// claiming a size near `usize::MAX` must produce the typed error rather
    /// than wrap (release) or panic (debug) in `offset + len`.
    #[test]
    fn test_slice_of_rejects_overflowing_range() {
        let bytes = [1u8, 2, 3];
        let err = slice_of(&bytes, 2, usize::MAX, "x").unwrap_err();
        assert!(
            matches!(err, ReleaseError::Tar { .. }),
            "expected Tar error for an overflowing range, got {err}"
        );
        assert!(
            err.to_string().contains("overflows"),
            "error must report the arithmetic overflow, got {err}"
        );
    }

    #[test]
    fn test_parse_app_vsn_dir() {
        assert_eq!(parse_app_vsn_dir("kernel-10.5"), Some(("kernel", "10.5")));
        assert_eq!(parse_app_vsn_dir("stdlib-6.0"), Some(("stdlib", "6.0")));
        assert_eq!(parse_app_vsn_dir("wx-2.4.1"), Some(("wx", "2.4.1")));
        assert_eq!(
            parse_app_vsn_dir("crypto-5.5.2.2"),
            Some(("crypto", "5.5.2.2"))
        );
        // Hyphenated app names: split at the LAST `-` followed by a digit.
        assert_eq!(
            parse_app_vsn_dir("some-app-1.0.0"),
            Some(("some-app", "1.0.0"))
        );
        assert_eq!(
            parse_app_vsn_dir("multi-word-name-2.7.3"),
            Some(("multi-word-name", "2.7.3"))
        );
        assert_eq!(parse_app_vsn_dir("no-version-here"), None);
        assert_eq!(parse_app_vsn_dir("noversion"), None);
    }

    #[test]
    fn test_reject_path_traversal_dotdot() {
        assert!(reject_path_traversal("lib/../etc/passwd").is_err());
        assert!(reject_path_traversal("../etc").is_err());
        assert!(reject_path_traversal("lib/app-1.0/..").is_err());
    }

    #[test]
    fn test_reject_path_traversal_absolute() {
        assert!(reject_path_traversal("/etc/passwd").is_err());
        assert!(reject_path_traversal("/lib/kernel-1.0/ebin/kernel.beam").is_err());
    }

    #[test]
    fn test_path_traversal_ok() {
        assert!(reject_path_traversal("lib/kernel-10.5/ebin/kernel.beam").is_ok());
        assert!(reject_path_traversal("releases/1.0/myapp.rel").is_ok());
    }

    /// A canonical path -- what `systools:make_tar` writes for every entry --
    /// must come back borrowed. The rebuild branch exists for the paths that
    /// actually carry `.` or a doubled separator, and a release holds
    /// thousands of entries.
    #[test]
    fn test_canonical_path_is_not_reallocated() {
        let path = "lib/kernel-10.5/ebin/kernel.beam";
        assert!(matches!(
            reject_path_traversal(path).unwrap(),
            Cow::Borrowed(_)
        ));
        assert!(matches!(
            reject_path_traversal("./lib/kernel-10.5/ebin/kernel.beam").unwrap(),
            Cow::Owned(_)
        ));
    }

    #[test]
    fn test_dot_normalization() {
        // Single dots are removed; output is the canonical path.
        assert_eq!(
            reject_path_traversal("lib/./kernel-10.5/./ebin/./kernel.beam").unwrap(),
            "lib/kernel-10.5/ebin/kernel.beam"
        );
        // Leading "./" is stripped.
        assert_eq!(
            reject_path_traversal("./lib/kernel-10.5/ebin/kernel.beam").unwrap(),
            "lib/kernel-10.5/ebin/kernel.beam"
        );
        // Consecutive separators collapse via the empty-component skip.
        assert_eq!(
            reject_path_traversal("releases//1.0/myapp.rel").unwrap(),
            "releases/1.0/myapp.rel"
        );
    }
}
