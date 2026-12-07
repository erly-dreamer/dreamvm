//! The zstd codec backend: the one module that touches libzstd.
//!
//! Every call into libzstd is confined here. The BIF bodies (`lib.rs`) speak
//! only Rust values (`&[u8]`, `Vec<u8>`, [`ParamValue`], the
//! [`Resource`](dreamvm_resources::Resource)-wrapped context types) to this
//! module; they never name a `zstd_safe` or `zstd_sys` type.
//!
//! ## Why C, not pure Rust
//!
//! There is no mature pure-Rust zstd *encoder* (`ruzstd` is decode-only), so the
//! codec is libzstd via the safe `zstd_safe` wrappers. libzstd (1.5.x) is the
//! same library OTP bundles, so frames interoperate.
//!
//! ## The streaming context surface
//!
//! This models OTP's low-level `zstd` NIF primitives one-to-one so the real
//! `zstd.beam` bytecode (`context/2`, `stream/2`, `finish/2`, `flush/1`,
//! `codec_loop`, `compress/2`, `decompress/2`, `dict/2,3`, `get_dict_id/1`,
//! `get_frame_header/1`) can drive them unchanged: DREAM answers the
//! `-nifs([...])` functions natively while the orchestration stays OTP's own
//! bytecode. The context is a [`Resource<T>`](dreamvm_resources::Resource)
//! wrapping a libzstd streaming `CCtx` or `DCtx`; the codec loop
//! ([`CompressCtx::stream`] / [`DecompressCtx::stream`]) replicates OTP's
//! `codec_nif` output-buffer protocol (see [`CodecOutcome`]).
//!
//! ## Scheduler placement
//!
//! Each streaming step compresses or decompresses at most one output-buffer
//! chunk (`ZSTD_CStreamOutSize`, about 128 KiB) before returning to the
//! scheduler. OTP marks these NIFs regular (flag 0) for the same reason: the
//! `codec_loop` bytecode yields between calls under normal reduction
//! accounting, so a large payload never monopolises a scheduler thread. All 24
//! internal `zstd:*_nif` leaves are registered synchronously as private
//! `CoreBifRegistration`s (`is_public: false`) driven by `zstd.beam`. Each step
//! is charged the timeslice OTP consumes for the input it took (one percent of a
//! slice per 1024 bytes, between one and one hundred percent).
//!
//! Dictionary loading and preparation (`ZSTD_CCtx_loadDictionary`,
//! `ZSTD_createCDict` and their decompression counterparts) is one libzstd call
//! that cannot be resumed. OTP registers the four NIFs that do it
//! (`load_compress_dictionary_nif`, `load_decompress_dictionary_nif`,
//! `create_cdict_nif`, `create_ddict_nif`) as dirty CPU jobs, and so does DREAM:
//! each checks its arguments and copies the dictionary bytes on the caller's
//! turn, runs the libzstd call on the dirty CPU pool, and publishes its result
//! on the caller's turn, with the context resource kept alive meanwhile.

use std::collections::HashMap;

use dreamvm_resources::Resource;
use zstd::zstd_safe::{self, CCtx, CDict, CParameter, DCtx, DDict, DParameter, Strategy, zstd_sys};

macro_rules! selected_nif_resource {
    ($resource:ty, $name:literal) => {
        impl dreamvm_resources::NifResource for $resource {
            const RESOURCE_NAME: &'static str = $name;

            fn live_count() -> &'static std::sync::atomic::AtomicUsize {
                static COUNT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                &COUNT
            }
        }

        dreamvm_resources::inventory::submit! {
            dreamvm_resources::ResourceTypeInfo {
                name: $name,
                live: || dreamvm_resources::load_count(
                    <$resource as dreamvm_resources::NifResource>::live_count(),
                ),
            }
        }
    };
}

/// libzstd's default compression level (`ZSTD_CLEVEL_DEFAULT`); the value
/// `zstd:compress/1` and a fresh context report for `compressionLevel`.
pub(crate) const DEFAULT_LEVEL: i32 = 3;

/// libzstd's `ZSTD_EndDirective`, decoded from the integer the beam passes as
/// the third `*_stream_nif` argument (`?ZSTD_e_continue|flush|end`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndDirective {
    Continue,
    Flush,
    End,
}

impl EndDirective {
    /// Decode the beam's directive integer (`0|1|2`); any other value is a
    /// caller error (`badarg`), matching `enif_get_int` + the compile-time
    /// `ZSTD_e_*` assertions in `zstd_nif.c`.
    pub(crate) fn from_i64(n: i64) -> Option<Self> {
        match n {
            0 => Some(Self::Continue),
            1 => Some(Self::Flush),
            2 => Some(Self::End),
            _ => None,
        }
    }

    fn to_zstd(self) -> zstd_sys::ZSTD_EndDirective {
        match self {
            Self::Continue => zstd_sys::ZSTD_EndDirective::ZSTD_e_continue,
            Self::Flush => zstd_sys::ZSTD_EndDirective::ZSTD_e_flush,
            Self::End => zstd_sys::ZSTD_EndDirective::ZSTD_e_end,
        }
    }
}

/// One step of the streaming codec: the exact shape OTP's `codec_nif` returns,
/// which `zstd.beam`'s `codec_loop`/`finish_1` pattern-match on.
///
/// - `ContinueRem` -> `{continue, Remainder, Output}` (input not fully consumed;
///   the output buffer filled first).
/// - `Continue`    -> `{continue, Output}` (input consumed, frame not ended).
/// - `Flush`       -> `{flush, Output}` (end/flush directive, output buffer full
///   with data still pending; the beam re-drives with empty input).
/// - `Done`        -> `{done, Output}` (end/flush directive, everything flushed).
pub(crate) enum CodecOutcome {
    ContinueRem {
        unconsumed_from: usize,
        output: Vec<u8>,
    },
    Continue {
        output: Vec<u8>,
    },
    Flush {
        output: Vec<u8>,
    },
    Done {
        output: Vec<u8>,
    },
}

/// A libzstd error, carrying its human-readable name (`ZSTD_getErrorName`),
/// surfaced to Erlang as `{zstd_error, <<Name>>}` exactly as the C NIF's
/// `make_zstd_error` does.
#[derive(Debug)]
pub(crate) struct ZstdError(pub(crate) String);

fn check(code: zstd_safe::SafeResult) -> Result<usize, ZstdError> {
    code.map_err(|e| ZstdError(zstd_safe::get_error_name(e).to_owned()))
}

