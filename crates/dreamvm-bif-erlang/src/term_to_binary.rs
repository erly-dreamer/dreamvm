//! `erlang:term_to_binary/1,2` and `erlang:binary_to_term/1,2`.
//!
//! These are the external-term-format codec BIFs. Phoenix leans on them for
//! ETS storage of arbitrary terms, distributed RPC payloads, and serialised
//! process state. The conversion + codec live in `dreamvm-etf` (layer 5); this
//! module is the thin BIF surface that parses options and maps errors to
//! `badarg`.
//!
//! # OTP semantics matched
//!
//! `term_to_binary/1` -> a binary in the 131-prefixed external format.
//! OTP source: `erts/emulator/beam/external.c` `term_to_binary_1`.
//!
//! `term_to_binary/2` accepts an option list:
//!   - `{minor_version, V}` with `V` in `0..=2`. DREAM accepts and validates
//!     the value but always emits the current (UTF-8 atoms + `NEW_FLOAT_EXT`)
//!     wire shape, regardless of `V`. See the KNOWN BOUNDED DIVERGENCE note
//!     below.
//!   - `compressed` (level 6) and `{compressed, L}` with `L` in `0..=9`.
//!     Level 0 disables compression (emits uncompressed). Levels 1-9 apply
//!     zlib deflate to the raw ETF bytes and wrap with the COMPRESSED_EXT
//!     framing (131 | 80 | 4-byte uncompressed size | deflated bytes).
//!     If zlib fails or the compressed output would be larger than the plain
//!     uncompressed form, the uncompressed form is emitted (matching OTP's
//!     `erts_term_to_binary_simple` fallback).
//!   - Any other option, a non-proper option list, or an out-of-range value is
//!     `badarg`.
//!
//! OTP source: `external.c` `term_to_binary_2` -> the option-parsing loop
//! (`am_compressed`, `am_minor_version`, ranges, and the
//! `return 0 /* badarg */` fall-throughs).
//!
//! `binary_to_term/1` -> the decoded term; malformed or truncated bytes
//! (including a bad version prefix) raise `badarg`.
//! OTP source: `external.c` `binary_to_term_1`.
//!
//! `binary_to_term/2` accepts `[safe]`, `{max_term_depth, N}`,
//! `{max_term_size, M}`, and `[]`. When `safe` is present the decoder runs a
//! byte-level prescan and rejects any atom not already in the node atom table
//! (mirroring OTP's `erts_atom_get` / `ERTS_DIST_EXT_BTT_SAFE`). Fun terms are
//! always rejected in safe mode. `max_term_depth` and `max_term_size` are
//! DREAM-specific extensions. Any other option is `badarg`.
//! OTP source: `external.c` `binary_to_term_2` (`am_safe` handling).
//!
//! ## `minor_version` tag selection
//!
//! OTP's `minor_version` selects the distribution flags that gate atom and
//! float tag selection (`external.c::term_to_binary_2`, mapping
//! `TERM_TO_BINARY_DFLAGS = DFLAG_NEW_FLOATS | DFLAG_UTF8_ATOMS`):
//!
//! - `0`: `& ~(NEW_FLOATS | UTF8_ATOMS)` -> legacy `FLOAT_EXT` (tag 99, ASCII)
//!   for floats AND latin1 `ATOM_EXT` (tag 100) for atoms.
//! - `1`: `& ~UTF8_ATOMS` -> `NEW_FLOAT_EXT` (tag 70) but still latin1
//!   `ATOM_EXT` (tag 100) for atoms.
//! - `2` (OTP's modern default): full flags -> `NEW_FLOAT_EXT` +
//!   `SMALL_ATOM_UTF8_EXT` / `ATOM_UTF8_EXT` (tags 119 / 118).
//!
//! DREAM threads the parsed `minor_version` through
//! [`dreamvm_etf::term_to_binary_opts`] (erly-etf's options-aware encoder), so
//! an explicit `{minor_version, 0|1}` emits the legacy tags byte-for-byte with
//! OTP. The default path (`minor_version 2`) is unchanged.
//!
//! ## `term_to_binary(self())` node-atom fix
//!
//! When a distributed node is running, locally-minted Pid terms carry the
//! live node name (not the `nonode@nohost` boot sentinel).  OTP's `enc_term`
//! substitutes `erts_this_node` for `nonode@nohost` at encode time.  DREAM
//! mirrors this: if `lifecycle::live_node_atom()` returns `Some(node)`, any
//! Pid whose node atom equals `nonode@nohost` is re-stamped with the live
//! node atom before encoding.  Non-distributed nodes (where `live_node_atom`
//! returns `None`) preserve `nonode@nohost` unchanged -- matching OTP's
//! non-distributed behaviour.

use dreamvm_error::Exception;
use dreamvm_etf::DecodeLimits;
use dreamvm_process::ProcessTable;
use dreamvm_term::{FunKind, Pid, ReprView, Term};

/// Walk a proper Erlang list into a `Vec` of its elements.
///
/// Returns `None` for an improper list (non-`Nil`, non-`Cons` tail) or a
/// non-list term, both of which the option parsers treat as `badarg`.
fn proper_list(term: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(cell_h, cell_t) => {
                out.push(cell_h.clone());
                cur = cell_t;
            }
            _ => return None,
        }
    }
}

