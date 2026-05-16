//! Bundled `rizer_companion` `.beam` matrix for the rizer toolbox.
//!
//! Ships one compiled `.beam` per supported peer-OTP major version as an
//! `include_bytes!()` constant.  Consumers (starting with `rizer-anchor`)
//! load the appropriate blob onto a peer node at runtime via
//! `code:load_binary/3` over rpc -- the peer needs no build toolchain,
//! rebar3 dependency, or pre-deployed library.
//!
//! See `docs/crates/rizer-companion-beams.md` for the full scope and
//! `docs/crates/rizer-anchor.md` "Companion library contract" for the
//! wire-shape protocol this crate ships.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::sync::OnceLock;

use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Bundled .beam blobs (one per supported peer-OTP major)
// ---------------------------------------------------------------------------

const BEAM_OTP_26: &[u8] = include_bytes!("../beams/rizer_companion_otp26.beam");
const BEAM_OTP_27: &[u8] = include_bytes!("../beams/rizer_companion_otp27.beam");
const BEAM_OTP_28: &[u8] = include_bytes!("../beams/rizer_companion_otp28.beam");

// ---------------------------------------------------------------------------
// Public surface
// ---------------------------------------------------------------------------

/// The companion's wire-shape protocol version that *this build of
/// `rizer-companion-beams`* knows how to drive.
///
/// The `vsn` attribute inside every bundled `.beam` must equal this value;
/// the `xtask check-companion-beams` gate asserts agreement at CI time.
/// A mismatch between this constant and a bundled blob is a packaging bug.
pub const COMPANION_PROTOCOL_VSN: u32 = 1;

/// One supported peer-OTP major version paired with the `.beam` blob
/// compiled against it.
#[derive(Debug, Clone)]
pub struct CompanionBeam {
    /// OTP major version this `.beam` was compiled against (e.g. 26, 27, 28).
    pub otp_major: u32,
    /// Module name encoded in the `.beam` (always `rizer_companion`; exposed
    /// for asserting against the peer's `code:which/1` result post-load).
    pub module: Atom,
    /// Companion library version, parsed from the `.beam`'s `vsn` attribute.
    /// Bumps when the companion's wire-shape protocol with `rizer-anchor` /
    /// `rizer-cluster` changes.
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
        let module = Atom::from_utf8(b"rizer_companion").expect("static atom valid");
        vec![
            CompanionBeam {
                otp_major: 26,
                module: module.clone(),
                companion_vsn: COMPANION_PROTOCOL_VSN,
                bytes: BEAM_OTP_26,
            },
            CompanionBeam {
                otp_major: 27,
                module: module.clone(),
                companion_vsn: COMPANION_PROTOCOL_VSN,
                bytes: BEAM_OTP_27,
            },
            CompanionBeam {
                otp_major: 28,
                module,
                companion_vsn: COMPANION_PROTOCOL_VSN,
                bytes: BEAM_OTP_28,
            },
        ]
    })
}

/// Pick the `.beam` whose `otp_major` matches the peer's OTP major version.
///
/// Returns `None` if the peer's OTP major is outside the bundled range;
/// consumers (typically `rizer-anchor`) surface this as a typed error naming
/// the OTP version they saw and the supported range.
pub fn for_otp_major(major: u32) -> Option<&'static CompanionBeam> {
    all().iter().find(|b| b.otp_major == major)
}