/// A parameter value decoded from the Erlang term the beam passes to
/// `set_compress_parameter_nif`, before the backend checks it against the
/// key's kind.
pub(crate) enum ParamValue {
    Int(i64),
    Bool(bool),
    Atom(String),
    /// A term no parameter accepts (neither an atom nor an `i64` integer).
    Other,
}

/// A parameter value read back by `get_*_parameter_nif`, ready for
/// `encode_param_get` (in `zstd/core_bifs.rs`) to encode as a term (integer,
/// boolean atom, or strategy atom).
pub(crate) enum ParamGet {
    Int(i64),
    Bool(bool),
    Strategy(&'static str),
}

/// Why a `set_*_parameter_nif` / `get_*_parameter_nif` call failed, projected
/// by `raise_param_err` (in `zstd/core_bifs.rs`) to the precise OTP exception
/// term (`{badarg, {invalid_key, K}}`, `{badarg, {invalid_value, V}}`, or
/// `{zstd_error, Msg}`).
#[derive(Debug)]
pub(crate) enum ParamError {
    InvalidKey,
    InvalidValue,
    Zstd(String),
}

// ---------------------------------------------------------------------------
// Parameter tables
// ---------------------------------------------------------------------------

/// How a compression parameter's value is shaped, so one table drives set
/// (term -> libzstd), get formatting, and the fresh-context default.
enum CKind {
    /// Signed integer parameter (currently only `compressionLevel`).
    Signed,
    /// Non-negative integer parameter (`windowLog`, LDM logs, ...).
    Unsigned,
    /// Boolean flag parameter (`checksumFlag`, `enableLongDistanceMatching`).
    Flag,
    /// The compression `strategy` enum.
    Strategy,
}

/// `(erlang key, kind, fresh-context default int)`. The default is what
/// `ZSTD_CCtx_getParameter` reports before the parameter is set (verified
/// against the OTP 29 oracle in the crate tests). Keys mirror `get_cparam` in
/// `zstd_nif.c`.
const CPARAMS: &[(&str, CKind, i32)] = &[
    ("compressionLevel", CKind::Signed, DEFAULT_LEVEL),
    ("windowLog", CKind::Unsigned, 0),
    ("hashLog", CKind::Unsigned, 0),
    ("chainLog", CKind::Unsigned, 0),
    ("searchLog", CKind::Unsigned, 0),
    ("minMatch", CKind::Unsigned, 0),
    ("targetLength", CKind::Unsigned, 0),
    ("strategy", CKind::Strategy, 0),
    ("targetCBlockSize", CKind::Unsigned, 0),
    ("enableLongDistanceMatching", CKind::Flag, 0),
    ("ldmHashLog", CKind::Unsigned, 0),
    ("ldmMinMatch", CKind::Unsigned, 0),
    ("ldmBucketSizeLog", CKind::Unsigned, 0),
    ("ldmHashRateLog", CKind::Unsigned, 0),
    ("contentSizeFlag", CKind::Flag, 1),
    ("checksumFlag", CKind::Flag, 0),
    ("dictIDFlag", CKind::Flag, 1),
];

fn cparam_entry(key: &str) -> Option<&'static (&'static str, CKind, i32)> {
    CPARAMS.iter().find(|(k, _, _)| *k == key)
}

/// The nine `t:strategy/0` atoms, in `ZSTD_strategy` numeric order (`fast` = 1).
/// `default` maps to 0 (and reads back as `default`). Mirrors the switch in
/// `set_compress_parameter_nif` / `get_compress_parameter_nif`.
const STRATEGIES: &[(&str, i32)] = &[
    ("fast", 1),
    ("dfast", 2),
    ("greedy", 3),
    ("lazy", 4),
    ("lazy2", 5),
    ("btlazy2", 6),
    ("btopt", 7),
    ("btultra", 8),
    ("btultra2", 9),
];

fn strategy_from_atom(name: &str) -> Option<i32> {
    if name == "default" {
        return Some(0);
    }
    STRATEGIES.iter().find(|(a, _)| *a == name).map(|(_, v)| *v)
}

fn strategy_to_atom(value: i32) -> ParamGet {
    if value == 0 {
        return ParamGet::Strategy("default");
    }
    match STRATEGIES.iter().find(|(_, v)| *v == value) {
        Some((a, _)) => ParamGet::Strategy(a),
        // A value libzstd stored that names no known strategy: report the raw
        // integer rather than fabricate an atom (defensive; unreachable for
        // values set through this API).
        None => ParamGet::Int(i64::from(value)),
    }
}

fn cparameter(key: &str, value: i32) -> Option<CParameter> {
    Some(match key {
        "compressionLevel" => CParameter::CompressionLevel(value),
        "windowLog" => CParameter::WindowLog(value as u32),
        "hashLog" => CParameter::HashLog(value as u32),
        "chainLog" => CParameter::ChainLog(value as u32),
        "searchLog" => CParameter::SearchLog(value as u32),
        "minMatch" => CParameter::MinMatch(value as u32),
        "targetLength" => CParameter::TargetLength(value as u32),
        "targetCBlockSize" => CParameter::TargetCBlockSize(value as u32),
        "strategy" => CParameter::Strategy(strategy_int(value)?),
        "enableLongDistanceMatching" => CParameter::EnableLongDistanceMatching(value != 0),
        "ldmHashLog" => CParameter::LdmHashLog(value as u32),
        "ldmMinMatch" => CParameter::LdmMinMatch(value as u32),
        "ldmBucketSizeLog" => CParameter::LdmBucketSizeLog(value as u32),
        "ldmHashRateLog" => CParameter::LdmHashRateLog(value as u32),
        "contentSizeFlag" => CParameter::ContentSizeFlag(value != 0),
        "checksumFlag" => CParameter::ChecksumFlag(value != 0),
        "dictIDFlag" => CParameter::DictIdFlag(value != 0),
        _ => return None,
    })
}

fn strategy_int(value: i32) -> Option<Strategy> {
    Some(match value {
        1 => Strategy::ZSTD_fast,
        2 => Strategy::ZSTD_dfast,
        3 => Strategy::ZSTD_greedy,
        4 => Strategy::ZSTD_lazy,
        5 => Strategy::ZSTD_lazy2,
        6 => Strategy::ZSTD_btlazy2,
        7 => Strategy::ZSTD_btopt,
        8 => Strategy::ZSTD_btultra,
        9 => Strategy::ZSTD_btultra2,
        _ => return None,
    })
}

