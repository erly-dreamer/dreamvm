//! Bundled `erly_companion` `.beam` matrix for the erly toolbox.
//!
//! Ship the compiled `erly_companion` Erlang module as bundled `.beam`
//! bytes, one per supported peer-OTP major version. Callers load the
//! matching blob onto a peer at runtime via `code:load_binary/3` over
//! rpc; the peer needs no build toolchain, no rebar3 dependency, and no
//! pre-deployed library.
//!
//! ## Quick start
//!
//! ```
//! use erly_beam::companion::{all, for_otp_major, COMPANION_PROTOCOL_VSN};
//!
//! // One .beam per supported peer OTP major, in ascending order.
//! let matrix = all();
//! assert!(matrix[0].otp_major < matrix[1].otp_major);
//!
//! // Pick the .beam that matches a peer's runtime OTP version.
//! let beam = for_otp_major(27).unwrap();
//! assert_eq!(beam.module.as_str(), "erly_companion");
//! assert_eq!(beam.companion_vsn, COMPANION_PROTOCOL_VSN);
//! assert!(!beam.bytes.is_empty());
//! ```
//!
//! ## Background
//!
//! Several erly tools need a small Erlang helper module resident on the
//! peer (to install lifecycle hooks, walk ETS tables, and similar).
//! `erly_companion` is that helper. A `.beam` file is the compiled form
//! of an Erlang module; `code:load_binary/3` is the BEAM call that
//! loads a module from raw bytes at runtime, bypassing the normal code
//! server path. Bundling the bytes here lets a Rust tool install the
//! companion onto a peer it does not own (a customer production node, a
//! forensic target) without asking the peer to fetch or build anything.
//!
//! ## Main entry points
//!
//! - [`all`] lists every bundled `.beam` in ascending OTP-major order.
//! - [`for_otp_major`] picks the `.beam` matching a peer's OTP major.
//! - [`CompanionBeam`] carries the OTP major, module name, companion
//!   `vsn`, and raw bytes.
//! - [`COMPANION_PROTOCOL_VSN`] is the wire-shape protocol version
//!   every bundled `.beam` implements.
//!
//! ## Related crates
//!
//! - `erly-inspect` is the primary caller; `Anchor::install` loads the
//!   matching companion onto the peer before installing its lifecycle
//!   hook.
//! - `erly-beam` (this crate) parses the `.beam` bytes (used internally to
//!   validate each blob's `vsn` attribute).
//! - `erly-etf` provides the `Term` type used to decode the `.beam`
//!   `Attr` chunk.
//!
//! ## Runtime stance
//!
//! Pure data. No I/O, no async, no threads. The bundled bytes are
//! `'static` slices; [`CompanionBeam`] is `Clone + Send + Sync +
//! 'static`. The first call to [`all`] parses each blob to verify its
//! `vsn` attribute and panics on a mismatch (a packaging bug).

use std::sync::OnceLock;

use crate::ParsedBeam;
use erly_etf::Term;
// `CompanionBeam::module` is an `Atom`, so a caller asserting against a
// peer's `code:which/1` result can name it without a direct
// `erly-symbols` dependency.
pub use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Bundled .beam blobs (one per supported peer-OTP major)
// ---------------------------------------------------------------------------

const BEAM_OTP_26: &[u8] = include_bytes!("../beams/erly_companion_otp26.beam");
const BEAM_OTP_27: &[u8] = include_bytes!("../beams/erly_companion_otp27.beam");
const BEAM_OTP_28: &[u8] = include_bytes!("../beams/erly_companion_otp28.beam");
const BEAM_OTP_29: &[u8] = include_bytes!("../beams/erly_companion_otp29.beam");

// ---------------------------------------------------------------------------
// Public surface
// ---------------------------------------------------------------------------

/// The companion's wire-shape protocol version that this build of
/// `erly-beam` knows how to drive.
///
/// The `vsn` attribute inside every bundled `.beam` equals this value;
/// the crate checks agreement on first access via [`all`]. A mismatch
/// between this constant and a bundled blob is a packaging bug.
pub const COMPANION_PROTOCOL_VSN: u32 = 7;
// Guard: test-file casts rely on this fitting in a u8 (Term::SmallInteger).
const _: () = assert!(COMPANION_PROTOCOL_VSN <= u8::MAX as u32);

/// One supported peer-OTP major version paired with the `.beam` blob
/// compiled against it.
#[derive(Debug, Clone)]
pub struct CompanionBeam {
    /// OTP major version this `.beam` was compiled against.
    pub otp_major: u32,
    /// Module name encoded in the `.beam` (always `erly_companion`).
    /// Pass it as the module argument to `code:load_binary/3` when
    /// installing the blob, and to `code:which/1` afterwards to verify
    /// the load took (`non_existing` means the module is not loaded).
    pub module: Atom,
    /// The companion's protocol version, parsed from the `.beam`'s `vsn`
    /// attribute. Equal to [`COMPANION_PROTOCOL_VSN`] for every bundled
    /// blob.
    pub companion_vsn: u32,
    /// The raw `.beam` bytes, ready to feed to `code:load_binary/3` on
    /// the peer.
    pub bytes: &'static [u8],
}

