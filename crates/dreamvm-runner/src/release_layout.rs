//! OTP release-directory auto-discovery.
//!
//! A standard OTP release built by `mix release` or `rebar3 release` has this
//! layout:
//!
//! ```text
//! $RELEASE_ROOT/
//!   bin/<appname>           <- runner script
//!   lib/<app>-<vsn>/        <- code path entries
//!   releases/
//!     RELEASES              <- installed release list (SASL)
//!     start_erl.data        <- "<erts_vsn> <release_vsn>"
//!     <release_vsn>/
//!       sys.config
//!       vm.args
//!       <appname>.boot
//!       <appname>.script
//!       <appname>.rel
//! ```
//!
//! OTP reference:
//! - `erts/etc/common/erlexec.c::get_start_erl_data` -- reads
//!   `$RELDIR/start_erl.data` (or an explicit file), splits on the first
//!   space to extract `<erts_vsn>` (first token) and `<release_vsn>` (second
//!   token), then sets `boot_script = "$RELDIR/<release_vsn>/start"` and
//!   `config_script = "$RELDIR/<release_vsn>/sys"`.
//! - `lib/sasl/src/release_handler.erl` -- creates and manages
//!   `releases/RELEASES` via `create_RELEASES/{1,2,3,4}`.

use std::path::{Path, PathBuf};

/// Paths resolved from a standard OTP release directory tree.
///
/// All fields are absolute. `sys_config` and `vm_args` exist on disk when the
/// struct is returned (discovery only succeeds when both files are present).
/// `boot` is the conventional `start.boot` path inside the active release
/// directory. Discovery does not require it so `--check` can still validate a
/// partial release tree, but the daemon selects it automatically when present.
#[derive(Debug, Clone)]
pub struct ReleaseLayout {
    /// The release root that was detected (`$RELEASE_ROOT`).
    pub release_root: PathBuf,
    /// The active release version string (read from `releases/start_erl.data`).
    pub release_vsn: String,
    /// Release name read from the matching `.rel` file under
    /// `releases/<release_vsn>/`.
    ///
    /// Layouts without one readable `.rel` file matching the active release
    /// version fall back to the release root directory name.
    pub release_name: String,
    /// `releases/<release_vsn>/sys.config`
    pub sys_config: PathBuf,
    /// `releases/<release_vsn>/vm.args`
    pub vm_args: PathBuf,
    /// `releases/<release_vsn>/start.boot` (existence not guaranteed)
    pub boot: PathBuf,
}

/// Try to discover an OTP release layout rooted at `root`.
///
/// Returns `Some(ReleaseLayout)` when:
/// - `root/releases/start_erl.data` exists and is readable.
/// - It contains a valid `"<erts_vsn> <release_vsn>"` line (OTP format: the
///   first token is the ERTS version, the second is the release version --
///   `erlexec.c::get_start_erl_data` splits on the first space character).
/// - `root/releases/<release_vsn>/sys.config` exists.
/// - `root/releases/<release_vsn>/vm.args` exists.
///
/// Returns `None` on any of: file absent, unreadable, malformed, or the
/// resolved `sys.config`/`vm.args` files missing. The caller falls back to
/// the existing behaviour (no release layout found).
///
/// Errors are intentionally swallowed with a debug trace (not propagated):
/// discovery is opportunistic and must never cause a startup failure on its
/// own. A genuine operator mistake (pointing `--release-root` at a wrong dir)
/// surfaces as `None`, and the caller reports "no release layout detected".
pub fn discover_release_layout(root: &Path) -> Option<ReleaseLayout> {
    let root = std::fs::canonicalize(root).ok()?;
    let releases_dir = root.join("releases");
    let start_erl_data = releases_dir.join("start_erl.data");

    // Read start_erl.data.
    let content = match read_start_erl_data(&start_erl_data) {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(
                path = %start_erl_data.display(),
                err = %e,
                "release auto-discovery: start_erl.data not found or unreadable"
            );
            return None;
        }
    };

    // OTP erlexec.c splits on the first space: token 0 = erts_vsn, token 1 =
    // release_vsn. Trailing whitespace (newlines) is stripped.
    // Reference: erlexec.c::get_start_erl_data -- `strchr(tmpbuffer, ' ')`.
    let release_vsn = match parse_start_erl_data(&content) {
        Some(vsn) => vsn,
        None => {
            tracing::debug!(
                path = %start_erl_data.display(),
                content = %content.trim(),
                "release auto-discovery: start_erl.data malformed (expected '<erts_vsn> <release_vsn>')"
            );
            return None;
        }
    };

    let vsn_dir = releases_dir.join(&release_vsn);
    let sys_config = vsn_dir.join("sys.config");
    let vm_args = vsn_dir.join("vm.args");
    let boot = vsn_dir.join("start.boot");
    let release_name = release_name_from_version_dir(&vsn_dir, &release_vsn).or_else(|| {
        root.file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
    })?;

    if !sys_config.is_file() {
        tracing::debug!(
            path = %sys_config.display(),
            "release auto-discovery: sys.config not found in release version dir"
        );
        return None;
    }
    if !vm_args.is_file() {
        tracing::debug!(
            path = %vm_args.display(),
            "release auto-discovery: vm.args not found in release version dir"
        );
        return None;
    }

    Some(ReleaseLayout {
        release_root: root,
        release_vsn,
        release_name,
        sys_config,
        vm_args,
        boot,
    })
}

