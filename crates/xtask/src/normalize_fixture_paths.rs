//! `cargo xtask normalize-fixture-paths` -- strip machine/slot-specific
//! absolute source paths from committed Elixir `.beam` fixtures.
//!
//! ## Why this exists
//!
//! `elixirc` records the compile-time source path verbatim into the `Dbgi`,
//! `Docs`, and `CInf` chunks (as a UTF-8 binary in `Dbgi`, as an OTP
//! `STRING_EXT` charlist in `Docs`/`CInf`). On an agent-pool host that path
//! embeds the user name and slot directory
//! (`/home/<user>/projects/dreamvm/.claude/agent-pool/slot-N/crates/...`),
//! so the committed fixture carries a builder-specific string. Shipped inside
//! DREAM binaries via `include_bytes!`, that leaks the build host.
//!
//! None of those three chunks is in `beam_lib:md5_chunks/0`
//! (`Atom`, `AtU8`, `Code`, `StrT`, `ImpT`, `ExpT`, `FunT`, `LitT`, `Meta`,
//! `Recs`, `DbgB`), so rewriting the path to the in-tree relative source
//! path preserves `module_md5` and leaves the bytecode identity-intact. The
//! fixtures stay loadable by both DREAM and stock OTP.
//!
//! ## What it does
//!
//! For each target chunk (`Dbgi`, `Docs`, `CInf`, `Attr`):
//!
//! 1. Decode the ETF payload. Elixir `Dbgi` and `Docs` are stored compressed
//!    (`131 | 80 | size:32 | zlib`), the COMPRESSED wrapper OTP's external
//!    term format accepts directly after the version byte; `erly_etf`
//!    decompresses that transparently. `CInf`/`Attr` are plain ETF.
//! 2. Walk the decoded term, replacing every string/binary value that is an
//!    absolute path (starts with `/`) ending in the fixture's relative
//!    source path with that relative path. The `STRING_EXT` path in
//!    `Docs`/`CInf` decodes to a list of small integers, so both binary and
//!    charlist shapes are handled.
//! 3. Re-encode (re-compressing if the chunk was compressed) and re-emit the
//!    BEAM.
//!
//! Idempotent: once the path is relative it no longer starts with `/`, so a
//! second run performs no replacement and writes nothing.
//!
//! ## Invocation
//!
//! - `cargo xtask normalize-fixture-paths` -- rewrite every known Elixir
//!   fixture listed in [`KNOWN_FIXTURES`].
//! - `cargo xtask normalize-fixture-paths <beam-path>` -- rewrite one fixture,
//!   deriving its relative source path from the lookup table keyed by file
//!   name. An unknown name is rejected.
//! - `cargo xtask normalize-fixture-paths <beam-path> <relative-source-path>`
//!   -- rewrite one fixture with an explicit source path.

use crate::workspace::workspace_root;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use erly_beam::{Chunk, ParsedBeam, encode_chunks};
use erly_etf::Term;
use flate2::Compression;
use flate2::write::ZlibEncoder;

const VERSION_BYTE: u8 = 131;
const COMPRESSED_TAG: u8 = 80;

const PATH_CHUNK_IDS: &[[u8; 4]] = &[*b"Dbgi", *b"Docs", *b"CInf", *b"Attr"];

const KNOWN_FIXTURES: &[(&str, &str)] = &[
    (
        "crates/dreamvm-liveview/fixtures/Elixir.DreamVM.LiveView.beam",
        "crates/dreamvm-liveview/sources/dreamvm_liveview_adapter.ex",
    ),
    (
        "crates/dreamvm-liveview/fixtures/Elixir.DreamVM.LiveView.Adapter.beam",
        "crates/dreamvm-liveview/sources/dreamvm_liveview_adapter.ex",
    ),
    (
        "crates/dreamvm-host-runtime/fixtures/Elixir.DreamVM.Grain.beam",
        "crates/dreamvm-host-runtime/sources/dreamvm_grain_elixir.ex",
    ),
    (
        "crates/dreamvm-host-runtime/fixtures/Elixir.DreamVM.beam",
        "crates/dreamvm-host-runtime/sources/dreamvm_elixir.ex",
    ),
    (
        "crates/dreamvm-host-runtime/fixtures/Elixir.DreamVM.Debug.beam",
        "crates/dreamvm-host-runtime/sources/dreamvm_elixir.ex",
    ),
    (
        "crates/dreamvm-host-runtime/fixtures/Elixir.DreamVM.Native.beam",
        "crates/dreamvm-host-runtime/sources/dreamvm_elixir.ex",
    ),
    (
        "crates/dreamvm-host-runtime/fixtures/Elixir.DreamVM.Sim.beam",
        "crates/dreamvm-host-runtime/sources/dreamvm_elixir.ex",
    ),
];