/// Match an atom term by name.
fn atom_is(term: &Term, name: &str) -> bool {
    matches!(term.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

fn ascii_atom(name: &'static [u8]) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name).expect("valid ASCII atom"))
}

fn proper_list_from_vec(elems: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for elem in elems.into_iter().rev() {
        acc = Term::cons(elem, acc);
    }
    acc
}

fn erl_erts_errors_info_map() -> Term {
    Term::map_from_pairs(vec![(
        ascii_atom(b"module"),
        ascii_atom(b"erl_erts_errors"),
    )])
}

fn term_to_binary_2_badarg(term: &Term, opts: &Term) -> Exception {
    Exception::error_3(
        ascii_atom(b"badarg"),
        proper_list_from_vec(vec![term.clone(), opts.clone()]),
        erl_erts_errors_info_map(),
    )
}

/// Extract a small integer from a term, if it is one.
fn as_int(term: &Term) -> Option<i64> {
    match term.view() {
        ReprView::Int(v) => Some(v),
        _ => None,
    }
}

/// Parsed options from `term_to_binary/2`.
#[derive(Default)]
pub(crate) struct T2bOptions {
    /// Compression level: `None` means uncompressed; `Some(0)` means no
    /// compression (same as uncompressed); `Some(1..=9)` applies zlib deflate.
    pub(crate) compression: Option<u8>,
    /// `deterministic` (OTP 26+): the encoding must be reproducible across
    /// runs. DREAM's ETF encoder is already deterministic (no map-ordering or
    /// hash-seed nondeterminism), so the flag is accepted-and-validated but
    /// changes no output. Tracked only to enforce the OTP rule that
    /// `deterministic` and `local` are mutually exclusive.
    pub(crate) deterministic: bool,
    /// `local` (OTP 26+): emit the node-local encoding optimisation. DREAM
    /// does not implement local encoding (single-node terms encode identically
    /// to the portable form), so the flag is accepted-and-validated only.
    pub(crate) local: bool,
    /// `{minor_version, V}` with `V` in `0..=2`. Selects the ETF atom/float
    /// tag set: `V2` (default) emits modern UTF-8 atoms + `NEW_FLOAT_EXT`;
    /// `V1`/`V0` emit legacy latin-1 `ATOM_EXT` (and, for `V0`, ASCII
    /// `FLOAT_EXT`). Threaded to `dreamvm_etf::term_to_binary_opts`.
    pub(crate) minor_version: dreamvm_etf::MinorVersion,
}

/// Parse a `term_to_binary/2` option. Returns `Err(badarg)` on anything
/// unsupported.
///
/// Mirrors OTP's `parse_t2b_opts` (`erts/emulator/beam/external.c`): besides
/// `compressed` / `{compressed, L}` / `{minor_version, V}`, the bare atoms
/// `deterministic` and `local` (OTP 26+) are valid. The shared parser does NOT
/// accept `iovec` -- that atom is only valid for `term_to_iovec/2`, handled by
/// [`parse_t2b_option_iovec`]. The `deterministic && local` mutual-exclusion is
/// enforced by the caller after the full option list is parsed (matching OTP's
/// post-loop check).
fn parse_t2b_option(opt: &Term, out: &mut T2bOptions) -> Result<(), Exception> {
    if atom_is(opt, "compressed") {
        // Default compression level is 6 (matching OTP's `term_to_binary(T, [compressed])`).
        out.compression = Some(6);
        return Ok(());
    }
    if atom_is(opt, "deterministic") {
        out.deterministic = true;
        return Ok(());
    }
    if atom_is(opt, "local") {
        out.local = true;
        return Ok(());
    }
    if let ReprView::Tuple(elems) = opt.view()
        && elems.len() == 2
    {
        // {minor_version, V} with V in 0..=2.
        if atom_is(&elems[0], "minor_version") {
            return match as_int(&elems[1]) {
                Some(0) => {
                    out.minor_version = dreamvm_etf::MinorVersion::V0;
                    Ok(())
                }
                Some(1) => {
                    out.minor_version = dreamvm_etf::MinorVersion::V1;
                    Ok(())
                }
                Some(2) => {
                    out.minor_version = dreamvm_etf::MinorVersion::V2;
                    Ok(())
                }
                _ => Err(Exception::badarg_no_interner()),
            };
        }
        // {compressed, L} with L in 0..=9.
        if atom_is(&elems[0], "compressed") {
            return match as_int(&elems[1]) {
                Some(level @ 0..=9) => {
                    out.compression = Some(level as u8);
                    Ok(())
                }
                _ => Err(Exception::badarg_no_interner()),
            };
        }
    }
    Err(Exception::badarg_no_interner())
}

/// Enforce OTP's post-parse rule: `deterministic` and `local` together is
/// `badarg` (`external.c::parse_t2b_opts`: `if (deterministic && local) return
/// 0;`).
fn check_t2b_option_combo(opts: &T2bOptions) -> Result<(), Exception> {
    if opts.deterministic && opts.local {
        return Err(Exception::badarg_no_interner());
    }
    Ok(())
}

/// Parse a full `term_to_binary/2`-style option list into [`T2bOptions`].
///
/// This is the single source of truth for the `term_to_binary/2`,
/// `term_to_iovec/2`, and `external_size/2` option surfaces (OTP's
/// `parse_t2b_opts` is shared the same way across `term_to_binary_2`,
/// `term_to_iovec_2`, and `external_size_2`). It enforces the proper-list
/// requirement, per-option validation, and the `deterministic`/`local`
/// mutual-exclusion. `badarg` on any malformed input.
pub(crate) fn parse_t2b_option_list(opts: &Term) -> Result<T2bOptions, Exception> {
    let options = proper_list(opts).ok_or_else(Exception::badarg_no_interner)?;
    let mut parsed = T2bOptions::default();
    for opt in &options {
        parse_t2b_option(opt, &mut parsed)?;
    }
    check_t2b_option_combo(&parsed)?;
    Ok(parsed)
}

/// Apply the `nonode@nohost` -> live-node-atom rewrite to a term, if warranted.
///
/// This is called after `term_to_binary` collects the raw ETF bytes but before
/// emitting the result, so it operates on the term tree rather than the bytes.
/// Returns a clone of `term` with any `nonode@nohost` Pid node atoms replaced
/// by the live node name (when a distributed node is running).
///
/// DREAM implements this as a term-level rewrite rather than a byte-level
/// patch to stay in the clean domain of `Term` operations; the ETF encoding
/// then faithfully encodes the corrected term.
fn rewrite_nonode_pids(term: &Term) -> Term {
    let live = match crate::lifecycle::live_node_atom() {
        Some(n) => n,
        None => return term.clone(), // non-distributed, no rewrite needed
    };
    static NONODE: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let nonode = NONODE.get_or_init(|| {
        erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("nonode@nohost is valid")
    });
    rewrite_pids_inner(term, nonode, &live)
}

fn rewrite_pids_inner(term: &Term, nonode: &erly_symbols::Atom, live: &erly_symbols::Atom) -> Term {
    match term.view() {
        ReprView::Pid(p) => {
            if p.inner().node() == nonode {
                // Re-stamp the Pid with the live node name.
                let old = p.inner();
                let new_erl =
                    erly_symbols::Pid::new(live.clone(), old.id(), old.serial(), old.creation());
                Term::pid(dreamvm_term::Pid::new(new_erl))
            } else {
                term.clone()
            }
        }
        ReprView::Tuple(elems) => Term::tuple(
            elems
                .iter()
                .map(|e| rewrite_pids_inner(e, nonode, live))
                .collect(),
        ),
        ReprView::Cons(cell_h, cell_t) => {
            let h = rewrite_pids_inner(cell_h, nonode, live);
            let t = rewrite_pids_inner(cell_t, nonode, live);
            Term::cons(h, t)
        }
        ReprView::Map(sm) => Term::map_from_pairs(
            sm.iter()
                .map(|(k, v)| {
                    (
                        rewrite_pids_inner(k, nonode, live),
                        rewrite_pids_inner(v, nonode, live),
                    )
                })
                .collect(),
        ),
        ReprView::HamtMap(hamt) => Term::map_from_pairs(
            hamt.iter()
                .map(|(k, v)| {
                    (
                        rewrite_pids_inner(k, nonode, live),
                        rewrite_pids_inner(v, nonode, live),
                    )
                })
                .collect(),
        ),
        // All other shapes carry no Pid nodes to rewrite.
        _ => term.clone(),
    }
}

/// Encode `term` to ETF bytes, applying the nonode rewrite and optional zlib
/// compression according to `opts`.
///
/// Format (compressed):
/// ```text
/// [131, 80, u32_big_endian(uncompressed_len), ...zlib_deflated_raw_etf...]
/// ```
/// Format (uncompressed, fallback when compression is no smaller):
/// ```text
/// [131, ...raw_etf...]
/// ```
///
/// OTP source: `external.c` `erts_term_to_binary_simple`.
pub(crate) fn encode_term(term: &Term, opts: &T2bOptions) -> Result<Vec<u8>, Exception> {
    let rewritten = rewrite_nonode_pids(term);
    let bytes = dreamvm_etf::term_to_binary_opts(&rewritten, opts.minor_version)
        .map_err(|_| Exception::badarg_no_interner())?;
    let level = match opts.compression {
        None | Some(0) => return Ok(bytes),
        Some(l) => l,
    };

    // bytes[0] is the 131 version prefix. The raw ETF content is bytes[1..].
    // OTP compresses bytes[1..] (the post-version content) and frames with
    // VERSION_MAGIC | COMPRESSED | 4-byte uncompressed size | deflated.
    let raw = &bytes[1..];
    let uncompressed_len = raw.len();
    compress_raw_etf(raw, uncompressed_len, level)
        .unwrap_or(bytes) // fall back to uncompressed on failure/size increase
        .pipe(Ok)
}

/// Trait to let `.pipe(Ok)` flow idiomatically.
trait Pipe: Sized {
    fn pipe<F, R>(self, f: F) -> R
    where
        F: FnOnce(Self) -> R,
    {
        f(self)
    }
}
impl<T> Pipe for T {}

/// Deflate `raw_etf` (the post-131 bytes) and wrap in the COMPRESSED_EXT
/// framing.  Returns `None` if the compressed output would be >= the
/// uncompressed size (OTP's fallback condition) or if zlib fails.
fn compress_raw_etf(raw: &[u8], uncompressed_len: usize, level: u8) -> Option<Vec<u8>> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    let flate_level = Compression::new(u32::from(level));
    let mut encoder = ZlibEncoder::new(Vec::new(), flate_level);
    encoder.write_all(raw).ok()?;
    let compressed = encoder.finish().ok()?;

    // OTP only uses the compressed form if it is strictly smaller than the
    // uncompressed form minus the 5-byte COMPRESSED_EXT overhead:
    // `dest_len = real_size - 5`.
    let overhead = 5usize; // 1 (COMPRESSED tag) + 4 (uncompressed size)
    if compressed.len() >= uncompressed_len.saturating_sub(overhead) {
        return None;
    }

    let mut out = Vec::with_capacity(6 + compressed.len());
    out.push(131u8); // VERSION_MAGIC
    out.push(80u8); // COMPRESSED tag ('P')
    let ulen = uncompressed_len as u32;
    out.extend_from_slice(&ulen.to_be_bytes());
    out.extend_from_slice(&compressed);
    Some(out)
}

// ---------------------------------------------------------------------------
// Rust-callable encode-options surface (v0.8 B6 term services)
// ---------------------------------------------------------------------------
//
// The codec's external encoding gains a named options struct so real consumers
// -- content addressing, signatures -- can ask for the guarantees by name
// instead of relying on the (in OTP: unspecified) plain map order. This is a
// thin public adapter over the shipped `term_to_binary/2` machinery
// ([`T2bOptions`] + [`encode_term`]); it re-uses the same encoder, so its bytes
// are byte-identical to the BIF for the same options. Canonical-by-default
// stays: DREAM's map encoding is already term-sorted, so `deterministic` changes
// no output (it is validated and honoured as a documented guarantee, not a
// transform).

/// Options for the Rust-callable external-term encoder ([`term_to_external`]) --
/// the design's `term_to_binary` options surface (`02` "Term services").
#[derive(Debug, Clone, Default)]
pub struct EncodeOptions {
    /// Reproducible-across-runs encoding (OTP 26+ `deterministic`). DREAM's
    /// encoder is already canonical (term-sorted map keys, no hash-seed
    /// nondeterminism), so this is a validated guarantee, not a transform.
    /// Mutually exclusive with `local` (OTP rule).
    pub deterministic: bool,
    /// Compression level. `None` or `Some(0)` emits the uncompressed form;
    /// `Some(1..=9)` applies zlib deflate with the COMPRESSED_EXT framing,
    /// falling back to uncompressed when that would not be smaller (OTP's
    /// `erts_term_to_binary_simple` behaviour). Levels above 9 are clamped by
    /// the underlying encoder's validation.
    pub compressed: Option<u8>,
    /// ETF atom/float tag set (`{minor_version, V}`): `V2` (default) emits
    /// modern UTF-8 atoms + `NEW_FLOAT_EXT`; `V1`/`V0` emit the legacy tags
    /// byte-for-byte with OTP.
    pub minor_version: dreamvm_etf::MinorVersion,
    /// Node-local encoding optimisation (OTP 26+ `local`). DREAM encodes
    /// single-node terms identically to the portable form, so this is
    /// accepted-and-validated only. Mutually exclusive with `deterministic`.
    pub local: bool,
}

/// Why a [`term_to_external`] encode was rejected. Mirrors the BIF's `badarg`
/// surface as a typed Rust error (a native caller gets a value, not an
/// Erlang exception).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    /// `deterministic` and `local` were both set (OTP's
    /// `parse_t2b_opts` mutual-exclusion: `if (deterministic && local) return
    /// 0 /* badarg */;`).
    DeterministicAndLocal,
    /// The term could not be encoded to the external term format.
    Encode,
}

/// Encode `term` to external-term-format bytes with `opts` -- the Rust-callable
/// twin of `erlang:term_to_binary/2`, byte-identical for the same options.
///
/// A caller holding an [`dreamvm_term::OffHeapTerm`] (the design's `OwnedTerm`)
/// passes it directly; it derefs to `&Term`.
pub fn term_to_external(term: &Term, opts: &EncodeOptions) -> Result<Vec<u8>, EncodeError> {
    // OTP's post-parse mutual-exclusion (see `check_t2b_option_combo`).
    if opts.deterministic && opts.local {
        return Err(EncodeError::DeterministicAndLocal);
    }
    let t2b = T2bOptions {
        compression: opts.compressed,
        deterministic: opts.deterministic,
        local: opts.local,
        minor_version: opts.minor_version,
    };
    encode_term(term, &t2b).map_err(|_| EncodeError::Encode)
}

// ---------------------------------------------------------------------------
// BIFs
// ---------------------------------------------------------------------------