/// The most `start_erl.data` bytes read. The file holds one `"<erts_vsn>
/// <release_vsn>"` line; erlexec reads it into a fixed buffer of a few hundred
/// bytes, so a marker this large is not one.
const START_ERL_DATA_LIMIT: u64 = 4096;

pub(crate) fn read_start_erl_data(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut content = String::new();
    std::fs::File::open(path)?
        .take(START_ERL_DATA_LIMIT + 1)
        .read_to_string(&mut content)?;
    if content.len() as u64 > START_ERL_DATA_LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("larger than {START_ERL_DATA_LIMIT} bytes"),
        ));
    }
    Ok(content)
}

fn release_name_from_version_dir(vsn_dir: &Path, release_vsn: &str) -> Option<String> {
    let mut rel_paths = std::fs::read_dir(vsn_dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|extension| extension.to_str()) == Some("rel"))
        .collect::<Vec<_>>();
    rel_paths.sort();

    let mut matching_names = rel_paths.into_iter().filter_map(|path| {
        let bytes = std::fs::read(path).ok()?;
        let spec = erly_release::from_rel_source_bytes(&bytes).ok()?;
        (spec.vsn == release_vsn).then_some(spec.name)
    });
    let release_name = matching_names.next()?;
    if matching_names.next().is_some() {
        tracing::debug!(
            path = %vsn_dir.display(),
            release_vsn,
            "release auto-discovery: multiple .rel files match the active release version"
        );
        return None;
    }
    Some(release_name)
}

/// Walk upward from `start` looking for a directory that looks like an OTP
/// release root (`releases/` and `lib/` subdirectories both present).
///
/// Returns the first ancestor (inclusive of `start`) that matches, or `None`
/// if no ancestor up to the filesystem root qualifies.
///
/// This mirrors the heuristic mix releases use: `$RELEASE_ROOT` is the
/// ancestor of `bin/`, `lib/`, and `releases/`. Walking up from the binary's
/// own directory finds the root when the binary is at `bin/<appname>`.
pub fn autodetect_release_root(start: &Path) -> Option<PathBuf> {
    let mut candidate = start.to_path_buf();
    loop {
        if candidate.join("releases").is_dir() && candidate.join("lib").is_dir() {
            return Some(candidate);
        }
        candidate = candidate.parent()?.to_path_buf();
    }
}