/// Decode a `set_parameter` value against a parameter's kind, returning the
/// signed integer libzstd stores (and this module tracks for `get_parameter`).
fn decode_value(kind: &CKind, value: &ParamValue) -> Result<i32, ParamError> {
    match (kind, value) {
        (CKind::Signed | CKind::Unsigned, ParamValue::Int(n)) => {
            i32::try_from(*n).map_err(|_| ParamError::InvalidValue)
        }
        (CKind::Flag, ParamValue::Bool(b)) => Ok(i32::from(*b)),
        (CKind::Strategy, ParamValue::Atom(a)) => {
            strategy_from_atom(a).ok_or(ParamError::InvalidValue)
        }
        _ => Err(ParamError::InvalidValue),
    }
}

// ---------------------------------------------------------------------------
// Compression context
// ---------------------------------------------------------------------------

/// A streaming compression context (`ZSTD_CCtx`), the resource behind OTP's
/// `{compress, Ref}`. Created by `init_compress_nif`, driven by
/// `compress_stream_nif`, and reset/closed by the matching NIFs.
pub(crate) struct CompressCtx {
    cctx: CCtx<'static>,
    /// Parameters explicitly set, by canonical key -> stored int.
    params: HashMap<&'static str, i32>,
    /// A referenced `CDict` (`ZSTD_CCtx_refCDict`) pinned alive for as long as
    /// the context may use it.
    pinned_dict: Option<Resource<CompressDict>>,
    /// Raw dictionary bytes loaded via `load_dictionary`, retained so resetting
    /// `strategy` to `default` can restore the dictionary cleanly.
    loaded_dict: Option<Vec<u8>>,
    /// True once streaming begins until `EndDirective::End` completes or `reset()`.
    in_stream: bool,
    /// Deferred reset to default strategy requested mid-stream, applied once
    /// `streamStage` returns to `zcss_init`.
    pending_strategy_reset: bool,
}

selected_nif_resource!(CompressCtx, "zstd_compress_context");

impl CompressCtx {
    pub(crate) fn new() -> Result<Self, ZstdError> {
        let cctx = CCtx::try_create()
            .ok_or_else(|| ZstdError("Allocation error : not enough memory".to_owned()))?;
        Ok(Self {
            cctx,
            params: HashMap::new(),
            pinned_dict: None,
            loaded_dict: None,
            in_stream: false,
            pending_strategy_reset: false,
        })
    }

    pub(crate) fn set_pledged_src_size(&mut self, size: u64) -> Result<(), ZstdError> {
        check(self.cctx.set_pledged_src_size(Some(size))).map(|_| ())
    }

    pub(crate) fn set_parameter(
        &mut self,
        key: &str,
        value: &ParamValue,
    ) -> Result<(), ParamError> {
        let (canon, kind, _default) = cparam_entry(key).ok_or(ParamError::InvalidKey)?;
        let stored = decode_value(kind, value)?;
        if *canon == "strategy" && stored == 0 {
            if self.params.get("strategy").copied().unwrap_or(0) != 0 {
                if self.in_stream {
                    self.pending_strategy_reset = true;
                } else {
                    self.reset_to_default_strategy()?;
                    self.pending_strategy_reset = false;
                }
            }
            self.params.remove("strategy");
            return Ok(());
        }
        let stored = if *canon == "compressionLevel" {
            let clamped = stored.clamp(zstd_safe::min_c_level(), zstd_safe::max_c_level());
            if clamped == 0 { DEFAULT_LEVEL } else { clamped }
        } else {
            stored
        };
        let param = cparameter(canon, stored).ok_or(ParamError::InvalidKey)?;
        self.cctx
            .set_parameter(param)
            .map_err(|e| ParamError::Zstd(zstd_safe::get_error_name(e).to_owned()))?;
        if *canon == "strategy" {
            self.pending_strategy_reset = false;
        }
        self.params.insert(canon, stored);
        Ok(())
    }

    /// Reset `ZSTD_c_strategy` back to `0` (`default`), which `zstd_safe` cannot
    /// express directly because `zstd_sys::ZSTD_strategy` omits discriminant `0`.
    fn reset_to_default_strategy(&mut self) -> Result<(), ParamError> {
        check(self.cctx.reset(zstd_safe::ResetDirective::Parameters))
            .map_err(|e| ParamError::Zstd(e.0))?;
        for (&k, &v) in &self.params {
            if k == "strategy" {
                continue;
            }
            if let Some(param) = cparameter(k, v) {
                self.cctx
                    .set_parameter(param)
                    .map_err(|e| ParamError::Zstd(zstd_safe::get_error_name(e).to_owned()))?;
            }
        }
        if let Some(ref dict) = self.pinned_dict {
            dict.with_value(|d| check(self.cctx.ref_cdict(&d.cdict)).map(|_| ()))
                .map_err(|_| ParamError::Zstd("dictionary resource is closed".to_owned()))?
                .map_err(|e| ParamError::Zstd(e.0))?;
        } else if let Some(ref raw) = self.loaded_dict {
            check(self.cctx.load_dictionary(raw)).map_err(|e| ParamError::Zstd(e.0))?;
        }
        Ok(())
    }

    pub(crate) fn get_parameter(&self, key: &str) -> Result<ParamGet, ParamError> {
        let (canon, kind, default) = cparam_entry(key).ok_or(ParamError::InvalidKey)?;
        let value = self.params.get(canon).copied().unwrap_or(*default);
        Ok(match kind {
            // OTP 29 parity: `get_compress_parameter_nif` returns `res ? true :
            // false` where `res` is `ZSTD_CCtx_getParameter`'s *success code*
            // (0), not the value -- so a boolean flag ALWAYS reads back `false`,
            // even right after being set `true`. Verified against the OTP 29
            // oracle; DREAM matches the pinned result rather than the value one
            // might expect. This noted OTP 29 `zstd_nif.c` boolean-readback bug
            // is documented in `docs/reference/beam-compat-matrix.md`.
            CKind::Flag => ParamGet::Bool(false),
            CKind::Strategy => strategy_to_atom(value),
            CKind::Signed | CKind::Unsigned => ParamGet::Int(i64::from(value)),
        })
    }

    /// Load a raw dictionary (`ZSTD_CCtx_loadDictionary`, copies internally). An
    /// empty dictionary resets the context to "no dictionary". Releases any
    /// previously pinned `CDict`, but only once libzstd has accepted the load:
    /// mid-frame it fails without dropping its pointer to the referenced dict.
    pub(crate) fn load_dictionary(&mut self, dict: &[u8]) -> Result<(), ZstdError> {
        check(self.cctx.load_dictionary(dict))?;
        self.pinned_dict = None;
        self.loaded_dict = (!dict.is_empty()).then(|| dict.to_vec());
        Ok(())
    }