pub(crate) fn otp_init_chunks_with_relative_paths(bytes: &[u8]) -> Result<Vec<Chunk>, String> {
    let beam = ParsedBeam::parse(bytes).map_err(|error| error.to_string())?;
    let mut chunks = beam.to_chunks();
    for chunk in &mut chunks {
        if matches!(&chunk.id, b"CInf" | b"Dbgi" | b"Docs") {
            let mut term = erly_etf::decode_with_prefix(&chunk.data)
                .map_err(|error| format!("decode init metadata: {error}"))?;
            for path in [
                "erts/preloaded/src/init.erl",
                "erts/preloaded/src",
                "bootstrap/lib/kernel/include/file.hrl",
                "lib/kernel/src",
                "lib/kernel/include",
            ] {
                rewrite_paths(&mut term, path.as_bytes());
            }
            chunk.data = erly_etf::encode_with_prefix(&term);
        }
    }
    Ok(chunks)
}

pub fn cmd_normalize_fixture_paths(args: &[String]) -> Result<(), String> {
    let root = workspace_root()?;

    if args.is_empty() {
        for (beam_rel, src_rel) in KNOWN_FIXTURES {
            normalize_beam(&root.join(beam_rel), src_rel)?;
        }
        return Ok(());
    }

    let beam_path = PathBuf::from(&args[0]);
    let src_rel = if args.len() >= 2 {
        args[1].as_str()
    } else {
        let file_name = beam_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("beam path has no file name: {}", args[0]))?;
        KNOWN_FIXTURES
            .iter()
            .find(|(b, _)| Path::new(b).file_name().and_then(|s| s.to_str()) == Some(file_name))
            .map(|(_, s)| *s)
            .ok_or_else(|| {
                format!(
                    "unknown fixture name {file_name:?}; pass an explicit \
                     <beam-path> <relative-source-path>"
                )
            })?
    };
    normalize_beam(&beam_path, src_rel)
}

fn normalize_beam(beam_path: &Path, src_rel: &str) -> Result<(), String> {
    let original = fs::read(beam_path).map_err(|e| format!("read {}: {e}", beam_path.display()))?;
    let beam =
        ParsedBeam::parse(&original).map_err(|e| format!("parse {}: {e}", beam_path.display()))?;
    let md5_before = beam.module_md5();
    let rel_bytes = src_rel.as_bytes();

    let mut chunks = beam.to_chunks();
    let mut touched: Vec<String> = Vec::new();
    for chunk in &mut chunks {
        if !PATH_CHUNK_IDS.contains(&chunk.id) {
            continue;
        }
        let id_str = std::str::from_utf8(&chunk.id).unwrap_or("????");
        if let Some(new_data) = rewrite_payload(&chunk.data, rel_bytes)
            .map_err(|e| format!("rewrite {id_str} in {}: {e}", beam_path.display()))?
        {
            chunk.data = new_data;
            touched.push(id_str.to_string());
        }
    }

    eprintln!(
        "normalize-fixture-paths: {} md5_before={}",
        beam_path.display(),
        hex(&md5_before)
    );

    if touched.is_empty() {
        eprintln!(
            "  no absolute source paths found (already normalized); \
             module_md5 unchanged"
        );
        return Ok(());
    }

    let out = encode_chunks(&chunks).map_err(|e| format!("encode {}: {e}", beam_path.display()))?;
    let md5_after = ParsedBeam::parse(&out)
        .map_err(|e| format!("re-parse {}: {e}", beam_path.display()))?
        .module_md5();
    if md5_after != md5_before {
        return Err(format!(
            "module_md5 changed across path normalization of {} \
             (before={} after={}); only Dbgi/Docs/CInf/Attr were touched and \
             none of those are in beam_lib:md5_chunks/0",
            beam_path.display(),
            hex(&md5_before),
            hex(&md5_after)
        ));
    }
    eprintln!(
        "  rewrote chunks: {}; md5_after={} (unchanged)",
        touched.join(", "),
        hex(&md5_after)
    );

    if out == original {
        eprintln!("  no byte change (replacement was a no-op)");
        return Ok(());
    }
    fs::write(beam_path, &out).map_err(|e| format!("write {}: {e}", beam_path.display()))?;
    eprintln!(
        "  wrote {} ({} -> {} bytes)",
        beam_path.display(),
        original.len(),
        out.len()
    );
    Ok(())
}

