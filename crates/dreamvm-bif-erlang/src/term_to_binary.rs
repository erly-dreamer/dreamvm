//! Erlang's external-term-format BIFs.
//!
//! `dreamvm-etf` owns encoding, decoding, safe atom checks, and resource
//! limits. This module parses BEAM option lists, applies compression, updates
//! the node atom table, validates safe external funs against loaded code, and
//! maps failures to Erlang exceptions.
//!
//! `term_to_binary/2` supports OTP's compression and minor-version options.
//! `binary_to_term/2` supports `safe` and `used`, plus DREAM's
//! `{max_term_depth, N}` and `{max_term_size, N}` limits. OTP's external-term
//! implementation is the behavioral authority.

use crate::extensions::dream_extensions_enabled;
use dreamvm_bif_traits::ExportLookup;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, NativeCall, NifCallTermDocument, NifLoadBigIntSign, NifLoadFunHeader, NifLoadFunKind,
    NifLoadTermDocument, NifLoadTermDocumentParts, NifLoadTermNode, NifLoadTermNodeId,
    NifLoadTermNodeKind, NifLoadTermRange,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingEtfDecodeOptions, YieldingEtfEncodeOptions, YieldingEtfMinorVersion, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::DecodeLimits;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Pid;
use dreamvm_term::VmIdentityDomain;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{FunKind, ReprView, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;
#[cfg(feature = "term-heap-kernel-migration")]
use num_traits::ToPrimitive;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use smallvec::SmallVec;
#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::VecDeque;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;

/// Walk a proper Erlang list into a `Vec` of its elements.
///
/// Returns `None` for an improper list (non-`Nil`, non-`Cons` tail) or a
/// non-list term, both of which the option parsers treat as `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_is(term: &Term, name: &str) -> bool {
    matches!(term.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ascii_atom(name: &'static [u8]) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name).expect("valid ASCII atom"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn binary_to_term_2_badopt() -> Exception {
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (ascii_atom(b"cause"), ascii_atom(b"badopt")),
        (ascii_atom(b"module"), ascii_atom(b"erl_erts_errors")),
    ]))
}

/// Extract a small integer from a term, if it is one.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn as_int(term: &Term) -> Option<i64> {
    match term.view() {
        ReprView::Int(v) => Some(v),
        _ => None,
    }
}

/// Parsed options from `term_to_binary/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    /// `local` (OTP 26+): emit `LOCAL_EXT`, seeded by this VM and using compact
    /// node fields for identities owned by it. The bytes are intentionally
    /// invalid in another VM. Mutually exclusive with `deterministic`.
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
/// `deterministic` and `local` (OTP 26+) are valid. The `iovec` atom is not a
/// `term_to_iovec/2` option: `external.c::term_to_iovec_2` passes a null
/// `iovecp` to `parse_t2b_opts`. The `deterministic && local` exclusion is
/// enforced by the caller after parsing (matching OTP's post-loop check).
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn check_t2b_option_combo(opts: &T2bOptions) -> Result<(), Exception> {
    if opts.deterministic && opts.local {
        return Err(Exception::badarg_no_interner());
    }
    Ok(())
}

/// Parse a full `term_to_binary/2`-style option list into [`T2bOptions`].
///
/// The inverse `term_to_iovec/2` and `external_size/2` owners share this
/// parser, matching OTP's common `parse_t2b_opts`. The selected ETF
/// continuation validates its own rooted option list. This parser enforces
/// proper-list shape, option values, and `deterministic`/`local` exclusion.
/// It returns `badarg` on malformed input.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn parse_t2b_option_list(opts: &Term) -> Result<T2bOptions, Exception> {
    let options = proper_list(opts).ok_or_else(Exception::badarg_no_interner)?;
    let mut parsed = T2bOptions::default();
    for opt in &options {
        parse_t2b_option(opt, &mut parsed)?;
    }
    check_t2b_option_combo(&parsed)?;
    Ok(parsed)
}

/// Encode `term` to ETF bytes with optional zlib compression according to
/// `opts`.
///
/// Provenance-bearing local identities project their owning VM's current wire
/// identity during ETF conversion. No node-text rewrite is required here.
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn encode_term(
    term: &Term,
    opts: &T2bOptions,
    identity_domain: Option<&VmIdentityDomain>,
) -> Result<Vec<u8>, Exception> {
    let bytes = if opts.local {
        let domain = identity_domain.ok_or_else(Exception::badarg_no_interner)?;
        dreamvm_etf::term_to_binary_local_in_domain(term, opts.minor_version, domain)
    } else {
        dreamvm_etf::term_to_binary_opts(term, opts.minor_version)
    }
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
trait Pipe: Sized {
    fn pipe<F, R>(self, f: F) -> R
    where
        F: FnOnce(Self) -> R,
    {
        f(self)
    }
}
#[cfg(not(feature = "term-heap-kernel-migration"))]
impl<T> Pipe for T {}

/// Deflate `raw_etf` (the post-131 bytes) and wrap in the COMPRESSED_EXT
/// framing.  Returns `None` if the compressed output would be >= the
/// uncompressed size (OTP's fallback condition) or if zlib fails.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// Options for the Rust-callable external-term encoder ([`term_to_external`]).
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    /// Node-local `LOCAL_EXT` encoding (OTP 26+ `local`). This context-free
    /// Rust helper rejects it because producing valid local bytes requires an
    /// exact VM identity domain. Mutually exclusive with `deterministic`.
    pub local: bool,
}

/// Why a [`term_to_external`] encode was rejected. Mirrors the BIF's `badarg`
/// surface as a typed Rust error (a native caller gets a value, not an
/// Erlang exception).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    /// `deterministic` and `local` were both set (OTP's
    /// `parse_t2b_opts` mutual-exclusion: `if (deterministic && local) return
    /// 0 /* badarg */;`).
    DeterministicAndLocal,
    /// Local encoding was requested through the context-free Rust API.
    ///
    /// Use the BEAM `term_to_binary/2` BIF from a running VM; its process
    /// context supplies the exact domain needed to validate the local format.
    LocalRequiresVm,
    /// The term could not be encoded to the external term format.
    Encode,
}

/// Encode `term` to external-term-format bytes with `opts`, the Rust-callable
/// twin of `erlang:term_to_binary/2`, byte-identical for the same options.
///
/// A caller holding an [`dreamvm_term::OffHeapTerm`] (the design's `OwnedTerm`)
/// passes it directly; it derefs to `&Term`.
///
/// # Errors
///
/// Returns [`EncodeError::DeterministicAndLocal`] when `opts` sets both
/// `deterministic` and `local` (OTP rejects the combination with `badarg`),
/// [`EncodeError::LocalRequiresVm`] when this context-free helper is asked for
/// `LOCAL_EXT`, or [`EncodeError::Encode`] when the term cannot be encoded.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    if t2b.local {
        return Err(EncodeError::LocalRequiresVm);
    }
    encode_term(term, &t2b, None).map_err(|_| EncodeError::Encode)
}

// ---------------------------------------------------------------------------
// BIFs
// ---------------------------------------------------------------------------

/// Input bytes per extra reduction charged by the inverse `binary_to_term/2`.
/// OTP decodes the external-term payload byte-by-byte, decrementing
/// a `reds` budget and charging `BUMP_REDS(p, consumed / B2T_BYTES_PER_REDUCTION)`
/// where `B2T_BYTES_PER_REDUCTION = 128` (`erts/emulator/beam/external.c:1914`).
/// DREAM mirrors the proportionality by charging `input_byte_len / 128`
/// post-hoc -- derived from the payload the decode walk already consumed, so
/// there is no separate pre-dispatch sizing walk. A payload below the divisor
/// charges 0 extra (the flat base cost still applies), matching OTP's baseline
/// for tiny terms.
///
/// The selected `term_to_binary/1,2` resident continuation charges bounded
/// traversal, bulk-copy, and compression work as each phase advances. Its
/// continuation owns the charge, so retrying a published phase never executes
/// or charges the phase twice.
#[cfg(not(feature = "term-heap-kernel-migration"))]
const B2T_BYTES_PER_REDUCTION: usize = 128;