    /// Reference a prepared `CDict` (`ZSTD_CCtx_refCDict`) and pin it alive.
    pub(crate) fn ref_cdict(&mut self, dict: &Resource<CompressDict>) -> Result<(), ZstdError> {
        dict.with_value(|d| check(self.cctx.ref_cdict(&d.cdict)).map(|_| ()))
            .map_err(|_| ZstdError("dictionary resource is closed".to_owned()))??;
        self.pinned_dict = Some(dict.clone());
        self.loaded_dict = None;
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        // `ZSTD_reset_session_only` -- drop any in-flight stream but keep the
        // parameters (OTP's `reset_compress_context`).
        let _ = self.cctx.reset(zstd_safe::ResetDirective::SessionOnly);
        self.in_stream = false;
        if self.pending_strategy_reset {
            let _ = self.reset_to_default_strategy();
            self.pending_strategy_reset = false;
        }
    }

    /// One streaming compression step: the `compress_stream_nif` body.
    pub(crate) fn stream(
        &mut self,
        input: &[u8],
        dir: EndDirective,
    ) -> Result<CodecOutcome, ZstdError> {
        let chunk = CCtx::out_size();
        let outcome = run_codec(chunk, input, dir, |out, inb| {
            check(self.cctx.compress_stream2(out, inb, dir.to_zstd()))
        });
        match &outcome {
            Err(_) => {
                // Match zstd_nif.c: a failed stream resets the session so the context
                // is reusable.
                self.reset();
            }
            Ok(CodecOutcome::Done { .. }) if dir == EndDirective::End => {
                self.in_stream = false;
                if self.pending_strategy_reset {
                    self.reset();
                }
            }
            Ok(_) => {
                self.in_stream = true;
            }
        }
        outcome
    }
}

// ---------------------------------------------------------------------------
// Decompression context
// ---------------------------------------------------------------------------

/// A streaming decompression context (`ZSTD_DCtx`), the resource behind OTP's
/// `{decompress, Ref}`.
pub(crate) struct DecompressCtx {
    dctx: DCtx<'static>,
    /// `windowLogMax` if set, for `get_decompress_parameter_nif`.
    window_log_max: Option<i32>,
    pinned_dict: Option<Resource<DecompressDict>>,
}

selected_nif_resource!(DecompressCtx, "zstd_decompress_context");

impl DecompressCtx {
    pub(crate) fn new() -> Result<Self, ZstdError> {
        let dctx = DCtx::try_create()
            .ok_or_else(|| ZstdError("Allocation error : not enough memory".to_owned()))?;
        Ok(Self {
            dctx,
            window_log_max: None,
            pinned_dict: None,
        })
    }

    /// Sets `key` to `v`. The caller has already read `v` as a C `int`, which
    /// `set_decompress_parameter_nif` does before it looks at the key.
    pub(crate) fn set_parameter(&mut self, key: &str, v: i32) -> Result<(), ParamError> {
        if key != "windowLogMax" {
            return Err(ParamError::InvalidKey);
        }
        self.dctx
            .set_parameter(DParameter::WindowLogMax(v as u32))
            .map_err(|e| ParamError::Zstd(zstd_safe::get_error_name(e).to_owned()))?;
        let effective = if v == 0 {
            zstd_sys::ZSTD_WINDOWLOG_LIMIT_DEFAULT as i32
        } else {
            v
        };
        self.window_log_max = Some(effective);
        Ok(())
    }

    pub(crate) fn get_parameter(&self, key: &str) -> Result<ParamGet, ParamError> {
        if key != "windowLogMax" {
            return Err(ParamError::InvalidKey);
        }
        // Fresh-context default: ZSTD_WINDOWLOG_LIMIT_DEFAULT (27).
        Ok(ParamGet::Int(i64::from(self.window_log_max.unwrap_or(27))))
    }

    /// Load a raw dictionary, releasing any pinned `DDict` only once libzstd
    /// has accepted it (see `CompressCtx::load_dictionary`).
    pub(crate) fn load_dictionary(&mut self, dict: &[u8]) -> Result<(), ZstdError> {
        check(self.dctx.load_dictionary(dict))?;
        self.pinned_dict = None;
        Ok(())
    }

    pub(crate) fn ref_ddict(&mut self, dict: &Resource<DecompressDict>) -> Result<(), ZstdError> {
        dict.with_value(|d| check(self.dctx.ref_ddict(&d.ddict)).map(|_| ()))
            .map_err(|_| ZstdError("dictionary resource is closed".to_owned()))??;
        self.pinned_dict = Some(dict.clone());
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        let _ = self.dctx.reset(zstd_safe::ResetDirective::SessionOnly);
    }

    /// One streaming decompression step: the `decompress_stream_nif` body.
    /// `ZSTD_decompressStream` ignores the end directive for the actual decode,
    /// but the directive still governs the `{done|flush|continue, ...}` tagging.
    pub(crate) fn stream(
        &mut self,
        input: &[u8],
        dir: EndDirective,
    ) -> Result<CodecOutcome, ZstdError> {
        let chunk = DCtx::out_size();
        let outcome = run_codec(chunk, input, dir, |out, inb| {
            check(self.dctx.decompress_stream(out, inb))
        });
        if outcome.is_err() {
            self.reset();
        }
        outcome
    }
}