fn rewrite_payload(data: &[u8], rel_bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let was_compressed = is_compressed_payload(data);
    let mut term = erly_etf::decode_with_prefix(data).map_err(|e| format!("ETF decode: {e}"))?;
    if !rewrite_paths(&mut term, rel_bytes) {
        return Ok(None);
    }
    let encoded = encode_term_payload(&term, was_compressed)?;
    Ok(Some(encoded))
}

fn encode_term_payload(term: &Term, compress: bool) -> Result<Vec<u8>, String> {
    let raw = erly_etf::encode_with_prefix(term);
    if !compress {
        return Ok(raw);
    }
    let inner = &raw[1..];
    let mut out = Vec::with_capacity(6 + raw.len() / 2);
    out.push(VERSION_BYTE);
    out.push(COMPRESSED_TAG);
    out.extend_from_slice(&(inner.len() as u32).to_be_bytes());
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(inner)
        .map_err(|e| format!("zlib compress: {e}"))?;
    let compressed = encoder.finish().map_err(|e| format!("zlib finish: {e}"))?;
    out.extend_from_slice(&compressed);
    Ok(out)
}

fn is_compressed_payload(data: &[u8]) -> bool {
    data.len() >= 6 && data[0] == VERSION_BYTE && data[1] == COMPRESSED_TAG
}

fn rewrite_paths(term: &mut Term, rel: &[u8]) -> bool {
    match term {
        Term::Binary(bytes) => {
            if is_absolute_source_path(bytes, rel) {
                bytes.clear();
                bytes.extend_from_slice(rel);
                return true;
            }
            false
        }
        Term::List { elements, tail } => {
            let nil_tail = matches!(tail.as_ref(), Term::Nil);
            if nil_tail && !elements.is_empty() {
                let composed: Vec<u8> = elements
                    .iter()
                    .filter_map(|e| {
                        if let Term::SmallInteger(b) = e {
                            Some(*b)
                        } else {
                            None
                        }
                    })
                    .collect();
                if composed.len() == elements.len() && is_absolute_source_path(&composed, rel) {
                    elements.clear();
                    for &b in rel {
                        elements.push(Term::SmallInteger(b));
                    }
                    return true;
                }
            }
            let mut changed = false;
            for e in elements.iter_mut() {
                changed |= rewrite_paths(e, rel);
            }
            changed |= rewrite_paths(tail, rel);
            changed
        }
        Term::Tuple(els) => {
            let mut changed = false;
            for e in els.iter_mut() {
                changed |= rewrite_paths(e, rel);
            }
            changed
        }
        Term::Map(pairs) => {
            let mut changed = false;
            for (k, v) in pairs.iter_mut() {
                changed |= rewrite_paths(k, rel);
                changed |= rewrite_paths(v, rel);
            }
            changed
        }
        _ => false,
    }
}