#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_ETF_WORK_PER_SLICE: u32 = 256;

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedEtfPurpose {
    Encode,
    Decode,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedEtfSeed {
    purpose: SelectedEtfPurpose,
    has_options: bool,
    iovec: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedEtfSeed {
    fn root_seed_count(&self) -> usize {
        usize::from(self.has_options) + 1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let (source, options) = match (self.has_options, roots) {
            (false, [source]) => (*source, None),
            (true, [source, options]) => (*source, Some(*options)),
            _ => return Err(YieldingResumeFailure::InvalidRoot),
        };
        Ok(Box::new(SelectedEtfContinuation {
            purpose: self.purpose,
            iovec: self.iovec,
            source,
            options,
            option: None,
            option_key: None,
            option_value: None,
            encode: YieldingEtfEncodeOptions::default(),
            decode: YieldingEtfDecodeOptions::default(),
            runtime: SelectedEtfRuntime::New,
            semantic_remainder: 0,
            byte_remainder: 0,
            base_reduction_pending: true,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedEtfContinuation {
    purpose: SelectedEtfPurpose,
    iovec: bool,
    source: YieldingRootId,
    options: Option<YieldingRootId>,
    option: Option<YieldingRootId>,
    option_key: Option<YieldingRootId>,
    option_value: Option<YieldingRootId>,
    encode: YieldingEtfEncodeOptions,
    decode: YieldingEtfDecodeOptions,
    runtime: SelectedEtfRuntime,
    semantic_remainder: usize,
    byte_remainder: usize,
    base_reduction_pending: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedEtfRuntime {
    New,
    Encoding {
        stream: dreamvm_etf::SelectedEtfEncodeStream,
        frames: Vec<SelectedEtfEncodeFrame>,
    },
    EncodeFinish(dreamvm_etf::SelectedEtfEncodeFinishSession),
    EncodeReady {
        chunks: VecDeque<Box<[u8]>>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
        next: usize,
        total: usize,
    },
    EncodeFlatten {
        chunks: VecDeque<Box<[u8]>>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
        bytes: Vec<u8>,
        chunk_offset: usize,
    },
    EncodeTerminal {
        bytes: Vec<u8>,
        magic: Option<dreamvm_etf::SelectedEtfMagicSaveCursor>,
    },
    EncodeTerminalCopy {
        bytes: Vec<u8>,
        copy: Vec<u8>,
        copied: usize,
    },
    EncodeInstall {
        bytes: Vec<u8>,
        copy: Vec<u8>,
    },
    EncodeMagicSave {
        bytes: Vec<u8>,
        reference: dreamvm_term::Ref,
        payload: dreamvm_term::MagicPayload,
        remaining: dreamvm_etf::SelectedEtfMagicSaveCursor,
    },
    DecodeCopy {
        bytes: Vec<u8>,
        copied: usize,
        target_len: usize,
    },
    Decoding(dreamvm_etf::SelectedEtfDecodeSession),
    DecodeReady {
        recipe: dreamvm_etf::SelectedEtfTermBuildRecipe,
        session: dreamvm_etf::SelectedEtfPlanSession,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedEtfEncodeFrame {
    Value {
        root: YieldingRootId,
        release: bool,
    },
    Tuple {
        root: YieldingRootId,
        arity: usize,
        next: usize,
        release: bool,
        begun: bool,
    },
    Binary {
        root: YieldingRootId,
        bit_len: u64,
        bit_offset: u64,
        release: bool,
        begun: bool,
    },
    BigInt {
        sign: dreamvm_term::FragmentBigIntSign,
        limbs: Vec<u64>,
        next: usize,
        begun: bool,
    },
    Fun {
        root: YieldingRootId,
        next: usize,
        release: bool,
        begun: bool,
    },
    MapDrain {
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: YieldingRootId,
        pair_count: usize,
        source: YieldingRootId,
        release: bool,
    },
    MapEmit {
        cursor: YieldingRootId,
        pair_count: usize,
        source: YieldingRootId,
        association: Option<YieldingRootId>,
        key: Option<YieldingRootId>,
        value: Option<YieldingRootId>,
        release: bool,
        begun: bool,
    },
    NativeRecord {
        root: YieldingRootId,
        field_names: Option<Box<[erly_symbols::Atom]>>,
        field_next: usize,
        value_next: usize,
        value_root: Option<YieldingRootId>,
        value_announced: bool,
        release: bool,
        begun: bool,
    },
    ListScan {
        cursor: YieldingRootId,
        values: Vec<YieldingRootId>,
        byte_list: bool,
    },
    ListEmit {
        values: Vec<YieldingRootId>,
        next: usize,
        tail: Option<YieldingRootId>,
        byte_list: bool,
        begun: bool,
    },
    End,
    EndRoot {
        root: YieldingRootId,
        release: bool,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedEtfEncodeAdvance {
    Advanced(usize),
    Retry,
    Complete,
    Badarg,
    Badopt,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectedEtfOptionStep {
    Pending,
    Ready,
    Badarg,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedEtfContinuation {
    fn push_encode_event(
        stream: &mut dreamvm_etf::SelectedEtfEncodeStream,
        event: dreamvm_etf::SelectedEtfEncodeEvent,
    ) -> SelectedEtfEncodeAdvance {
        match stream.push(event) {
            Ok(()) => SelectedEtfEncodeAdvance::Advanced(1),
            Err(dreamvm_etf::SelectedEtfEncodeFailure::Capacity) => SelectedEtfEncodeAdvance::Retry,
            Err(
                dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                | dreamvm_etf::SelectedEtfEncodeFailure::Compression,
            ) => SelectedEtfEncodeAdvance::SystemLimit,
            Err(
                dreamvm_etf::SelectedEtfEncodeFailure::BadOption(_)
                | dreamvm_etf::SelectedEtfEncodeFailure::Etf(_),
            ) => SelectedEtfEncodeAdvance::Badarg,
        }
    }

    fn advance_encode_frame(
        context: &mut YieldingResumeContext<'_>,
        stream: &mut dreamvm_etf::SelectedEtfEncodeStream,
        frames: &mut Vec<SelectedEtfEncodeFrame>,
    ) -> Result<SelectedEtfEncodeAdvance, YieldingResumeFailure> {
        use dreamvm_etf::SelectedEtfEncodeEvent as Event;
        use dreamvm_term::{LexicalTermClass as Class, RegionSetNumber};

        let Some(frame) = frames.pop() else {
            return Ok(SelectedEtfEncodeAdvance::Complete);
        };
        match frame {
            SelectedEtfEncodeFrame::Value { root, release } => {
                let class = context.etf_term_class(root)?;
                let event = match class {
                    Class::Integer => match context.number(root)? {
                        Some(RegionSetNumber::Small(value)) => Some(Event::Small(value)),
                        Some(RegionSetNumber::BigInt(value)) => {
                            let (sign, limbs) = value.to_u64_digits();
                            let sign = if sign == num_bigint::Sign::Minus {
                                dreamvm_term::FragmentBigIntSign::Negative
                            } else {
                                dreamvm_term::FragmentBigIntSign::Positive
                            };
                            frames.push(SelectedEtfEncodeFrame::BigInt {
                                sign,
                                limbs,
                                next: 0,
                                begun: false,
                            });
                            if release {
                                context.release_root(root)?;
                            }
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                        Some(RegionSetNumber::Float(_)) | None => {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        }
                    },
                    Class::Float => match context.number(root)? {
                        Some(RegionSetNumber::Float(value)) => Some(Event::Float(value)),
                        _ => return Ok(SelectedEtfEncodeAdvance::Badarg),
                    },
                    Class::Atom => context.atom_identity(root)?.map(Event::Atom),
                    Class::Nil => Some(Event::Nil),
                    Class::Reference | Class::Port | Class::Pid => {
                        match context.etf_identity(root)? {
                            Some(dreamvm_error::YieldingEtfIdentity::Reference(reference)) => {
                                Some(Event::Reference(reference))
                            }
                            Some(dreamvm_error::YieldingEtfIdentity::MagicReference {
                                reference,
                                payload,
                            }) => Some(Event::MagicReference { reference, payload }),
                            Some(dreamvm_error::YieldingEtfIdentity::Port(port)) => {
                                Some(Event::Port(port))
                            }
                            Some(dreamvm_error::YieldingEtfIdentity::Pid(pid)) => {
                                Some(Event::Pid(pid))
                            }
                            None => return Ok(SelectedEtfEncodeAdvance::Badarg),
                        }
                    }
                    Class::Tuple { arity } => {
                        frames.push(SelectedEtfEncodeFrame::Tuple {
                            root,
                            arity,
                            next: 0,
                            release,
                            begun: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::ListCell => {
                        let cursor = match context.retain_root(root) {
                            Ok(cursor) => cursor,
                            Err(YieldingResumeFailure::Allocation) => {
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        };
                        frames.push(SelectedEtfEncodeFrame::ListScan {
                            cursor,
                            values: Vec::new(),
                            byte_list: true,
                        });
                        if release {
                            context.release_root(root)?;
                        }
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Binary { bit_len } => {
                        frames.push(SelectedEtfEncodeFrame::Binary {
                            root,
                            bit_len,
                            bit_offset: 0,
                            release,
                            begun: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Function => {
                        if context.etf_fun_header(root)?.is_none() {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        }
                        frames.push(SelectedEtfEncodeFrame::Fun {
                            root,
                            next: 0,
                            release,
                            begun: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Map { pairs } => {
                        let snapshot_root = match context.retain_root(root) {
                            Ok(snapshot_root) => snapshot_root,
                            Err(YieldingResumeFailure::Allocation) => {
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        };
                        let accumulator = match context.retain_etf_nil_root() {
                            Ok(accumulator) => accumulator,
                            Err(YieldingResumeFailure::Allocation) => {
                                context.release_root(snapshot_root)?;
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        };
                        let snapshot = match context.open_map_snapshot(
                            snapshot_root,
                            dreamvm_error::YieldingMapSnapshotDirection::Reverse,
                            dreamvm_error::YieldingMapSnapshotRole::Association,
                        ) {
                            Ok(Some(snapshot)) => snapshot,
                            Ok(None) => {
                                context.release_root(accumulator)?;
                                context.release_root(snapshot_root)?;
                                return Ok(SelectedEtfEncodeAdvance::Badarg);
                            }
                            Err(YieldingResumeFailure::Allocation) => {
                                context.release_root(accumulator)?;
                                context.release_root(snapshot_root)?;
                                frames.push(SelectedEtfEncodeFrame::Value { root, release });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => {
                                context.release_root(accumulator)?;
                                return Err(error);
                            }
                        };
                        frames.push(SelectedEtfEncodeFrame::MapDrain {
                            snapshot,
                            accumulator,
                            pair_count: pairs,
                            source: root,
                            release,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::NativeRecord { .. } => {
                        frames.push(SelectedEtfEncodeFrame::NativeRecord {
                            root,
                            field_names: None,
                            field_next: 0,
                            value_next: 0,
                            value_root: None,
                            value_announced: false,
                            release,
                            begun: false,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    Class::Resource => {
                        return Ok(SelectedEtfEncodeAdvance::Badarg);
                    }
                };
                let Some(event) = event else {
                    return Ok(SelectedEtfEncodeAdvance::Badarg);
                };
                let result = Self::push_encode_event(stream, event);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Value { root, release });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::Tuple {
                root,
                arity,
                next,
                release,
                begun,
            } => {
                if !begun {
                    let result = Self::push_encode_event(stream, Event::BeginTuple { arity });
                    frames.push(SelectedEtfEncodeFrame::Tuple {
                        root,
                        arity,
                        next,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                if next < arity {
                    let child = match context.retain_tuple_element(root, next) {
                        Ok(child) => child,
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::Tuple {
                                root,
                                arity,
                                next,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    };
                    frames.push(SelectedEtfEncodeFrame::Tuple {
                        root,
                        arity,
                        next: next + 1,
                        release,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root: child,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Tuple {
                        root,
                        arity,
                        next,
                        release,
                        begun,
                    });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::Binary {
                root,
                bit_len,
                bit_offset,
                release,
                begun,
            } => {
                if !begun {
                    let result = Self::push_encode_event(stream, Event::BeginBinary { bit_len });
                    frames.push(SelectedEtfEncodeFrame::Binary {
                        root,
                        bit_len,
                        bit_offset,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                if bit_offset < bit_len {
                    let width = u8::try_from((bit_len - bit_offset).min(64))
                        .expect("bounded ETF chunk fits u8");
                    let Some(bits) = context.etf_bitstring_chunk(root, bit_offset, width)? else {
                        return Ok(SelectedEtfEncodeAdvance::Badarg);
                    };
                    let result =
                        Self::push_encode_event(stream, Event::BinaryChunk { bits, width });
                    frames.push(SelectedEtfEncodeFrame::Binary {
                        root,
                        bit_len,
                        bit_offset: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            bit_offset
                        } else {
                            bit_offset + u64::from(width)
                        },
                        release,
                        begun,
                    });
                    return Ok(result);
                }
                let result = Self::push_encode_event(stream, Event::EndBinary);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Binary {
                        root,
                        bit_len,
                        bit_offset,
                        release,
                        begun,
                    });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::BigInt {
                sign,
                limbs,
                next,
                begun,
            } => {
                if !begun {
                    let result = Self::push_encode_event(
                        stream,
                        Event::BeginBigInt {
                            sign,
                            limb_count: limbs.len(),
                        },
                    );
                    frames.push(SelectedEtfEncodeFrame::BigInt {
                        sign,
                        limbs,
                        next,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                if let Some(limb) = limbs.get(next).copied() {
                    let result = Self::push_encode_event(stream, Event::BigIntLimb(limb));
                    frames.push(SelectedEtfEncodeFrame::BigInt {
                        sign,
                        limbs,
                        next: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            next
                        } else {
                            next + 1
                        },
                        begun,
                    });
                    return Ok(result);
                }
                let result = Self::push_encode_event(stream, Event::EndBigInt);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::BigInt {
                        sign,
                        limbs,
                        next,
                        begun,
                    });
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::Fun {
                root,
                next,
                release,
                begun,
            } => {
                if !begun {
                    let event = Event::BeginFun(
                        context
                            .etf_fun_header(root)?
                            .ok_or(YieldingResumeFailure::Projection)?,
                    );
                    let result = Self::push_encode_event(stream, event);
                    if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                        frames.push(SelectedEtfEncodeFrame::Fun {
                            root,
                            next,
                            release,
                            begun,
                        });
                        return Ok(result);
                    }
                    frames.push(SelectedEtfEncodeFrame::Fun {
                        root,
                        next,
                        release,
                        begun: true,
                    });
                    return Ok(result);
                }
                let env_len = context
                    .etf_fun_header(root)?
                    .ok_or(YieldingResumeFailure::Projection)?
                    .env_len;
                if next < env_len {
                    let child = match context.retain_etf_fun_environment(root, next) {
                        Ok(child) => child,
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::Fun {
                                root,
                                next,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    };
                    frames.push(SelectedEtfEncodeFrame::Fun {
                        root,
                        next: next + 1,
                        release,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root: child,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::Fun {
                        root,
                        next,
                        release,
                        begun,
                    });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::MapDrain {
                snapshot,
                accumulator,
                pair_count,
                source,
                release,
            } => match context.advance_map_snapshot(snapshot, accumulator)? {
                dreamvm_error::YieldingMapSnapshotStep::Pending { reductions } => {
                    frames.push(SelectedEtfEncodeFrame::MapDrain {
                        snapshot,
                        accumulator,
                        pair_count,
                        source,
                        release,
                    });
                    Ok(SelectedEtfEncodeAdvance::Advanced(reductions.max(1)))
                }
                dreamvm_error::YieldingMapSnapshotStep::End => {
                    frames.push(SelectedEtfEncodeFrame::MapEmit {
                        cursor: accumulator,
                        pair_count,
                        source,
                        association: None,
                        key: None,
                        value: None,
                        release,
                        begun: false,
                    });
                    Ok(SelectedEtfEncodeAdvance::Advanced(1))
                }
                dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more } => {
                    if has_more {
                        frames.push(SelectedEtfEncodeFrame::MapDrain {
                            snapshot,
                            accumulator,
                            pair_count,
                            source,
                            release,
                        });
                    } else {
                        frames.push(SelectedEtfEncodeFrame::MapEmit {
                            cursor: accumulator,
                            pair_count,
                            source,
                            association: None,
                            key: None,
                            value: None,
                            release,
                            begun: false,
                        });
                    }
                    Ok(SelectedEtfEncodeAdvance::Advanced(1))
                }
            },
            SelectedEtfEncodeFrame::MapEmit {
                cursor,
                pair_count,
                source,
                association,
                key,
                value,
                release,
                begun,
            } => {
                if !begun {
                    let result = Self::push_encode_event(stream, Event::BeginMap { pair_count });
                    frames.push(SelectedEtfEncodeFrame::MapEmit {
                        cursor,
                        pair_count,
                        source,
                        association,
                        key,
                        value,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                let association = if let Some(association) = association {
                    association
                } else {
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Nil => {
                            context.release_root(cursor)?;
                            frames.push(SelectedEtfEncodeFrame::EndRoot {
                                root: source,
                                release,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                        YieldingListCell::Improper => {
                            return Ok(SelectedEtfEncodeAdvance::Badarg);
                        }
                        YieldingListCell::Cons { head } => {
                            if context.tuple_arity(head)? != Some(2) {
                                context.release_root(head)?;
                                return Ok(SelectedEtfEncodeAdvance::Badarg);
                            }
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(head),
                                key,
                                value,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                    }
                };
                let key = if let Some(key) = key {
                    key
                } else {
                    match context.retain_tuple_element(association, 0) {
                        Ok(key) => {
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(association),
                                key: Some(key),
                                value,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                        }
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(association),
                                key: None,
                                value,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    }
                };
                let value = if let Some(value) = value {
                    value
                } else {
                    match context.retain_tuple_element(association, 1) {
                        Ok(value) => value,
                        Err(YieldingResumeFailure::Allocation) => {
                            frames.push(SelectedEtfEncodeFrame::MapEmit {
                                cursor,
                                pair_count,
                                source,
                                association: Some(association),
                                key: Some(key),
                                value: None,
                                release,
                                begun,
                            });
                            return Ok(SelectedEtfEncodeAdvance::Retry);
                        }
                        Err(error) => return Err(error),
                    }
                };
                context.release_root(association)?;
                frames.push(SelectedEtfEncodeFrame::MapEmit {
                    cursor,
                    pair_count,
                    source,
                    association: None,
                    key: None,
                    value: None,
                    release,
                    begun,
                });
                frames.push(SelectedEtfEncodeFrame::Value {
                    root: value,
                    release: true,
                });
                frames.push(SelectedEtfEncodeFrame::Value {
                    root: key,
                    release: true,
                });
                Ok(SelectedEtfEncodeAdvance::Advanced(1))
            }
            SelectedEtfEncodeFrame::NativeRecord {
                root,
                field_names,
                field_next,
                value_next,
                value_root,
                value_announced,
                release,
                begun,
            } => {
                if !begun {
                    let header = context
                        .etf_native_record_header(root)?
                        .ok_or(YieldingResumeFailure::Projection)?;
                    let event = Event::BeginNativeRecord {
                        module: header.module,
                        name: header.name,
                        is_exported: header.is_exported,
                        field_count: header.field_names.len(),
                    };
                    let names = header.field_names;
                    let result = Self::push_encode_event(stream, event);
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            None
                        } else {
                            Some(names)
                        },
                        field_next,
                        value_next,
                        value_root,
                        value_announced,
                        release,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                let names = field_names
                    .as_ref()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                if let Some(field) = names.get(field_next) {
                    let result = Self::push_encode_event(
                        stream,
                        Event::NativeRecordField {
                            atom: field.clone(),
                        },
                    );
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names,
                        field_next: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            field_next
                        } else {
                            field_next + 1
                        },
                        value_next,
                        value_root,
                        value_announced,
                        release,
                        begun,
                    });
                    return Ok(result);
                }
                if let Some(field) = names.get(value_next).cloned() {
                    let child = if let Some(value_root) = value_root {
                        value_root
                    } else {
                        match context.retain_etf_native_record_value(root, &field) {
                            Ok(value_root) => value_root,
                            Err(YieldingResumeFailure::Allocation) => {
                                frames.push(SelectedEtfEncodeFrame::NativeRecord {
                                    root,
                                    field_names,
                                    field_next,
                                    value_next,
                                    value_root: None,
                                    value_announced,
                                    release,
                                    begun,
                                });
                                return Ok(SelectedEtfEncodeAdvance::Retry);
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    if !value_announced {
                        let result = Self::push_encode_event(stream, Event::NativeRecordValue);
                        frames.push(SelectedEtfEncodeFrame::NativeRecord {
                            root,
                            field_names,
                            field_next,
                            value_next,
                            value_root: Some(child),
                            value_announced: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                            release,
                            begun,
                        });
                        return Ok(result);
                    }
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names,
                        field_next,
                        value_next: value_next + 1,
                        value_root: None,
                        value_announced: false,
                        release,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root: child,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::NativeRecord {
                        root,
                        field_names,
                        field_next,
                        value_next,
                        value_root,
                        value_announced,
                        release,
                        begun,
                    });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
            SelectedEtfEncodeFrame::ListScan {
                cursor,
                mut values,
                mut byte_list,
            } => {
                if values.try_reserve(1).is_err() {
                    frames.push(SelectedEtfEncodeFrame::ListScan {
                        cursor,
                        values,
                        byte_list,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Retry);
                }
                match context.pop_list_root(cursor)? {
                    YieldingListCell::Cons { head } => {
                        byte_list &= context
                            .small_integer(head)?
                            .is_some_and(|value| (0..=255).contains(&value));
                        values.push(head);
                        frames.push(SelectedEtfEncodeFrame::ListScan {
                            cursor,
                            values,
                            byte_list,
                        });
                        Ok(SelectedEtfEncodeAdvance::Advanced(1))
                    }
                    YieldingListCell::Nil => {
                        context.release_root(cursor)?;
                        let string = byte_list && values.len() <= u16::MAX as usize;
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next: 0,
                            tail: None,
                            byte_list: string,
                            begun: false,
                        });
                        Ok(SelectedEtfEncodeAdvance::Advanced(1))
                    }
                    YieldingListCell::Improper => {
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next: 0,
                            tail: Some(cursor),
                            byte_list: false,
                            begun: false,
                        });
                        Ok(SelectedEtfEncodeAdvance::Advanced(1))
                    }
                }
            }
            SelectedEtfEncodeFrame::ListEmit {
                values,
                next,
                tail,
                byte_list,
                begun,
            } => {
                if !begun {
                    let event = if byte_list {
                        Event::BeginString {
                            byte_len: values.len(),
                        }
                    } else {
                        Event::BeginList {
                            length: values.len(),
                        }
                    };
                    let result = Self::push_encode_event(stream, event);
                    frames.push(SelectedEtfEncodeFrame::ListEmit {
                        values,
                        next,
                        tail,
                        byte_list,
                        begun: !matches!(result, SelectedEtfEncodeAdvance::Retry),
                    });
                    return Ok(result);
                }
                if byte_list && next < values.len() {
                    let end = (next + 256).min(values.len());
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(end - next).is_err() {
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next,
                            tail,
                            byte_list,
                            begun,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Retry);
                    }
                    for root in &values[next..end] {
                        let value = context
                            .small_integer(*root)?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        bytes.push(
                            u8::try_from(value).map_err(|_| YieldingResumeFailure::Projection)?,
                        );
                    }
                    let result = Self::push_encode_event(
                        stream,
                        Event::StringChunk(bytes.into_boxed_slice()),
                    );
                    if !matches!(result, SelectedEtfEncodeAdvance::Retry) {
                        for root in &values[next..end] {
                            context.release_root(*root)?;
                        }
                    }
                    frames.push(SelectedEtfEncodeFrame::ListEmit {
                        values,
                        next: if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                            next
                        } else {
                            end
                        },
                        tail,
                        byte_list,
                        begun,
                    });
                    return Ok(result);
                }
                if !byte_list && next < values.len() {
                    let root = values[next];
                    frames.push(SelectedEtfEncodeFrame::ListEmit {
                        values,
                        next: next + 1,
                        tail,
                        byte_list,
                        begun,
                    });
                    frames.push(SelectedEtfEncodeFrame::Value {
                        root,
                        release: true,
                    });
                    return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                }
                if !byte_list {
                    if let Some(tail) = tail {
                        frames.push(SelectedEtfEncodeFrame::End);
                        frames.push(SelectedEtfEncodeFrame::Value {
                            root: tail,
                            release: true,
                        });
                        return Ok(SelectedEtfEncodeAdvance::Advanced(1));
                    }
                    let result = Self::push_encode_event(stream, Event::Nil);
                    if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                        frames.push(SelectedEtfEncodeFrame::ListEmit {
                            values,
                            next,
                            tail,
                            byte_list,
                            begun,
                        });
                    } else {
                        frames.push(SelectedEtfEncodeFrame::End);
                    }
                    return Ok(result);
                }
                Self::push_encode_event(stream, Event::EndString).pipe(Ok)
            }
            SelectedEtfEncodeFrame::End => Self::push_encode_event(stream, Event::End).pipe(Ok),
            SelectedEtfEncodeFrame::EndRoot { root, release } => {
                let result = Self::push_encode_event(stream, Event::End);
                if matches!(result, SelectedEtfEncodeAdvance::Retry) {
                    frames.push(SelectedEtfEncodeFrame::EndRoot { root, release });
                } else if release {
                    context.release_root(root)?;
                }
                Ok(result)
            }
        }
    }

    fn retain_option_tuple_children(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if self.option_key.is_none() {
            match context.retain_tuple_element(option, 0) {
                Ok(root) => self.option_key = Some(root),
                Err(YieldingResumeFailure::Allocation) => {
                    return Ok(SelectedEtfOptionStep::Pending);
                }
                Err(error) => return Err(error),
            }
        }
        if self.option_value.is_none() {
            match context.retain_tuple_element(option, 1) {
                Ok(root) => self.option_value = Some(root),
                Err(YieldingResumeFailure::Allocation) => {
                    return Ok(SelectedEtfOptionStep::Pending);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn clear_option_roots(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(root) = self.option_key.take() {
            context.release_root(root)?;
        }
        if let Some(root) = self.option_value.take() {
            context.release_root(root)?;
        }
        if let Some(root) = self.option.take() {
            context.release_root(root)?;
        }
        Ok(())
    }

    fn parse_encode_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if let Some(atom) = context.atom_identity(option)? {
            match atom.as_str() {
                "compressed" => self.encode.compression = Some(6),
                "deterministic" => self.encode.deterministic = true,
                "local" => self.encode.local = true,
                _ => return Ok(SelectedEtfOptionStep::Badarg),
            }
            return Ok(SelectedEtfOptionStep::Ready);
        }
        if context.tuple_arity(option)? != Some(2) {
            return Ok(SelectedEtfOptionStep::Badarg);
        }
        if self.retain_option_tuple_children(context, option)? == SelectedEtfOptionStep::Pending {
            return Ok(SelectedEtfOptionStep::Pending);
        }
        let key = self.option_key.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let value = self
            .option_value
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let Some(key) = context.atom_identity(key)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        let Some(value) = context.small_integer(value)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        match (key.as_str(), value) {
            ("compressed", level @ 0..=9) => self.encode.compression = Some(level as u8),
            ("minor_version", 0) => self.encode.minor_version = YieldingEtfMinorVersion::V0,
            ("minor_version", 1) => self.encode.minor_version = YieldingEtfMinorVersion::V1,
            ("minor_version", 2) => self.encode.minor_version = YieldingEtfMinorVersion::V2,
            _ => return Ok(SelectedEtfOptionStep::Badarg),
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn parse_decode_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        option: YieldingRootId,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        if let Some(atom) = context.atom_identity(option)? {
            match atom.as_str() {
                "safe" => self.decode.safe = true,
                "used" => self.decode.used = true,
                _ => return Ok(SelectedEtfOptionStep::Badarg),
            }
            return Ok(SelectedEtfOptionStep::Ready);
        }
        if !dream_extensions_enabled() || context.tuple_arity(option)? != Some(2) {
            return Ok(SelectedEtfOptionStep::Badarg);
        }
        if self.retain_option_tuple_children(context, option)? == SelectedEtfOptionStep::Pending {
            return Ok(SelectedEtfOptionStep::Pending);
        }
        let key = self.option_key.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let value = self
            .option_value
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let Some(key) = context.atom_identity(key)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        let Some(value) = context.small_integer(value)? else {
            return Ok(SelectedEtfOptionStep::Badarg);
        };
        match (key.as_str(), value) {
            ("max_term_depth", value) if value > 0 && value <= i64::from(u32::MAX) => {
                self.decode.max_term_depth = value as u32;
            }
            ("max_term_size", value) if value > 0 => match usize::try_from(value) {
                Ok(value) => self.decode.max_term_size = value,
                Err(_) => return Ok(SelectedEtfOptionStep::Badarg),
            },
            _ => return Ok(SelectedEtfOptionStep::Badarg),
        }
        Ok(SelectedEtfOptionStep::Ready)
    }

    fn parse_one_option(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<SelectedEtfOptionStep, YieldingResumeFailure> {
        let Some(cursor) = self.options else {
            return Ok(SelectedEtfOptionStep::Ready);
        };
        if self.option.is_none() {
            match context.pop_list_root(cursor)? {
                YieldingListCell::Cons { head } => self.option = Some(head),
                YieldingListCell::Nil => {
                    context.release_root(cursor)?;
                    self.options = None;
                    if self.encode.deterministic && self.encode.local {
                        return Ok(SelectedEtfOptionStep::Badarg);
                    }
                    return Ok(SelectedEtfOptionStep::Ready);
                }
                YieldingListCell::Improper => return Ok(SelectedEtfOptionStep::Badarg),
            }
        }
        let option = self.option.ok_or(YieldingResumeFailure::InvalidRoot)?;
        let step = match self.purpose {
            SelectedEtfPurpose::Encode => self.parse_encode_option(context, option)?,
            SelectedEtfPurpose::Decode => self.parse_decode_option(context, option)?,
        };
        if step == SelectedEtfOptionStep::Ready {
            self.clear_option_roots(context)?;
            Ok(SelectedEtfOptionStep::Pending)
        } else {
            Ok(step)
        }
    }

    fn reductions_for(&mut self, work: usize, per_reduction: usize, semantic: bool) -> u32 {
        let remainder = if semantic {
            &mut self.semantic_remainder
        } else {
            &mut self.byte_remainder
        };
        let total = remainder.saturating_add(work);
        let reductions = total / per_reduction;
        *remainder = total % per_reduction;
        u32::try_from(reductions).unwrap_or(u32::MAX)
    }

    fn raise_system_limit(
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        context.raise_system_limit()
    }

    fn raise_bad_option(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        match self.purpose {
            SelectedEtfPurpose::Encode => context.raise_badarg(),
            SelectedEtfPurpose::Decode => context.raise_badopt(),
        }
    }

    fn start_encode(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<SelectedEtfRuntime, SelectedEtfEncodeAdvance> {
        let minor = match self.encode.minor_version {
            YieldingEtfMinorVersion::V0 => dreamvm_etf::SelectedEtfMinorVersion::V0,
            YieldingEtfMinorVersion::V1 => dreamvm_etf::SelectedEtfMinorVersion::V1,
            YieldingEtfMinorVersion::V2 => dreamvm_etf::SelectedEtfMinorVersion::V2,
        };
        let compression = self.encode.compression.map_or(
            dreamvm_etf::SelectedEtfCompression::Disabled,
            dreamvm_etf::SelectedEtfCompression::Level,
        );
        let local = if self.encode.local {
            Some(
                context
                    .etf_identity_domain()
                    .map_err(|_| SelectedEtfEncodeAdvance::SystemLimit)?,
            )
        } else {
            None
        };
        let options = dreamvm_etf::SelectedEtfEncodeOptions::new(
            minor,
            self.encode.deterministic,
            local,
            compression,
        )
        .map_err(|error| match error {
            dreamvm_etf::SelectedEtfEncodeFailure::Capacity
            | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
            | dreamvm_etf::SelectedEtfEncodeFailure::Compression => {
                SelectedEtfEncodeAdvance::SystemLimit
            }
            dreamvm_etf::SelectedEtfEncodeFailure::BadOption(_) => SelectedEtfEncodeAdvance::Badopt,
            dreamvm_etf::SelectedEtfEncodeFailure::Etf(_) => SelectedEtfEncodeAdvance::Badarg,
        })?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(1)
            .map_err(|_| SelectedEtfEncodeAdvance::Retry)?;
        frames.push(SelectedEtfEncodeFrame::Value {
            root: self.source,
            release: false,
        });
        Ok(SelectedEtfRuntime::Encoding {
            stream: dreamvm_etf::SelectedEtfEncodeStream::new(options, u32::MAX as usize),
            frames,
        })
    }

    fn resume_codec(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let runtime = core::mem::replace(&mut self.runtime, SelectedEtfRuntime::New);
        match runtime {
            SelectedEtfRuntime::New => match self.purpose {
                SelectedEtfPurpose::Encode => match self.start_encode(context) {
                    Ok(runtime) => {
                        self.runtime = runtime;
                        Ok(YieldingBifStep::Yielded { reductions: 0 })
                    }
                    Err(SelectedEtfEncodeAdvance::Retry) => {
                        self.runtime = SelectedEtfRuntime::New;
                        Ok(YieldingBifStep::Yielded { reductions: 0 })
                    }
                    Err(SelectedEtfEncodeAdvance::Badarg) => {
                        context.raise_badarg()?;
                        Ok(YieldingBifStep::Complete { reductions: 1 })
                    }
                    Err(SelectedEtfEncodeAdvance::Badopt) => {
                        self.raise_bad_option(context)?;
                        Ok(YieldingBifStep::Complete { reductions: 1 })
                    }
                    Err(SelectedEtfEncodeAdvance::SystemLimit) => {
                        Self::raise_system_limit(context)?;
                        Ok(YieldingBifStep::Complete { reductions: 1 })
                    }
                    Err(
                        SelectedEtfEncodeAdvance::Advanced(_) | SelectedEtfEncodeAdvance::Complete,
                    ) => Err(YieldingResumeFailure::BackendInvariant),
                },
                SelectedEtfPurpose::Decode => {
                    let Some(len) = context.binary_len(self.source)? else {
                        context.raise_badarg()?;
                        return Ok(YieldingBifStep::Complete { reductions: 1 });
                    };
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(len).is_err() {
                        self.runtime = SelectedEtfRuntime::New;
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    // Reserve once while empty, then initialize and copy only
                    // one charged window per scheduler activation.
                    self.runtime = SelectedEtfRuntime::DecodeCopy {
                        bytes,
                        copied: 0,
                        target_len: len,
                    };
                    Ok(YieldingBifStep::Yielded { reductions: 1 })
                }
            },
            SelectedEtfRuntime::Encoding {
                mut stream,
                mut frames,
            } => {
                let mut work = 0usize;
                while work < SELECTED_ETF_WORK_PER_SLICE as usize {
                    let advance = Self::advance_encode_frame(context, &mut stream, &mut frames);
                    match advance? {
                        SelectedEtfEncodeAdvance::Advanced(charged) => {
                            work = work.saturating_add(charged);
                        }
                        SelectedEtfEncodeAdvance::Retry => {
                            self.runtime = SelectedEtfRuntime::Encoding { stream, frames };
                            let reductions = self.reductions_for(work, 32, true);
                            return Ok(YieldingBifStep::Yielded { reductions });
                        }
                        SelectedEtfEncodeAdvance::Complete => match stream.finish() {
                            Ok(session) => {
                                self.runtime = SelectedEtfRuntime::EncodeFinish(session);
                                let reductions = self.reductions_for(work, 32, true);
                                return Ok(YieldingBifStep::Yielded { reductions });
                            }
                            Err(dreamvm_etf::SelectedEtfEncodeFailure::Capacity) => {
                                Self::raise_system_limit(context)?;
                                return Ok(YieldingBifStep::Complete {
                                    reductions: self.reductions_for(work, 32, true).max(1),
                                });
                            }
                            Err(
                                dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                                | dreamvm_etf::SelectedEtfEncodeFailure::Compression,
                            ) => {
                                Self::raise_system_limit(context)?;
                                return Ok(YieldingBifStep::Complete {
                                    reductions: self.reductions_for(work, 32, true).max(1),
                                });
                            }
                            Err(_) => {
                                context.raise_badarg()?;
                                return Ok(YieldingBifStep::Complete {
                                    reductions: self.reductions_for(work, 32, true).max(1),
                                });
                            }
                        },
                        SelectedEtfEncodeAdvance::Badarg => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: self.reductions_for(work, 32, true).max(1),
                            });
                        }
                        SelectedEtfEncodeAdvance::Badopt => {
                            self.raise_bad_option(context)?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: self.reductions_for(work, 32, true).max(1),
                            });
                        }
                        SelectedEtfEncodeAdvance::SystemLimit => {
                            Self::raise_system_limit(context)?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: self.reductions_for(work, 32, true).max(1),
                            });
                        }
                    }
                }
                self.runtime = SelectedEtfRuntime::Encoding { stream, frames };
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(work, 32, true),
                })
            }
            SelectedEtfRuntime::EncodeFinish(session) => {
                match session.resume(SELECTED_ETF_WORK_PER_SLICE as usize * 8) {
                    dreamvm_etf::SelectedEtfEncodeFinishProgress::Pending {
                        session,
                        work_charged,
                    } => {
                        self.runtime = SelectedEtfRuntime::EncodeFinish(session);
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 256, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfEncodeFinishProgress::Ready {
                        encoded,
                        work_charged,
                    } => {
                        let (chunks, magic) = encoded.into_parts();
                        self.runtime = SelectedEtfRuntime::EncodeReady {
                            chunks: chunks.into(),
                            magic: Some(magic),
                            next: 0,
                            total: 0,
                        };
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 256, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfEncodeFinishProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        match error {
                            dreamvm_etf::SelectedEtfEncodeFailure::Capacity
                            | dreamvm_etf::SelectedEtfEncodeFailure::WireLimit
                            | dreamvm_etf::SelectedEtfEncodeFailure::Compression => {
                                Self::raise_system_limit(context)?
                            }
                            _ => context.raise_badarg()?,
                        }
                        Ok(YieldingBifStep::Complete {
                            reductions: self.reductions_for(work_charged, 256, false).max(1),
                        })
                    }
                }
            }
            SelectedEtfRuntime::EncodeReady {
                chunks,
                magic,
                mut next,
                mut total,
            } => {
                let mut measured = 0;
                while next < chunks.len() && measured < SELECTED_ETF_WORK_PER_SLICE as usize {
                    let Some(next_total) = total.checked_add(chunks[next].len()) else {
                        self.runtime = SelectedEtfRuntime::EncodeReady {
                            chunks,
                            magic,
                            next,
                            total,
                        };
                        return match Self::raise_system_limit(context) {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                            Err(error) => Err(error),
                        };
                    };
                    total = next_total;
                    next += 1;
                    measured += 1;
                }
                if next < chunks.len() {
                    self.runtime = SelectedEtfRuntime::EncodeReady {
                        chunks,
                        magic,
                        next,
                        total,
                    };
                    return Ok(YieldingBifStep::Yielded {
                        reductions: self.reductions_for(measured, 32, true).max(1),
                    });
                }
                let mut bytes = Vec::new();
                if bytes.try_reserve_exact(total).is_err() {
                    self.runtime = SelectedEtfRuntime::EncodeReady {
                        chunks,
                        magic,
                        next,
                        total,
                    };
                    return Ok(YieldingBifStep::Yielded {
                        reductions: self.reductions_for(measured, 32, true).max(1),
                    });
                }
                self.runtime = SelectedEtfRuntime::EncodeFlatten {
                    chunks,
                    magic,
                    bytes,
                    chunk_offset: 0,
                };
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(measured, 32, true).max(1),
                })
            }
            SelectedEtfRuntime::EncodeFlatten {
                mut chunks,
                magic,
                mut bytes,
                mut chunk_offset,
            } => {
                let mut copied = 0;
                let mut visited = 0;
                let byte_budget = SELECTED_ETF_WORK_PER_SLICE as usize * 128;
                while !chunks.is_empty()
                    && copied < byte_budget
                    && visited < SELECTED_ETF_WORK_PER_SLICE as usize
                {
                    let chunk = chunks.front().expect("nonempty encoded chunk queue");
                    let take = (chunk.len() - chunk_offset).min(byte_budget - copied);
                    let end = chunk_offset + take;
                    bytes.extend_from_slice(&chunk[chunk_offset..end]);
                    copied += take;
                    chunk_offset = end;
                    if chunk_offset == chunk.len() {
                        chunks.pop_front();
                        chunk_offset = 0;
                        visited += 1;
                    }
                }
                if chunks.is_empty() {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic };
                } else {
                    self.runtime = SelectedEtfRuntime::EncodeFlatten {
                        chunks,
                        magic,
                        bytes,
                        chunk_offset,
                    };
                }
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(copied, 256, false).max(1),
                })
            }
            SelectedEtfRuntime::EncodeTerminal { bytes, mut magic } => {
                if let Some(cursor) = magic.take() {
                    match cursor.take_next() {
                        dreamvm_etf::SelectedEtfMagicSaveStep::Complete => {}
                        dreamvm_etf::SelectedEtfMagicSaveStep::Request { request, remaining } => {
                            let (reference, payload) = request.into_parts();
                            self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                                bytes,
                                reference,
                                payload,
                                remaining,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 1 });
                        }
                    }
                }
                let mut copy = Vec::new();
                if copy.try_reserve_exact(bytes.len()).is_err() {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic };
                    return Ok(YieldingBifStep::Yielded { reductions: 1 });
                }
                self.runtime = SelectedEtfRuntime::EncodeTerminalCopy {
                    bytes,
                    copy,
                    copied: 0,
                };
                Ok(YieldingBifStep::Yielded { reductions: 1 })
            }
            SelectedEtfRuntime::EncodeTerminalCopy {
                bytes,
                mut copy,
                copied,
            } => {
                let take = (bytes.len() - copied).min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                let end = copied + take;
                copy.extend_from_slice(&bytes[copied..end]);
                if end == bytes.len() {
                    self.runtime = SelectedEtfRuntime::EncodeInstall { bytes, copy };
                } else {
                    self.runtime = SelectedEtfRuntime::EncodeTerminalCopy {
                        bytes,
                        copy,
                        copied: end,
                    };
                }
                Ok(YieldingBifStep::Yielded {
                    reductions: self.reductions_for(take, 256, false).max(1),
                })
            }
            SelectedEtfRuntime::EncodeInstall { bytes, copy } => {
                let iovec = self.iovec;
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                    if iovec {
                        let nil = builder.nil()?;
                        let list = builder.cons(binary, nil)?;
                        builder.select_result(list)
                    } else {
                        builder.select_result(binary)
                    }
                });
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic: None };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                        self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic: None };
                        return match Self::raise_system_limit(context) {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                            Err(error) => Err(error),
                        };
                    }
                    Err(_) => return Err(YieldingResumeFailure::BackendInvariant),
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        self.runtime = SelectedEtfRuntime::EncodeTerminal { bytes, magic: None };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    return Err(error);
                }
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
            SelectedEtfRuntime::EncodeMagicSave {
                bytes,
                reference,
                payload,
                remaining,
            } => match context.save_etf_magic_reference(&reference, &payload) {
                Ok(true) => {
                    self.runtime = SelectedEtfRuntime::EncodeTerminal {
                        bytes,
                        magic: Some(remaining),
                    };
                    Ok(YieldingBifStep::Yielded { reductions: 1 })
                }
                Ok(false) => {
                    self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                        bytes,
                        reference,
                        payload,
                        remaining,
                    };
                    match context.raise_badarg() {
                        Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                        Err(error) => Err(error),
                    }
                }
                Err(error) => {
                    self.runtime = SelectedEtfRuntime::EncodeMagicSave {
                        bytes,
                        reference,
                        payload,
                        remaining,
                    };
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        Ok(YieldingBifStep::Yielded { reductions: 1 })
                    } else {
                        Err(error)
                    }
                }
            },
            SelectedEtfRuntime::DecodeCopy {
                mut bytes,
                copied,
                target_len,
            } => {
                let take = (target_len - copied).min(SELECTED_ETF_WORK_PER_SLICE as usize * 128);
                let end = copied + take;
                bytes.resize(end, 0);
                if take != 0 {
                    match context.copy_binary_window(self.source, copied, &mut bytes[copied..end]) {
                        Ok(true) => {}
                        Ok(false) => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete { reductions: 1 });
                        }
                        Err(
                            YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory,
                        ) => {
                            self.runtime = SelectedEtfRuntime::DecodeCopy {
                                bytes,
                                copied,
                                target_len,
                            };
                            return Ok(YieldingBifStep::Yielded { reductions: 1 });
                        }
                        Err(error) => return Err(error),
                    }
                }
                let reductions = self.reductions_for(take, 128, false);
                if end < target_len {
                    self.runtime = SelectedEtfRuntime::DecodeCopy {
                        bytes,
                        copied: end,
                        target_len,
                    };
                    return Ok(YieldingBifStep::Yielded { reductions });
                }
                let domain = context.etf_identity_domain()?;
                let options =
                    dreamvm_etf::SelectedEtfDecodeOptions::new(self.decode.safe, self.decode.used);
                // Every decoded term consumes at least one ETF byte. Bound
                // term count by the same first-term byte envelope instead of
                // rejecting valid, compact lists at an unrelated node count.
                let limits = dreamvm_etf::SelectedEtfTermBuildLimits::new(
                    self.decode.max_term_size,
                    32 * 1024 * 1024,
                );
                let decode_limits = dreamvm_etf::DecodeLimits {
                    max_depth: self.decode.max_term_depth,
                    max_size_bytes: self.decode.max_term_size,
                };
                self.runtime = SelectedEtfRuntime::Decoding(
                    dreamvm_etf::SelectedEtfDecodeSession::new_bounded(
                        bytes.into_boxed_slice(),
                        options,
                        domain,
                        limits,
                        decode_limits,
                    ),
                );
                Ok(YieldingBifStep::Yielded { reductions })
            }
            SelectedEtfRuntime::Decoding(session) => {
                match session.resume(SELECTED_ETF_WORK_PER_SLICE as usize * 128) {
                    dreamvm_etf::SelectedEtfDecodeProgress::Pending {
                        session,
                        work_charged,
                    } => {
                        self.runtime = SelectedEtfRuntime::Decoding(session);
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 128, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::NeedEffect {
                        request,
                        work_charged,
                    } => {
                        use dreamvm_etf::{
                            SelectedEtfDecodeAdmission as Admission,
                            SelectedEtfDecodeEffect as Effect,
                            SelectedEtfDecodeEffectResolution as Resolution,
                        };
                        let resolution = match request.effect() {
                            Effect::Atom { atom, admission } => {
                                let admission = match admission {
                                    Admission::ExistingOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ExistingOnly
                                    }
                                    Admission::ActiveOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ActiveOnly
                                    }
                                    Admission::Admit => dreamvm_error::YieldingEtfAdmission::Admit,
                                };
                                if context.resolve_etf_atom(atom, admission)? {
                                    Resolution::Accepted
                                } else {
                                    Resolution::Rejected
                                }
                            }
                            Effect::Export {
                                module,
                                function,
                                arity,
                                admission,
                            } => {
                                let admission = match admission {
                                    Admission::ExistingOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ExistingOnly
                                    }
                                    Admission::ActiveOnly => {
                                        dreamvm_error::YieldingEtfAdmission::ActiveOnly
                                    }
                                    Admission::Admit => dreamvm_error::YieldingEtfAdmission::Admit,
                                };
                                // OTP's safe EXPORT_EXT accepts a builtin
                                // without a loaded code-index entry. Match
                                // the NIF adapter and the inverse decoder's
                                // active-export walk before querying that
                                // separate registry.
                                if crate::process::is_builtin_atoms(module, function, *arity)
                                    || context.resolve_etf_export(
                                        module, function, *arity, admission,
                                    )?
                                {
                                    Resolution::Accepted
                                } else {
                                    Resolution::Rejected
                                }
                            }
                            Effect::RecoverMagic { reference } => {
                                Resolution::Recovered(context.recover_etf_magic(reference)?)
                            }
                        };
                        let session = request
                            .resolve(resolution)
                            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                        self.runtime = SelectedEtfRuntime::Decoding(session);
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 128, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::Ready {
                        decoded,
                        work_charged,
                    } => {
                        let (recipe, _) = decoded.into_parts();
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        Ok(YieldingBifStep::Yielded {
                            reductions: self.reductions_for(work_charged, 128, false),
                        })
                    }
                    dreamvm_etf::SelectedEtfDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        match error {
                            dreamvm_etf::SelectedEtfDecodeFailure::Badarg(_) => {
                                context.raise_badarg()?
                            }
                            dreamvm_etf::SelectedEtfDecodeFailure::SystemLimit
                            | dreamvm_etf::SelectedEtfDecodeFailure::Capacity => {
                                Self::raise_system_limit(context)?
                            }
                        }
                        Ok(YieldingBifStep::Complete {
                            reductions: self.reductions_for(work_charged, 128, false).max(1),
                        })
                    }
                }
            }
            SelectedEtfRuntime::DecodeReady {
                recipe,
                mut session,
            } => {
                let (plan, work) = match recipe
                    .resume_plan_session(&mut session, SELECTED_ETF_WORK_PER_SLICE as usize)
                {
                    Ok(progress) => progress,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    Err(_) => {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return match context.raise_badarg() {
                            Ok(()) => Ok(YieldingBifStep::Complete { reductions: 1 }),
                            Err(
                                YieldingResumeFailure::Allocation
                                | YieldingResumeFailure::Build
                                | YieldingResumeFailure::RootInventory,
                            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
                            Err(error) => Err(error),
                        };
                    }
                };
                let Some(plan) = plan else {
                    self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                    return Ok(YieldingBifStep::Yielded {
                        reductions: self.reductions_for(work, 32, true).max(1),
                    });
                };
                if let Err(error) = context.return_prepared_term_plan(plan) {
                    if matches!(
                        error,
                        YieldingResumeFailure::Allocation
                            | YieldingResumeFailure::Build
                            | YieldingResumeFailure::RootInventory
                    ) {
                        let session = recipe.start_plan_session();
                        self.runtime = SelectedEtfRuntime::DecodeReady { recipe, session };
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    return Err(error);
                }
                Ok(YieldingBifStep::Complete {
                    reductions: self.reductions_for(work, 32, true).max(1),
                })
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedEtfContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let base_reductions = u32::from(core::mem::take(&mut self.base_reduction_pending));
        if self.options.is_some() {
            match self.parse_one_option(context)? {
                SelectedEtfOptionStep::Pending => {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: base_reductions,
                    });
                }
                SelectedEtfOptionStep::Badarg => {
                    self.raise_bad_option(context)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: base_reductions.max(1),
                    });
                }
                SelectedEtfOptionStep::Ready => {}
            }
        }
        let step = self.resume_codec(context)?;
        Ok(match step {
            YieldingBifStep::Yielded { reductions } => YieldingBifStep::Yielded {
                reductions: reductions.saturating_add(base_reductions),
            },
            YieldingBifStep::Complete { reductions } => YieldingBifStep::Complete {
                reductions: reductions.saturating_add(base_reductions),
            },
            YieldingBifStep::Trap { future, reductions } => YieldingBifStep::Trap {
                future,
                reductions: reductions.saturating_add(base_reductions),
            },
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_selected_etf(purpose: SelectedEtfPurpose, has_options: bool) -> YieldingBifStart {
    YieldingBifStart::new(SelectedEtfSeed {
        purpose,
        has_options,
        iovec: false,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_selected_iovec(has_options: bool) -> YieldingBifStart {
    YieldingBifStart::new(SelectedEtfSeed {
        purpose: SelectedEtfPurpose::Encode,
        has_options,
        iovec: true,
    })
}

/// Selected `erlang:term_to_binary/1` through the resident yielding owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_binary",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_binary_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Encode,
        false,
    ))
}

/// Selected `erlang:term_to_binary/2` through the resident yielding owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_binary",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_binary_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Encode,
        true,
    ))
}

/// Selected `erlang:binary_to_term/1` through the resident yielding owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_term_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Decode,
        false,
    ))
}

/// Selected `erlang:binary_to_term/2` through the resident yielding owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_binary_to_term_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_etf(
        SelectedEtfPurpose::Decode,
        true,
    ))
}

/// Record the post-hoc reduction charge for a `binary_to_term` decode over
/// `byte_len` input bytes. The interpreter's process-BIF dispatch path drains
/// and charges it after the body returns (see
/// `dreamvm_error::extra_reductions`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn charge_b2t_reductions(byte_len: usize) {
    let reds = (byte_len / B2T_BYTES_PER_REDUCTION).min(u32::MAX as usize) as u32;
    dreamvm_error::extra_reductions::charge_extra_reductions(reds);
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "term_to_iovec", arity = 1, cost = 1)]
pub fn bif_term_to_iovec_1(term: Term) -> Result<Term, Exception> {
    let opts = T2bOptions::default();
    let bytes = encode_term(&term, &opts, None)?;
    let bin = Term::binary(bytes);
    // Single-element proper list: [bin].
    Ok(Term::cons(bin, Term::nil()))
}

/// Encode the exact source through the selected ETF continuation, then return
/// its bytes in a one-binary iovec rooted in the caller destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_iovec",
    arity = 1,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_iovec_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_iovec(false))
}

/// The options variant retains the selected encoder's bounded traversal and
/// exact output bytes. OTP rejects the `iovec` atom in this BIF's options.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_iovec",
    arity = 2,
    cost = 0,
    charge_owner = "continuation"
)]
pub fn bif_term_to_iovec_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_selected_iovec(true))
}

/// `erlang:term_to_iovec/2` -- serialise with options, returning an iovec.
///
/// Accepts the same option set as `term_to_binary/2`.
/// Unrecognised options raise `badarg`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `term_to_iovec/2` (NIF stub);
/// `erts/emulator/beam/erl_bif_binary.c` `binary_term_to_iovec_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "term_to_iovec",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_term_to_iovec_2_process(
    _caller: &Pid,
    term: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let options = proper_list(&opts).ok_or_else(Exception::badarg_no_interner)?;
    let mut parsed = T2bOptions::default();
    for opt in &options {
        parse_t2b_option(opt, &mut parsed)?;
    }
    check_t2b_option_combo(&parsed)?;
    let bytes = encode_term(&term, &parsed, Some(table.identity_domain()))?;
    let bin = Term::binary(bytes);
    Ok(Term::cons(bin, Term::nil()))
}

/// Extract the byte slice from a binary term, or `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
//   2. **EXPORT_EXT active-code-index entry.** An `fun M:F/A` external reference
//      (EXPORT_EXT, tag 113) is rejected when
//      `erts_active_export_entry(mod, name, arity)` returns NULL
//      (`external.c:5011-5014`). Despite its name, that lookup may find an
//      inactive error-handler/import entry, not only a currently loaded
//      function. The check applies only to EXPORT_EXT; NEW_FUN_EXT carries no
//      such requirement (`external.c:5081-5155`).
//
// DREAM's approach:
//
//   - Axis 1 lives in dreamvm-etf: `binary_to_term_with_opts` runs a byte-level
//     prescan BEFORE the full decode, walking all atom tags in the raw ETF bytes
//     and rejecting any atom name not already in the node atom table (via
//     `ProcessTable::atom_table()`). This mirrors `erts_atom_get` vs
//     `erts_atom_put`.
//
//   - Axis 2 lives HERE, in the BIF tier: dreamvm-etf has no code table. DREAM
//     recognizes builtins plus the VM's monotonic active export-entry table.
//     Trusted decoding stages valid EXPORT_EXT MFAs in wire order; successful
//     code-index seams promote the staged set. Safe decoding only reads the
//     active view, then walks the decoded term for external funs and rejects an
//     absent MFA with `badarg`. This table is deliberately distinct from
//     callable exports, matching OTP's inactive error-handler stubs/imports.
//
// `max_term_depth` and `max_term_size` are DREAM-specific extensions: callers
// can cap the decoded term's byte width and its nesting depth before decode
// begins. The default
// retains the 32 MiB COMPRESSED_EXT correctness bound
// (`dest_len > 32*1024*1024` in `external.c`) but applies no depth policy.
//
// OTP source: `external.c` `binary_to_term_2` -- `opts |= ERTS_DIST_EXT_BTT_SAFE`;
// `dec_term` depth bounded by C-stack; size guard at `dest_len > 32*1024*1024`.

/// `erlang:binary_to_term/2` -- decode with options.
///
/// Recognised options:
///
/// - `safe`: restrict decoding to (1) atoms already present in the node atom
///   table -- pre-scanned via `erts_atom_get`-equivalent lookup in dreamvm-etf,
///   no new atoms created -- and (2) external `fun M:F/A` references
///   (EXPORT_EXT) whose MFA has an active ETF export-table entry. Modern OTP `[safe]`
///   does NOT blanket-reject funs. Its `erts_active_export_entry` name is
///   surprising: the lookup may return an inactive error-handler/import entry
///   from the active code index, not only a currently loaded function. DREAM
///   mirrors that separation with a monotonic active/staged table; callable
///   exports remain a distinct registry. `dreamvm-etf` itself has no code state.
///   OTP source: `external.c:5011-5014`, `export.h:175-183`, and
///   `export.c::erts_find_export_entry`.
///
/// - `{max_term_depth, N}`: reject the payload if its nesting depth exceeds `N`.
///   A DREAM extension, and therefore gated behind the `dream_extensions`
///   capability (ADR 0037): OTP's option list is exactly `safe | used`, and
///   `erlang:binary_to_term(B, [{max_term_depth, 10}])` is `error:badarg` on
///   the pinned OTP 29.0.5. On a default VM DREAM rejects it the same way, so
///   code written against DREAM cannot silently "work" here and crash on
///   production OTP.
///
/// - `{max_term_size, M}`: reject the payload if the width of the decoded term
///   (the version byte plus that term's body) exceeds `M`. Bytes trailing the
///   first complete term are outside the bound, because `binary_to_term/2`
///   stops there and never reads them. Same status and the same gate as
///   `max_term_depth`. OTP's nearest analogue is the 32 MB `COMPRESSED_EXT`
///   guard (`dest_len > 32*1024*1024` in `external.c`), which is not
///   caller-settable.
///
/// - `used`: return `{Term, BytesUsed}` instead of `Term`, where `BytesUsed` is
///   the number of input bytes the decode consumed (the version byte plus the
///   term body, excluding any trailing bytes). For a COMPRESSED_EXT payload the
///   count is the *compressed* outer length, not the decompressed size --
///   matching OTP, which reports the bytes physically read from the binary.
///   OTP source: `external.c` `binary_to_term_int` with `ERTS_DIST_EXT_BTT_USED`.
///
/// `[]` or missing options: same as `binary_to_term/1`, including its 32 MiB
/// default size bound and default-unbounded nesting depth.
/// Any other option or a non-proper option list is `badarg`, matching OTP's
/// `else { goto error; }` on the first unrecognised element.
///
/// OTP source: `external.c` `binary_to_term_2`.
///
/// `wants_process = true`, so the `#[bif]` macro does not submit it to the BIF
/// inventory; the generated `bif_binary_to_term_2_shim` is wired into
/// `PROCESS_BIF_REGISTRY` (in `process.rs`) so the BIF is reachable from BEAM
/// bytecode.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "binary_to_term",
    arity = 2,
    cost = 1,
    charge_owner = "body",
    wants_process = true
)]
pub fn bif_binary_to_term_2(
    _caller: &Pid,
    bin: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let options = proper_list(&opts).ok_or_else(binary_to_term_2_badopt)?;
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
            && dream_extensions_enabled()
        {
            if atom_is(&elems[0], "max_term_depth") {
                match as_int(&elems[1]) {
                    Some(n) if n > 0 && n <= u32::MAX as i64 => {
                        limits.max_depth = n as u32;
                    }
                    _ => return Err(binary_to_term_2_badopt()),
                }
            } else if atom_is(&elems[0], "max_term_size") {
                match as_int(&elems[1]) {
                    Some(n) if n > 0 => {
                        limits.max_size_bytes = n as usize;
                    }
                    _ => return Err(binary_to_term_2_badopt()),
                }
            } else {
                return Err(binary_to_term_2_badopt());
            }
        } else {
            return Err(binary_to_term_2_badopt());
        }
    }
    let bytes = binary_bytes(&bin)?;
    // K3 Gap B: charge size-proportional reductions for the decode walk (see
    // the inverse decoder. OTP `BUMP_REDS(p, consumed / 128)`.
    charge_b2t_reductions(bytes.len());
    // Both decoder forms share option validation in dreamvm-etf. Keeping the
    // gates there prevents `used` from drifting away from the ordinary path.
    let (decoded, used_count) = if !safe {
        let lookup = table.export_lookup().map(|lookup| lookup.as_ref());
        let mut admit = |atom: &Atom| table.atom_table().intern(atom.as_str()).is_ok();
        let mut stage = |module: Atom, function: Atom, arity: u32| {
            if let Some(lookup) = lookup {
                lookup.stage_etf_export_entries(&[(module, function, arity)]);
            }
        };
        dreamvm_etf::binary_to_term_used_trusted_with_hooks_in_domain(
            bytes,
            table.atom_table(),
            limits,
            &mut admit,
            &mut stage,
            table.identity_domain(),
            None,
        )
        .map_err(|error| match error {
            dreamvm_etf::EtfError::AtomTableCapExceeded => Exception::system_limit_no_interner(),
            _ => Exception::badarg_no_interner(),
        })?
    } else {
        dreamvm_etf::binary_to_term_used_with_opts_in_domain(
            bytes,
            true,
            table.atom_table(),
            limits,
            table.identity_domain(),
            None,
        )
        .map_err(|_| Exception::badarg_no_interner())?
    };

    if safe
        && !all_external_mfas_active(
            &decoded,
            table.export_lookup().map(|lookup| lookup.as_ref()),
        )
    {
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
/// present in the active ETF export-entry table.
///
/// Builtins use DREAM's `erts_is_builtin` equivalent. Other entries use the
/// VM-wide active/staged table reached through `ProcessTable::export_lookup`.
/// Like OTP's export table, this is monotonic and independent of callable
/// export liveness: imports and inactive error-handler stubs remain visible.
///
/// Local closures (`FunKind::External` false, i.e. NEW_FUN_EXT) carry no
/// module-loaded requirement and are never liveness-checked, matching OTP
/// (`external.c:5081-5155` has no `erts_active_export_entry` call). The walk
/// still recurses into a local fun's captured environment so an active-entry
/// gate nested inside one is not missed.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn all_external_mfas_active(term: &Term, export_lookup: Option<&dyn ExportLookup>) -> bool {
    /// A suspended part of the recursive traversal this replaces. Iterators
    /// retain only the unvisited siblings, so a wide compound does not put all
    /// of its children on the worklist at once.
    enum Frame<'a> {
        Terms(std::slice::Iter<'a, Term>),
        ConsTail(&'a Term),
        FlatMap(std::slice::Iter<'a, (Term, Term)>),
        HamtMap(Box<dyn Iterator<Item = (&'a Term, &'a Term)> + 'a>),
        MapValue(&'a Term),
        RecordValues(std::slice::Iter<'a, (dreamvm_term::AtomIndex, Term)>),
    }

    // `current` is the one child being visited. The SmallVec contains only
    // borrowed continuations, preserving recursive DFS order without either
    // Rust-stack growth or a frontier proportional to a compound's width.
    let mut current = Some(term);
    let mut worklist: SmallVec<[Frame<'_>; 16]> = SmallVec::new();

    loop {
        if let Some(term) = current.take() {
            match term.view() {
                ReprView::Fun(closure) => {
                    // Preserve the recursive short circuit: an external MFA is
                    // checked before any captured environment value.
                    if closure.kind == FunKind::External
                        && !crate::process::is_builtin_atoms(
                            closure.module.atom(),
                            closure.function.atom(),
                            closure.arity,
                        )
                        && !export_lookup.is_some_and(|lookup| {
                            lookup.is_etf_export_entry_active(
                                closure.module.atom(),
                                closure.function.atom(),
                                closure.arity,
                            )
                        })
                    {
                        return false;
                    }

                    let mut env = closure.env.iter();
                    if let Some(child) = env.next() {
                        if !env.as_slice().is_empty() {
                            worklist.push(Frame::Terms(env));
                        }
                        current = Some(child);
                    }
                }
                ReprView::Tuple(elems) => {
                    let mut elems = elems.iter();
                    if let Some(child) = elems.next() {
                        if !elems.as_slice().is_empty() {
                            worklist.push(Frame::Terms(elems));
                        }
                        current = Some(child);
                    }
                }
                ReprView::Cons(head, tail) => {
                    worklist.push(Frame::ConsTail(tail));
                    current = Some(head);
                }
                ReprView::Map(map) => {
                    let mut entries = map.iter();
                    if let Some((key, value)) = entries.next() {
                        if !entries.as_slice().is_empty() {
                            worklist.push(Frame::FlatMap(entries));
                        }
                        worklist.push(Frame::MapValue(value));
                        current = Some(key);
                    }
                }
                ReprView::HamtMap(map) => {
                    let mut entries = map.iter();
                    if let Some((key, value)) = entries.next() {
                        if entries.len() != 0 {
                            worklist.push(Frame::HamtMap(Box::new(entries)));
                        }
                        worklist.push(Frame::MapValue(value));
                        current = Some(key);
                    }
                }
                ReprView::NativeRecord(record) => {
                    let mut fields = record.fields.iter();
                    if let Some((_, value)) = fields.next() {
                        if !fields.as_slice().is_empty() {
                            worklist.push(Frame::RecordValues(fields));
                        }
                        current = Some(value);
                    }
                }
                _ => {}
            }
            continue;
        }

        let Some(frame) = worklist.pop() else {
            return true;
        };
        match frame {
            Frame::Terms(mut terms) => {
                let child = terms.next().expect("non-empty term continuation");
                if !terms.as_slice().is_empty() {
                    worklist.push(Frame::Terms(terms));
                }
                current = Some(child);
            }
            Frame::ConsTail(tail) | Frame::MapValue(tail) => current = Some(tail),
            Frame::FlatMap(mut entries) => {
                let (key, value) = entries.next().expect("non-empty flat-map continuation");
                if !entries.as_slice().is_empty() {
                    worklist.push(Frame::FlatMap(entries));
                }
                worklist.push(Frame::MapValue(value));
                current = Some(key);
            }
            Frame::HamtMap(mut entries) => {
                let (key, value) = entries.next().expect("non-empty HAMT continuation");
                if entries.size_hint().0 != 0 {
                    worklist.push(Frame::HamtMap(entries));
                }
                worklist.push(Frame::MapValue(value));
                current = Some(key);
            }
            Frame::RecordValues(mut fields) => {
                let (_, value) = fields.next().expect("non-empty record continuation");
                if !fields.as_slice().is_empty() {
                    worklist.push(Frame::RecordValues(fields));
                }
                current = Some(value);
            }
        }
    }
}

/// Decode the one-term ETF prefix accepted by Rustler's
/// `Env::binary_to_term` methods.
///
/// This is deliberately separate from `erlang:binary_to_term/1,2`:
/// `enif_binary_to_term` rejects top-level `COMPRESSED_EXT`, returns an exact
/// consumed-prefix count, and selects either lookup-only atom/export checks or
/// trusted atom admission with a flag. DREAM retains its default 32 MiB size
/// limit for both forms. Nesting is unbounded by default because the complete
/// direct path is iterative; BEAM callers can still select
/// `{max_term_depth, N}` through `erlang:binary_to_term/2`.
///
/// Rustler compatibility seam. DREAM-native BIFs should accept typed
/// `dreamvm-nif` arguments. Runtime code that owns ETF bytes should use
/// [`dreamvm_etf::binary_to_term_with_opts`] or
/// [`dreamvm_etf::binary_to_term_used_with_opts`]; BEAM code should call
/// `erlang:binary_to_term/1,2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub fn decode_nif_external_term(
    data: &[u8],
    safe: bool,
    atom_table: &dreamvm_atom_table::AtomTable,
    export_lookup: Option<&dyn ExportLookup>,
    identity_domain: &VmIdentityDomain,
) -> Option<(Term, usize)> {
    // OTP's `erts_decode_ext_size` recognizes one version-prefixed ordinary
    // term, but does not enter the COMPRESSED_EXT arm used by the Erlang BIF.
    if data.first() != Some(&131) || data.get(1) == Some(&80) {
        return None;
    }

    let limits = DecodeLimits::default();
    let prefix_len =
        dreamvm_etf::external_term_prefix_len_with_opts_in_domain(data, limits, identity_domain)
            .ok()?;
    let prefix = &data[..prefix_len];

    // Structurally validate the complete first term before trusted atom
    // admission. ERTS performs the same no-side-effect sizing pass, then its
    // decoder admits atoms and export stubs together in wire order.
    let (decoded, used) = if safe {
        dreamvm_etf::binary_to_term_used_structurally_validated_safe_in_domain(
            prefix,
            atom_table,
            limits,
            identity_domain,
            None,
        )
        .ok()?
    } else {
        let mut admit = |atom: &Atom| atom_table.intern(atom.as_str()).is_ok();
        let mut stage = |module: Atom, function: Atom, arity: u32| {
            if let Some(lookup) = export_lookup {
                lookup.stage_etf_export_entries(&[(module, function, arity)]);
            }
        };
        dreamvm_etf::binary_to_term_used_structurally_validated_trusted_with_hooks_in_domain(
            prefix,
            &mut admit,
            &mut stage,
            identity_domain,
            None,
        )
        .ok()?
    };

    if safe && !all_external_mfas_active(&decoded, export_lookup) {
        return None;
    }

    Some((decoded, used))
}

#[cfg(feature = "term-heap-kernel-migration")]
enum NifCallDocumentWork<'a> {
    Visit(&'a erly_etf::Term, Option<NifLoadTermNodeId>),
    List {
        elements: &'a [erly_etf::Term],
        index: usize,
        tail: &'a erly_etf::Term,
        parent: Option<NifLoadTermNodeId>,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
fn append_nif_call_document_node(
    parts: &mut NifLoadTermDocumentParts,
    kind: NifLoadTermNodeKind,
    parent: Option<NifLoadTermNodeId>,
) -> Option<NifLoadTermNodeId> {
    parts.nodes.try_reserve(1).ok()?;
    let node = NifLoadTermNodeId(parts.nodes.len());
    parts.nodes.push(NifLoadTermNode {
        kind,
        parent,
        first_child: None,
        last_child: None,
        next_sibling: None,
    });
    if let Some(parent) = parent {
        let previous = parts.nodes.get(parent.0)?.last_child;
        if let Some(previous) = previous {
            parts.nodes.get_mut(previous.0)?.next_sibling = Some(node);
        } else {
            parts.nodes.get_mut(parent.0)?.first_child = Some(node);
        }
        parts.nodes.get_mut(parent.0)?.last_child = Some(node);
    } else if parts.nodes.len() == 1 {
        parts.root = node;
    } else {
        return None;
    }
    Some(node)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn extend_nif_call_document_bytes(storage: &mut Vec<u8>, bytes: &[u8]) -> Option<NifLoadTermRange> {
    let start = storage.len();
    storage.try_reserve_exact(bytes.len()).ok()?;
    storage.extend_from_slice(bytes);
    Some(NifLoadTermRange::new(start, storage.len()))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_nif_call_document(
    source: &erly_etf::Term,
    identity_domain: &VmIdentityDomain,
) -> Option<Arc<NifCallTermDocument>> {
    let mut parts = NifLoadTermDocumentParts {
        nodes: Vec::new(),
        root: NifLoadTermNodeId(0),
        limbs: Vec::new(),
        bytes: Vec::new(),
        native_field_names: Vec::new(),
    };
    let mut work = vec![NifCallDocumentWork::Visit(source, None)];
    while let Some(step) = work.pop() {
        match step {
            NifCallDocumentWork::List {
                elements,
                index,
                tail,
                parent,
            } => {
                if index == elements.len() {
                    work.try_reserve(1).ok()?;
                    work.push(NifCallDocumentWork::Visit(tail, parent));
                    continue;
                }
                let node =
                    append_nif_call_document_node(&mut parts, NifLoadTermNodeKind::Cons, parent)?;
                work.try_reserve(2).ok()?;
                work.push(NifCallDocumentWork::List {
                    elements,
                    index: index + 1,
                    tail,
                    parent: Some(node),
                });
                work.push(NifCallDocumentWork::Visit(&elements[index], Some(node)));
            }
            NifCallDocumentWork::Visit(term, parent) => match term {
                erly_etf::Term::SmallInteger(value) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Small(i64::from(*value)),
                        parent,
                    )?;
                }
                erly_etf::Term::Integer(value) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Small(i64::from(*value)),
                        parent,
                    )?;
                }
                erly_etf::Term::BigInt(value) => {
                    let sign = match value.sign {
                        erly_etf::Sign::Positive => num_bigint::Sign::Plus,
                        erly_etf::Sign::Negative => num_bigint::Sign::Minus,
                    };
                    let value = num_bigint::BigInt::from_bytes_le(sign, &value.digits);
                    if let Some(value) = value.to_i64() {
                        append_nif_call_document_node(
                            &mut parts,
                            NifLoadTermNodeKind::Small(value),
                            parent,
                        )?;
                    } else {
                        let (sign, limbs) = value.to_u64_digits();
                        let start = parts.limbs.len();
                        parts.limbs.try_reserve_exact(limbs.len()).ok()?;
                        parts.limbs.extend(limbs);
                        let end = parts.limbs.len();
                        append_nif_call_document_node(
                            &mut parts,
                            NifLoadTermNodeKind::BigInt {
                                sign: if matches!(sign, num_bigint::Sign::Minus) {
                                    NifLoadBigIntSign::Negative
                                } else {
                                    NifLoadBigIntSign::Positive
                                },
                                limbs: NifLoadTermRange::new(start, end),
                            },
                            parent,
                        )?;
                    }
                }
                erly_etf::Term::Float(value) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Float(value.value().to_bits()),
                        parent,
                    )?;
                }
                erly_etf::Term::Atom(atom) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Atom(atom.clone()),
                        parent,
                    )?;
                }
                erly_etf::Term::Tuple(fields) => {
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Tuple {
                            arity: fields.len(),
                        },
                        parent,
                    )?;
                    work.try_reserve(fields.len()).ok()?;
                    work.extend(
                        fields
                            .iter()
                            .rev()
                            .map(|field| NifCallDocumentWork::Visit(field, Some(node))),
                    );
                }
                erly_etf::Term::Nil => {
                    append_nif_call_document_node(&mut parts, NifLoadTermNodeKind::Nil, parent)?;
                }
                erly_etf::Term::List { elements, tail } => {
                    work.try_reserve(1).ok()?;
                    work.push(NifCallDocumentWork::List {
                        elements,
                        index: 0,
                        tail,
                        parent,
                    });
                }
                erly_etf::Term::Binary(bytes) => {
                    let range = extend_nif_call_document_bytes(&mut parts.bytes, bytes)?;
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Binary {
                            bytes: range,
                            bit_len: u64::try_from(bytes.len()).ok()?.checked_mul(8)?,
                        },
                        parent,
                    )?;
                }
                erly_etf::Term::BitBinary(binary) => {
                    let bytes = binary.bytes();
                    let range = extend_nif_call_document_bytes(&mut parts.bytes, bytes)?;
                    let bit_len = if bytes.is_empty() {
                        0
                    } else {
                        u64::try_from(bytes.len() - 1)
                            .ok()?
                            .checked_mul(8)?
                            .checked_add(u64::from(binary.bits_in_last_byte()))?
                    };
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Binary {
                            bytes: range,
                            bit_len,
                        },
                        parent,
                    )?;
                }
                erly_etf::Term::Map(pairs) => {
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Map {
                            pair_count: pairs.len(),
                        },
                        parent,
                    )?;
                    work.try_reserve(pairs.len().checked_mul(2)?).ok()?;
                    for (key, value) in pairs.iter().rev() {
                        work.push(NifCallDocumentWork::Visit(value, Some(node)));
                        work.push(NifCallDocumentWork::Visit(key, Some(node)));
                    }
                }
                erly_etf::Term::NativeRecord(record) => {
                    let field_start = parts.native_field_names.len();
                    parts
                        .native_field_names
                        .try_reserve_exact(record.fields.len())
                        .ok()?;
                    parts
                        .native_field_names
                        .extend(record.fields.iter().map(|(name, _)| name.clone()));
                    let field_end = parts.native_field_names.len();
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::NativeRecord {
                            module: record.module.clone(),
                            name: record.name.clone(),
                            is_exported: record.is_exported,
                            field_names: NifLoadTermRange::new(field_start, field_end),
                        },
                        parent,
                    )?;
                    work.try_reserve(record.fields.len()).ok()?;
                    work.extend(
                        record
                            .fields
                            .iter()
                            .rev()
                            .map(|(_, value)| NifCallDocumentWork::Visit(value, Some(node))),
                    );
                }
                erly_etf::Term::Pid(pid) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Pid(
                            identity_domain.classify_pid(pid.clone(), None).ok()?,
                        ),
                        parent,
                    )?;
                }
                erly_etf::Term::Port(port) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Port(
                            identity_domain.classify_port(port.clone(), None).ok()?,
                        ),
                        parent,
                    )?;
                }
                erly_etf::Term::Reference(reference) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Reference(
                            identity_domain.classify_ref(reference.clone(), None).ok()?,
                        ),
                        parent,
                    )?;
                }
                erly_etf::Term::Export(fun) => {
                    append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Fun(NifLoadFunHeader {
                            kind: NifLoadFunKind::External,
                            module: fun.module.clone(),
                            function: fun.function.clone(),
                            arity: u32::from(fun.arity),
                            fun_label: u32::MAX,
                            index: 0,
                            old_index: 0,
                            old_uniq: 0,
                            new_uniq: None,
                            creator: None,
                            env_len: 0,
                        }),
                        parent,
                    )?;
                }
                erly_etf::Term::NewFun(fun) => {
                    // NEW_FUN_EXT carries a recursively decoded PID, but OTP
                    // retains only the receiving VM's init-process identity
                    // after validating that wire child. Keep the callback
                    // document aligned with the ordinary ETF decoders so its
                    // local closure is admissible in the destination heap.
                    drop(identity_domain.classify_pid(fun.pid.clone(), None).ok()?);
                    let creator = identity_domain.mint_pid(0, 0).ok()?;
                    let node = append_nif_call_document_node(
                        &mut parts,
                        NifLoadTermNodeKind::Fun(NifLoadFunHeader {
                            kind: NifLoadFunKind::Local,
                            module: fun.module.clone(),
                            function: fun.module.clone(),
                            arity: u32::from(fun.arity),
                            fun_label: u32::MAX,
                            index: fun.index,
                            old_index: fun.old_index,
                            old_uniq: u32::try_from(fun.old_uniq).ok()?,
                            new_uniq: Some(fun.uniq),
                            creator: Some(creator),
                            env_len: fun.free_vars.len(),
                        }),
                        parent,
                    )?;
                    work.try_reserve(fun.free_vars.len()).ok()?;
                    work.extend(
                        fun.free_vars
                            .iter()
                            .rev()
                            .map(|value| NifCallDocumentWork::Visit(value, Some(node))),
                    );
                }
            },
        }
    }
    let document = Arc::new(NifLoadTermDocument::from_bounded_visit(parts));
    Some(Arc::new(NifCallTermDocument::Bounded {
        node: document.root(),
        document,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn admit_selected_nif_etf_prefix(
    prefix: &[u8],
    safe: bool,
    atom_table: &dreamvm_atom_table::AtomTable,
    export_lookup: Option<&dyn ExportLookup>,
    identity_domain: &VmIdentityDomain,
) -> Option<()> {
    use dreamvm_etf::{
        SelectedEtfDecodeAdmission as Admission, SelectedEtfDecodeEffect as Effect,
        SelectedEtfDecodeEffectResolution as Resolution, SelectedEtfDecodeProgress as Progress,
    };

    let mut raw = Vec::new();
    raw.try_reserve_exact(prefix.len()).ok()?;
    raw.extend_from_slice(prefix);
    let mut session = dreamvm_etf::SelectedEtfDecodeSession::new_bounded(
        raw.into_boxed_slice(),
        dreamvm_etf::SelectedEtfDecodeOptions::new(safe, false),
        identity_domain.clone(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(usize::MAX, usize::MAX),
        dreamvm_etf::DecodeLimits::default(),
    );
    loop {
        match session.resume(32 * 1024) {
            Progress::Pending { session: next, .. } => session = next,
            Progress::NeedEffect { request, .. } => {
                let resolution = match request.effect() {
                    Effect::Atom { atom, admission } => {
                        let accepted = match admission {
                            Admission::ExistingOnly | Admission::ActiveOnly => {
                                atom_table.existing(atom.as_str()).is_some()
                            }
                            Admission::Admit => atom_table.intern(atom.as_str()).is_ok(),
                        };
                        if accepted {
                            Resolution::Accepted
                        } else {
                            Resolution::Rejected
                        }
                    }
                    Effect::Export {
                        module,
                        function,
                        arity,
                        admission,
                    } => {
                        let accepted = if crate::process::is_builtin_atoms(module, function, *arity)
                        {
                            true
                        } else {
                            match admission {
                                Admission::ExistingOnly | Admission::ActiveOnly => export_lookup
                                    .is_some_and(|lookup| {
                                        lookup.is_etf_export_entry_active(module, function, *arity)
                                    }),
                                Admission::Admit => {
                                    if let Some(lookup) = export_lookup {
                                        lookup.stage_etf_export_entries(&[(
                                            module.clone(),
                                            function.clone(),
                                            *arity,
                                        )]);
                                    }
                                    true
                                }
                            }
                        };
                        if accepted {
                            Resolution::Accepted
                        } else {
                            Resolution::Rejected
                        }
                    }
                    Effect::RecoverMagic { .. } => Resolution::Recovered(None),
                };
                session = request.resolve(resolution).ok()?;
            }
            Progress::Ready { decoded, .. } => {
                return (decoded.consumed_width() == prefix.len()).then_some(());
            }
            Progress::Failed { .. } => return None,
        }
    }
}

/// Decode one Rustler callback ETF value into an immutable selected document.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn decode_nif_external_term_selected(
    data: &[u8],
    safe: bool,
    atom_table: &dreamvm_atom_table::AtomTable,
    export_lookup: Option<&dyn ExportLookup>,
    identity_domain: &VmIdentityDomain,
) -> Option<(Arc<NifCallTermDocument>, usize)> {
    if data.first() != Some(&131) || data.get(1) == Some(&80) {
        return None;
    }
    let prefix_len = dreamvm_etf::selected_nif_first_term_prefix_len(
        data,
        dreamvm_etf::DecodeLimits::default().max_size_bytes,
    )?;
    let prefix = &data[..prefix_len];
    admit_selected_nif_etf_prefix(prefix, safe, atom_table, export_lookup, identity_domain)?;
    let decoded = erly_etf::decode_with_prefix(prefix).ok()?;
    let document = build_nif_call_document(&decoded, identity_domain)?;
    Some((document, prefix_len))
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use dreamvm_term::ReprOwned;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::ProcessTable;
    use dreamvm_term::{NodeIdentityReservation, NodeName, Pid, Port, Ref};
    use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};

    use super::*;

    fn decode_nif_test(
        data: &[u8],
        safe: bool,
        atom_table: &AtomTable,
        export_lookup: Option<&dyn ExportLookup>,
    ) -> Option<(Term, usize)> {
        super::decode_nif_external_term(
            data,
            safe,
            atom_table,
            export_lookup,
            &VmIdentityDomain::new(),
        )
    }

    #[test]
    fn nif_external_term_decode_classifies_exact_current_identities_in_both_modes() {
        let domain = VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::exact(
            NodeName::parse("nif-current@identity.test").unwrap(),
            11,
        )
        .unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        let current = Atom::known("nif-current@identity.test");
        let exact = ErlPid::new(current.clone(), 41, 2, 11);
        let stale = ErlPid::new(current, 42, 3, 10);
        let foreign = ErlPid::new(Atom::known("nif-foreign@identity.test"), 43, 4, 7);
        let exact_port = ErlPort::new(Atom::known("nif-current@identity.test"), 51, 11);
        let exact_ref = ErlRef::new(Atom::known("nif-current@identity.test"), 11, &[61]).unwrap();
        let source = Term::tuple(vec![
            Term::pid(Pid::external(exact)),
            Term::pid(Pid::external(stale.clone())),
            Term::pid(Pid::external(foreign.clone())),
            Term::port(Port::external(exact_port)),
            Term::reference(Ref::external(exact_ref)),
        ]);
        let bytes = dreamvm_etf::term_to_binary(&source).unwrap();
        let atoms = AtomTable::default();
        atoms.intern("nif-current@identity.test").unwrap();
        atoms.intern("nif-foreign@identity.test").unwrap();

        for safe in [false, true] {
            let (decoded, used) =
                super::decode_nif_external_term(&bytes, safe, &atoms, None, &domain).unwrap();
            assert_eq!(used, bytes.len());
            let ReprView::Tuple(fields) = decoded.view() else {
                panic!("decoded tuple");
            };
            assert!(matches!(
                fields[0].view(),
                ReprView::Pid(pid) if pid.local_parts(&domain) == Some((41, 2))
            ));
            assert!(matches!(
                fields[1].view(),
                ReprView::Pid(pid)
                    if pid.local_parts(&domain).is_none() && pid.to_erly() == stale
            ));
            assert!(matches!(
                fields[2].view(),
                ReprView::Pid(pid)
                    if pid.local_parts(&domain).is_none() && pid.to_erly() == foreign
            ));
            assert!(matches!(
                fields[3].view(),
                ReprView::Port(port) if port.local_parts(&domain) == Some(51)
            ));
            assert!(matches!(
                fields[4].view(),
                ReprView::Ref(reference)
                    if reference.local_parts(&domain) == Some(&[61, 0, 0][..])
            ));
        }
    }

    #[test]
    fn nif_safe_and_trusted_decode_same_vm_local_ext_prefixes() {
        let domain = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let source = tuple(vec![atom("ok"), Term::pid(domain.mint_pid(47, 2).unwrap())]);
        let mut bytes = dreamvm_etf::term_to_binary_local_in_domain(
            &source,
            dreamvm_etf::MinorVersion::V2,
            &domain,
        )
        .unwrap();
        let prefix_len = bytes.len();
        bytes.extend_from_slice(&[0xde, 0xad]);

        let atoms = AtomTable::default();
        atoms.intern("ok").unwrap();
        for safe in [true, false] {
            let (decoded, used) =
                super::decode_nif_external_term(&bytes, safe, &atoms, None, &domain).unwrap();
            assert_eq!(decoded, source);
            assert_eq!(used, prefix_len);
            assert!(
                super::decode_nif_external_term(&bytes, safe, &atoms, None, &foreign).is_none()
            );
        }

        bytes[2] ^= 1;
        assert!(super::decode_nif_external_term(&bytes, false, &atoms, None, &domain).is_none());
    }

    /// Build a minimal `ProcessTable` for tests that exercise the
    /// `wants_process`-gated `binary_to_term/2` inner function.
    fn make_proc_table() -> ProcessTable {
        let at = Arc::new(AtomTable::default());
        ProcessTable::new(at)
    }

    fn reason_atom(exc: &Exception) -> Option<&str> {
        match exc.value.view() {
            ReprView::Atom(atom) => Some(atom.atom().as_str()),
            _ => None,
        }
    }

    /// A process table and provenance-bearing caller for process-context tests.
    fn proc_context() -> (ProcessTable, Pid) {
        let mut table = make_proc_table();
        let pid = spawn_caller(&mut table);
        (table, pid)
    }

    fn spawn_caller(table: &mut ProcessTable) -> Pid {
        let key = table.spawn(dreamvm_process::SpawnOpts::default());
        table
            .resident_pid(&key)
            .expect("spawned caller belongs to this process table")
    }

    /// Decode with `binary_to_term/2` and empty options in a fresh process.
    fn decode_default_for_test(bin: Term) -> Result<Term, Exception> {
        let (mut pt, pid) = proc_context();
        super::bif_binary_to_term_2_inner(
            &pid,
            bin,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
    }

    /// Call `bif_binary_to_term_2_inner` with a fresh process table.
    fn b2t_2(bin: Term, opts: Term) -> Result<Term, Exception> {
        let (mut pt, pid) = proc_context();
        bif_binary_to_term_2_inner(
            &pid,
            bin,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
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

    fn with_test_process<T>(f: impl FnOnce(&Pid, &mut dreamvm_process::ResidentOps<'_>) -> T) -> T {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let caller = table.spawn(dreamvm_process::SpawnOpts::default());
        f(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
    }

    fn encode_default_for_test(term: Term) -> Result<Term, Exception> {
        let bytes = encode_term(&term, &T2bOptions::default(), None)?;
        Ok(Term::binary(bytes))
    }

    fn encode_with_options_for_test(term: Term, opts: Term) -> Result<Term, Exception> {
        let parsed = parse_t2b_option_list(&opts)?;
        let bytes = encode_term(&term, &parsed, None)?;
        Ok(Term::binary(bytes))
    }

    fn bif_term_to_iovec_2_inner(term: Term, opts: Term) -> Result<Term, Exception> {
        with_test_process(|caller, table| {
            bif_term_to_iovec_2_process_inner(caller, term, opts, table)
        })
    }

    fn small_utf8_atom_etf(name: &str) -> Vec<u8> {
        assert!(name.len() <= u8::MAX as usize);
        let mut bytes = vec![131, 119, name.len() as u8];
        bytes.extend_from_slice(name.as_bytes());
        bytes
    }

    #[test]
    fn nif_decoder_accepts_one_term_with_trailing_bytes_and_reports_exact_prefix() {
        let atoms = AtomTable::default();
        let data = [131, 97, 42, 131, 97, 99];
        let (decoded, used) = decode_nif_test(&data, true, &atoms, None).unwrap();
        assert_eq!(decoded, Term::from(42_i64));
        assert_eq!(used, 3);
    }

    #[test]
    fn nif_decoder_does_not_bound_or_scan_irrelevant_large_trailing_bytes() {
        let atoms = AtomTable::default();
        let mut data = vec![131, 97, 42];
        data.resize(DecodeLimits::default().max_size_bytes + 1, 0);

        for safe in [true, false] {
            let (decoded, used) = decode_nif_test(&data, safe, &atoms, None).unwrap();
            assert_eq!(decoded, Term::from(42_i64));
            assert_eq!(used, 3);
        }
    }

    #[test]
    fn nif_trusted_decode_does_not_admit_atoms_from_trailing_terms() {
        let atoms = AtomTable::default();
        let trailing_name = "nif_decoder_trailing_atom_xyzzy";
        let mut data = vec![131, 97, 42];
        data.extend_from_slice(&small_utf8_atom_etf(trailing_name));

        let (_, used) = decode_nif_test(&data, false, &atoms, None).unwrap();
        assert_eq!(used, 3);
        assert!(atoms.by_name(trailing_name).is_none());
    }

    #[test]
    fn nif_safe_and_trusted_atom_admission_matches_enif_modes() {
        let atoms = AtomTable::default();
        let bytes = small_utf8_atom_etf("nif_decoder_novel_atom_xyzzy");

        assert!(decode_nif_test(&bytes, true, &atoms, None).is_none());
        let (decoded, used) = decode_nif_test(&bytes, false, &atoms, None).unwrap();
        assert!(
            matches!(decoded.view(), ReprView::Atom(atom) if atom.atom().as_str() == "nif_decoder_novel_atom_xyzzy")
        );
        assert_eq!(used, bytes.len());
        assert!(atoms.by_name("nif_decoder_novel_atom_xyzzy").is_some());
        assert!(decode_nif_test(&bytes, true, &atoms, None).is_some());
    }

    #[test]
    fn nif_safe_rejects_nested_atoms_across_supported_carriers_without_admission() {
        use dreamvm_term::{AtomIndex, FunClosure, NativeRecord};

        let atoms = AtomTable::default();
        let names = [
            "nif_nested_map_key_xyzzy",
            "nif_nested_pid_node_xyzzy",
            "nif_nested_port_node_xyzzy",
            "nif_nested_ref_node_xyzzy",
            "nif_nested_fun_module_xyzzy",
            "nif_nested_fun_creator_xyzzy",
            "nif_nested_fun_env_xyzzy",
            "nif_nested_export_module_xyzzy",
            "nif_nested_export_function_xyzzy",
            "nif_nested_record_module_xyzzy",
            "nif_nested_record_name_xyzzy",
            "nif_nested_record_field_xyzzy",
            "nif_nested_record_value_xyzzy",
        ];
        let symbol = |name: &str| erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap();
        let index = |name: &str| AtomIndex::pack(symbol(name), 0, 0);

        let pid = Term::pid(Pid::external(ErlPid::new(symbol(names[1]), 1, 0, 0)));
        let port = Term::port(Port::external(ErlPort::new(symbol(names[2]), 2, 0)));
        let reference = Term::reference(Ref::external(
            ErlRef::new(symbol(names[3]), 0, &[3, 0, 0]).unwrap(),
        ));
        let local_fun = Term::fun(FunClosure {
            module: index(names[4]),
            function: index(names[4]),
            arity: 0,
            fun_label: u32::MAX,
            env: vec![atom(names[6])],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: Some(Box::new([0; 16])),
            kind: FunKind::Local,
            creator: Some(Pid::external(ErlPid::new(symbol(names[5]), 4, 0, 0))),
        });
        let external_fun = Term::fun(FunClosure {
            module: index(names[7]),
            function: index(names[8]),
            arity: 1,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        let record = Term::native_record(NativeRecord {
            module: index(names[9]),
            name: index(names[10]),
            is_exported: true,
            fields: vec![(index(names[11]), atom(names[12]))],
        });
        let nested = Term::map_from_pairs(vec![(
            atom(names[0]),
            tuple(vec![pid, port, reference, local_fun, external_fun, record]),
        )]);
        let bytes = dreamvm_etf::term_to_binary(&nested).unwrap();

        assert!(decode_nif_test(&bytes, true, &atoms, None).is_none());
        for name in names {
            assert!(
                atoms.by_name(name).is_none(),
                "safe decoding must not admit {name}"
            );
        }
        assert!(decode_nif_test(&bytes, false, &atoms, None).is_some());
        for name in names {
            assert!(
                atoms.by_name(name).is_some(),
                "trusted decoding must admit {name}"
            );
        }
    }

    #[test]
    fn nif_trusted_malformed_input_does_not_admit_atoms() {
        let atoms = AtomTable::default();
        let name = "nif_decoder_malformed_atom_xyzzy";
        let atom_bytes = small_utf8_atom_etf(name);
        let mut malformed = vec![131, 104, 2];
        malformed.extend_from_slice(&atom_bytes[1..]);
        // The tuple declares a second child but carries none.
        assert!(decode_nif_test(&malformed, false, &atoms, None).is_none());
        assert!(atoms.by_name(name).is_none());
    }

    #[test]
    fn nif_decoder_rejects_compressed_etf_in_safe_and_trusted_modes() {
        let atoms = AtomTable::default();
        let term = list((0..256).map(|_| atom("ok")).collect());
        let encoded = encode_with_options_for_test(
            term,
            list(vec![tuple(vec![atom("compressed"), Term::from(9_i64)])]),
        )
        .unwrap();
        let ReprView::Binary(bytes) = encoded.view() else {
            panic!("expected binary");
        };
        assert_eq!(bytes.get(1), Some(&80));
        assert!(decode_nif_test(bytes, true, &atoms, None).is_none());
        assert!(decode_nif_test(bytes, false, &atoms, None).is_none());
    }

    #[test]
    fn nif_decoder_rejects_nested_compressed_etf_in_all_container_positions() {
        let atoms = AtomTable::default();
        let raw = dreamvm_etf::term_to_binary(&list(
            (0..256).map(|_| atom("nested_compressed")).collect(),
        ))
        .unwrap();
        let compressed = compress_raw_etf(&raw[1..], raw.len() - 1, 9)
            .expect("repeated atoms produce compressed ETF");
        assert_eq!(compressed.get(1), Some(&80));
        let nested = &compressed[1..];

        let mut tuple_bytes = vec![131, 104, 1];
        tuple_bytes.extend_from_slice(nested);

        let mut list_bytes = vec![131, 108, 0, 0, 0, 1];
        list_bytes.extend_from_slice(nested);
        list_bytes.push(106);

        let mut map_bytes = vec![131, 116, 0, 0, 0, 1, 97, 1];
        map_bytes.extend_from_slice(nested);

        for bytes in [&tuple_bytes, &list_bytes, &map_bytes] {
            assert!(decode_nif_test(bytes, true, &atoms, None).is_none());
            assert!(decode_nif_test(bytes, false, &atoms, None).is_none());
        }
    }

    #[test]
    fn nif_trusted_decode_stages_until_a_code_index_commit() {
        let table = proc_table_with_lists_exports();
        let lookup = table.export_lookup().map(|lookup| lookup.as_ref());
        assert!(
            decode_nif_test(EXPORT_EXT_LISTS_REVERSE_1, true, table.atom_table(), lookup,)
                .is_some()
        );
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_none()
        );
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                false,
                table.atom_table(),
                lookup,
            )
            .is_some()
        );
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_none()
        );
        lookup
            .expect("test registry installed")
            .commit_etf_export_entries(&[]);
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_some()
        );
    }

    #[test]
    fn bif_and_nif_round_trip_export_ext_arity_256() {
        let mut table = proc_table_with_lists_exports();
        let pid = spawn_caller(&mut table);
        let lookup = Arc::clone(table.export_lookup().expect("test registry installed"));

        let (nif_term, _) = decode_nif_test(
            EXPORT_EXT_LISTS_MODULE_INFO_256,
            false,
            table.atom_table(),
            Some(lookup.as_ref()),
        )
        .expect("trusted NIF decode accepts EXPORT_EXT arity 256");
        assert_eq!(
            dreamvm_etf::term_to_binary(&nif_term).unwrap(),
            EXPORT_EXT_LISTS_MODULE_INFO_256,
        );

        let bif_term = super::bif_binary_to_term_2_inner(
            &pid,
            Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_256.to_vec()),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("default decode accepts EXPORT_EXT arity 256");
        let ReprView::Fun(closure) = bif_term.view() else {
            panic!("expected external fun");
        };
        assert_eq!(closure.arity, 256);

        lookup.commit_etf_export_entries(&[]);
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_256,
                true,
                table.atom_table(),
                Some(lookup.as_ref()),
            )
            .is_some()
        );
        assert!(!lookup.is_exported(
            &Atom::from_utf8(b"lists").unwrap(),
            &Atom::from_utf8(b"module_info").unwrap(),
            256,
        ));
    }

    #[test]
    fn nif_failed_trusted_decode_keeps_an_earlier_export_stub_staged() {
        let table = proc_table_with_lists_exports();
        let lookup = table.export_lookup().map(|lookup| lookup.as_ref());

        let mut malformed = vec![131, 104, 2];
        malformed.extend_from_slice(&EXPORT_EXT_LISTS_MODULE_INFO_3[1..]);
        // A structurally complete second EXPORT_EXT for the same MFA with an
        // atom where the arity integer belongs. The first hook has already
        // staged its entry when this later semantic failure occurs.
        malformed.extend_from_slice(&[
            113, 119, 5, b'l', b'i', b's', b't', b's', 119, 11, b'm', b'o', b'd', b'u', b'l', b'e',
            b'_', b'i', b'n', b'f', b'o', 119, 2, b'o', b'k',
        ]);

        assert!(decode_nif_test(&malformed, false, table.atom_table(), lookup).is_none());
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_none()
        );
        lookup
            .expect("test registry installed")
            .commit_etf_export_entries(&[]);
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_some()
        );
        assert!(!lookup.expect("test registry installed").is_exported(
            &Atom::from_utf8(b"lists").unwrap(),
            &Atom::from_utf8(b"module_info").unwrap(),
            3,
        ));
    }

    #[test]
    fn nif_invalid_outer_arity_keeps_nested_export_staged() {
        let table = proc_table_with_lists_exports();
        let lookup = table.export_lookup().map(|lookup| lookup.as_ref());
        let mut nested = vec![131, 113, 119, 9];
        nested.extend_from_slice(b"outer_mod");
        nested.extend_from_slice(&[119, 9]);
        nested.extend_from_slice(b"outer_fun");
        nested.extend_from_slice(&EXPORT_EXT_LISTS_MODULE_INFO_3[1..]);

        assert!(decode_nif_test(&nested, false, table.atom_table(), lookup).is_none());
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_none()
        );
        lookup
            .expect("test registry installed")
            .commit_etf_export_entries(&[]);
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_some()
        );
    }

    #[test]
    fn nif_structural_truncation_emits_no_export_staging_side_effect() {
        let table = proc_table_with_lists_exports();
        let lookup = table.export_lookup().map(|lookup| lookup.as_ref());

        let mut truncated = vec![131, 104, 2];
        truncated.extend_from_slice(&EXPORT_EXT_LISTS_MODULE_INFO_3[1..]);
        // The outer tuple promises a second child, but the bytes end after the
        // valid first export. OTP's sizing pass rejects this before decoding.
        assert!(decode_nif_test(&truncated, false, table.atom_table(), lookup).is_none());

        lookup
            .expect("test registry installed")
            .commit_etf_export_entries(&[]);
        assert!(
            decode_nif_test(
                EXPORT_EXT_LISTS_MODULE_INFO_3,
                true,
                table.atom_table(),
                lookup,
            )
            .is_none()
        );
    }

    #[test]
    fn trusted_default_decode_stages_export_entry() {
        let mut table = proc_table_with_lists_exports();
        let pid = spawn_caller(&mut table);
        let trusted = Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec());
        bif_binary_to_term_2_inner(
            &pid,
            trusted,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("default decode accepts trusted EXPORT_EXT");

        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec()),
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "trusted decoding stages but does not immediately activate"
        );

        let lookup = Arc::clone(table.export_lookup().expect("test registry installed"));
        lookup.commit_etf_export_entries(&[(
            Atom::from_utf8(b"unrelated").unwrap(),
            Atom::from_utf8(b"flip").unwrap(),
            0,
        )]);
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec()),
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_ok(),
            "the next unrelated successful flip promotes the staged stub"
        );
        assert!(!lookup.is_exported(
            &Atom::from_utf8(b"lists").unwrap(),
            &Atom::from_utf8(b"module_info").unwrap(),
            3,
        ));
    }

    #[test]
    fn trusted_bif_structural_truncation_does_not_stage_an_earlier_export() {
        let mut table = proc_table_with_lists_exports();
        let pid = spawn_caller(&mut table);
        let mut truncated = vec![131, 104, 2];
        truncated.extend_from_slice(&EXPORT_EXT_LISTS_MODULE_INFO_3[1..]);

        assert!(
            super::bif_binary_to_term_2_inner(
                &pid,
                Term::binary(truncated),
                Term::nil(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
        table
            .export_lookup()
            .expect("test registry installed")
            .commit_etf_export_entries(&[]);
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec()),
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
    }

    #[test]
    fn trusted_bif_admits_atoms_only_until_a_semantic_failure() {
        let mut table = make_proc_table();
        let pid = spawn_caller(&mut table);
        let mut bytes = vec![131, 104, 3, 119, 22];
        bytes.extend_from_slice(b"ordered_atom_first_xyz");
        bytes.push(113);
        for name in [
            b"ordered_export_mod_xyz".as_slice(),
            b"ordered_export_fun_xyz",
        ] {
            bytes.extend_from_slice(&[119, name.len() as u8]);
            bytes.extend_from_slice(name);
        }
        let bad_arity = b"ordered_bad_arity_xyz";
        bytes.extend_from_slice(&[119, bad_arity.len() as u8]);
        bytes.extend_from_slice(bad_arity);
        let unreached = b"ordered_unreached_xyz";
        bytes.extend_from_slice(&[119, unreached.len() as u8]);
        bytes.extend_from_slice(unreached);

        assert!(
            super::bif_binary_to_term_2_inner(
                &pid,
                Term::binary(bytes),
                Term::nil(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
        for admitted in [
            "ordered_atom_first_xyz",
            "ordered_export_mod_xyz",
            "ordered_export_fun_xyz",
            "ordered_bad_arity_xyz",
        ] {
            assert!(table.atom_table().by_name(admitted).is_some());
        }
        assert!(
            table
                .atom_table()
                .by_name("ordered_unreached_xyz")
                .is_none()
        );
    }

    #[test]
    fn active_export_walk_reaches_native_record_fields() {
        let table = proc_table_with_lists_exports();
        let external_fun = dreamvm_etf::binary_to_term(EXPORT_EXT_LISTS_MODULE_INFO_3).unwrap();
        let index = |name: &str| {
            dreamvm_term::AtomIndex::pack(
                erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap(),
                0,
                0,
            )
        };
        let record = Term::native_record(dreamvm_term::NativeRecord {
            module: index("lists"),
            name: index("record_name"),
            is_exported: true,
            fields: vec![(index("field"), external_fun)],
        });
        assert!(!all_external_mfas_active(
            &record,
            table.export_lookup().map(|lookup| lookup.as_ref()),
        ));
    }

    #[test]
    fn default_bif_and_nif_decoders_accept_deep_terms_and_malformed_cleanup_on_a_small_stack() {
        const DEPTH: usize = 20_000;
        let valid = deep_unary_tuple_etf(DEPTH, &[97, 7]);
        let truncated = deep_unary_tuple_etf(DEPTH, &[]);

        std::thread::Builder::new()
            .name("deep-default-bif-nif-etf".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut table = make_proc_table();
                let pid = spawn_caller(&mut table);
                let decoded = super::bif_binary_to_term_2_inner(
                    &pid,
                    Term::binary(valid.clone()),
                    Term::nil(),
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                )
                .expect("default decode has no depth ceiling");
                drop(decoded);

                let decoded = bif_binary_to_term_2_inner(
                    &pid,
                    Term::binary(valid.clone()),
                    Term::nil(),
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                )
                .expect("binary_to_term(Bin, []) has no default depth ceiling");
                drop(decoded);

                let atoms = AtomTable::default();
                for safe in [true, false] {
                    let (decoded, used) = decode_nif_test(&valid, safe, &atoms, None)
                        .expect("Rustler's safe and trusted defaults accept deep ETF");
                    assert_eq!(used, valid.len());
                    drop(decoded);
                    assert!(
                        decode_nif_test(&truncated, safe, &atoms, None).is_none(),
                        "deep truncation remains a bounded malformed-input failure"
                    );
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    // --- ETF encoder round-trips through the default inverse decoder ---

    fn rt(term: Term) {
        let bin = encode_default_for_test(term.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary, got {:?}", bin);
        };
        assert_eq!(bytes[0], 131, "external format must carry the 131 prefix");
        let out = decode_default_for_test(bin).unwrap();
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
    /// map keys, byte-identical to OTP 29.0.5's `[deterministic]` output -- and,
    /// because DREAM's default map encoding is *already* canonical (the
    /// `dreamvm-term` sorted-map invariant), identical to the no-option form too.
    ///
    /// This is the real ETF map-order parity contract: plain
    /// `term_to_binary` map order is unspecified in OTP (atom-id order for small
    /// maps, HAMT-hash order for large; neither reproducible across OTP node
    /// restarts), so the only order a caller can rely on across a DREAM/OTP
    /// boundary is `[deterministic]`. DREAM matches it exactly.
    ///
    /// OTP 29.0.5: `term_to_binary(#{a=>1,b=>2,c=>3}, [deterministic])`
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

        let det =
            encode_with_options_for_test(m.clone(), list(vec![atom("deterministic")])).unwrap();
        let ReprView::Binary(det_bytes) = det.view() else {
            panic!("term_to_binary/2 must return a binary");
        };
        assert_eq!(
            det_bytes, otp_deterministic_golden,
            "[deterministic] must byte-match OTP's canonical (term-sorted) map order"
        );

        // The default (no-option) form is already canonical, so it must equal the
        // deterministic form: DREAM never emits OTP's non-reproducible plain order.
        let plain = encode_default_for_test(m).unwrap();
        let ReprView::Binary(plain_bytes) = plain.view() else {
            panic!("term_to_binary/1 must return a binary");
        };
        assert_eq!(
            plain_bytes, det_bytes,
            "DREAM's default map order is already canonical == [deterministic]"
        );
    }

    /// The Rust-callable [`term_to_external`] with `deterministic` must match
    /// OTP 29.0.5's canonical map order.
    #[test]
    fn term_to_external_deterministic_matches_otp() {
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
        let out = decode_default_for_test(Term::binary(bytes)).unwrap();
        assert_eq!(out, term, "compressed encode must round-trip");
    }

    // --- binary_to_term badarg on malformed bytes ---

    #[test]
    fn binary_to_term_malformed_is_badarg() {
        // Empty binary, wrong version, truncated.
        for bad in [vec![], vec![130, 97, 1], vec![131, 97]] {
            let r = decode_default_for_test(Term::binary(bad));
            assert!(r.is_err(), "malformed bytes must be badarg");
        }
    }

    #[test]
    fn binary_to_term_non_binary_is_badarg() {
        assert!(decode_default_for_test(Term::from(42i64)).is_err());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn binary_to_term_2_bad_options_carry_badopt_cause() {
        let bytes = dreamvm_etf::term_to_binary(&atom("ok")).unwrap();
        let expected = Term::map_from_pairs(vec![
            (atom("cause"), atom("badopt")),
            (atom("module"), atom("erl_erts_errors")),
        ]);
        for options in [
            list(vec![atom("unknown")]),
            list(vec![tuple(vec![atom("max_term_depth"), Term::from(0i64)])]),
            Term::cons(atom("safe"), atom("improper")),
        ] {
            let error = b2t_2(Term::binary(bytes.clone()), options)
                .expect_err("invalid binary_to_term/2 options must raise badarg");
            assert_eq!(error.value, atom("badarg"));
            assert_eq!(error.top_frame_error_info.as_deref(), Some(&expected));
        }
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
                encode_with_options_for_test(term.clone(), opts).is_ok(),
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
                encode_with_options_for_test(term.clone(), opts).is_err(),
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
    /// Live oracle (OTP 29.0.5): `term_to_binary(lists:seq(1,1000),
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
                encode_with_options_for_test(term.clone(), opts).is_err(),
                "zstd compression is not an OTP 29 term_to_binary option; must be badarg"
            );
        }
    }

    #[test]
    fn t2b_2_round_trips_with_compressed_requested() {
        // With `compressed` requested on a sufficiently large term, output is
        // compressed and round-trips correctly.
        // Use a large repeated binary to ensure compression actually wins.
        let big: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
        let term = Term::binary(big);
        let bin = encode_with_options_for_test(
            term.clone(),
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
        )
        .unwrap();
        let out = decode_default_for_test(bin.clone()).unwrap();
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
        let bin =
            encode_with_options_for_test(term.clone(), list(vec![atom("compressed")])).unwrap();
        let out = decode_default_for_test(bin.clone()).unwrap();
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
        let bin = encode_default_for_test(Term::from(42i64)).unwrap();
        assert!(b2t_2(bin.clone(), list(vec![])).is_ok());
    }

    #[test]
    fn b2t_2_accepts_safe_for_known_atom() {
        // safe must accept a payload whose atom is already in the process table.
        // Pre-intern "ok" before encoding.
        let mut pt = make_proc_table();
        let pid = spawn_caller(&mut pt);
        pt.atom_table().intern("ok").unwrap();
        let bin = encode_default_for_test(atom("ok")).unwrap();
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                bin,
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_ok()
        );
    }

    #[test]
    fn b2t_2_rejects_unknown_option() {
        let bin = encode_default_for_test(Term::from(42i64)).unwrap();
        assert!(b2t_2(bin, list(vec![atom("unsafe_opt")])).is_err());
    }

    /// `[used]` returns `{Term, BytesUsed}`. For `term_to_binary({hello, 1})`
    /// OTP 29.0.5 reports 12 bytes used; trailing padding does not inflate the
    /// count.
    ///
    /// OTP probe: `binary_to_term(<<(term_to_binary({hello,1}))/binary,0,0,0>>,
    /// [used])` => `{{hello,1}, 12}`.
    #[test]
    fn b2t_2_used_returns_term_and_byte_count() {
        let term = tuple(vec![atom("hello"), Term::from(1i64)]);
        let bin = encode_default_for_test(term.clone()).unwrap();
        let ReprView::Binary(plain) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        let plain_len = plain.len() as i64;
        assert_eq!(plain_len, 12, "OTP 29.0.5 golden: {{hello,1}} is 12 bytes");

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
        let bin = encode_with_options_for_test(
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

    #[test]
    fn b2t_2_used_honours_depth_limit() {
        let mut term = Term::from(1i64);
        for _ in 0..6 {
            term = tuple(vec![term]);
        }
        let bin = encode_default_for_test(term).unwrap();
        let opts = list(vec![
            atom("used"),
            tuple(vec![atom("max_term_depth"), Term::from(5i64)]),
        ]);

        assert!(b2t_2(bin, opts).is_err());
    }

    #[test]
    fn b2t_2_used_honours_inflated_size_limit() {
        let bin = encode_with_options_for_test(
            Term::binary(vec![b'a'; 4 * 1024]),
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
        )
        .unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("expected binary");
        };
        assert!(bytes.len() < 128, "fixture must fit as compressed input");
        let opts = list(vec![
            atom("used"),
            tuple(vec![atom("max_term_size"), Term::from(128i64)]),
        ]);

        assert!(b2t_2(bin, opts).is_err());
    }

    #[test]
    fn non_safe_decode_reports_atom_table_capacity() {
        let mut table = ProcessTable::new(Arc::new(AtomTable::new(0)));
        let pid = spawn_caller(&mut table);
        let bin = encode_default_for_test(atom("new_atom")).unwrap();

        let error = super::bif_binary_to_term_2_inner(
            &pid,
            bin,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap_err();
        assert_eq!(reason_atom(&error), Some("system_limit"));
    }

    /// `[used]` composes with `[safe]`: a known atom decodes and reports its
    /// byte count; the safe atom-gate still rejects a novel atom.
    #[test]
    fn b2t_2_used_with_safe() {
        let mut pt = make_proc_table();
        let pid = spawn_caller(&mut pt);
        pt.atom_table().intern("ok").unwrap();
        let bin = encode_default_for_test(atom("ok")).unwrap();
        let ReprView::Binary(plain) = bin.view() else {
            panic!("expected binary");
        };
        let plain_len = plain.len() as i64;

        let out = bif_binary_to_term_2_inner(
            &pid,
            bin.clone(),
            list(vec![atom("safe"), atom("used")]),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("[safe, used] must accept a known atom");
        let ReprView::Tuple(elems) = out.view() else {
            panic!("[used] must return a 2-tuple");
        };
        assert_eq!(elems[0], atom("ok"));
        assert_eq!(elems[1], Term::from(plain_len));

        // A novel atom is still rejected under [safe, used].
        let novel = encode_default_for_test(atom("novel_used_safe_xyzzy")).unwrap();
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                novel,
                list(vec![atom("safe"), atom("used")]),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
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
        let bin = encode_default_for_test(atom("totally_novel_atom_xyzzy")).unwrap();
        let result = b2t_2(bin, list(vec![atom("safe")]));
        assert!(
            result.is_err(),
            "safe must reject novel atom, got: {result:?}"
        );
    }

    // --- binary_to_term/2 [safe] active export-entry view ---
    //
    // These hand-built EXPORT_EXT encodings exercise DREAM's current
    // active code-index registry after the existing-atom gate:
    //
    //   `lists:reverse/1`     -- a loaded export.        `[safe]` -> decodes.
    //   `lists:module_info/3` -- atoms exist, absent from DREAM's registry.

    /// EXPORT_EXT for `fun lists:reverse/1` -- a loaded export. OTP 29.0.5:
    /// `term_to_binary(fun lists:reverse/1)`.
    const EXPORT_EXT_LISTS_REVERSE_1: &[u8] = &[
        131, 113, 119, 5, 108, 105, 115, 116, 115, 119, 7, 114, 101, 118, 101, 114, 115, 101, 97, 1,
    ];

    /// EXPORT_EXT for `fun lists:module_info/3` -- both atoms exist but the MFA
    /// has no active export entry in the focused DREAM fixture.
    const EXPORT_EXT_LISTS_MODULE_INFO_3: &[u8] = &[
        131, 113, 119, 5, 108, 105, 115, 116, 115, 119, 11, 109, 111, 100, 117, 108, 101, 95, 105,
        110, 102, 111, 97, 3,
    ];

    /// EXPORT_EXT for `fun lists:module_info/256`, whose arity uses
    /// INTEGER_EXT rather than NEW_FUN_EXT's byte-sized arity field.
    const EXPORT_EXT_LISTS_MODULE_INFO_256: &[u8] = &[
        131, 113, 119, 5, 108, 105, 115, 116, 115, 119, 11, 109, 111, 100, 117, 108, 101, 95, 105,
        110, 102, 111, 98, 0, 0, 1, 0,
    ];

    /// EXPORT_EXT for OTP's private `prim_file:get_device_cwd_nif/1` helper.
    #[cfg(unix)]
    const EXPORT_EXT_PRIM_FILE_DEVICE_CWD_1: &[u8] = &[
        131, 113, 119, 9, 112, 114, 105, 109, 95, 102, 105, 108, 101, 119, 18, 103, 101, 116, 95,
        100, 101, 118, 105, 99, 101, 95, 99, 119, 100, 95, 110, 105, 102, 97, 1,
    ];

    /// Build a process table whose atom set covers `lists`, `reverse`,
    /// `module_info`, and whose active export-entry registry contains
    /// `lists:reverse/1`. The atoms exist for ALL three test MFAs, so the
    /// `[safe]` atom-gate passes and the EXPORT_EXT liveness gate is the only
    /// thing that can reject.
    fn proc_table_with_lists_exports() -> ProcessTable {
        let mut pt = make_proc_table();
        for name in ["lists", "reverse", "module_info", "m", "r", "f", "n"] {
            pt.atom_table().intern(name).unwrap();
        }
        let registry = Arc::new(crate::export_registry::ExportRegistry::new());
        registry.register_module_exports("lists", &[("reverse", 1)]);
        registry.commit_etf_entries(&[(
            erly_symbols::Atom::from_utf8(b"lists").unwrap(),
            erly_symbols::Atom::from_utf8(b"reverse").unwrap(),
            1,
        )]);
        pt.set_export_lookup(registry);
        pt
    }

    #[cfg(unix)]
    fn proc_table_for_private_nif_export() -> ProcessTable {
        let mut table = make_proc_table();
        for name in ["prim_file", "get_device_cwd_nif"] {
            table.atom_table().intern(name).unwrap();
        }
        table.set_export_lookup(Arc::new(crate::export_registry::ExportRegistry::new()));
        table
    }

    #[cfg(unix)]
    #[test]
    fn bif_safe_decode_requires_an_active_export_entry_for_private_nif_funs() {
        let module = Atom::from_utf8(b"prim_file").unwrap();
        let function = Atom::from_utf8(b"get_device_cwd_nif").unwrap();
        assert!(
            crate::dispatch::BIF_REGISTRY.iter().any(|entry| {
                entry.module == "prim_file"
                    && entry.function == "get_device_cwd_nif"
                    && entry.arity == 1
                    && entry.visibility == dreamvm_error::BifVisibility::PrivateNif
            }),
            "the supported-host private helper must be linked into this test"
        );
        assert!(!crate::process::is_builtin_atoms(&module, &function, 1));

        let mut table = proc_table_for_private_nif_export();
        let pid = spawn_caller(&mut table);
        let safe_decode = |table: &mut ProcessTable| {
            bif_binary_to_term_2_inner(
                &pid,
                Term::binary(EXPORT_EXT_PRIM_FILE_DEVICE_CWD_1.to_vec()),
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(table, None),
            )
        };
        assert!(safe_decode(&mut table).is_err());
        super::bif_binary_to_term_2_inner(
            &pid,
            Term::binary(EXPORT_EXT_PRIM_FILE_DEVICE_CWD_1.to_vec()),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("trusted BEAM decode stages the private external fun");
        let lookup = Arc::clone(table.export_lookup().expect("test registry installed"));
        lookup.commit_etf_export_entries(&[]);
        assert!(safe_decode(&mut table).is_ok());
        assert!(!lookup.is_exported(&module, &function, 1));
    }

    #[cfg(unix)]
    #[test]
    fn nif_safe_decode_requires_an_active_export_entry_for_private_nif_funs() {
        let table = proc_table_for_private_nif_export();
        let lookup = table.export_lookup().map(|lookup| lookup.as_ref());

        assert!(
            decode_nif_test(
                EXPORT_EXT_PRIM_FILE_DEVICE_CWD_1,
                true,
                table.atom_table(),
                lookup,
            )
            .is_none()
        );
        assert!(
            decode_nif_test(
                EXPORT_EXT_PRIM_FILE_DEVICE_CWD_1,
                false,
                table.atom_table(),
                lookup,
            )
            .is_some()
        );
        lookup
            .expect("test registry installed")
            .commit_etf_export_entries(&[]);
        assert!(
            decode_nif_test(
                EXPORT_EXT_PRIM_FILE_DEVICE_CWD_1,
                true,
                table.atom_table(),
                lookup,
            )
            .is_some()
        );
    }

    #[derive(Clone, Copy)]
    enum DeepCarrier {
        Tuple,
        List,
        MapValue,
        LocalFunEnv,
        NativeRecordValue,
    }

    fn push_test_atom(bytes: &mut Vec<u8>, name: u8) {
        bytes.extend_from_slice(&[119, 1, name]);
    }

    fn carrier_prefix(carrier: DeepCarrier, child_len: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        match carrier {
            DeepCarrier::Tuple => bytes.extend_from_slice(&[104, 1]),
            DeepCarrier::List => bytes.extend_from_slice(&[108, 0, 0, 0, 1]),
            DeepCarrier::MapValue => {
                bytes.extend_from_slice(&[116, 0, 0, 0, 1, 97, 0]);
            }
            DeepCarrier::NativeRecordValue => {
                bytes.extend_from_slice(&[67, 0, 0, 0, 1, 0]);
                for name in [b'm', b'r', b'f'] {
                    push_test_atom(&mut bytes, name);
                }
            }
            DeepCarrier::LocalFunEnv => {
                bytes.push(112);
                // NEW_FUN_EXT's size includes its own four-byte size field.
                let body_len = 4 + 48 + child_len;
                bytes.extend_from_slice(&(body_len as u32).to_be_bytes());
                bytes.push(0); // arity
                bytes.extend_from_slice(&[0; 16]); // uniq
                bytes.extend_from_slice(&0_u32.to_be_bytes()); // index
                bytes.extend_from_slice(&1_u32.to_be_bytes()); // num_free
                push_test_atom(&mut bytes, b'm');
                bytes.extend_from_slice(&[97, 0, 97, 0]); // old index + old uniq
                bytes.push(88); // NEW_PID_EXT creator
                push_test_atom(&mut bytes, b'n');
                bytes.extend_from_slice(&0_u32.to_be_bytes());
                bytes.extend_from_slice(&0_u32.to_be_bytes());
                bytes.extend_from_slice(&0_u32.to_be_bytes());
                debug_assert_eq!(bytes.len(), 53);
            }
        }
        bytes
    }

    fn carrier_suffix(carrier: DeepCarrier) -> &'static [u8] {
        match carrier {
            DeepCarrier::List => &[106],
            _ => &[],
        }
    }

    /// Build deep ETF without recursively constructing or encoding a source
    /// `Term`, so the test isolates the decoder and active-export walk.
    fn deep_external_fun_etf(depth: usize, external_fun: &[u8]) -> Vec<u8> {
        let carriers = [
            DeepCarrier::Tuple,
            DeepCarrier::List,
            DeepCarrier::MapValue,
            DeepCarrier::LocalFunEnv,
            DeepCarrier::NativeRecordValue,
        ];
        let shapes: Vec<_> = (0..depth)
            .map(|index| carriers[index % carriers.len()])
            .collect();
        let mut inner_lengths = vec![0; depth + 1];
        inner_lengths[depth] = external_fun.len();
        for index in (0..depth).rev() {
            let carrier = shapes[index];
            inner_lengths[index] = carrier_prefix(carrier, inner_lengths[index + 1]).len()
                + inner_lengths[index + 1]
                + carrier_suffix(carrier).len();
        }

        let mut bytes = Vec::with_capacity(inner_lengths[0] + 1);
        bytes.push(131);
        for (index, carrier) in shapes.iter().copied().enumerate() {
            bytes.extend_from_slice(&carrier_prefix(carrier, inner_lengths[index + 1]));
        }
        bytes.extend_from_slice(external_fun);
        for carrier in shapes.into_iter().rev() {
            bytes.extend_from_slice(carrier_suffix(carrier));
        }
        bytes
    }

    fn deep_unary_tuple_etf(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(1 + depth * 2 + leaf.len());
        bytes.push(131);
        for _ in 0..depth {
            bytes.extend_from_slice(&[104, 1]);
        }
        bytes.extend_from_slice(leaf);
        bytes
    }

    /// `[safe]` decodes an EXPORT_EXT whose MFA has an active export entry.
    #[test]
    fn b2t_2_safe_accepts_loaded_export_ext_fun() {
        let mut pt = proc_table_with_lists_exports();
        let pid = spawn_caller(&mut pt);
        let bin = Term::binary(EXPORT_EXT_LISTS_REVERSE_1.to_vec());
        let out = bif_binary_to_term_2_inner(
            &pid,
            bin,
            list(vec![atom("safe")]),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("[safe] must accept fun lists:reverse/1 -- a loaded export");
        let ReprView::Fun(closure) = out.view() else {
            panic!("expected an external fun, got {out:?}");
        };
        assert_eq!(closure.kind, FunKind::External);
        assert_eq!(closure.arity, 1);
    }

    /// `[safe]` rejects an EXPORT_EXT whose atoms all exist but whose MFA is NOT
    /// an active export entry. This is the crux divergence from a pure
    /// atom-gate: `lists` and `module_info` are both interned, so the atom-gate
    /// passes; only the active-code-index check can reject.
    #[test]
    fn b2t_2_safe_rejects_unloaded_export_ext_fun() {
        let mut pt = proc_table_with_lists_exports();
        let pid = spawn_caller(&mut pt);
        let bin = Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec());
        let result = bif_binary_to_term_2_inner(
            &pid,
            bin,
            list(vec![atom("safe")]),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            result.is_err(),
            "[safe] must reject fun lists:module_info/3 (atoms exist but MFA is not a loaded export), got: {result:?}"
        );
    }

    #[test]
    fn safe_export_walk_short_circuits_at_the_first_inactive_sibling() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use dreamvm_term::{AtomIndex, FunClosure};

        struct RejectFirst(AtomicUsize);

        impl ExportLookup for RejectFirst {
            fn is_exported(&self, _module: &Atom, _function: &Atom, _arity: u32) -> bool {
                false
            }

            fn register_module_exports(&self, _module: &Atom, _exports: &[(Atom, u32)]) {}

            fn is_etf_export_entry_active(
                &self,
                _module: &Atom,
                function: &Atom,
                _arity: u32,
            ) -> bool {
                assert_eq!(self.0.fetch_add(1, Ordering::SeqCst), 0);
                assert_eq!(function.as_str(), "module_info");
                false
            }
        }

        let inactive = dreamvm_etf::binary_to_term(EXPORT_EXT_LISTS_MODULE_INFO_3).unwrap();
        let term = tuple(vec![inactive.clone(), inactive]);
        let lookup = RejectFirst(AtomicUsize::new(0));
        assert!(!all_external_mfas_active(&term, Some(&lookup)));
        assert_eq!(lookup.0.load(Ordering::SeqCst), 1);

        let index = |name: &str| AtomIndex::pack(Atom::from_utf8(name.as_bytes()).unwrap(), 0, 0);
        let unvisited_environment = Term::fun(FunClosure {
            module: index("lists"),
            function: index("should_not_visit"),
            arity: 0,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        let inactive_outer = Term::fun(FunClosure {
            module: index("lists"),
            function: index("module_info"),
            arity: 3,
            fun_label: u32::MAX,
            env: vec![unvisited_environment],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        let lookup = RejectFirst(AtomicUsize::new(0));
        assert!(!all_external_mfas_active(&inactive_outer, Some(&lookup)));
        assert_eq!(lookup.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn safe_export_walk_is_stack_safe_across_all_recursive_carriers() {
        use dreamvm_term::{AtomIndex, FunClosure, NativeRecord};

        let table = proc_table_with_lists_exports();
        let lookup = Arc::clone(table.export_lookup().expect("test export lookup"));
        std::thread::Builder::new()
            .name("deep-safe-export-walk".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let index =
                    |name: &str| AtomIndex::pack(Atom::from_utf8(name.as_bytes()).unwrap(), 0, 0);
                let mut term = dreamvm_etf::binary_to_term(EXPORT_EXT_LISTS_MODULE_INFO_3).unwrap();
                for depth in 0..20_000 {
                    term = match depth % 5 {
                        0 => tuple(vec![term]),
                        1 => Term::cons(term, Term::nil()),
                        2 => Term::map_from_pairs(vec![(Term::from(0_i64), term)]),
                        3 => Term::fun(FunClosure {
                            module: index("m"),
                            function: index("m"),
                            arity: 0,
                            fun_label: u32::MAX,
                            env: vec![term],
                            index: 0,
                            old_index: 0,
                            old_uniq: 0,
                            new_uniq: Some(Box::new([0; 16])),
                            kind: FunKind::Local,
                            creator: None,
                        }),
                        _ => Term::native_record(NativeRecord {
                            module: index("m"),
                            name: index("r"),
                            is_exported: false,
                            fields: vec![(index("f"), term)],
                        }),
                    };
                }
                assert!(!all_external_mfas_active(&term, Some(lookup.as_ref())));

                let inactive = dreamvm_etf::binary_to_term(EXPORT_EXT_LISTS_MODULE_INFO_3).unwrap();
                let hamt = Term::map_from_pairs(
                    (0..33)
                        .map(|key| {
                            let value = if key == 17 {
                                inactive.clone()
                            } else {
                                Term::from(key as i64)
                            };
                            (Term::from(key as i64), value)
                        })
                        .collect(),
                );
                assert!(matches!(hamt.view(), ReprView::HamtMap(_)));
                assert!(!all_external_mfas_active(&hamt, Some(lookup.as_ref())));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn bif_safe_default_walks_deep_active_and_inactive_exports_on_a_small_stack() {
        const DEPTH: usize = 20_000;
        let active = deep_external_fun_etf(DEPTH, &EXPORT_EXT_LISTS_REVERSE_1[1..]);
        let inactive = deep_external_fun_etf(DEPTH, &EXPORT_EXT_LISTS_MODULE_INFO_3[1..]);

        std::thread::Builder::new()
            .name("deep-bif-safe-export".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                for (bytes, accepted) in [(active, true), (inactive, false)] {
                    let mut table = proc_table_with_lists_exports();
                    let pid = spawn_caller(&mut table);
                    let result = bif_binary_to_term_2_inner(
                        &pid,
                        Term::binary(bytes),
                        list(vec![atom("safe")]),
                        &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                    );
                    assert_eq!(result.is_ok(), accepted);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn nif_safe_default_walks_deep_active_and_inactive_exports_on_a_small_stack() {
        const DEPTH: usize = 20_000;
        let active = deep_external_fun_etf(DEPTH, &EXPORT_EXT_LISTS_REVERSE_1[1..]);
        let inactive = deep_external_fun_etf(DEPTH, &EXPORT_EXT_LISTS_MODULE_INFO_3[1..]);

        std::thread::Builder::new()
            .name("deep-nif-safe-export".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let table = proc_table_with_lists_exports();
                let lookup = table.export_lookup().map(|lookup| lookup.as_ref());
                assert!(decode_nif_test(&active, true, table.atom_table(), lookup).is_some());
                assert!(decode_nif_test(&inactive, true, table.atom_table(), lookup).is_none());
                assert!(
                    decode_nif_test(&inactive, false, table.atom_table(), lookup).is_some(),
                    "trusted Rustler decoding accepts inactive exports at deep nesting"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// WITHOUT `[safe]`, the same unloaded-export EXPORT_EXT decodes to the fun
    /// -- the export-entry gate is `[safe]`-only.
    #[test]
    fn b2t_2_non_safe_decodes_unloaded_export_ext_fun() {
        let mut pt = proc_table_with_lists_exports();
        let pid = spawn_caller(&mut pt);
        let bin = Term::binary(EXPORT_EXT_LISTS_MODULE_INFO_3.to_vec());
        let out = bif_binary_to_term_2_inner(
            &pid,
            bin,
            list(vec![]),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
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
        let mut pt = make_proc_table();
        let pid = spawn_caller(&mut pt);
        let bin = encode_default_for_test(atom("novel_then_safe_xyzzy")).unwrap();

        // [safe] up front rejects -- the atom is not yet in the node table.
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                bin.clone(),
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err(),
            "precondition: [safe] must reject before the non-safe decode interns the atom"
        );

        // A non-safe default decode interns the atom.
        super::bif_binary_to_term_2_inner(
            &pid,
            bin.clone(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            pt.atom_table().by_name("novel_then_safe_xyzzy").is_some(),
            "non-safe default decode must intern the atom (erts_atom_put)"
        );

        // Now the [safe] decode of the same bytes succeeds.
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                bin,
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_ok(),
            "after a non-safe decode interns the atom, a [safe] decode must succeed"
        );
    }

    #[test]
    fn non_safe_decode_interns_atom_from_compressed_payload() {
        let mut pt = make_proc_table();
        let pid = spawn_caller(&mut pt);
        let name = "compressed_novel_then_safe_xyzzy";
        let mut elems = Vec::new();
        for _ in 0..256 {
            elems.push(atom(name));
        }
        let term = list(elems);
        let bin = encode_with_options_for_test(
            term,
            list(vec![tuple(vec![atom("compressed"), Term::from(6i64)])]),
        )
        .unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("expected binary");
        };
        assert_eq!(bytes[1], 80, "test payload must use COMPRESSED_EXT");

        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                bin.clone(),
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err(),
            "precondition: [safe] must reject before non-safe decode interns the atom"
        );

        super::bif_binary_to_term_2_inner(
            &pid,
            bin.clone(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            pt.atom_table().by_name(name).is_some(),
            "non-safe decode must intern atoms from compressed payloads"
        );
        assert!(
            bif_binary_to_term_2_inner(
                &pid,
                bin,
                list(vec![atom("safe")]),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_ok(),
            "after non-safe decode, [safe] must accept the compressed payload"
        );
    }

    /// safe=true accepts an ETF binary whose atom was pre-interned in the
    /// process atom table.
    ///
    /// OTP source: same as above -- `erts_atom_get` succeeds for known atoms.
    #[test]
    fn b2t_2_safe_accepts_known_atom() {
        let mut pt = make_proc_table();
        let pid = spawn_caller(&mut pt);
        // Pre-intern the atom into the process table.
        pt.atom_table().intern("pre_interned_atom").unwrap();
        let bin = encode_default_for_test(atom("pre_interned_atom")).unwrap();
        let result = bif_binary_to_term_2_inner(
            &pid,
            bin,
            list(vec![atom("safe")]),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            result.is_ok(),
            "safe must accept pre-interned atom, got: {result:?}"
        );
    }

    /// Install a thread-local VM context with the `dream_extensions`
    /// capability set (ADR 0037), so the read path
    /// (`vm_settings::with_current_or_fallback`) observes it. Each libtest
    /// test runs on its own thread and the slot is thread-local, so this is
    /// test-local.
    fn install_extensions_vm(enabled: bool) {
        use std::sync::Arc;
        let settings = Arc::new(dreamvm_resources::vm_settings::VmSettings::new());
        settings.set_dream_extensions(enabled);
        dreamvm_resources::vm_settings::set_current(
            settings,
            Arc::new(dreamvm_resources::vm_services::VmServices::new()),
            Arc::new(dreamvm_resources::os_monitor::OsMonitorState::default()),
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        );
    }

    /// A default VM is OTP-faithful: OTP's `binary_to_term/2` option list is
    /// exactly `safe | used`, and anything else is `badarg` (`external.c`
    /// `binary_to_term_2`, whose loop ends `else { goto error; }`). Probed on
    /// the pinned OTP 29.0.5:
    /// `erlang:binary_to_term(term_to_binary(hello), [{max_term_depth, 10}])`
    /// is `error:badarg`.
    #[test]
    fn b2t_2_extension_options_are_badarg_on_a_default_vm() {
        install_extensions_vm(false);
        for key in ["max_term_depth", "max_term_size"] {
            let bin = encode_default_for_test(atom("hello")).unwrap();
            let result = b2t_2(bin, list(vec![tuple(vec![atom(key), Term::from(64i64)])]));
            assert!(
                result.is_err(),
                "{{{key}, N}} must be badarg without dream_extensions, got: {result:?}"
            );
        }
    }

    /// `{max_term_depth, N}` accepts exactly N nested containers and rejects
    /// N+1 even though the default path is unbounded.
    ///
    /// Gated behind `dream_extensions` (ADR 0037) -- see the default-VM test
    /// above for the ungated behaviour.
    #[test]
    fn b2t_2_max_term_depth_accepts_n_and_rejects_n_plus_one() {
        install_extensions_vm(true);
        const LIMIT: usize = 64;
        let options = || {
            list(vec![tuple(vec![
                atom("max_term_depth"),
                Term::from(LIMIT as i64),
            ])])
        };

        assert!(
            b2t_2(
                Term::binary(deep_unary_tuple_etf(LIMIT, &[97, 1])),
                options(),
            )
            .is_ok(),
            "an explicit depth limit accepts exactly N nested containers"
        );
        assert!(
            b2t_2(
                Term::binary(deep_unary_tuple_etf(LIMIT + 1, &[97, 1])),
                options(),
            )
            .is_err(),
            "an explicit depth limit rejects N+1 nested containers"
        );
    }

    /// {max_term_size, M} rejects a term whose encoded width exceeds M.
    ///
    /// Gated behind `dream_extensions` (ADR 0037). OTP analogy:
    /// `dest_len > 32*1024*1024` in external.c for COMPRESSED_EXT.
    #[test]
    fn b2t_2_max_term_size_rejects_large_binary() {
        install_extensions_vm(true);
        // 100 KB binary.
        let big: Vec<u8> = vec![0u8; 100 * 1024];
        let bin = encode_default_for_test(Term::binary(big)).unwrap();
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
        Term::pid(Pid::external(erl_pid))
    }

    /// A test `Ref` term (`nonode@nohost`, creation=0, ids=[42, 0, 0]).
    fn test_ref() -> Term {
        let erl_ref = ErlRef::new(nonode(), 0, &[42, 0, 0]).expect("valid ref construction");
        Term::reference(Ref::external(erl_ref))
    }

    /// A test `Port` term (`nonode@nohost`, id=7, creation=0).
    fn test_port() -> Term {
        let erl_port = ErlPort::new(nonode(), 7, 0);
        Term::port(Port::external(erl_port))
    }

    #[test]
    fn round_trip_pid() {
        // A Pid (e.g. from `self()`) must survive term_to_binary -> binary_to_term
        // unchanged. OTP: `NEW_PID_EXT` tag (88) in erl_ext_dist.
        let pid = test_pid();
        let bin = encode_default_for_test(pid.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        assert_eq!(bytes[0], 131, "must carry the ETF version prefix");
        let out = decode_default_for_test(bin).unwrap();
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
        let bin = encode_default_for_test(r.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        assert_eq!(bytes[0], 131, "must carry the ETF version prefix");
        let out = decode_default_for_test(bin).unwrap();
        assert_eq!(out, r, "Ref must survive term_to_binary -> binary_to_term");
    }

    /// A Port (e.g. from `open_port/2`) must survive the BIF round-trip.
    /// OTP: `V4_PORT_EXT` tag (120) in erl_ext_dist -- node atom + u64 id +
    /// u32 creation. Golden bytes are the OTP-29.0.5 differential for a port
    /// `#Port<0.7>` on `nonode@nohost` (id=7, creation=0), probed via
    /// `term_to_binary(Port)` against the pinned OTP.
    #[test]
    fn round_trip_port() {
        let port = test_port();
        let bin = encode_default_for_test(port.clone()).unwrap();
        let ReprView::Binary(bytes) = bin.view() else {
            panic!("term_to_binary must return a binary");
        };
        // OTP-29.0.5 golden for #Port<0.7> on nonode@nohost (creation 0).
        // Layout: VERSION_MAGIC(131) | V4_PORT_EXT(120) | node atom
        // (SMALL_ATOM_UTF8_EXT 119, len 13, "nonode@nohost") | u64-BE id |
        // u32-BE creation.
        let mut expected: Vec<u8> = vec![131, 120, 119, 13];
        expected.extend_from_slice(b"nonode@nohost");
        expected.extend_from_slice(&7u64.to_be_bytes()); // id = 7
        expected.extend_from_slice(&0u32.to_be_bytes()); // creation = 0
        assert_eq!(bytes, expected, "V4_PORT_EXT bytes must match OTP exactly");
        let out = decode_default_for_test(bin).unwrap();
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
        let bin = encode_default_for_test(tup.clone()).unwrap();
        let out = decode_default_for_test(bin).unwrap();
        assert_eq!(out, tup);
    }

    #[test]
    fn round_trip_pid_inside_tuple() {
        // A Pid embedded in a tuple also round-trips: locks that the ETF codec
        // handles Pids recursively (important for monitor DOWN messages etc.).
        let pid = test_pid();
        let tup = Term::tuple(vec![atom("ok"), pid]);
        let bin = encode_default_for_test(tup.clone()).unwrap();
        let out = decode_default_for_test(bin).unwrap();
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
            let expected = encode_default_for_test(term.clone()).unwrap();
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
        let expected = encode_with_options_for_test(term.clone(), opts.clone()).unwrap();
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
    /// deterministic])`, so rejecting it broke `dreamvm erlc` end-to-end compiles).
    /// Verified against OTP 29.0.5: `term_to_binary(T,[{minor_version,2},
    /// deterministic])` returns a binary; the flag does not change DREAM's
    /// already-deterministic output. OTP source: `external.c::parse_t2b_opts`.
    #[test]
    fn term_to_binary_2_deterministic_option_accepted() {
        let bin = encode_with_options_for_test(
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
        let back = decode_default_for_test(Term::binary(bytes.to_vec())).unwrap();
        assert_eq!(back, tuple(vec![atom("a"), atom("b")]));
    }

    /// `term_to_binary/2` emits a same-VM `LOCAL_EXT` value for `local`.
    #[test]
    fn term_to_binary_2_local_option_accepted() {
        with_test_process(|caller, table| {
            let source = tuple(vec![atom("ok"), Term::pid(caller.clone())]);
            let opts = list(vec![atom("local")]);
            let parsed = parse_t2b_option_list(&opts).unwrap();
            let bin = Term::binary(
                encode_term(&source, &parsed, Some(table.identity_domain()))
                    .expect("local ETF encoding must accept the local option"),
            );
            let ReprView::Binary(bytes) = bin.view() else {
                panic!("term_to_binary must return a binary");
            };
            assert_eq!(&bytes[..2], &[131, 121]);
            assert_eq!(
                dreamvm_etf::binary_to_term_in_domain(bytes, table.identity_domain(), None)
                    .expect("same VM decodes its local bytes"),
                source,
            );

            let iovec = bif_term_to_iovec_2_process_inner(caller, source, opts, table).unwrap();
            let ReprView::Cons(iovec_bin, tail) = iovec.view() else {
                panic!("term_to_iovec/2 returns one binary");
            };
            assert!(tail.is_nil());
            assert_eq!(iovec_bin, &bin);
        });
    }

    /// `term_to_binary/2` with both `deterministic` and `local` is `badarg`
    /// (OTP's post-parse mutual-exclusion: `if (deterministic && local) return
    /// 0;`). Verified against OTP 29.0.5.
    #[test]
    fn term_to_binary_2_deterministic_and_local_is_badarg() {
        let r = encode_with_options_for_test(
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
        let decoded = decode_default_for_test(bin).unwrap();
        assert_eq!(decoded, term);
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use erly_symbols::{Atom, Pid as ErlPid};

    fn deep_unary_tuple_etf(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(1 + depth * 2 + leaf.len());
        bytes.push(131);
        for _ in 0..depth {
            bytes.extend_from_slice(&[104, 1]);
        }
        bytes.extend_from_slice(leaf);
        bytes
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_nif_document_conversion_is_iterative_and_normalizes_new_fun_creator() {
        const DEPTH: usize = 20_000;
        let valid = deep_unary_tuple_etf(DEPTH, &[97, 7]);
        std::thread::Builder::new()
            .name("deep-selected-nif-etf".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let atoms = AtomTable::default();
                let domain = VmIdentityDomain::new();
                let (document, used) =
                    decode_nif_external_term_selected(&valid, false, &atoms, None, &domain)
                        .expect("selected Rustler decode has no semantic depth ceiling");
                assert_eq!(used, valid.len());
                assert_eq!(document.tuple_arity(), Some(1));
            })
            .unwrap()
            .join()
            .unwrap();

        let domain = VmIdentityDomain::new();
        let creator = ErlPid::new(Atom::known("creator@callback.test"), 37, 41, 3);
        let expected = domain
            .mint_pid(0, 0)
            .expect("the receiving VM has an init pid");
        let encoded = erly_etf::encode_with_prefix(&erly_etf::Term::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 1,
            uniq: [7; 16],
            index: 11,
            module: Atom::known("callback_fun"),
            old_index: 13,
            old_uniq: 17,
            pid: creator,
            free_vars: Vec::new(),
        }));
        let atoms = AtomTable::default();
        let (document, used) =
            decode_nif_external_term_selected(&encoded, false, &atoms, None, &domain)
                .expect("selected Rustler decode accepts a valid NEW_FUN_EXT");
        assert_eq!(used, encoded.len());
        let NifCallTermDocument::Bounded { document, node } = document.as_ref() else {
            panic!("ETF input produces a bounded callback document")
        };
        let NifLoadTermNodeKind::Fun(header) = document.kind(*node).expect("fun root") else {
            panic!("NEW_FUN_EXT produces a fun node")
        };
        assert_eq!(header.creator.as_ref(), Some(&expected));
        assert_eq!(header.module.as_str(), "callback_fun");
        assert_eq!(header.function.as_str(), "callback_fun");
        assert_eq!(header.arity, 1);
        assert_eq!(header.fun_label, u32::MAX);
        assert_eq!(header.index, 11);
        assert_eq!(header.old_index, 13);
        assert_eq!(header.old_uniq, 17);
        assert_eq!(header.new_uniq, Some([7; 16]));
        assert_eq!(header.env_len, 0);

        let malformed_creator = ErlPid::new(Atom::known("creator@callback.test"), 1 << 28, 0, 3);
        let malformed = erly_etf::encode_with_prefix(&erly_etf::Term::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 0,
            uniq: [9; 16],
            index: 1,
            module: Atom::known("callback_fun"),
            old_index: 2,
            old_uniq: 3,
            pid: malformed_creator,
            free_vars: Vec::new(),
        }));
        assert!(
            decode_nif_external_term_selected(&malformed, false, &atoms, None, &domain).is_none(),
            "an invalid wire creator must fail before init-pid normalization"
        );
    }
}