/// Input bytes per reduction charged for `binary_to_term/1,2` (K3 Gap B
/// residual). OTP decodes the external-term payload byte-by-byte, decrementing
/// a `reds` budget and charging `BUMP_REDS(p, consumed / B2T_BYTES_PER_REDUCTION)`
/// where `B2T_BYTES_PER_REDUCTION = 128` (`erts/emulator/beam/external.c:1914`).
/// DREAM mirrors the proportionality by charging `input_byte_len / 128`
/// post-hoc -- derived from the payload the decode walk already consumed, so
/// there is no separate pre-dispatch sizing walk. A payload below the divisor
/// charges 0 extra (the flat base cost still applies), matching OTP's baseline
/// for tiny terms.
///
/// Note: `term_to_binary/1,2` is deliberately NOT charged proportionally.
/// Measured against OTP 29.0.1, `term_to_binary` charges a FLAT ~1 reduction
/// even for a 1,000,000-node term (deep or flat) -- its trapping size/encode
/// passes only decrement the reduction budget when a magic-bin trap context is
/// in play, which the common in-one-pass path does not create. Charging it
/// proportionally would DIVERGE from C BEAM; BEAM-compat is non-negotiable, so
/// it keeps `cost = 1`. (`external.c` `term_to_binary_1` fast path
/// `BUMP_REDS(p, 1)` and the `enc_term_int` ctx-gated `--r`.)
const B2T_BYTES_PER_REDUCTION: usize = 128;

/// Record the post-hoc reduction charge for a `binary_to_term` decode over
/// `byte_len` input bytes. The interpreter's process-BIF dispatch path drains
/// and charges it after the body returns (see
/// `dreamvm_error::extra_reductions`).
fn charge_b2t_reductions(byte_len: usize) {
    let reds = (byte_len / B2T_BYTES_PER_REDUCTION).min(u32::MAX as usize) as u32;
    dreamvm_error::extra_reductions::charge_extra_reductions(reds);
}

/// `erlang:term_to_binary/1` -- serialise to the external term format.
#[dreamvm_bif_macro::bif(module = "erlang", name = "term_to_binary", arity = 1, cost = 1)]
pub fn bif_term_to_binary_1(term: Term) -> Result<Term, Exception> {
    let opts = T2bOptions::default();
    let bytes = encode_term(&term, &opts)?;
    Ok(Term::binary(bytes))
}

/// `erlang:term_to_binary/2` -- serialise with options.
///
/// Recognised options: `compressed`, `{compressed, Level}`, `{minor_version, V}`.
/// Compression uses real zlib deflate (flate2) when Level > 0.
#[dreamvm_bif_macro::bif(module = "erlang", name = "term_to_binary", arity = 2, cost = 1)]
pub fn bif_term_to_binary_2(term: Term, opts: Term) -> Result<Term, Exception> {
    let options = proper_list(&opts).ok_or_else(|| term_to_binary_2_badarg(&term, &opts))?;
    let mut parsed = T2bOptions::default();
    for opt in &options {
        parse_t2b_option(opt, &mut parsed).map_err(|_| term_to_binary_2_badarg(&term, &opts))?;
    }
    check_t2b_option_combo(&parsed).map_err(|_| term_to_binary_2_badarg(&term, &opts))?;
    let bytes = encode_term(&term, &parsed).map_err(|_| term_to_binary_2_badarg(&term, &opts))?;
    Ok(Term::binary(bytes))
}

// ---------------------------------------------------------------------------
// erlang:term_to_iovec/1,2
// ---------------------------------------------------------------------------
//
// OTP source: `erts/preloaded/src/erlang.erl` -- `term_to_iovec/1` and
// `term_to_iovec/2` are NIF stubs (`erlang:nif_error(undefined)`). The C
// implementation can scatter large off-heap refc binaries directly into the
// iovec rather than copying them into the output binary.
//
// DREAM does not yet have sub-binary / refc-binary tracking; all binaries
// are heap binaries. The single-element-list form `[term_to_binary(T)]` is
// therefore byte-identical to OTP's iovec (flattened). The OTP spec says:
//   "iolist_to_binary(term_to_iovec(Term)) will produce exactly the same
//    result as term_to_binary(Term)."
// A single-binary iovec satisfies this property.
//
// Both `/1` and `/2` accept the same option set as `term_to_binary/2`.
// Residual: full scatter-gather refc-binary path deferred -- tracked in
// `docs/crates/dreamvm-bif-erlang.md` deferred section.

/// `erlang:term_to_iovec/1` -- serialise to an iovec (list of binaries).
///
/// Returns `[term_to_binary(Term)]` -- a single-binary list.  Flattening the
/// iovec via `iolist_to_binary/1` produces exactly `term_to_binary(Term)`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `term_to_iovec/1` (NIF stub);
/// `erts/emulator/beam/erl_bif_binary.c` `binary_term_to_iovec_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "term_to_iovec", arity = 1, cost = 1)]
pub fn bif_term_to_iovec_1(term: Term) -> Result<Term, Exception> {
    let opts = T2bOptions::default();
    let bytes = encode_term(&term, &opts)?;
    let bin = Term::binary(bytes);
    // Single-element proper list: [bin].
    Ok(Term::cons(bin, Term::nil()))
}

/// `erlang:term_to_iovec/2` -- serialise with options, returning an iovec.
///
/// Accepts the same option set as `term_to_binary/2` (`compressed`,
/// `{compressed, L}`, `{minor_version, V}`).  Deterministic and local options
/// are validated for OTP compat but do not change the output (DREAM always
/// emits the canonical wire shape).  Unrecognised options raise `badarg`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `term_to_iovec/2` (NIF stub);
/// `erts/emulator/beam/erl_bif_binary.c` `binary_term_to_iovec_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "term_to_iovec", arity = 2, cost = 1)]
pub fn bif_term_to_iovec_2(term: Term, opts: Term) -> Result<Term, Exception> {
    let options = proper_list(&opts).ok_or_else(Exception::badarg_no_interner)?;
    let mut parsed = T2bOptions::default();
    for opt in &options {
        parse_t2b_option_iovec(opt, &mut parsed)?;
    }
    check_t2b_option_combo(&parsed)?;
    let bytes = encode_term(&term, &parsed)?;
    let bin = Term::binary(bytes);
    Ok(Term::cons(bin, Term::nil()))
}

/// Extended option parser for `term_to_iovec/2`.
///
/// Accepts everything [`parse_t2b_option`] accepts (including `deterministic`
/// and `local`), plus the `iovec` atom -- the OTP option that is only valid
/// for `term_to_iovec/2` (`external.c::parse_t2b_opts` guards it behind
/// `iovecp`). DREAM always returns a single-binary iovec, so `iovec` is
/// accepted-and-validated with no effect.
fn parse_t2b_option_iovec(opt: &Term, out: &mut T2bOptions) -> Result<(), Exception> {
    if atom_is(opt, "iovec") {
        return Ok(());
    }
    parse_t2b_option(opt, out)
}