fn is_absolute_source_path(bytes: &[u8], rel: &[u8]) -> bool {
    bytes.first() == Some(&b'/') && bytes.ends_with(rel)
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_absolute_source_path_matches_slot_path() {
        let rel = b"crates/dreamvm-liveview/sources/dreamvm_liveview_adapter.ex";
        let abs = b"/home/devuser/projects/dreamvm/.claude/agent-pool/slot-3/crates/dreamvm-liveview/sources/dreamvm_liveview_adapter.ex";
        assert!(is_absolute_source_path(abs, rel));
    }

    #[test]
    fn is_absolute_source_path_rejects_relative() {
        let rel = b"crates/dreamvm-liveview/sources/dreamvm_liveview_adapter.ex";
        assert!(!is_absolute_source_path(rel, rel));
    }

    #[test]
    fn is_absolute_source_path_rejects_wrong_suffix() {
        let rel = b"crates/x/sources/foo.ex";
        let abs = b"/home/u/crates/y/sources/foo.ex";
        assert!(!is_absolute_source_path(abs, rel));
    }

    #[test]
    fn rewrite_paths_replaces_binary_path() {
        let rel = b"crates/a/sources/a.ex";
        let mut term = Term::Tuple(vec![
            Term::Atom(erly_symbols::Atom::known("source")),
            Term::Binary(
                b"/home/u/projects/dreamvm/.claude/agent-pool/slot-1/crates/a/sources/a.ex"
                    .to_vec(),
            ),
        ]);
        assert!(rewrite_paths(&mut term, rel));
        match &term {
            Term::Tuple(els) => match &els[1] {
                Term::Binary(b) => assert_eq!(b, rel),
                other => panic!("expected binary, got {other:?}"),
            },
            other => panic!("expected tuple, got {other:?}"),
        }
    }

    #[test]
    fn rewrite_paths_replaces_charlist_path_and_preserves_relative() {
        let rel = b"crates/a/sources/a.ex";
        let path = b"/home/u/slot-2/crates/a/sources/a.ex";
        let mut term = Term::List {
            elements: path.iter().map(|&b| Term::SmallInteger(b)).collect(),
            tail: Box::new(Term::Nil),
        };
        assert!(rewrite_paths(&mut term, rel));
        match &term {
            Term::List { elements, tail } => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                let composed: Vec<u8> = elements
                    .iter()
                    .filter_map(|e| {
                        if let Term::SmallInteger(b) = e {
                            Some(*b)
                        } else {
                            None
                        }
                    })
                    .collect();
                assert_eq!(composed, rel);
            }
            other => panic!("expected list, got {other:?}"),
        }
        // Idempotent: relative path no longer matches.
        assert!(!rewrite_paths(&mut term, rel));
    }

    #[test]
    fn encode_term_payload_round_trips_compressed() {
        let term = Term::Tuple(vec![
            Term::Atom(erly_symbols::Atom::known("ok")),
            Term::SmallInteger(7),
        ]);
        let encoded = encode_term_payload(&term, true).unwrap();
        assert!(is_compressed_payload(&encoded));
        let decoded = erly_etf::decode_with_prefix(&encoded).unwrap();
        assert_eq!(decoded, term);
    }

    #[test]
    fn encode_term_payload_round_trips_uncompressed() {
        let term = Term::SmallInteger(42);
        let encoded = encode_term_payload(&term, false).unwrap();
        assert!(!is_compressed_payload(&encoded));
        let decoded = erly_etf::decode_with_prefix(&encoded).unwrap();
        assert_eq!(decoded, term);
    }

    #[test]
    fn rewrite_payload_compressed_chunk_preserves_compression() {
        let rel = b"crates/a/sources/a.ex";
        let abs = b"/home/u/slot-2/crates/a/sources/a.ex".to_vec();
        let term = Term::Tuple(vec![
            Term::Atom(erly_symbols::Atom::known("source")),
            Term::Binary(abs),
        ]);
        let compressed = encode_term_payload(&term, true).unwrap();
        let rewritten = rewrite_payload(&compressed, rel).unwrap().unwrap();
        assert!(
            is_compressed_payload(&rewritten),
            "compression must be preserved"
        );
        let decoded = erly_etf::decode_with_prefix(&rewritten).unwrap();
        match &decoded {
            Term::Tuple(els) => match &els[1] {
                Term::Binary(b) => assert_eq!(b, rel),
                other => panic!("expected binary, got {other:?}"),
            },
            other => panic!("expected tuple, got {other:?}"),
        }
    }
}
