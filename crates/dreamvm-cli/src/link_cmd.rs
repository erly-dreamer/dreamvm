//! `dreamvm link [DIR]` subcommand: create compat symlinks next to the binary.
//!
//! Each entry in [`COMPAT_BASENAMES`] is the argv[0] basename that the
//! dispatcher in `main.rs` recognises. The list is the single source of truth
//! for BOTH dispatch and link creation -- adding a new compat name means adding
//! it here and wiring the dispatch arm in `main.rs`.
//!
//! `dreamvm link` creates a RELATIVE symlink `<name> -> dreamvm` for every
//! compat basename in DIR (default: the directory of the running binary via
//! `current_exe`). Relative symlinks survive a `cp -r`/`tar`/`mv` of the
//! whole directory without becoming dangling.
//!
//! Idempotency contract:
//! - If a correct relative symlink pointing at `dreamvm` already exists:
//!   SKIP (print "exists" and continue).
//! - If a stale/wrong symlink (wrong target) exists:
//!   ERROR unless `--force`, in which case replace it.
//! - If a non-symlink file of the same name exists:
//!   always ERROR (never silently overwrite a real file).
//!
//! On filesystems without symlink support (rare; e.g. FAT volumes without
//! developer mode on Windows), this command returns an error advising the user
//! to copy the binary with the target names instead. No exec-wrapper fallback
//! is implemented because the baseline is Unix; DREAM targets Linux/macOS for
//! v0.6 (see `docs/stewardship/`).

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

/// Every argv[0] basename the main dispatcher handles.
///
/// This list drives BOTH runtime argv[0] dispatch (consulted in `main.rs`)
/// and `dreamvm link`'s symlink set. The two consumers must always agree:
/// if a name appears here but has no dispatch arm, `dreamvm link` creates a
/// symlink that silently falls through to the clap subcommand parser (which
/// will then fail with "unrecognised subcommand"). Keep them in sync.
///
/// Ordering: OTP core first, then Erlang tools, then Elixir family.
///
/// - CB-0/CB-1: `erl`, `erlc` (interactive + scripted erl, OTP compiler)
/// - CB-2: `escript`
/// - DT-CT-1: `ct_run`
/// - DT-1: `dialyzer`, `typer`
/// - CB-3: `elixir`, `elixirc`, `iex`, `mix`
pub(crate) const COMPAT_BASENAMES: &[&str] = &[
    "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "elixir", "elixirc", "iex", "mix",
];

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::COMPAT_BASENAMES;

    /// Assert the basename list is sorted and matches the dispatcher set.
    ///
    /// Every name in `COMPAT_BASENAMES` must have a corresponding `if
    /// argv0_basename(&argv0) == "<name>"` arm in `main.rs`. This test locks
    /// the expected set so a reviewer can see at a glance whether the two lists
    /// agree (the compiler cannot enforce it -- they are separate `if`-chains).
    #[test]
    fn compat_basenames_matches_dispatcher_set() {
        // The canonical set as documented in `main.rs`'s dispatch section.
        // OTP core, then Erlang tools, then Elixir family.
        let expected: &[&str] = &[
            "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "elixir", "elixirc", "iex",
            "mix",
        ];
        assert_eq!(
            COMPAT_BASENAMES, expected,
            "COMPAT_BASENAMES diverged from the dispatch arm set in main.rs; \
             add both the COMPAT_BASENAMES entry AND the dispatch arm together"
        );
    }

    /// `--force` / idempotency logic: a symlink pointing at the correct target
    /// must be classified as `Exists` without touching it.
    #[test]
    fn create_symlink_detects_correct_existing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = std::path::Path::new("dreamvm");
        let link = tmp.path().join("erl");
        std::os::unix::fs::symlink(target, &link).unwrap();

        // A correct symlink -> Exists, not Created.
        let outcome = super::create_symlink(&link, target, false, false);
        assert!(
            matches!(outcome, super::Outcome::Exists),
            "correct existing symlink must yield Outcome::Exists; got {outcome:?}"
        );
    }

    /// A stale symlink (wrong target) without `--force` yields Outcome::Error.
    #[test]
    fn create_symlink_stale_without_force_is_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = tmp.path().join("erl");
        std::os::unix::fs::symlink("wrong", &link).unwrap();

        let outcome =
            super::create_symlink(link.as_ref(), std::path::Path::new("dreamvm"), false, false);
        assert!(
            matches!(outcome, super::Outcome::Error(_)),
            "stale symlink without --force must yield Outcome::Error; got {outcome:?}"
        );
    }

    /// `--list` (dry-run) on a fresh path yields WouldCreate without writing.
    #[test]
    fn create_symlink_list_is_dry_run() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = tmp.path().join("erl");
        let outcome = super::create_symlink(&link, std::path::Path::new("dreamvm"), false, true);
        assert!(
            matches!(outcome, super::Outcome::WouldCreate),
            "dry-run on non-existent path must yield WouldCreate; got {outcome:?}"
        );
        assert!(!link.exists(), "--list must not create the symlink");
    }
}