/// Extract the byte slice from a binary term, or `badarg`.
fn binary_bytes(term: &Term) -> Result<&[u8], Exception> {
    match term.view() {
        ReprView::Binary(bytes) => Ok(bytes),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// binary_to_term [safe] enforcement + limits
// ---------------------------------------------------------------------------
//
// OTP's `safe` option (`am_safe` in `external.c`) restricts decoding along two
// independent axes (NOT a blanket "no funs" rule -- modern OTP `[safe]` decodes
// funs fine as long as these two constraints hold):
//
//   1. **No new atoms.** Every atom reference must resolve to an atom already in
//      the atom table. `dec_atom` under `ERTS_DIST_EXT_BTT_SAFE` uses
//      `erts_atom_get` (lookup-only) instead of `erts_atom_put`
//      (create-or-lookup), so a novel atom aborts the decode
//      (`external.c` `dec_atom`). This applies to every tag that carries an
//      atom, including the module/function atoms of NEW_FUN_EXT and EXPORT_EXT.
//
//   2. **EXPORT_EXT active-export liveness.** An `fun M:F/A` external reference
//      (EXPORT_EXT, tag 113) is rejected unless `M:F/A` is a *currently-loaded*
//      export, EVEN WHEN all three atoms already exist. OTP's EXPORT_EXT decode
//      arm calls `erts_active_export_entry(mod, name, arity)` and aborts if it
//      returns NULL (`external.c:5011-5014`). This liveness check is gated on
//      `ERTS_DIST_EXT_BTT_SAFE` and applies ONLY to EXPORT_EXT -- NEW_FUN_EXT
//      (a local closure) carries no module-loaded requirement and is decoded
//      without any `erts_active_export_entry` call (`external.c:5081-5155`).
//
// DREAM's approach:
//
//   - Axis 1 lives in dreamvm-etf: `binary_to_term_with_opts` runs a byte-level
//     prescan BEFORE the full decode, walking all atom tags in the raw ETF bytes
//     and rejecting any atom name not already in the node atom table (via
//     `ProcessTable::atom_table()`). This mirrors `erts_atom_get` vs
//     `erts_atom_put`.
//
//   - Axis 2 lives HERE, in the BIF tier: dreamvm-etf has no code table, so it
//     cannot answer "is M:F/A a loaded export". After the term decodes (the
//     atom-gate already ran, so no novel atoms were created), this module walks
//     the decoded term for external-fun (`FunKind::External`) values and rejects
//     with `badarg` if any of their MFAs is not a currently-loaded export.
//     A post-decode walk-then-reject is observably identical to OTP's
//     reject-during-decode for `[safe]`: the only observable difference would be
//     a value-vs-`badarg`, and there is no intervening side effect OTP lacks
//     (the atom-gate already blocked novel-atom creation; no atoms are interned
//     on the safe path).
//
// `max_term_depth` and `max_term_size` are DREAM-specific extensions: they cap
// the raw payload size and the nesting depth before decode begins. OTP's
// equivalent bounds are the C-stack for depth and the 32 MB COMPRESSED_EXT
// guard for size (`dest_len > 32*1024*1024` in `external.c`). DREAM makes
// both tunable per call.
//
// OTP source: `external.c` `binary_to_term_2` -- `opts |= ERTS_DIST_EXT_BTT_SAFE`;
// `dec_term` depth bounded by C-stack; size guard at `dest_len > 32*1024*1024`.

/// `erlang:binary_to_term/1` -- decode from the external term format.
///
/// Malformed or truncated bytes raise `badarg`, matching OTP.
///
/// A non-safe decode interns every atom the payload carries into the node atom
/// table (OTP's `dec_atom` -> `erts_atom_put`), so a novel atom decoded here is
/// thereafter resolvable -- and a later `binary_to_term(Bin, [safe])` of the
/// same atom succeeds.  This requires the node atom table, so the BIF is
/// `wants_process = true` and is wired into `PROCESS_BIF_REGISTRY` (in
/// `process.rs`).
///
/// OTP source: `external.c` `binary_to_term_1` -> `dec_term` -> `dec_atom`
/// (`erts_atom_put` when the safe flag is clear, ~3055-3067).
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_binary_to_term_1(
    _caller: &Pid,
    bin: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let bytes = binary_bytes(&bin)?;
    // K3 Gap B: charge size-proportional reductions for the decode walk, derived
    // from the payload byte count we are about to traverse (no separate sizing
    // pass). OTP `BUMP_REDS(p, consumed / 128)`.
    charge_b2t_reductions(bytes.len());
    // Intern atoms into the node table before the decode (OTP's non-safe
    // `erts_atom_put`). The walker scans the raw ETF payload, so strip the 131
    // version byte first (same offset the safe prescan uses). Best-effort:
    // payload shapes the byte-walk cannot reach are left to the full decode,
    // which is the authority for badarg. Interning failure here must not reject
    // an otherwise-valid payload.
    if bytes.len() > 1 {
        let _ = dreamvm_etf::intern_atoms(&bytes[1..], table.atom_table());
    }
    dreamvm_etf::binary_to_term(bytes).map_err(|_| Exception::badarg_no_interner())
}

/// `erlang:binary_to_term/2` -- decode with options.
///
/// Recognised options:
///
/// - `safe`: restrict decoding to (1) atoms already present in the node atom
///   table -- pre-scanned via `erts_atom_get`-equivalent lookup in dreamvm-etf,
///   no new atoms created -- and (2) external `fun M:F/A` references
///   (EXPORT_EXT) whose MFA is a currently-loaded export. Modern OTP `[safe]`
///   does NOT blanket-reject funs: a NEW_FUN_EXT or an EXPORT_EXT for a loaded
///   MFA decodes fine. The EXPORT_EXT liveness check mirrors OTP's
///   `erts_active_export_entry` call under `ERTS_DIST_EXT_BTT_SAFE` and is
///   enforced here by a post-decode walk (dreamvm-etf has no code table).
///   OTP source: `external.c` `binary_to_term_2`; the EXPORT_EXT liveness gate
///   at `external.c:5011-5014`.
///
/// - `{max_term_depth, N}`: reject the payload if its nesting depth exceeds `N`.
///   DREAM-specific extension; OTP's bound is the C-stack depth.
///
/// - `{max_term_size, M}`: reject the payload if its raw byte count exceeds `M`.
///   DREAM-specific extension; OTP analogues the 32 MB COMPRESSED_EXT guard
///   (`dest_len > 32*1024*1024` in `external.c`).
///
/// - `used`: return `{Term, BytesUsed}` instead of `Term`, where `BytesUsed` is
///   the number of input bytes the decode consumed (the version byte plus the
///   term body, excluding any trailing bytes). For a COMPRESSED_EXT payload the
///   count is the *compressed* outer length, not the decompressed size --
///   matching OTP, which reports the bytes physically read from the binary.
///   OTP source: `external.c` `binary_to_term_int` with `ERTS_DIST_EXT_BTT_USED`.
///
/// `[]` or missing options: same as `binary_to_term/1`.
/// Any other option or a non-proper option list is `badarg`.
///
/// OTP source: `external.c` `binary_to_term_2`.
///
/// `wants_process = true`, so the `#[bif]` macro does not submit it to the BIF
/// inventory; the generated `bif_binary_to_term_2_shim` is wired into
/// `PROCESS_BIF_REGISTRY` (in `process.rs`) so the BIF is reachable from BEAM
/// bytecode.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_binary_to_term_2(
    _caller: &Pid,
    bin: Term,
    opts: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let options = proper_list(&opts).ok_or_else(Exception::badarg_no_interner)?;
    let mut safe = false;
    let mut used = false;
    let mut limits = DecodeLimits::default();
    for opt in &options {
        if atom_is(opt, "safe") {
            safe = true;
        } else if atom_is(opt, "used") {
            // `used` makes the result `{Term, BytesUsed}` -- the count of input
            // bytes the decode consumed (OTP `ERTS_DIST_EXT_BTT_USED`).
            used = true;
        } else if let ReprView::Tuple(elems) = opt.view()
            && elems.len() == 2
        {
            if atom_is(&elems[0], "max_term_depth") {
                match as_int(&elems[1]) {
                    Some(n) if n > 0 && n <= u32::MAX as i64 => {
                        limits.max_depth = n as u32;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
            } else if atom_is(&elems[0], "max_term_size") {
                match as_int(&elems[1]) {
                    Some(n) if n > 0 => {
                        limits.max_size_bytes = n as usize;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
            } else {
                return Err(Exception::badarg_no_interner());
            }
        } else {
            return Err(Exception::badarg_no_interner());
        }
    }
    let bytes = binary_bytes(&bin)?;
    // K3 Gap B: charge size-proportional reductions for the decode walk (see
    // `binary_to_term/1`). OTP `BUMP_REDS(p, consumed / 128)`.
    charge_b2t_reductions(bytes.len());
    // Non-safe decode interns every decoded atom into the node table (OTP's
    // `dec_atom` -> `erts_atom_put`); the safe path only looks atoms up
    // (`erts_atom_get`, handled inside `binary_to_term_with_opts`'s prescan) and
    // must not create new atoms. Strip the 131 version byte first, then
    // best-effort intern as in `binary_to_term/1`.
    if !safe && bytes.len() > 1 {
        let _ = dreamvm_etf::intern_atoms(&bytes[1..], table.atom_table());
    }

    // `binary_to_term_with_opts` runs the size/depth caps and (under `safe`) the
    // atom prescan, then decodes. When `used` was requested we additionally need
    // the consumed-byte count, which the used-aware codec reports; running both
    // would decode twice, so for the `used` path we decode once via the
    // used-aware form and apply the same gates here.
    let (decoded, used_count) = if used {
        // Enforce the size cap before decoding (the depth cap and safe prescan
        // are applied by binary_to_term_with_opts; replicate the size guard and
        // safe prescan inline so the `used` path honours every option).
        if bytes.len() > limits.max_size_bytes {
            return Err(Exception::badarg_no_interner());
        }
        if safe && bytes.len() > 1 {
            dreamvm_etf::prescan_atoms_safe(&bytes[1..], table.atom_table())
                .map_err(|_| Exception::badarg_no_interner())?;
        }
        dreamvm_etf::binary_to_term_used(bytes).map_err(|_| Exception::badarg_no_interner())?
    } else {
        let term = dreamvm_etf::binary_to_term_with_opts(bytes, safe, table.atom_table(), limits)
            .map_err(|_| Exception::badarg_no_interner())?;
        (term, 0)
    };

    // EXPORT_EXT active-export liveness (OTP `external.c:5011-5014`): under
    // `[safe]`, an external `fun M:F/A` reference must name a currently-loaded
    // export, even when all three atoms already exist. dreamvm-etf has no code
    // table, so the gate runs here as a post-decode walk. The atom-gate above
    // already rejected novel atoms, so no observable side effect (atom creation)
    // happens between decode and this check that OTP would not have.
    if safe && !all_external_funs_loaded(&decoded, table) {
        return Err(Exception::badarg_no_interner());
    }

    if used {
        // OTP returns `{Term, BytesUsed}` for the `used` option.
        Ok(Term::tuple(vec![decoded, Term::from(used_count as i64)]))
    } else {
        Ok(decoded)
    }
}

/// Walk `term` and return `false` if any external `fun M:F/A` value
/// (`FunKind::External`, produced by an EXPORT_EXT tag) names an MFA that is not
/// a currently-loaded export.
///
/// "Loaded export" is the same two-source test `erlang:function_exported/3`
/// uses: a builtin (in `BIF_REGISTRY` / `PROCESS_BIF_REGISTRY`, DREAM's
/// `erts_is_builtin` equivalent) or an entry in the per-Scheduler
/// `ExportRegistry` reached through `ProcessTable::export_lookup`. This mirrors
/// OTP's `erts_active_export_entry`, which resolves BIF stub exports and loaded
/// user-module exports alike against the active code index.
///
/// Local closures (`FunKind::External` false, i.e. NEW_FUN_EXT) carry no
/// module-loaded requirement and are never liveness-checked, matching OTP
/// (`external.c:5081-5155` has no `erts_active_export_entry` call). The walk
/// still recurses into a local fun's captured environment so a loaded-export
/// gate nested inside one is not missed.
fn all_external_funs_loaded(term: &Term, table: &ProcessTable) -> bool {
    match term.view() {
        ReprView::Fun(closure) => {
            if closure.kind == FunKind::External {
                let module = &closure.module;
                let function = &closure.function;
                let arity = closure.arity;
                let is_loaded = crate::process::is_builtin_by_idx(module, function, arity)
                    || table.export_lookup().is_some_and(|lookup| {
                        lookup.is_exported(module.atom(), function.atom(), arity)
                    });
                if !is_loaded {
                    return false;
                }
            }
            closure
                .env
                .iter()
                .all(|t| all_external_funs_loaded(t, table))
        }
        ReprView::Tuple(elems) => elems.iter().all(|t| all_external_funs_loaded(t, table)),
        ReprView::Cons(head, tail) => {
            all_external_funs_loaded(head, table) && all_external_funs_loaded(tail, table)
        }
        ReprView::Map(map) => map
            .iter()
            .all(|(k, v)| all_external_funs_loaded(k, table) && all_external_funs_loaded(v, table)),
        ReprView::HamtMap(map) => map
            .iter()
            .all(|(k, v)| all_external_funs_loaded(k, table) && all_external_funs_loaded(v, table)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::ReprOwned;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::ProcessTable;
    use dreamvm_term::{Pid, Port, Ref};
    use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};

    use super::*;

    /// Build a minimal `ProcessTable` for tests that exercise the
    /// `wants_process`-gated `binary_to_term/2` inner function.
    fn make_proc_table() -> ProcessTable {
        let at = Arc::new(AtomTable::default());
        ProcessTable::new(at)
    }

    /// A dummy caller pid for process-context tests.
    fn dummy_pid() -> Pid {
        let erl = ErlPid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            0,
            0,
            0,
        );
        Pid::new(erl)
    }

    /// Call `bif_binary_to_term_1_inner` with a fresh process table.
    fn bif_binary_to_term_1_inner(bin: Term) -> Result<Term, Exception> {
        let pid = dummy_pid();
        let mut pt = make_proc_table();
        super::bif_binary_to_term_1_inner(&pid, bin, &mut pt)
    }

    /// Call `bif_binary_to_term_2_inner` with a fresh process table.
    fn b2t_2(bin: Term, opts: Term) -> Result<Term, Exception> {
        let pid = dummy_pid();
        let mut pt = make_proc_table();
        bif_binary_to_term_2_inner(&pid, bin, opts, &mut pt)
    }

    fn atom(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn nonode() -> Atom {
        Atom::from_utf8(b"nonode@nohost").expect("nonode@nohost is a valid atom")
    }

    fn list(elems: Vec<Term>) -> Term {
        let mut acc = Term::nil();
        for e in elems.into_iter().rev() {
            acc = Term::cons(e, acc);
        }
        acc
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term::tuple(elems)
    }

    // --- term_to_binary/1 round-trips through binary_to_term/1 ---

    fn rt(term: Term) {
        let bin = bif_term_to_binary_1_inner(term.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary, got {:?}", bin);
        };
        assert_eq!(bytes[0], 131, "external format must carry the 131 prefix");
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(out, term, "round-trip must preserve the term");
    }

    #[test]
    fn round_trip_int_boundary() {
        rt(Term::from(0i64));
        rt(Term::from(255i64));
        rt(Term::from(256i64));
        rt(Term::from(-1i64));
        rt(Term::from(i64::MAX));
    }

    #[test]
    fn round_trip_bigint() {
        let n = num_bigint::BigInt::from(1u64) << 100;
        rt(Term::bigint(n));
    }

    #[test]
    fn round_trip_float_atom_binary() {
        rt(Term::float(-1.5));
        rt(atom("hello"));
        rt(Term::binary(vec![1, 2, 3, 255, 0]));
    }

    #[test]
    fn round_trip_tuple_list_nested() {
        rt(tuple(vec![Term::from(1i64), atom("ok"), Term::from(2i64)]));
        rt(list(vec![Term::from(10i64), Term::from(20i64)]));
        rt(tuple(vec![
            list(vec![Term::from(1i64), Term::from(2i64)]),
            atom("nested"),
        ]));
    }

    #[test]
    fn round_trip_map() {
        // Phoenix stores maps via term_to_binary; this is the headline case.
        let m = Term::map_from_pairs(vec![
            (atom("a"), Term::from(1i64)),
            (atom("b"), list(vec![Term::from(2i64), Term::from(3i64)])),
        ]);
        rt(m);
    }

    /// `term_to_binary/2` with `[deterministic]` must emit canonical term-sorted
    /// map keys, byte-identical to OTP 29.0.1's `[deterministic]` output -- and,
    /// because DREAM's default map encoding is *already* canonical (the
    /// `dreamvm-term` sorted-map invariant), identical to the no-option form too.
    ///
    /// This is the real ETF map-order parity contract (task #33): plain
    /// `term_to_binary` map order is unspecified in OTP (atom-id order for small
    /// maps, HAMT-hash order for large -- neither reproducible across OTP node
    /// restarts), so the only order a caller can rely on across a DREAM/OTP
    /// boundary is `[deterministic]`. DREAM matches it exactly.
    ///
    /// OTP 29.0.1: `term_to_binary(#{a=>1,b=>2,c=>3}, [deterministic])`
    ///   => [131,116,0,0,0,3, 119,1,97,97,1, 119,1,98,97,2, 119,1,99,97,3]
    #[test]
    fn t2b_2_deterministic_matches_otp_canonical_map_order() {
        // Scrambled insertion order; the sorted-map invariant canonicalises it.
        let m = Term::map_from_pairs(vec![
            (atom("c"), Term::from(3i64)),
            (atom("a"), Term::from(1i64)),
            (atom("b"), Term::from(2i64)),
        ]);
        let otp_deterministic_golden: &[u8] = &[
            131, 116, 0, 0, 0, 3, // MAP_EXT, arity 3
            119, 1, 97, 97, 1, // a => 1
            119, 1, 98, 97, 2, // b => 2
            119, 1, 99, 97, 3, // c => 3
        ];

        let det = bif_term_to_binary_2_inner(m.clone(), list(vec![atom("deterministic")])).unwrap();
        let ReprView::Binary(det_bytes) = det.view() else {
            panic!("term_to_binary/2 must return a binary");
        };
        assert_eq!(
            det_bytes, otp_deterministic_golden,
            "[deterministic] must byte-match OTP's canonical (term-sorted) map order"
        );

        // The default (no-option) form is already canonical, so it must equal the
        // deterministic form: DREAM never emits OTP's non-reproducible plain order.
        let plain = bif_term_to_binary_1_inner(m).unwrap();
        let ReprView::Binary(plain_bytes) = plain.view() else {
            panic!("term_to_binary/1 must return a binary");
        };
        assert_eq!(
            plain_bytes, det_bytes,
            "DREAM's default map order is already canonical == [deterministic]"
        );
    }

    /// The Rust-callable [`term_to_external`] with `deterministic` must produce
    /// the SAME bytes as the `term_to_binary/2 [deterministic]` BIF -- it shares
    /// the encoder -- so it byte-matches OTP 29.0.1's canonical map order (the
    /// golden pinned in `t2b_2_deterministic_matches_otp_canonical_map_order`).
    #[test]
    fn term_to_external_deterministic_matches_the_bif_and_otp() {
        let m = Term::map_from_pairs(vec![
            (atom("c"), Term::from(3i64)),
            (atom("a"), Term::from(1i64)),
            (atom("b"), Term::from(2i64)),
        ]);
        let otp_golden: &[u8] = &[
            131, 116, 0, 0, 0, 3, // MAP_EXT, arity 3
            119, 1, 97, 97, 1, // a => 1
            119, 1, 98, 97, 2, // b => 2
            119, 1, 99, 97, 3, // c => 3
        ];
        let opts = EncodeOptions {
            deterministic: true,
            ..EncodeOptions::default()
        };
        assert_eq!(
            super::term_to_external(&m, &opts).unwrap(),
            otp_golden,
            "term_to_external([deterministic]) must byte-match OTP's canonical map order"
        );

        // Byte-identical to the BIF path on the same term/options.
        let via_bif = bif_term_to_binary_1_inner(m).unwrap();
        let ReprView::Binary(bif_bytes) = via_bif.view() else {
            panic!("term_to_binary/1 must return a binary");
        };
        assert_eq!(
            super::term_to_external(
                &Term::map_from_pairs(vec![
                    (atom("a"), Term::from(1i64)),
                    (atom("b"), Term::from(2i64)),
                    (atom("c"), Term::from(3i64)),
                ]),
                &opts
            )
            .unwrap(),
            bif_bytes,
            "the Rust encode surface shares the BIF encoder byte-for-byte"
        );
    }

    /// `deterministic` and `local` together is rejected (OTP's mutual-exclusion),
    /// surfaced as a typed Rust error rather than an Erlang `badarg`.
    #[test]
    fn term_to_external_rejects_deterministic_and_local() {
        let opts = EncodeOptions {
            deterministic: true,
            local: true,
            ..EncodeOptions::default()
        };
        assert_eq!(
            super::term_to_external(&atom("x"), &opts),
            Err(EncodeError::DeterministicAndLocal)
        );
    }

    /// A compressed encode round-trips back through `binary_to_term` and carries
    /// the COMPRESSED_EXT (80) tag for a compressible input.
    #[test]
    fn term_to_external_compressed_round_trips() {
        let big: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
        let term = Term::binary(big);
        let opts = EncodeOptions {
            compressed: Some(6),
            ..EncodeOptions::default()
        };
        let bytes = super::term_to_external(&term, &opts).unwrap();
        assert_eq!(bytes[0], 131, "ETF version prefix");
        assert_eq!(bytes[1], 80, "COMPRESSED_EXT tag for compressible input");
        let out = bif_binary_to_term_1_inner(Term::binary(bytes)).unwrap();
        assert_eq!(out, term, "compressed encode must round-trip");
    }

    // --- binary_to_term badarg on malformed bytes ---

    #[test]
    fn binary_to_term_malformed_is_badarg() {
        // Empty binary, wrong version, truncated.
        for bad in [vec![], vec![130, 97, 1], vec![131, 97]] {
            let r = bif_binary_to_term_1_inner(Term::binary(bad));
            assert!(r.is_err(), "malformed bytes must be badarg");
        }
    }

    #[test]
    fn binary_to_term_non_binary_is_badarg() {
        assert!(bif_binary_to_term_1_inner(Term::from(42i64)).is_err());
    }

    // --- term_to_binary/2 option handling ---

    #[test]
    fn t2b_2_accepts_valid_options() {
        let term = atom("x");
        for opts in [
            list(vec![]),
            list(vec![atom("compressed")]),
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(1i64)])]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(0i64)])]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(2i64)])]),
        ] {
            assert!(
                bif_term_to_binary_2_inner(term.clone(), opts).is_ok(),
                "valid option list rejected"
            );
        }
    }

    #[test]
    fn t2b_2_rejects_bad_options() {
        let term = atom("x");
        for opts in [
            list(vec![atom("bogus")]),
            list(vec![tuple(vec![atom("minor_version"), Term::from(3i64)])]),
            list(vec![tuple(vec![atom("compressed"), Term::from(10i64)])]),
            // improper option list
            Term::cons(atom("compressed"), atom("x")),
        ] {
            assert!(
                bif_term_to_binary_2_inner(term.clone(), opts).is_err(),
                "bad option list accepted"
            );
        }
    }

    /// `{compressed, <atom>}` (e.g. `{compressed, zstd}`) is `badarg`, matching
    /// OTP 29. OTP does NOT support a zstd-compressed external term format: the
    /// external term format's only compression tag is COMPRESSED (80), which is
    /// always zlib. `parse_t2b_opts` accepts `{compressed, L}` only when
    /// `is_small(tp[2])` and `0 <= L < 10`; any non-small second element (an
    /// atom) falls through to `return 0 /* badarg */`
    /// (`erts/emulator/beam/external.c:1516-1519`, then `:1533-1534`). The
    /// `zstd` atom that appears in `erlang:system_info(embedded_3pps)` merely
    /// reports that the zstd *library* is linked into the emulator; it is not a
    /// term_to_binary format.
    ///
    /// Live oracle (OTP 29.0.1): `term_to_binary(lists:seq(1,1000),
    /// [{compressed,zstd}])` => `error:badarg` (also `zstd`, `{zstd,3}`,
    /// `{compressed,{zstd,3}}` -- all badarg). DREAM must reject it too, and
    /// must NOT invent a non-portable zstd wire framing that no other BEAM node
    /// could decode. This guards that parity.
    #[test]
    fn t2b_2_compressed_zstd_is_badarg_like_otp() {
        let term = atom("x");
        for opts in [
            list(vec![tuple(vec![atom("compressed"), atom("zstd")])]),
            list(vec![atom("zstd")]),
            list(vec![tuple(vec![atom("zstd"), Term::from(3i64)])]),
        ] {
            assert!(
                bif_term_to_binary_2_inner(term.clone(), opts).is_err(),
                "zstd compression is not an OTP 29 term_to_binary option; must be badarg"
            );
        }
    }

    #[test]
    fn term_to_binary_2_badarg_carries_erl_erts_error_info() {
        let term = atom("foo");
        let opts = atom("bar");
        let expected_args = list(vec![term.clone(), opts.clone()]);
        let expected_info = Term::map_from_pairs(vec![(atom("module"), atom("erl_erts_errors"))]);

        let err = bif_term_to_binary_2_inner(term, opts)
            .expect_err("bad second argument must raise badarg");

        assert_eq!(err.value, atom("badarg"));
        assert_eq!(err.top_frame_args.as_deref(), Some(&expected_args));
        assert_eq!(err.top_frame_error_info.as_deref(), Some(&expected_info));
    }

    #[test]
    fn term_to_binary_2_dispatch_badarg_carries_erl_erts_error_info() {
        let table = crate::BifTable::new();
        let bif = table
            .lookup("erlang", "term_to_binary", 2)
            .expect("term_to_binary/2 must be registered");
        let term = atom("foo");
        let opts = atom("bar");
        let expected_args = list(vec![term.clone(), opts.clone()]);
        let expected_info = Term::map_from_pairs(vec![(atom("module"), atom("erl_erts_errors"))]);

        let err = table
            .dispatch(bif, &[term, opts])
            .into_sync_result()
            .expect_err("bad second argument must raise badarg");

        assert_eq!(err.value, atom("badarg"));
        assert_eq!(err.top_frame_args.as_deref(), Some(&expected_args));
        assert_eq!(err.top_frame_error_info.as_deref(), Some(&expected_info));
    }

    #[test]
    fn t2b_2_round_trips_with_compressed_requested() {
        // With `compressed` requested on a sufficiently large term, output is
        // compressed and round-trips correctly.
        // Use a large repeated binary to ensure compression actually wins.
        let big: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
        let term = Term::binary(big);
        let bin = bif_term_to_binary_2_inner(
            term.clone(),
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
        )
        .unwrap();
        let out = bif_binary_to_term_1_inner(bin.clone()).unwrap();
        assert_eq!(out, term, "compressed round-trip must preserve the term");
        // The output should be shorter than the uncompressed form for a
        // compressible input; verify the COMPRESSED_EXT tag is present.
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("expected binary");
        };
        assert_eq!(bytes[0], 131, "must carry ETF version prefix");
        // For a large compressible term, byte[1] should be 80 (COMPRESSED).
        assert_eq!(
            bytes[1], 80,
            "expected COMPRESSED_EXT tag (80) for compressible input"
        );
    }

    #[test]
    fn t2b_2_small_term_uncompressed_fallback() {
        // Very small terms don't compress meaningfully; output stays uncompressed.
        let term = atom("ok");
        let bin = bif_term_to_binary_2_inner(term.clone(), list(vec![atom("compressed")])).unwrap();
        let out = bif_binary_to_term_1_inner(bin.clone()).unwrap();
        assert_eq!(
            out, term,
            "small term with compressed opt must still round-trip"
        );
        // Output may be compressed or uncompressed; the important thing is
        // that the round-trip works (already verified above).
    }

    // --- binary_to_term/2 option handling ---

    #[test]
    fn b2t_2_accepts_empty_opts_list() {
        // Empty options list behaves identically to binary_to_term/1.
        // Use a non-atom payload (integer) so no atom-table check is involved.
        let bin = bif_term_to_binary_1_inner(Term::from(42i64)).unwrap();
        assert!(b2t_2(bin.clone(), list(vec![])).is_ok());
    }

    #[test]
    fn b2t_2_accepts_safe_for_known_atom() {
        // safe must accept a payload whose atom is already in the process table.
        // Pre-intern "ok" before encoding.
        let pid = dummy_pid();
        let mut pt = make_proc_table();
        pt.atom_table().intern("ok").unwrap();
        let bin = bif_term_to_binary_1_inner(atom("ok")).unwrap();
        assert!(bif_binary_to_term_2_inner(&pid, bin, list(vec![atom("safe")]), &mut pt).is_ok());
    }

    #[test]
    fn b2t_2_rejects_unknown_option() {
        let bin = bif_term_to_binary_1_inner(Term::from(42i64)).unwrap();
        assert!(b2t_2(bin, list(vec![atom("unsafe_opt")])).is_err());
    }

    /// `[used]` returns `{Term, BytesUsed}`. For `term_to_binary({hello, 1})`
    /// OTP 29.0.1 reports 12 bytes used; trailing padding does not inflate the
    /// count.
    ///
    /// OTP probe: `binary_to_term(<<(term_to_binary({hello,1}))/binary,0,0,0>>,
    /// [used])` => `{{hello,1}, 12}`.
    #[test]
    fn b2t_2_used_returns_term_and_byte_count() {
        let term = tuple(vec![atom("hello"), Term::from(1i64)]);
        let bin = bif_term_to_binary_1_inner(term.clone()).unwrap();
        let ReprView::Binary(plain) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        let plain_len = plain.len() as i64;
        assert_eq!(plain_len, 12, "OTP 29.0.1 golden: {{hello,1}} is 12 bytes");

        // Append trailing padding; `used` must report only the term's bytes.
        let mut padded = plain.to_vec();
        padded.extend_from_slice(&[0, 0, 0]);
        let out = b2t_2(Term::binary(padded), list(vec![atom("used")])).unwrap();

        let ReprView::Tuple(elems) = out.view() else {
            panic!("[used] must return a 2-tuple, got {out:?}");
        };
        assert_eq!(elems.len(), 2, "[used] tuple must be {{Term, BytesUsed}}");
        assert_eq!(elems[0], term, "[used] first element must be the term");
        assert_eq!(
            elems[1],
            Term::from(plain_len),
            "[used] byte count must exclude trailing padding"
        );
    }

    /// `[used]` on a COMPRESSED_EXT payload reports the *compressed* outer
    /// length, not the decompressed size (OTP parity).
    #[test]
    fn b2t_2_used_counts_compressed_outer_length() {
        // A large repeated binary so compression actually fires.
        let big: Vec<u8> = std::iter::repeat_n(b'a', 200).collect();
        let term = Term::binary(big);
        let bin = bif_term_to_binary_2_inner(
            term.clone(),
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
        )
        .unwrap();
        let ReprView::Binary(compressed) = bin.view() else {
            panic!("expected binary");
        };
        assert_eq!(compressed[1], 80, "precondition: payload is COMPRESSED_EXT");
        let compressed_len = compressed.len() as i64;

        let mut padded = compressed.to_vec();
        padded.extend_from_slice(&[0, 0, 0, 0, 0]);
        let out = b2t_2(Term::binary(padded), list(vec![atom("used")])).unwrap();
        let ReprView::Tuple(elems) = out.view() else {
            panic!("[used] must return a 2-tuple");
        };
        assert_eq!(elems[0], term, "decompressed term must round-trip");
        assert_eq!(
            elems[1],
            Term::from(compressed_len),
            "[used] must report the compressed outer length, not the inflated size"
        );
    }

    /// `[used]` composes with `[safe]`: a known atom decodes and reports its
    /// byte count; the safe atom-gate still rejects a novel atom.
    #[test]
    fn b2t_2_used_with_safe() {
        let pid = dummy_pid();
        let mut pt = make_proc_table();
        pt.atom_table().intern("ok").unwrap();
        let bin = bif_term_to_binary_1_inner(atom("ok")).unwrap();
        let ReprView::Binary(plain) = bin.view() else {
            panic!("expected binary");
        };
        let plain_len = plain.len() as i64;

        let out = bif_binary_to_term_2_inner(
            &pid,
            bin.clone(),
            list(vec![atom("safe"), atom("used")]),
            &mut pt,
        )
        .expect("[safe, used] must accept a known atom");
        let ReprView::Tuple(elems) = out.view() else {
            panic!("[used] must return a 2-tuple");
        };
        assert_eq!(elems[0], atom("ok"));
        assert_eq!(elems[1], Term::from(plain_len));

        // A novel atom is still rejected under [safe, used].
        let novel = bif_term_to_binary_1_inner(atom("novel_used_safe_xyzzy")).unwrap();
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                novel,
                list(vec![atom("safe"), atom("used")]),
                &mut pt,
            )
            .is_err(),
            "[safe, used] must still reject a novel atom"
        );
    }

    /// safe=true rejects an ETF binary containing a novel atom (not in the
    /// process atom table at call time).
    ///
    /// OTP source: `external.c` `binary_to_term_2` ERTS_DIST_EXT_BTT_SAFE:
    /// `if (!erts_atom_get((char*)ep, len, objp, char_enc)) goto error`.
    #[test]
    fn b2t_2_safe_rejects_novel_atom() {
        // Encode an atom that the fresh ProcessTable has never seen.
        let bin = bif_term_to_binary_1_inner(atom("totally_novel_atom_xyzzy")).unwrap();
        let result = b2t_2(bin, list(vec![atom("safe")]));
        assert!(
            result.is_err(),
            "safe must reject novel atom, got: {result:?}"
        );
    }

    // --- binary_to_term/2 [safe] EXPORT_EXT active-export liveness ---
    //
    // OTP `external.c:5011-5014`: under `[safe]`, an external `fun M:F/A`
    // (EXPORT_EXT, tag 113) is rejected unless `M:F/A` is a currently-loaded
    // export, even when all three atoms already exist. The golden bytes below
    // were captured from OTP 29.0.1 via `mise exec -- erl`; they are hand-built
    // EXPORT_EXT encodings (131, 113, atom M, atom F, small_int A) so that the
    // function atom can be a pre-existing atom whose MFA is NOT an export:
    //
    //   `lists:reverse/1`     -- a loaded export.        `[safe]` -> decodes.
    //   `lists:module_info/3` -- atoms exist, NOT an     `[safe]` -> badarg;
    //                            export (only /0, /1).   no-`[safe]` -> decodes.

    /// EXPORT_EXT for `fun lists:reverse/1` -- a loaded export. OTP 29.0.1:
    /// `term_to_binary(fun lists:reverse/1)`.
    const EXPORT_EXT_LISTS_REVERSE_1: &[u8] = &[
        131, 113, 119, 5, 108, 105, 115, 116, 115, 119, 7, 114, 101, 118, 101, 114, 115, 101, 97, 1,
    ];

    /// EXPORT_EXT for `fun lists:module_info/3` -- both atoms exist but the MFA
    /// is NOT an export of `lists` (only `module_info/0` and `/1` are). Built by
    /// hand in OTP 29.0.1 so no export stub is created; `[safe]` -> badarg.
    const EXPORT_EXT_LISTS_MODULE_INFO_3: &[u8] = &[
        131, 113, 119, 5, 108, 105, 115, 116, 115, 119, 11, 109, 111, 100, 117, 108, 101, 95, 105,
        110, 102, 111, 97, 3,
    ];

    /// Build a process table whose atom set covers `lists`, `reverse`,
    /// `module_info`, and whose export registry knows the genuinely-loaded
    /// `lists:reverse/1`. The atoms exist for ALL three test MFAs, so the
    /// `[safe]` atom-gate passes and the EXPORT_EXT liveness gate is the only
    /// thing that can reject.
    fn proc_table_with_lists_exports() -> ProcessTable {
        let mut pt = make_proc_table();
        for name in ["lists", "reverse", "module_info"] {
            pt.atom_table().intern(name).unwrap();
        }
        let registry = Arc::new(crate::export_registry::ExportRegistry::new());
        registry.register_module_exports("lists", &[("reverse", 1)]);
        pt.set_export_lookup(registry);
        pt
    }

    /// `[safe]` decodes an EXPORT_EXT whose MFA IS a loaded export.
    #[test]
    fn b2t_2_safe_accepts_loaded_export_ext_fun() {
        let pid = dummy_pid();
        let mut pt = proc_table_with_lists_exports();
        let bin = Term::binary(EXPORT_EXT_LISTS_REVERSE_1.to_vec());
        let out = bif_binary_to_term_2_inner(&pid, bin, list(vec![atom("safe")]), &mut pt)
            .expect("[safe] must accept fun lists:reverse/1 -- a loaded export");
        let ReprView::Fun(closure) = out.view() else {
            panic!("expected an external fun, got {out:?}");
        };
        assert_eq!(closure.kind, FunKind::External);
        assert_eq!(closure.arity, 1);
    }

    /// `[safe]` rejects an EXPORT_EXT whose atoms all exist but whose MFA is NOT
    /// a currently-loaded export. This is the crux divergence from a pure
    /// atom-gate: `lists` and `module_info` are both interned, so the atom-gate
    /// passes; only the active-export liveness check can reject. OTP 29.0.1
    /// `binary_to_term(<<...>>, [safe])` -> badarg.
    #[test]
    fn b2t_2_safe_rejects_unloaded_export_ext_fun() {
        let pid = dummy_pid();
        let mut pt = proc_table_with_lists_exports();
        let bin = Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec());
        let result = bif_binary_to_term_2_inner(&pid, bin, list(vec![atom("safe")]), &mut pt);
        assert!(
            result.is_err(),
            "[safe] must reject fun lists:module_info/3 (atoms exist but MFA is not a loaded export), got: {result:?}"
        );
    }

    /// WITHOUT `[safe]`, the same unloaded-export EXPORT_EXT decodes to the fun
    /// -- the liveness gate is `[safe]`-only, matching OTP (the
    /// `erts_active_export_entry` check is behind `ERTS_DIST_EXT_BTT_SAFE`).
    #[test]
    fn b2t_2_non_safe_decodes_unloaded_export_ext_fun() {
        let pid = dummy_pid();
        let mut pt = proc_table_with_lists_exports();
        let bin = Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec());
        let out = bif_binary_to_term_2_inner(&pid, bin, list(vec![]), &mut pt)
            .expect("non-[safe] must decode fun lists:module_info/3 unchanged");
        let ReprView::Fun(closure) = out.view() else {
            panic!("expected an external fun, got {out:?}");
        };
        assert_eq!(closure.kind, FunKind::External);
        assert_eq!(closure.arity, 3);
    }

    /// A non-safe `binary_to_term` interns its decoded atoms into the node
    /// table, so a later `[safe]` decode of the same novel atom -- on the SAME
    /// process table -- then succeeds.
    ///
    /// This is the OTP safe/non-safe ordering: `dec_atom` calls `erts_atom_put`
    /// when the safe flag is clear (`external.c` ~3060), making the atom a
    /// permanent table member that the next `[safe]` decode's `erts_atom_get`
    /// resolves.  Before the fix, the non-safe decode never populated the node
    /// table, so the `[safe]` step would always reject.
    #[test]
    fn non_safe_decode_interns_atom_for_later_safe_decode() {
        let pid = dummy_pid();
        let mut pt = make_proc_table();
        let bin = bif_term_to_binary_1_inner(atom("novel_then_safe_xyzzy")).unwrap();

        // [safe] up front rejects -- the atom is not yet in the node table.
        assert!(
            bif_binary_to_term_2_inner(&pid, bin.clone(), list(vec![atom("safe")]), &mut pt)
                .is_err(),
            "precondition: [safe] must reject before the non-safe decode interns the atom"
        );

        // Non-safe binary_to_term/1 decodes AND interns the atom.
        super::bif_binary_to_term_1_inner(&pid, bin.clone(), &mut pt).unwrap();
        assert!(
            pt.atom_table().by_name("novel_then_safe_xyzzy").is_some(),
            "non-safe binary_to_term/1 must intern the decoded atom (erts_atom_put)"
        );

        // Now the [safe] decode of the same bytes succeeds.
        assert!(
            bif_binary_to_term_2_inner(&pid, bin, list(vec![atom("safe")]), &mut pt).is_ok(),
            "after a non-safe decode interns the atom, a [safe] decode must succeed"
        );
    }

    #[test]
    fn non_safe_decode_interns_atom_from_compressed_payload() {
        let pid = dummy_pid();
        let mut pt = make_proc_table();
        let name = "compressed_novel_then_safe_xyzzy";
        let mut elems = Vec::new();
        for _ in 0..256 {
            elems.push(atom(name));
        }
        let term = list(elems);
        let bin = bif_term_to_binary_2_inner(
            term,
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
        )
        .unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("expected binary");
        };
        assert_eq!(bytes[1], 80, "test payload must use COMPRESSED_EXT");

        assert!(
            bif_binary_to_term_2_inner(&pid, bin.clone(), list(vec![atom("safe")]), &mut pt)
                .is_err(),
            "precondition: [safe] must reject before non-safe decode interns the atom"
        );

        super::bif_binary_to_term_1_inner(&pid, bin.clone(), &mut pt).unwrap();
        assert!(
            pt.atom_table().by_name(name).is_some(),
            "non-safe decode must intern atoms from compressed payloads"
        );
        assert!(
            bif_binary_to_term_2_inner(&pid, bin, list(vec![atom("safe")]), &mut pt).is_ok(),
            "after non-safe decode, [safe] must accept the compressed payload"
        );
    }

    /// safe=true accepts an ETF binary whose atom was pre-interned in the
    /// process atom table.
    ///
    /// OTP source: same as above -- `erts_atom_get` succeeds for known atoms.
    #[test]
    fn b2t_2_safe_accepts_known_atom() {
        let pid = dummy_pid();
        let mut pt = make_proc_table();
        // Pre-intern the atom into the process table.
        pt.atom_table().intern("pre_interned_atom").unwrap();
        let bin = bif_term_to_binary_1_inner(atom("pre_interned_atom")).unwrap();
        let result = bif_binary_to_term_2_inner(&pid, bin, list(vec![atom("safe")]), &mut pt);
        assert!(
            result.is_ok(),
            "safe must accept pre-interned atom, got: {result:?}"
        );
    }

    /// {max_term_depth, N} rejects terms nested more than N levels deep.
    ///
    /// OTP analogy: dec_term C-stack depth; DREAM makes this explicit.
    /// Uses nested tuples: `{1, {1, {1, ...}}}` where each level is one more
    /// nesting depth (unlike a flat list which is depth 1 regardless of length).
    #[test]
    fn b2t_2_max_term_depth_rejects_deep_list() {
        // Build a 15-deep tuple nest: {1, {1, {1, ... 1 ...}}}.
        let mut t = Term::from(1i64);
        for _ in 0..15 {
            t = Term::tuple(vec![Term::from(1i64), t]);
        }
        let bin = bif_term_to_binary_1_inner(t).unwrap();
        let result = b2t_2(
            bin,
            list(vec![tuple(vec![atom("max_term_depth"), Term::from(5i64)])]),
        );
        assert!(
            result.is_err(),
            "15-deep tuple nest must be rejected at max_term_depth=5, got: {result:?}"
        );
    }

    /// {max_term_size, M} rejects payloads whose raw byte count exceeds M.
    ///
    /// OTP analogy: `dest_len > 32*1024*1024` in external.c for COMPRESSED_EXT.
    #[test]
    fn b2t_2_max_term_size_rejects_large_binary() {
        // 100 KB binary.
        let big: Vec<u8> = vec![0u8; 100 * 1024];
        let bin = bif_term_to_binary_1_inner(Term::binary(big)).unwrap();
        let result = b2t_2(
            bin,
            list(vec![tuple(vec![atom("max_term_size"), Term::from(64i64)])]),
        );
        assert!(
            result.is_err(),
            "100KB binary must be rejected at max_term_size=64, got: {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Pid / Ref / Port roundtrip
    //
    // OTP's ETF spec (erl_ext_dist) defines wire tags for all three identity
    // types. DREAM's dreamvm-etf crate encodes/decodes all three: Pid via
    // NEW_PID_EXT (88), Ref via NEWER_REFERENCE_EXT (90), Port via
    // V4_PORT_EXT (120). These tests lock the BIF-surface round-trip.
    // -----------------------------------------------------------------------

    /// A test `Pid` term (`nonode@nohost`, id=1, serial=0, creation=0).
    fn test_pid() -> Term {
        let erl_pid = ErlPid::new(nonode(), 1, 0, 0);
        Term::pid(Pid::new(erl_pid))
    }

    /// A test `Ref` term (`nonode@nohost`, creation=0, ids=[42, 0, 0]).
    fn test_ref() -> Term {
        let erl_ref = ErlRef::new(nonode(), 0, &[42, 0, 0]).expect("valid ref construction");
        Term::reference(Ref::new(erl_ref))
    }

    /// A test `Port` term (`nonode@nohost`, id=7, creation=0).
    fn test_port() -> Term {
        let erl_port = ErlPort::new(nonode(), 7, 0);
        Term::port(Port::new(erl_port))
    }

    #[test]
    fn round_trip_pid() {
        // A Pid (e.g. from `self()`) must survive term_to_binary -> binary_to_term
        // unchanged. OTP: `NEW_PID_EXT` tag (88) in erl_ext_dist.
        let pid = test_pid();
        let bin = bif_term_to_binary_1_inner(pid.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        assert_eq!(bytes[0], 131, "must carry the ETF version prefix");
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(
            out, pid,
            "Pid must survive term_to_binary -> binary_to_term"
        );
    }

    #[test]
    fn round_trip_ref() {
        // A Ref (e.g. from `make_ref()` or a monitor) must survive the roundtrip.
        // OTP: `NEWER_REFERENCE_EXT` tag (90) in erl_ext_dist.
        let r = test_ref();
        let bin = bif_term_to_binary_1_inner(r.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        assert_eq!(bytes[0], 131, "must carry the ETF version prefix");
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(out, r, "Ref must survive term_to_binary -> binary_to_term");
    }

    /// A Port (e.g. from `open_port/2`) must survive the BIF round-trip.
    /// OTP: `V4_PORT_EXT` tag (120) in erl_ext_dist -- node atom + u64 id +
    /// u32 creation. Golden bytes are the OTP-29.0.1 differential for a port
    /// `#Port<0.7>` on `nonode@nohost` (id=7, creation=0), probed via
    /// `term_to_binary(Port)` against the pinned OTP.
    #[test]
    fn round_trip_port() {
        let port = test_port();
        let bin = bif_term_to_binary_1_inner(port.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        // OTP-29.0.1 golden for #Port<0.7> on nonode@nohost (creation 0).
        // Layout: VERSION_MAGIC(131) | V4_PORT_EXT(120) | node atom
        // (SMALL_ATOM_UTF8_EXT 119, len 13, "nonode@nohost") | u64-BE id |
        // u32-BE creation.
        let mut expected: Vec<u8> = vec![131, 120, 119, 13];
        expected.extend_from_slice(b"nonode@nohost");
        expected.extend_from_slice(&7u64.to_be_bytes()); // id = 7
        expected.extend_from_slice(&0u32.to_be_bytes()); // creation = 0
        assert_eq!(bytes, expected, "V4_PORT_EXT bytes must match OTP exactly");
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(
            out, port,
            "Port must survive term_to_binary -> binary_to_term"
        );
    }

    #[test]
    fn round_trip_port_inside_tuple() {
        // A Port embedded in a tuple round-trips: locks that the ETF codec
        // handles Ports recursively (e.g. an `{ok, Port}` reply).
        let port = test_port();
        let tup = Term::tuple(vec![atom("ok"), port]);
        let bin = bif_term_to_binary_1_inner(tup.clone()).unwrap();
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(out, tup);
    }

    #[test]
    fn round_trip_pid_inside_tuple() {
        // A Pid embedded in a tuple also round-trips: locks that the ETF codec
        // handles Pids recursively (important for monitor DOWN messages etc.).
        let pid = test_pid();
        let tup = Term::tuple(vec![atom("ok"), pid]);
        let bin = bif_term_to_binary_1_inner(tup.clone()).unwrap();
        let out = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(out, tup);
    }

    // -----------------------------------------------------------------------
    // term_to_iovec/1,2
    // -----------------------------------------------------------------------
    //
    // OTP contract: iolist_to_binary(term_to_iovec(T)) == term_to_binary(T).
    // DREAM's single-binary iovec satisfies this property.

    fn flatten_iovec(iovec: Term) -> Vec<u8> {
        let mut cur = iovec;
        let mut out = Vec::new();
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    match head.view() {
                        ReprView::Binary(b) => out.extend_from_slice(b),
                        other => panic!("iovec element not a binary: {other:?}"),
                    }
                    cur = tail;
                }
                other => panic!("iovec not a proper list: {other:?}"),
            }
        }
        out
    }

    /// `term_to_iovec/1` returns a proper list of binaries whose concatenation
    /// equals `term_to_binary/1`.
    ///
    /// OTP: `iolist_to_binary(term_to_iovec(T)) == term_to_binary(T)`.
    #[test]
    fn term_to_iovec_1_equals_term_to_binary_1() {
        for term in [
            Term::from(42i64),
            atom("hello"),
            Term::binary(vec![1, 2, 3]),
            tuple(vec![Term::from(1i64), atom("ok")]),
        ] {
            let expected = bif_term_to_binary_1_inner(term.clone()).unwrap();
            let ReprView::Binary(expected_bytes) = expected.view() else {
                panic!("term_to_binary must return a binary");
            };
            let iovec = bif_term_to_iovec_1_inner(term.clone()).unwrap();
            let flat = flatten_iovec(iovec);
            assert_eq!(
                flat, *expected_bytes,
                "iovec flattened bytes must match term_to_binary for {term:?}"
            );
        }
    }

    /// `term_to_iovec/2` with `compressed` option produces the same output as
    /// `term_to_binary/2` with `compressed`.
    ///
    /// OTP: `iolist_to_binary(term_to_iovec(T, Opts)) == term_to_binary(T, Opts)`.
    #[test]
    fn term_to_iovec_2_with_compressed_equals_term_to_binary_2() {
        let big: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
        let term = Term::binary(big);
        let opts = list(vec![atom("compressed")]);
        let expected = bif_term_to_binary_2_inner(term.clone(), opts.clone()).unwrap();
        let ReprView::Binary(expected_bytes) = expected.view() else {
            panic!("expected binary");
        };
        let iovec = bif_term_to_iovec_2_inner(term, opts).unwrap();
        let flat = flatten_iovec(iovec);
        assert_eq!(
            flat, *expected_bytes,
            "iovec with compressed must match term_to_binary with compressed"
        );
    }

    /// `term_to_iovec/2` with `deterministic` option is valid (OTP compat).
    #[test]
    fn term_to_iovec_2_deterministic_option_accepted() {
        let iovec =
            bif_term_to_iovec_2_inner(atom("ok"), list(vec![atom("deterministic")])).unwrap();
        // Must be a non-empty list of binaries.
        assert!(matches!(iovec.view(), ReprView::Cons(_, _)));
    }

    /// `term_to_iovec/2` with unknown option raises badarg.
    #[test]
    fn term_to_iovec_2_unknown_option_is_badarg() {
        let r = bif_term_to_iovec_2_inner(atom("ok"), list(vec![atom("bogus_opt")]));
        assert!(r.is_err());
    }

    /// `term_to_binary/2` with `deterministic` is valid (OTP 26+; the `beam_asm`
    /// literal-table pass uses `term_to_binary(Lit, [{minor_version,2},
    /// deterministic])`, so rejecting it broke `dream erlc` end-to-end compiles).
    /// Verified against OTP 29.0.1: `term_to_binary(T,[{minor_version,2},
    /// deterministic])` returns a binary; the flag does not change DREAM's
    /// already-deterministic output. OTP source: `external.c::parse_t2b_opts`.
    #[test]
    fn term_to_binary_2_deterministic_option_accepted() {
        let bin = bif_term_to_binary_2_inner(
            tuple(vec![atom("a"), atom("b")]),
            list(vec![
                tuple(vec![atom("minor_version"), Term::from(2i64)]),
                atom("deterministic"),
            ]),
        )
        .expect("term_to_binary/2 must accept {minor_version,2} + deterministic");
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        // Round-trips back to the original term.
        let back = bif_binary_to_term_1_inner(Term::binary(bytes.to_vec())).unwrap();
        assert_eq!(back, tuple(vec![atom("a"), atom("b")]));
    }

    /// `term_to_binary/2` accepts the bare `local` atom (OTP 26+), no effect.
    #[test]
    fn term_to_binary_2_local_option_accepted() {
        let bin = bif_term_to_binary_2_inner(atom("ok"), list(vec![atom("local")]))
            .expect("term_to_binary/2 must accept the local option");
        assert!(matches!(bin.view(), ReprView::Binary(_)));
    }

    /// `term_to_binary/2` with both `deterministic` and `local` is `badarg`
    /// (OTP's post-parse mutual-exclusion: `if (deterministic && local) return
    /// 0;`). Verified against OTP 29.0.1.
    #[test]
    fn term_to_binary_2_deterministic_and_local_is_badarg() {
        let r = bif_term_to_binary_2_inner(
            atom("ok"),
            list(vec![atom("deterministic"), atom("local")]),
        );
        assert!(
            r.is_err(),
            "deterministic + local together must raise badarg (OTP parity)"
        );
    }

    /// Roundtrip: `binary_to_term(iolist_to_binary(term_to_iovec(T)))` == T.
    #[test]
    fn term_to_iovec_roundtrip() {
        let term = tuple(vec![
            Term::from(1i64),
            atom("ok"),
            Term::binary(vec![7, 8, 9]),
        ]);
        let iovec = bif_term_to_iovec_1_inner(term.clone()).unwrap();
        let flat = flatten_iovec(iovec);
        let bin = Term::binary(flat);
        let decoded = bif_binary_to_term_1_inner(bin).unwrap();
        assert_eq!(decoded, term);
    }
}
