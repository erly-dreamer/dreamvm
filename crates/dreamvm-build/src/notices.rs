//! Third-party license and notice attribution bundling for packaged BEAM outputs.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Filename of the top-level attribution file written beside packaged outputs.
pub const NOTICE_FILENAME: &str = "NOTICE";

/// Filename of the consolidated third-party notice and license bundle.
pub const THIRD_PARTY_NOTICES_FILENAME: &str = "THIRD-PARTY-NOTICES";

/// Repository root `NOTICE` text.
pub const ROOT_NOTICE: &str = include_str!("../notices/NOTICE");

/// Bundled Erlang/OTP Apache-2.0 license text.
pub const OTP_LICENSE: &str = include_str!("../notices/licenses/otp/LICENSE.txt");

/// Bundled Erlang/OTP notice text.
pub const OTP_NOTICE: &str = include_str!("../notices/licenses/otp/NOTICE");

/// Bundled Elixir Apache-2.0 license text.
pub const ELIXIR_LICENSE: &str = include_str!("../notices/licenses/elixir/LICENSE");

/// Bundled Gleam Apache-2.0 license text.
pub const GLEAM_LICENSE: &str = include_str!("../notices/licenses/gleam/LICENSE");

/// Bundled `jiffy` MIT license text.
pub const JIFFY_LICENSE: &str = include_str!("../notices/licenses/jiffy/LICENSE");

/// Bundled `rustler` / `serde_rustler` Apache-2.0 license text.
pub const RUSTLER_LICENSE_APACHE: &str = include_str!("../notices/licenses/rustler/LICENSE-APACHE");

/// Bundled `rustler` / `serde_rustler` MIT license text.
pub const RUSTLER_LICENSE_MIT: &str = include_str!("../notices/licenses/rustler/LICENSE-MIT");

const UNICODE_LICENSE: &str = include_str!("../notices/licenses/unicode/LICENSE");

/// Paths to the notice files written by [`write_third_party_notices`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundledNotices {
    /// Path to the copied root `NOTICE` file.
    pub notice_path: PathBuf,
    /// Path to the consolidated `THIRD-PARTY-NOTICES` file.
    pub third_party_notices_path: PathBuf,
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
            + UNICODE_LICENSE.len()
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
    append_section(&mut out, "Unicode LICENSE (Unicode-3.0)", UNICODE_LICENSE);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn third_party_notices_include_the_unicode_license() {
        assert!(third_party_notices_text().contains(UNICODE_LICENSE.trim_end()));
    }

    #[test]
    fn bundled_notices_match_workspace_copies() {
        let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        if !crate_dir.ends_with("crates/dreamvm-build") {
            return;
        }
        let workspace = crate_dir.join("../..");
        for (path, bundled) in [
            ("NOTICE", ROOT_NOTICE),
            ("licenses/otp/LICENSE.txt", OTP_LICENSE),
            ("licenses/otp/NOTICE", OTP_NOTICE),
            ("licenses/elixir/LICENSE", ELIXIR_LICENSE),
            ("licenses/gleam/LICENSE", GLEAM_LICENSE),
            ("licenses/jiffy/LICENSE", JIFFY_LICENSE),
            ("licenses/rustler/LICENSE-APACHE", RUSTLER_LICENSE_APACHE),
            ("licenses/rustler/LICENSE-MIT", RUSTLER_LICENSE_MIT),
            ("licenses/unicode/LICENSE", UNICODE_LICENSE),
        ] {
            let original = std::fs::read(workspace.join(path))
                .unwrap_or_else(|error| panic!("read workspace {path}: {error}"));
            assert_eq!(bundled.as_bytes(), original, "bundled {path} drifted");
        }
    }
}