/// Shared output-buffer loop for both codecs, mirroring `codec_nif` in
/// `zstd_nif.c`. `step` runs one libzstd `*Stream*` call over the shared
/// in/out buffers. Compression (`compress_stream2`) returns a lower bound on
/// the output still to flush; decompression (`decompress_stream`) returns a
/// hint of the input size needed to fill the output buffer. The loop only
/// reads the value's sign, like the shared output-full branch in `zstd_nif.c`.
fn run_codec(
    chunk: usize,
    input: &[u8],
    dir: EndDirective,
    mut step: impl FnMut(
        &mut zstd_safe::OutBuffer<'_, Vec<u8>>,
        &mut zstd_safe::InBuffer<'_>,
    ) -> Result<usize, ZstdError>,
) -> Result<CodecOutcome, ZstdError> {
    let mut out = Vec::new();
    out.try_reserve_exact(chunk)
        .map_err(|_| ZstdError("Allocation error : not enough memory".to_owned()))?;
    let mut in_buf = zstd_safe::InBuffer::around(input);
    let mut out_buf = zstd_safe::OutBuffer::around(&mut out);

    // do { codec } while (input not consumed && output not full)
    let mut remaining;
    loop {
        remaining = step(&mut out_buf, &mut in_buf)?;
        if !(in_buf.pos < input.len() && out_buf.pos() < chunk) {
            break;
        }
    }

    let in_pos = in_buf.pos;
    // Last use of `out_buf` -- NLL ends its borrow of `out` here, freeing `out`
    // to be moved into the outcome below. Each `compress_stream2` call already
    // flushed the written length into `out` (the wrapper's Drop sets the Vec
    // len), so no explicit flush is needed.
    let out_full = out_buf.pos() == chunk;

    // Directive nonzero (flush/end) and all input consumed: the frame or flush
    // is being finalised.
    if dir != EndDirective::Continue && in_pos == input.len() {
        return Ok(if out_full && remaining > 0 {
            CodecOutcome::Flush { output: out }
        } else {
            CodecOutcome::Done { output: out }
        });
    }

    if in_pos < input.len() {
        Ok(CodecOutcome::ContinueRem {
            unconsumed_from: in_pos,
            output: out,
        })
    } else {
        Ok(CodecOutcome::Continue { output: out })
    }
}

// ---------------------------------------------------------------------------
// Dictionaries
// ---------------------------------------------------------------------------

/// A prepared compression dictionary (`ZSTD_CDict`), the resource behind OTP's
/// `{cdict, Ref}`.
pub(crate) struct CompressDict {
    cdict: CDict<'static>,
}

selected_nif_resource!(CompressDict, "zstd_compress_dict");

/// A prepared decompression dictionary (`ZSTD_DDict`), the resource behind OTP's
/// `{ddict, Ref}`.
pub(crate) struct DecompressDict {
    ddict: DDict<'static>,
}

selected_nif_resource!(DecompressDict, "zstd_decompress_dict");

/// Build a `CDict` at `level` (`create_cdict_nif`). `None` on the (rare) null
/// return, surfaced by the caller as `{error, invalid_compress_dict}`.
pub(crate) fn create_cdict(dict: &[u8], level: i32) -> Option<CompressDict> {
    CDict::try_create(dict, level).map(|cdict| CompressDict { cdict })
}

/// Build a `DDict` (`create_ddict_nif`). `None` -> `{error,
/// invalid_decompress_dict}`.
pub(crate) fn create_ddict(dict: &[u8]) -> Option<DecompressDict> {
    DDict::try_create(dict).map(|ddict| DecompressDict { ddict })
}

/// `getDictId_fromCDict_nif` (0 = no / non-conformant dictionary).
pub(crate) fn cdict_id(dict: &CompressDict) -> u32 {
    dict.cdict.get_dict_id().map(u32::from).unwrap_or(0)
}

/// `getDictId_fromDDict_nif`.
pub(crate) fn ddict_id(dict: &DecompressDict) -> u32 {
    dict.ddict.get_dict_id().map(u32::from).unwrap_or(0)
}

/// `getDictId_fromDict_nif`: the dictID embedded in a raw dictionary binary.
pub(crate) fn dict_id_from_dict(bytes: &[u8]) -> u32 {
    zstd_safe::get_dict_id_from_dict(bytes)
        .map(u32::from)
        .unwrap_or(0)
}