/// All bundled `.beam` variants in ascending `otp_major` order.
///
/// The set is fixed at compile time (`include_bytes!` constants); the
/// returned slice is `'static`. The first call parses each blob to
/// verify its `vsn` attribute matches [`COMPANION_PROTOCOL_VSN`].
///
/// # Panics
///
/// Panics if any bundled `.beam` fails to parse or its `vsn` attribute
/// does not match [`COMPANION_PROTOCOL_VSN`]. Either condition is a
/// packaging bug: regenerate the bundled blobs against the committed
/// `companion/erly_companion.erl` source and recommit.
pub fn all() -> &'static [CompanionBeam] {
    static CACHE: OnceLock<Vec<CompanionBeam>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let module = Atom::from_utf8(b"erly_companion").expect("static atom valid");
        vec![
            build_entry(26, module.clone(), BEAM_OTP_26),
            build_entry(27, module.clone(), BEAM_OTP_27),
            build_entry(28, module.clone(), BEAM_OTP_28),
            build_entry(29, module, BEAM_OTP_29),
        ]
    })
}

/// Construct a [`CompanionBeam`] and assert its `vsn` attribute matches
/// [`COMPANION_PROTOCOL_VSN`].
///
/// A mismatch is a packaging bug: the bundled blob and the constant are
/// out of sync. Fail fast rather than handing a caller bytes whose
/// protocol shape does not match what the rest of the toolbox expects.
fn build_entry(otp_major: u32, module: Atom, bytes: &'static [u8]) -> CompanionBeam {
    let vsn = parse_vsn(bytes)
        .unwrap_or_else(|e| panic!("erly-beam::companion: OTP {otp_major} bundled .beam: {e}"));
    if vsn != COMPANION_PROTOCOL_VSN {
        panic!(
            "erly-beam::companion: OTP {otp_major} bundled .beam has vsn {vsn}, expected {COMPANION_PROTOCOL_VSN} -- regenerate via `cargo xtask gen-companion-beams`"
        );
    }
    CompanionBeam {
        otp_major,
        module,
        companion_vsn: vsn,
        bytes,
    }
}

/// Extract the single-integer `vsn` attribute from a `.beam`'s `Attr`
/// chunk.
///
/// The Erlang compiler emits module-level `-vsn(N)` attributes as
/// `{vsn, [N]}` entries in the `Attr` chunk's proplist. Accepted forms
/// for `N` are [`Term::SmallInteger`] (the typical wire form for small
/// values) and any non-negative [`Term::Integer`] (the 32-bit signed
/// form the ETF decoder may use for larger values). Any other shape is
/// a packaging bug.
fn parse_vsn(bytes: &[u8]) -> Result<u32, String> {
    let parsed = ParsedBeam::parse(bytes).map_err(|e| format!("parsing .beam IFF: {e}"))?;
    let attrs_term = parsed
        .attributes()
        .ok_or_else(|| String::from("`Attr` chunk absent"))?
        .map_err(|e| format!("decoding `Attr` chunk ETF: {e}"))?;

    let pairs = match &attrs_term {
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        Term::Nil => return Err(String::from("`Attr` chunk is empty -- no `vsn` attribute")),
        _ => return Err(format!("`Attr` chunk is not a proper list: {attrs_term:?}")),
    };

    for entry in pairs {
        let Term::Tuple(fields) = entry else { continue };
        let [Term::Atom(key), value] = fields.as_slice() else {
            continue;
        };
        if key.as_str() != "vsn" {
            continue;
        }
        let inner = match value {
            Term::List { elements, tail } if matches!(**tail, Term::Nil) && elements.len() == 1 => {
                &elements[0]
            }
            _ => {
                return Err(format!(
                    "`vsn` attribute value is not a one-element list: {value:?}"
                ));
            }
        };
        return match inner {
            Term::SmallInteger(n) => Ok(u32::from(*n)),
            Term::Integer(n) if *n >= 0 => Ok(*n as u32),
            _ => Err(format!(
                "`vsn` element is not a non-negative integer: {inner:?}"
            )),
        };
    }
    Err(String::from("`vsn` attribute not present in `Attr` chunk"))
}

/// Pick the `.beam` whose `otp_major` matches the peer's OTP major version.
///
/// Returns `None` if the peer's OTP major is outside the bundled range;
/// callers (typically `erly-inspect`) surface this as a typed error naming
/// the OTP version they saw and the supported range.
pub fn for_otp_major(major: u32) -> Option<&'static CompanionBeam> {
    all().iter().find(|b| b.otp_major == major)
}