/// Parse the `start_erl.data` content and return the release version string.
///
/// OTP format: `"<erts_vsn> <release_vsn>\n"`. We split on the first ASCII
/// space and return the token that follows it, which ends at the next
/// whitespace (OTP's Windows `erlexec` stops the version there too). Returns
/// `None` when the content does not contain a space or that token is empty.
fn parse_start_erl_data(content: &str) -> Option<String> {
    // Find the first space -- everything after it is the release version.
    let space_pos = content.find(' ')?;
    content[space_pos + 1..]
        .split_whitespace()
        .next()
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    // Build a minimal OTP-shaped release tree under `base`:
    //
    //   <base>/
    //     lib/
    //     releases/
    //       start_erl.data     (contents: "<erts_vsn> <release_vsn>")
    //       <release_vsn>/
    //         sys.config
    //         vm.args
    //         start.boot       (optional -- created when `with_boot` is true)
    //         myapp.rel
    fn make_release_tree(
        base: &std::path::Path,
        erts_vsn: &str,
        release_vsn: &str,
        with_boot: bool,
    ) {
        let releases = base.join("releases");
        let vsn_dir = releases.join(release_vsn);
        fs::create_dir_all(&vsn_dir).unwrap();
        fs::create_dir_all(base.join("lib")).unwrap();
        fs::write(
            releases.join("start_erl.data"),
            format!("{erts_vsn} {release_vsn}\n"),
        )
        .unwrap();
        fs::write(vsn_dir.join("sys.config"), b"[{myapp, [{port, 8080}]}].").unwrap();
        fs::write(vsn_dir.join("vm.args"), b"-name myapp@127.0.0.1\n").unwrap();
        fs::write(
            vsn_dir.join("myapp.rel"),
            format!(
                "{{release, {{\"myapp\", \"{release_vsn}\"}}, {{erts, \"{erts_vsn}\"}}, \
                 [{{kernel, \"1.0\"}}, {{stdlib, \"1.0\"}}]}}."
            ),
        )
        .unwrap();
        if with_boot {
            fs::write(vsn_dir.join("start.boot"), b"").unwrap();
        }
    }

    #[test]
    fn discover_finds_correct_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        make_release_tree(root, "15.0", "1.0.0", false);

        let layout = discover_release_layout(root).expect("should discover layout");
        assert_eq!(layout.release_vsn, "1.0.0");
        assert_eq!(layout.release_name, "myapp");
        assert_eq!(layout.sys_config, root.join("releases/1.0.0/sys.config"));
        assert_eq!(layout.vm_args, root.join("releases/1.0.0/vm.args"));
        assert_eq!(layout.boot, root.join("releases/1.0.0/start.boot"));
        assert_eq!(layout.release_root, root);
    }

    #[test]
    fn discover_uses_the_rel_file_matching_the_active_version() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        make_release_tree(root, "15.0", "1.0.0", false);
        fs::write(
            root.join("releases/1.0.0/aaa.rel"),
            b"{release, {\"stale\", \"0.9.0\"}, {erts, \"15.0\"}, \
              [{kernel, \"1.0\"}, {stdlib, \"1.0\"}]}.",
        )
        .unwrap();

        let layout = discover_release_layout(root).expect("should discover layout");
        assert_eq!(layout.release_name, "myapp");
    }

    #[test]
    fn discover_returns_none_when_start_erl_data_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        // Create releases dir but no start_erl.data.
        fs::create_dir_all(root.join("releases")).unwrap();
        assert!(discover_release_layout(root).is_none());
    }

    #[test]
    fn discover_returns_none_when_start_erl_data_malformed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let releases = root.join("releases");
        fs::create_dir_all(&releases).unwrap();
        // No space -- parse_start_erl_data returns None.
        fs::write(releases.join("start_erl.data"), b"nospace\n").unwrap();
        assert!(discover_release_layout(root).is_none());
    }

    #[test]
    fn discover_returns_none_when_sys_config_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let releases = root.join("releases");
        let vsn_dir = releases.join("1.0.0");
        fs::create_dir_all(&vsn_dir).unwrap();
        fs::write(releases.join("start_erl.data"), b"15.0 1.0.0\n").unwrap();
        // sys.config absent; vm.args present.
        fs::write(vsn_dir.join("vm.args"), b"-name x@y\n").unwrap();
        assert!(discover_release_layout(root).is_none());
    }

    #[test]
    fn discover_returns_none_when_vm_args_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let releases = root.join("releases");
        let vsn_dir = releases.join("1.0.0");
        fs::create_dir_all(&vsn_dir).unwrap();
        fs::write(releases.join("start_erl.data"), b"15.0 1.0.0\n").unwrap();
        // vm.args absent; sys.config present.
        fs::write(vsn_dir.join("sys.config"), b"[].").unwrap();
        assert!(discover_release_layout(root).is_none());
    }

    #[test]
    fn parse_start_erl_data_happy_path() {
        assert_eq!(
            parse_start_erl_data("15.0 1.2.3\n"),
            Some("1.2.3".to_owned())
        );
    }

    #[test]
    fn parse_start_erl_data_windows_crlf() {
        assert_eq!(
            parse_start_erl_data("15.0 1.2.3\r\n"),
            Some("1.2.3".to_owned())
        );
    }

    #[test]
    fn parse_start_erl_data_stops_the_version_at_whitespace() {
        assert_eq!(
            parse_start_erl_data("15.0 1.2.3 extra\n"),
            Some("1.2.3".to_owned())
        );
        assert_eq!(
            parse_start_erl_data("15.0 1.2.3\tx\n"),
            Some("1.2.3".to_owned())
        );
    }

    #[test]
    fn parse_start_erl_data_no_trailing_newline() {
        assert_eq!(parse_start_erl_data("15.0 1.2.3"), Some("1.2.3".to_owned()));
    }

    #[test]
    fn parse_start_erl_data_no_space_returns_none() {
        assert_eq!(parse_start_erl_data("nospace"), None);
    }

    #[test]
    fn start_erl_data_is_read_up_to_its_limit_only() {
        let tmp = tempfile::TempDir::new().unwrap();
        let marker = tmp.path().join("start_erl.data");
        let at_limit = format!("15.0 {}", "1".repeat(START_ERL_DATA_LIMIT as usize - 5));
        fs::write(&marker, &at_limit).unwrap();
        assert_eq!(read_start_erl_data(&marker).unwrap(), at_limit);

        fs::write(&marker, format!("{at_limit}1")).unwrap();
        let error = read_start_erl_data(&marker).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[cfg(unix)]
    #[test]
    fn an_endless_marker_is_cut_off_at_the_limit() {
        // `/dev/zero` never ends: only a bounded read returns.
        let error = read_start_erl_data(Path::new("/dev/zero")).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn oversized_start_erl_data_is_not_a_release() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let marker = format!("15.0 1.2.3{}", " ".repeat(START_ERL_DATA_LIMIT as usize));
        fs::create_dir_all(root.join("releases/1.2.3")).unwrap();
        fs::write(root.join("releases/start_erl.data"), marker).unwrap();
        fs::write(root.join("releases/1.2.3/sys.config"), "[].").unwrap();
        fs::write(root.join("releases/1.2.3/vm.args"), "").unwrap();
        assert!(discover_release_layout(root).is_none());
    }

    #[test]
    fn parse_start_erl_data_trailing_space_returns_none() {
        // "15.0 " -- second token is empty after trim.
        assert_eq!(parse_start_erl_data("15.0 "), None);
    }

    #[test]
    fn autodetect_finds_root_from_bin_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        // Create the release structure: lib/ + releases/.
        fs::create_dir_all(root.join("lib")).unwrap();
        fs::create_dir_all(root.join("releases")).unwrap();
        // Simulate starting from bin/ (the subdirectory where the binary lives).
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();

        let found = autodetect_release_root(&bin_dir).expect("should find root");
        assert_eq!(found, root);
    }

    #[test]
    fn autodetect_returns_none_when_no_release_layout_in_tree() {
        let tmp = tempfile::TempDir::new().unwrap();
        // No lib/ or releases/ anywhere.
        assert!(autodetect_release_root(tmp.path()).is_none());
    }
}
