//! Third-party license and notice attribution bundling for packaged BEAM outputs.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::core_build::{PackApplicationError, pack_application};

/// Filename of the top-level attribution file written beside packaged outputs.
pub const NOTICE_FILENAME: &str = "NOTICE";

/// Filename of the consolidated third-party notice and license bundle.
pub const THIRD_PARTY_NOTICES_FILENAME: &str = "THIRD-PARTY-NOTICES";

/// Repository root `NOTICE` text.
pub const ROOT_NOTICE: &str = include_str!("../../../NOTICE");

/// Bundled Erlang/OTP Apache-2.0 license text.
pub const OTP_LICENSE: &str = include_str!("../../../licenses/otp/LICENSE.txt");

/// Bundled Erlang/OTP notice text.
pub const OTP_NOTICE: &str = include_str!("../../../licenses/otp/NOTICE");

/// Bundled Elixir Apache-2.0 license text.
pub const ELIXIR_LICENSE: &str = include_str!("../../../licenses/elixir/LICENSE");

/// Bundled Gleam Apache-2.0 license text.
pub const GLEAM_LICENSE: &str = include_str!("../../../licenses/gleam/LICENSE");

/// Bundled `jiffy` MIT license text.
pub const JIFFY_LICENSE: &str = include_str!("../../../licenses/jiffy/LICENSE");

/// Bundled `rustler` / `serde_rustler` Apache-2.0 license text.
pub const RUSTLER_LICENSE_APACHE: &str = include_str!("../../../licenses/rustler/LICENSE-APACHE");

/// Bundled `rustler` / `serde_rustler` MIT license text.
pub const RUSTLER_LICENSE_MIT: &str = include_str!("../../../licenses/rustler/LICENSE-MIT");

/// Paths to the notice files written beside a packaged application output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundledNotices {
    /// Path to the copied root `NOTICE` file.
    pub notice_path: PathBuf,
    /// Path to the consolidated `THIRD-PARTY-NOTICES` file.
    pub third_party_notices_path: PathBuf,
}

/// Output paths and bytes produced by [`pack_application_to_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagedApplicationOutput {
    /// Path to the written `<name>-<version>.zip` archive.
    pub archive_path: PathBuf,
    /// Deterministic compressed application archive bytes.
    pub archive_bytes: Vec<u8>,
    /// Third-party attribution files written beside the archive.
    pub notices: BundledNotices,
}

/// Render the consolidated third-party attribution and upstream license bundle.
#[must_use]
pub fn third_party_notices_text() -> String {
    let mut out = String::with_capacity(
        ROOT_NOTICE.len()
            + OTP_NOTICE.len()
            + OTP_LICENSE.len()
            + ELIXIR_LICENSE.len()
            + GLEAM_LICENSE.len()
            + JIFFY_LICENSE.len()
            + RUSTLER_LICENSE_APACHE.len()
            + RUSTLER_LICENSE_MIT.len()
            + 1024,
    );
    out.push_str(ROOT_NOTICE.trim_end());
    out.push_str("\n\n");
    append_section(&mut out, "Erlang/OTP NOTICE", OTP_NOTICE);
    append_section(&mut out, "Erlang/OTP LICENSE (Apache-2.0)", OTP_LICENSE);
    append_section(&mut out, "Elixir LICENSE (Apache-2.0)", ELIXIR_LICENSE);
    append_section(&mut out, "Gleam LICENSE (Apache-2.0)", GLEAM_LICENSE);
    append_section(&mut out, "jiffy LICENSE (MIT)", JIFFY_LICENSE);
    append_section(
        &mut out,
        "rustler / serde_rustler LICENSE-APACHE (Apache-2.0)",
        RUSTLER_LICENSE_APACHE,
    );
    append_section(
        &mut out,
        "rustler / serde_rustler LICENSE-MIT (MIT)",
        RUSTLER_LICENSE_MIT,
    );
    out
}

fn append_section(out: &mut String, title: &str, body: &str) {
    let _ = writeln!(
        out,
        "================================================================================"
    );
    let _ = writeln!(out, "{title}");
    let _ = writeln!(
        out,
        "================================================================================"
    );
    out.push_str(body.trim_end());
    out.push_str("\n\n");
}

/// Write `NOTICE` and `THIRD-PARTY-NOTICES` into `output_dir`.
///
/// Creates `output_dir` if it does not already exist.
///
/// # Errors
///
/// Returns any filesystem error encountered while creating `output_dir` or
/// writing the attribution files.
pub fn write_third_party_notices(output_dir: impl AsRef<Path>) -> std::io::Result<BundledNotices> {
    let output_dir = output_dir.as_ref();
    std::fs::create_dir_all(output_dir)?;
    let notice_path = output_dir.join(NOTICE_FILENAME);
    let third_party_notices_path = output_dir.join(THIRD_PARTY_NOTICES_FILENAME);
    std::fs::write(&notice_path, ROOT_NOTICE)?;
    std::fs::write(&third_party_notices_path, third_party_notices_text())?;
    Ok(BundledNotices {
        notice_path,
        third_party_notices_path,
    })
}

/// Package an OTP application archive into `output_dir` alongside `NOTICE` and
/// `THIRD-PARTY-NOTICES`.
///
/// Writes `<output_dir>/<name>-<version>.zip` using [`pack_application`] and
/// places the third-party attribution files in the same output directory.
///
/// # Errors
///
/// Returns [`PackApplicationError`] when packaging fails or writing output files
/// to `output_dir` fails.
pub fn pack_application_to_dir(
    name: impl AsRef<str>,
    version: impl AsRef<str>,
    root: impl AsRef<Path>,
    output_dir: impl AsRef<Path>,
) -> Result<PackagedApplicationOutput, PackApplicationError> {
    let name = name.as_ref();
    let version = version.as_ref();
    let output_dir = output_dir.as_ref();
    let archive_bytes = pack_application(name, version, root)?;
    let notices = write_third_party_notices(output_dir).map_err(PackApplicationError::Write)?;
    let archive_path = output_dir.join(format!("{name}-{version}.zip"));
    std::fs::write(&archive_path, &archive_bytes).map_err(PackApplicationError::Write)?;
    Ok(PackagedApplicationOutput {
        archive_path,
        archive_bytes,
        notices,
    })
}