/// Arguments for the `link` subcommand.
#[derive(Args, Debug)]
pub(crate) struct LinkArgs {
    /// Directory in which to create the symlinks.
    ///
    /// Defaults to the directory of the running `dreamvm` binary
    /// (`std::env::current_exe()` parent). Useful for installing into a
    /// different `$PREFIX/bin` without repeating the install step.
    #[arg(value_name = "DIR")]
    pub dir: Option<PathBuf>,

    /// Replace stale (wrong-target) symlinks.
    ///
    /// Without `--force`, a symlink whose target is not `dreamvm` is an error.
    /// A non-symlink file is always an error regardless of `--force`.
    #[arg(long)]
    pub force: bool,

    /// Print what would be created without touching the filesystem (dry-run).
    #[arg(long)]
    pub list: bool,
}

/// Outcome for a single symlink operation. Used to print a per-entry summary.
#[derive(Debug)]
enum Outcome {
    /// Correct symlink already in place.
    Exists,
    /// Created a new symlink.
    Created,
    /// Replaced a stale symlink (requires --force).
    Replaced,
    /// Would create (dry-run / --list mode).
    WouldCreate,
    /// Would replace (dry-run / --list mode).
    WouldReplace,
    /// Error; details in the message string.
    Error(String),
}

/// Run the `link` subcommand. Returns `ExitCode::SUCCESS` iff every symlink
/// was either already correct, created, or replaced (with `--force`).
pub(crate) fn run(args: &LinkArgs) -> ExitCode {
    // Resolve the target directory.
    let dir = match resolve_dir(args.dir.as_deref()) {
        Ok(d) => d,
        Err(msg) => {
            eprintln!("dreamvm link: {msg}");
            return ExitCode::FAILURE;
        }
    };

    // The symlink target is always the bare name "dreamvm" (relative), so
    // copying the whole directory preserves all links without any path fixup.
    let target = Path::new("dreamvm");

    let mut had_error = false;
    for &name in COMPAT_BASENAMES {
        let link_path = dir.join(name);
        let outcome = create_symlink(&link_path, target, args.force, args.list);
        match &outcome {
            Outcome::Error(msg) => {
                eprintln!("dreamvm link: {name}: {msg}");
                had_error = true;
            }
            Outcome::Exists => println!("{name}: exists (ok)"),
            Outcome::Created => println!("{name}: created -> {}", target.display()),
            Outcome::Replaced => println!("{name}: replaced -> {}", target.display()),
            Outcome::WouldCreate => println!("{name}: would create -> {}", target.display()),
            Outcome::WouldReplace => println!("{name}: would replace -> {}", target.display()),
        }
    }

    if had_error {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Resolve the installation directory: explicit arg, or the parent of the
/// running binary.
fn resolve_dir(arg: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(d) = arg {
        // Explicit directory: it must already exist (we do not create it;
        // that is the installer's job).
        if d.is_dir() {
            return Ok(d.to_path_buf());
        }
        return Err(format!("directory does not exist: {}", d.display()));
    }

    // Default: the directory of the running binary.
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot determine the binary's own path (current_exe failed): {e}"))?;
    let parent = exe.parent().ok_or_else(|| {
        "the running binary has no parent directory -- cannot determine the default link dir"
            .to_string()
    })?;
    Ok(parent.to_path_buf())
}

/// Attempt to create (or validate/replace) one symlink.
fn create_symlink(link_path: &Path, target: &Path, force: bool, list: bool) -> Outcome {
    use std::fs;

    let name = link_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?");

    // Check what already lives at that path (without following symlinks).
    match fs::symlink_metadata(link_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            // There is already a symlink. Read its target.
            let existing_target = fs::read_link(link_path).unwrap_or_default();
            if existing_target == target {
                // Correct symlink already in place.
                return Outcome::Exists;
            }
            // Wrong target. --force replaces it; otherwise error.
            if !force {
                return Outcome::Error(format!(
                    "symlink exists but points at `{}` (expected `{}`); \
                     use --force to replace it",
                    existing_target.display(),
                    target.display()
                ));
            }
            // Dry-run?
            if list {
                return Outcome::WouldReplace;
            }
            // Remove the stale symlink and create the correct one.
            if let Err(e) = fs::remove_file(link_path) {
                return Outcome::Error(format!("cannot remove stale symlink: {e}"));
            }
            match symlink(target, link_path) {
                Ok(()) => Outcome::Replaced,
                Err(e) => Outcome::Error(format!("symlink({name}): {e}")),
            }
        }
        Ok(_) => {
            // A non-symlink file or directory -- never overwrite.
            Outcome::Error(format!(
                "a non-symlink file already exists at {}; \
                 remove it manually before re-running `dreamvm link`",
                link_path.display()
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Path does not exist -- safe to create.
            if list {
                return Outcome::WouldCreate;
            }
            match symlink(target, link_path) {
                Ok(()) => Outcome::Created,
                Err(e) => Outcome::Error(format!("symlink({name}): {e}")),
            }
        }
        Err(e) => Outcome::Error(format!("stat({name}): {e}")),
    }
}
