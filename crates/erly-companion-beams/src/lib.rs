//! Bundled `erly_companion` `.beam` matrix for the erly toolbox.
//!
//! Ships one compiled `.beam` per supported peer-OTP major version as an
//! `include_bytes!()` constant.  Consumers (starting with `erly-anchor`)
//! load the appropriate blob onto a peer node at runtime via
//! `code:load_binary/3` over rpc -- the peer needs no build toolchain,
//! rebar3 dependency, or pre-deployed library.
//!
//! See `docs/crates/erly-companion-beams.md` for the full scope and
//! `docs/crates/erly-anchor.md` "Companion library contract" for the
//! wire-shape protocol this crate ships.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::sync::OnceLock;

use erly_beam_format::ParsedBeam;
use erly_etf::Term;
use erly_symbols::Atom;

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

/// The companion's wire-shape protocol version that *this build of
/// `erly-companion-beams`* knows how to drive.
///
/// The `vsn` attribute inside every bundled `.beam` must equal this value;
/// the `xtask check-companion-beams` gate asserts agreement at CI time.
/// A mismatch between this constant and a bundled blob is a packaging bug.
pub const COMPANION_PROTOCOL_VSN: u32 = 5;
// Guard: test-file casts rely on this fitting in a u8 (Term::SmallInteger).
const _: () = assert!(COMPANION_PROTOCOL_VSN <= u8::MAX as u32);

/// One supported peer-OTP major version paired with the `.beam` blob
/// compiled against it.
#[derive(Debug, Clone)]
pub struct CompanionBeam {
    /// OTP major version this `.beam` was compiled against.
    pub otp_major: u32,
    /// Module name encoded in the `.beam` (always `erly_companion`; exposed
    /// for asserting against the peer's `code:which/1` result post-load).
    pub module: Atom,
    /// Companion library version, parsed from the `.beam`'s `vsn` attribute.
    /// Bumps when the companion's wire-shape protocol with `erly-anchor` /
    /// `erly-cluster` changes.
    pub companion_vsn: u32,
    /// The raw `.beam` bytes, ready to feed to `code:load_binary/3` on the
    /// peer.
    pub bytes: &'static [u8],
}

/// All bundled `.beam` variants in ascending `otp_major` order.
///
/// The set is fixed at compile time (`include_bytes!` constants); the slice
/// is `'static`.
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

/// Construct a `CompanionBeam` and assert its `vsn` attribute matches
/// `COMPANION_PROTOCOL_VSN`.  The matching is enforced at build time by
/// `xtask check-companion-beams`; this runtime check is the
/// defense-in-depth that catches drift between the constant and a
/// tampered or stale committed blob.  A mismatch is a packaging-bug
/// invariant violation and panics loudly per the framework-level
/// fail-fast rule (see `docs/stewardship/resilience.md`).
fn build_entry(otp_major: u32, module: Atom, bytes: &'static [u8]) -> CompanionBeam {
    let vsn = parse_vsn(bytes)
        .unwrap_or_else(|e| panic!("erly-companion-beams: OTP {otp_major} bundled .beam: {e}"));
    if vsn != COMPANION_PROTOCOL_VSN {
        panic!(
            "erly-companion-beams: OTP {otp_major} bundled .beam has vsn {vsn}, expected {COMPANION_PROTOCOL_VSN} -- regenerate via `cargo xtask gen-companion-beams`"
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
/// chunk.  The Erlang compiler emits module-level `-vsn(N)` attributes
/// as `{vsn, [N]}` entries in the `Attr` chunk's proplist.  We accept
/// `Term::SmallInteger` (the typical wire form for small N) and any
/// non-negative `Term::Integer` (the 32-bit signed form the ETF decoder
/// may use for larger values).  Any other value shape is a packaging
/// bug.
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
/// consumers (typically `erly-anchor`) surface this as a typed error naming
/// the OTP version they saw and the supported range.
pub fn for_otp_major(major: u32) -> Option<&'static CompanionBeam> {
    all().iter().find(|b| b.otp_major == major)
}