/// `getDictId_fromFrame_nif`: the dictID a frame was compressed with.
pub(crate) fn dict_id_from_frame(bytes: &[u8]) -> u32 {
    zstd_safe::get_dict_id_from_frame(bytes)
        .map(u32::from)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Frame header
// ---------------------------------------------------------------------------

/// The `get_frame_header/1` fields (`ZSTD_frameHeader`). `frame_content_size` is
/// `None` for `ZSTD_CONTENTSIZE_UNKNOWN` (encoded as the atom `undefined`).
pub(crate) struct FrameHeader {
    pub(crate) frame_content_size: Option<u64>,
    pub(crate) window_size: u64,
    pub(crate) block_size_max: u32,
    pub(crate) is_skippable: bool,
    pub(crate) header_size: u32,
    pub(crate) dict_id: u32,
    pub(crate) checksum_flag: bool,
}

/// Read a zstd frame header (`get_frame_header_nif`). Returns the libzstd error
/// name on a non-frame or malformed input, or `"Src size is incorrect"` when
/// the input ends before the full header (`ZSTD_getFrameHeader` returns `> 0`),
/// which the caller raises as `{zstd_error, Msg}`. That is the shape
/// `zstd:get_frame_header/1` catches to yield `{error, Reason}`, and
/// `zstd:get_dict_id/1` uses to route frame-vs-dict.
///
/// The one local FFI function in this crate, making two direct `zstd_sys`
/// calls: `zstd_safe` does not wrap `ZSTD_getFrameHeader`, and the decode
/// checks its return with the raw `ZSTD_isError` predicate (`zstd_safe`
/// invokes the same predicate internally for its own wrappers). It reads a
/// header struct out of a byte slice with no context pointer and no aliasing,
/// so the `unsafe` is a self-contained FFI read. The crate's `Cargo.toml`
/// downgrades the workspace `unsafe_code = "forbid"` to `"deny"`; this
/// function is its only user.
#[allow(unsafe_code)]
pub(crate) fn get_frame_header(src: &[u8]) -> Result<FrameHeader, String> {
    // ZSTD_CONTENTSIZE_UNKNOWN == (0ULL - 1).
    const CONTENTSIZE_UNKNOWN: u64 = u64::MAX;

    let mut hdr = std::mem::MaybeUninit::<zstd_sys::ZSTD_FrameHeader>::zeroed();
    // Safety: `ZSTD_getFrameHeader` writes `*hdr` and reads `src[..len]`; both
    // pointers are valid, and the return code is checked for both error and
    // incomplete-header (`> 0`) status before `hdr` is read.
    let code =
        unsafe { zstd_sys::ZSTD_getFrameHeader(hdr.as_mut_ptr(), src.as_ptr().cast(), src.len()) };
    // Safety: `ZSTD_isError` is a pure predicate over the size_t return.
    if unsafe { zstd_sys::ZSTD_isError(code) } != 0 {
        return Err(zstd_safe::get_error_name(code).to_owned());
    }
    if code > 0 {
        return Err("Src size is incorrect".to_owned());
    }
    // Safety: `code == 0` means libzstd populated the header completely.
    let hdr = unsafe { hdr.assume_init() };

    // The libzstd header fields are `c_ulonglong` / `c_uint`, which are `u64` /
    // `u32` on every platform DREAM targets (LP64/LLP64), so they assign into the
    // `FrameHeader` fields without a cast.
    let fcs: u64 = hdr.frameContentSize;
    Ok(FrameHeader {
        frame_content_size: (fcs != CONTENTSIZE_UNKNOWN).then_some(fcs),
        window_size: hdr.windowSize,
        block_size_max: hdr.blockSizeMax,
        is_skippable: hdr.frameType == zstd_sys::ZSTD_FrameType_e::ZSTD_skippableFrame,
        header_size: hdr.headerSize,
        dict_id: hdr.dictID,
        checksum_flag: hdr.checksumFlag != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive a streaming compress of `data` end-to-end (the `codec_loop` an OTP
    /// `zstd:compress/2` runs), returning the concatenated frame.
    fn stream_compress(data: &[u8], level: i32) -> Vec<u8> {
        let mut ctx = CompressCtx::new().unwrap();
        if level != DEFAULT_LEVEL {
            ctx.set_parameter("compressionLevel", &ParamValue::Int(i64::from(level)))
                .expect("set level");
        }
        ctx.set_pledged_src_size(data.len() as u64).expect("pledge");
        drive_stream(|d, dir| ctx.stream(d, dir), data)
    }

    /// Drive a streaming decompress of a complete `frame`.
    fn stream_decompress(frame: &[u8]) -> Vec<u8> {
        let mut ctx = DecompressCtx::new().unwrap();
        drive_stream(|d, dir| ctx.stream(d, dir), frame)
    }

    /// The essence of `zstd.beam`'s `codec_loop`: feed the whole input with the
    /// `end` directive, following `{continue, Rem, Out}` / `{flush, Out}` until
    /// `{done, Out}`, concatenating every output chunk.
    fn drive_stream(
        mut step: impl FnMut(&[u8], EndDirective) -> Result<CodecOutcome, ZstdError>,
        input: &[u8],
    ) -> Vec<u8> {
        let mut acc = Vec::new();
        let mut pending = input;
        loop {
            match step(pending, EndDirective::End).expect("codec step") {
                CodecOutcome::ContinueRem {
                    unconsumed_from,
                    output,
                } => {
                    acc.extend_from_slice(&output);
                    pending = &pending[unconsumed_from..];
                }
                CodecOutcome::Continue { output } | CodecOutcome::Flush { output } => {
                    acc.extend_from_slice(&output);
                    pending = &[];
                }
                CodecOutcome::Done { output } => {
                    acc.extend_from_slice(&output);
                    break;
                }
            }
        }
        acc
    }

    #[test]
    fn streaming_round_trip_small() {
        let data = b"the quick brown fox jumps over the lazy dog";
        let frame = stream_compress(data, DEFAULT_LEVEL);
        assert_eq!(stream_decompress(&frame), data);
        // A streamed frame is a standard frame the one-shot decoder also reads.
        assert_eq!(zstd::decode_all(&frame[..]).unwrap(), data);
    }

    #[test]
    fn streaming_round_trip_large_multichunk() {
        // Larger than one output buffer, forcing the {continue, Rem, Out} arm.
        let data: Vec<u8> = (0..500_000u32).map(|i| (i % 251) as u8).collect();
        let frame = stream_compress(&data, DEFAULT_LEVEL);
        assert!(frame.len() < data.len());
        assert_eq!(stream_decompress(&frame), data);
        assert_eq!(zstd::decode_all(&frame[..]).unwrap(), data);
    }

    #[test]
    fn streaming_incompressible_hits_continue_rem_with_valid_unconsumed_offset() {
        let mut x = 0x1234_5678_9abc_def0u64;
        let data: Vec<u8> = (0..400_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        let mut cctx = CompressCtx::new().unwrap();
        let mut compressed = Vec::new();
        let mut pending = &data[..];
        let mut saw_continue_rem = false;
        loop {
            match cctx.stream(pending, EndDirective::End).unwrap() {
                CodecOutcome::ContinueRem {
                    unconsumed_from,
                    output,
                } => {
                    assert!(unconsumed_from > 0 && unconsumed_from < pending.len());
                    saw_continue_rem = true;
                    compressed.extend_from_slice(&output);
                    pending = &pending[unconsumed_from..];
                }
                CodecOutcome::Continue { output } | CodecOutcome::Flush { output } => {
                    compressed.extend_from_slice(&output);
                    pending = &[];
                }
                CodecOutcome::Done { output } => {
                    compressed.extend_from_slice(&output);
                    break;
                }
            }
        }
        assert!(saw_continue_rem);
        assert_eq!(stream_decompress(&compressed), data);
    }

    #[test]
    fn empty_input_streams_to_empty_frame() {
        let frame = stream_compress(b"", DEFAULT_LEVEL);
        assert_eq!(stream_decompress(&frame), b"");
        assert_eq!(zstd::decode_all(&frame[..]).unwrap(), b"");
    }

    #[test]
    fn streamed_frame_decodes_the_one_shot_output_too() {
        // Cross-path: the streaming decoder reads a one-shot `encode_all` frame.
        let data = b"abcabcabcabc".repeat(64);
        let frame = zstd::encode_all(&data[..], 9).unwrap();
        assert_eq!(stream_decompress(&frame), data);
    }

    #[test]
    fn levels_round_trip() {
        let data = b"parametric round trip".repeat(40);
        for level in [1, 3, 9, 19] {
            let frame = stream_compress(&data, level);
            assert_eq!(stream_decompress(&frame), data, "level {level}");
        }
    }

    #[test]
    fn get_parameter_reads_back_defaults_and_sets() {
        let mut ctx = CompressCtx::new().unwrap();
        assert!(matches!(
            ctx.get_parameter("compressionLevel"),
            Ok(ParamGet::Int(3))
        ));
        assert!(matches!(
            ctx.get_parameter("checksumFlag"),
            Ok(ParamGet::Bool(false))
        ));
        assert!(matches!(
            ctx.get_parameter("strategy"),
            Ok(ParamGet::Strategy("default"))
        ));
        ctx.set_parameter("compressionLevel", &ParamValue::Int(15))
            .unwrap();
        assert!(matches!(
            ctx.get_parameter("compressionLevel"),
            Ok(ParamGet::Int(15))
        ));
        // OTP 29 parity: a boolean flag always reads back `false`, even after
        // being set `true` (the upstream `res ? true : false` quirk). The `set`
        // still applies to compression; only the read-back is pinned to `false`.
        ctx.set_parameter("checksumFlag", &ParamValue::Bool(true))
            .unwrap();
        assert!(matches!(
            ctx.get_parameter("checksumFlag"),
            Ok(ParamGet::Bool(false))
        ));
        ctx.set_parameter("strategy", &ParamValue::Atom("btopt".into()))
            .unwrap();
        assert!(matches!(
            ctx.get_parameter("strategy"),
            Ok(ParamGet::Strategy("btopt"))
        ));
        assert!(matches!(
            ctx.get_parameter("nonesuch"),
            Err(ParamError::InvalidKey)
        ));
    }

    #[test]
    fn advanced_params_produce_readable_frames() {
        // windowLog + strategy + checksum + LDM: an aggressively-parameterised
        // frame still round-trips (params affect ratio, not correctness).
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 97) as u8).collect();
        let mut ctx = CompressCtx::new().unwrap();
        ctx.set_parameter("windowLog", &ParamValue::Int(20))
            .unwrap();
        ctx.set_parameter("strategy", &ParamValue::Atom("btultra2".into()))
            .unwrap();
        ctx.set_parameter("checksumFlag", &ParamValue::Bool(true))
            .unwrap();
        ctx.set_parameter("enableLongDistanceMatching", &ParamValue::Bool(true))
            .unwrap();
        ctx.set_pledged_src_size(data.len() as u64).unwrap();
        let frame = drive_stream(|d, dir| ctx.stream(d, dir), &data);
        assert_eq!(zstd::decode_all(&frame[..]).unwrap(), data);
    }

    #[test]
    fn dictionary_round_trip_and_matching_ids() {
        let dict_bytes = b"common-prefix-shared-across-records-".repeat(32);
        let data = b"common-prefix-shared-across-records-payload-42".to_vec();

        let cdict = create_cdict(&dict_bytes, DEFAULT_LEVEL).expect("cdict");
        let ddict = create_ddict(&dict_bytes).expect("ddict");

        // A cdict and ddict built from the same bytes share a dictID (0 only for
        // a non-conformant dictionary; this structured sample is conformant).
        assert_eq!(cdict_id(&cdict), ddict_id(&ddict));
        assert_eq!(cdict_id(&cdict), dict_id_from_dict(&dict_bytes));

        let cdict_res = Resource::new(cdict);
        let mut cctx = CompressCtx::new().unwrap();
        cctx.ref_cdict(&cdict_res).expect("ref cdict");
        cctx.set_pledged_src_size(data.len() as u64).unwrap();
        let frame = drive_stream(|d, dir| cctx.stream(d, dir), &data);

        // The frame's embedded dictID matches the dictionary used.
        assert_eq!(dict_id_from_frame(&frame), cdict_id_res(&cdict_res));

        let ddict_res = Resource::new(ddict);
        let mut dctx = DecompressCtx::new().unwrap();
        dctx.ref_ddict(&ddict_res).expect("ref ddict");
        assert_eq!(drive_stream(|d, dir| dctx.stream(d, dir), &frame), data);
    }

    #[test]
    fn failed_mid_stream_compress_dictionary_load_keeps_the_cdict_pinned() {
        let dict_bytes = b"common-prefix-shared-across-records-".repeat(32);
        let data = b"common-prefix-shared-across-records-payload-42".to_vec();

        let cdict = Resource::new(create_cdict(&dict_bytes, DEFAULT_LEVEL).expect("cdict"));
        let mut cctx = CompressCtx::new().unwrap();
        cctx.ref_cdict(&cdict).expect("ref cdict");
        cctx.stream(b"hello", EndDirective::Continue)
            .expect("start a frame");
        // libzstd refuses to load a dictionary mid-frame and keeps its
        // pointer to the referenced CDict, so the pin must survive the error.
        assert!(cctx.load_dictionary(b"other").is_err());
        assert!(cctx.pinned_dict.is_some());
        drop(cdict);
        let finished = cctx.stream(&data, EndDirective::End).expect("finish frame");
        assert!(matches!(finished, CodecOutcome::Done { .. }));
    }

    #[test]
    fn failed_mid_stream_decompress_dictionary_load_keeps_the_ddict_pinned() {
        let dict_bytes = b"common-prefix-shared-across-records-".repeat(32);
        let data = b"common-prefix-shared-across-records-payload-42".to_vec();
        let mut plain = CompressCtx::new().unwrap();
        plain.set_pledged_src_size(data.len() as u64).unwrap();
        let frame = drive_stream(|d, dir| plain.stream(d, dir), &data);

        let ddict = Resource::new(create_ddict(&dict_bytes).expect("ddict"));
        let mut dctx = DecompressCtx::new().unwrap();
        dctx.ref_ddict(&ddict).expect("ref ddict");
        dctx.stream(&frame[..frame.len() / 2], EndDirective::Continue)
            .expect("start a frame");
        assert!(dctx.load_dictionary(b"other").is_err());
        assert!(dctx.pinned_dict.is_some());
    }

    fn cdict_id_res(res: &Resource<CompressDict>) -> u32 {
        res.with_value(cdict_id).expect("cdict live")
    }

    #[test]
    fn get_frame_header_reads_a_frame_and_rejects_a_non_frame() {
        let data = b"header inspection payload".repeat(4);
        // Compress via the streaming path (pledges the source size, as OTP's
        // `zstd:compress` does) so the frame header carries the content size --
        // `zstd::encode_all` streams without a pledge and reports UNKNOWN.
        let frame = stream_compress(&data, DEFAULT_LEVEL);
        let hdr = get_frame_header(&frame).expect("valid frame header");
        assert_eq!(hdr.frame_content_size, Some(data.len() as u64));
        assert!(!hdr.is_skippable);
        assert_eq!(hdr.dict_id, 0);

        // A raw (non-frame) binary is an error -- the branch `get_dict_id/1`
        // uses to route to the dict path.
        assert!(get_frame_header(b"not a zstd frame").is_err());
    }

    #[test]
    fn get_frame_header_rejects_empty_and_truncated_headers() {
        let frame = stream_compress(b"truncated header payload", DEFAULT_LEVEL);
        assert!(get_frame_header(&[]).is_err());
        assert!(get_frame_header(&frame[..4]).is_err());
    }

    #[test]
    fn set_parameter_normalizes_compression_level_and_window_log_max() {
        let mut cctx = CompressCtx::new().unwrap();
        cctx.set_parameter("compressionLevel", &ParamValue::Int(999))
            .unwrap();
        assert!(matches!(
            cctx.get_parameter("compressionLevel"),
            Ok(ParamGet::Int(n)) if n == i64::from(zstd_safe::max_c_level())
        ));
        cctx.set_parameter("compressionLevel", &ParamValue::Int(-999_999))
            .unwrap();
        assert!(matches!(
            cctx.get_parameter("compressionLevel"),
            Ok(ParamGet::Int(n)) if n == i64::from(zstd_safe::min_c_level())
        ));
        cctx.set_parameter("compressionLevel", &ParamValue::Int(0))
            .unwrap();
        assert!(matches!(
            cctx.get_parameter("compressionLevel"),
            Ok(ParamGet::Int(3))
        ));

        let mut dctx = DecompressCtx::new().unwrap();
        dctx.set_parameter("windowLogMax", 20).unwrap();
        assert!(matches!(
            dctx.get_parameter("windowLogMax"),
            Ok(ParamGet::Int(20))
        ));
        dctx.set_parameter("windowLogMax", 0).unwrap();
        assert!(matches!(
            dctx.get_parameter("windowLogMax"),
            Ok(ParamGet::Int(27))
        ));
    }

    #[test]
    fn strategy_default_restores_level_implied_strategy() {
        let data: Vec<u8> = (0..8192u32)
            .map(|i| {
                let x = i.wrapping_mul(2_654_435_761) >> 24;
                b"abcdef0123456789\n "[((x as usize) + ((i as usize) % 7)) % 18]
            })
            .collect();

        let mut expected_ctx = CompressCtx::new().unwrap();
        expected_ctx
            .set_parameter("compressionLevel", &ParamValue::Int(9))
            .unwrap();
        expected_ctx
            .set_pledged_src_size(data.len() as u64)
            .unwrap();
        let expected_frame = drive_stream(|d, dir| expected_ctx.stream(d, dir), &data);

        let mut fast_ctx = CompressCtx::new().unwrap();
        fast_ctx
            .set_parameter("compressionLevel", &ParamValue::Int(9))
            .unwrap();
        fast_ctx
            .set_parameter("strategy", &ParamValue::Atom("fast".into()))
            .unwrap();
        fast_ctx.set_pledged_src_size(data.len() as u64).unwrap();
        let fast_frame = drive_stream(|d, dir| fast_ctx.stream(d, dir), &data);
        assert_ne!(
            fast_frame, expected_frame,
            "level 9 default strategy must differ from explicit fast"
        );

        let mut reset_ctx = CompressCtx::new().unwrap();
        reset_ctx
            .set_parameter("compressionLevel", &ParamValue::Int(9))
            .unwrap();
        reset_ctx
            .set_parameter("strategy", &ParamValue::Atom("fast".into()))
            .unwrap();
        reset_ctx
            .set_parameter("strategy", &ParamValue::Atom("default".into()))
            .unwrap();
        assert!(matches!(
            reset_ctx.get_parameter("strategy"),
            Ok(ParamGet::Strategy("default"))
        ));
        reset_ctx.set_pledged_src_size(data.len() as u64).unwrap();
        let reset_frame = drive_stream(|d, dir| reset_ctx.stream(d, dir), &data);
        assert_eq!(reset_frame, expected_frame);

        // Resetting strategy to `default` also preserves a pinned CDict.
        let dict_bytes = b"common-prefix-shared-across-records-".repeat(32);
        let cdict = Resource::new(create_cdict(&dict_bytes, DEFAULT_LEVEL).expect("cdict"));
        let mut dict_ctx = CompressCtx::new().unwrap();
        dict_ctx.ref_cdict(&cdict).unwrap();
        dict_ctx
            .set_parameter("strategy", &ParamValue::Atom("btopt".into()))
            .unwrap();
        dict_ctx
            .set_parameter("strategy", &ParamValue::Atom("default".into()))
            .unwrap();
        assert!(dict_ctx.pinned_dict.is_some());
        dict_ctx
            .set_pledged_src_size(dict_bytes.len() as u64)
            .unwrap();
        let dict_frame = drive_stream(|d, dir| dict_ctx.stream(d, dir), &dict_bytes);
        assert_eq!(dict_id_from_frame(&dict_frame), cdict_id_res(&cdict));
    }

    #[test]
    fn strategy_default_mid_stream_stages_reset_for_next_frame() {
        let data: Vec<u8> = (0..8192u32)
            .map(|i| {
                let x = i.wrapping_mul(2_654_435_761) >> 24;
                b"abcdef0123456789\n "[((x as usize) + ((i as usize) % 7)) % 18]
            })
            .collect();

        let mut expected_ctx = CompressCtx::new().unwrap();
        expected_ctx
            .set_parameter("compressionLevel", &ParamValue::Int(9))
            .unwrap();
        expected_ctx
            .set_pledged_src_size(data.len() as u64)
            .unwrap();
        let expected_frame = drive_stream(|d, dir| expected_ctx.stream(d, dir), &data);

        let mut ctx = CompressCtx::new().unwrap();
        ctx.set_parameter("compressionLevel", &ParamValue::Int(9))
            .unwrap();
        ctx.set_parameter("strategy", &ParamValue::Atom("fast".into()))
            .unwrap();

        let step = ctx.stream(b"hello", EndDirective::Continue).unwrap();
        assert!(matches!(
            step,
            CodecOutcome::Continue { .. }
                | CodecOutcome::ContinueRem { .. }
                | CodecOutcome::Flush { .. }
        ));

        ctx.set_parameter("strategy", &ParamValue::Atom("default".into()))
            .unwrap();
        assert!(matches!(
            ctx.get_parameter("strategy"),
            Ok(ParamGet::Strategy("default"))
        ));

        loop {
            match ctx.stream(b"", EndDirective::End).unwrap() {
                CodecOutcome::Done { .. } => break,
                CodecOutcome::Continue { .. }
                | CodecOutcome::ContinueRem { .. }
                | CodecOutcome::Flush { .. } => {}
            }
        }

        ctx.set_pledged_src_size(data.len() as u64).unwrap();
        let next_frame = drive_stream(|d, dir| ctx.stream(d, dir), &data);
        assert_eq!(next_frame, expected_frame);
    }

    #[test]
    fn run_codec_returns_typed_error_on_unreservable_chunk() {
        let err = run_codec(usize::MAX, b"", EndDirective::End, |_, _| Ok(0));
        assert!(err.is_err());
    }
}
