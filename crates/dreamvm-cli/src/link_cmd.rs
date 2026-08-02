//! Install the command names understood by DREAM's multi-call executable.
//!
//! Unix installations use relative symbolic links. Other platforms use
//! executable entries with the platform suffix, preferring hard links and
//! falling back to copies. Regular entries carry a content-based ownership
//! record so `--force` can replace a stale DREAM entry without claiming an
//! unrelated file.

#[cfg(any(not(unix), test))]
use sha2::{Digest as _, Sha256};
#[cfg(any(not(unix), test))]
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

/// Every argv[0] basename the main dispatcher handles.
///
/// This list drives runtime dispatch and the entries created by `dreamvm
/// link`. A name added here must also have a dispatch arm in `lib.rs`.
///
/// Ordering: OTP core first, then Erlang tools, then the Elixir family.
pub(crate) use dreamvm_host_runtime::DREAM_COMPAT_COMMANDS as COMPAT_BASENAMES;

#[cfg(test)]
mod tests {
    use super::COMPAT_BASENAMES;

    #[test]
    fn compat_basenames_matches_dispatcher_set() {
        let expected: &[&str] = &[
            "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "run_erl", "to_erl", "elixir",
            "elixirc", "iex", "mix",
        ];
        assert_eq!(
            COMPAT_BASENAMES, expected,
            "COMPAT_BASENAMES diverged from the dispatch match in lib.rs; \
             update the basename list and dispatch match together"
        );
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[test]
    fn entry_path_uses_the_platform_executable_suffix() {
        let directory = std::path::Path::new("commands");
        assert_eq!(
            super::entry_path(directory, "erl"),
            directory.join(format!("erl{}", std::env::consts::EXE_SUFFIX))
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_target_is_relative_to_the_entry_directory() {
        assert_eq!(
            super::relative_symlink_target(
                std::path::Path::new("/opt/dream/bin"),
                std::path::Path::new("/opt/dream/bin/dreamvm"),
            ),
            std::path::Path::new("dreamvm")
        );
        assert_eq!(
            super::relative_symlink_target(
                std::path::Path::new("/home/alice/.local/bin"),
                std::path::Path::new("/srv/dream/dreamvm"),
            ),
            std::path::Path::new("../../../../srv/dream/dreamvm")
        );
    }

    #[test]
    fn regular_entry_is_idempotent_and_replaces_only_owned_stale_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let replacement = tmp.path().join("dreamvm-test-replacement");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream-v1").unwrap();
        let digest_v1 = super::digest_file(&source).unwrap();

        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest_v1, false, false),
            super::Outcome::Created
        ));
        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest_v1, false, false),
            super::Outcome::Exists
        ));

        // Replace the source inode so a hard-linked entry keeps the old bytes.
        std::fs::write(&replacement, b"dream-v2").unwrap();
        std::fs::remove_file(&source).unwrap();
        std::fs::rename(&replacement, &source).unwrap();
        let digest_v2 = super::digest_file(&source).unwrap();
        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest_v2, false, false),
            super::Outcome::Error(_)
        ));
        assert_eq!(std::fs::read(&entry).unwrap(), b"dream-v1");

        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest_v2, true, false),
            super::Outcome::Replaced
        ));
        assert_eq!(std::fs::read(&entry).unwrap(), b"dream-v2");
    }

    #[test]
    fn exact_unowned_entry_is_adopted_and_can_be_upgraded() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let replacement = tmp.path().join("dreamvm-test-replacement");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream-v1").unwrap();
        std::fs::copy(&source, &entry).unwrap();
        let digest_v1 = super::digest_file(&source).unwrap();

        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest_v1, false, true),
            super::Outcome::WouldAdopt
        ));
        assert!(!marker.exists());
        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest_v1, false, false),
            super::Outcome::Adopted
        ));
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            super::owner_record(&digest_v1)
        );

        std::fs::write(&replacement, b"dream-v2").unwrap();
        std::fs::remove_file(&source).unwrap();
        std::fs::rename(&replacement, &source).unwrap();
        let digest_v2 = super::digest_file(&source).unwrap();
        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest_v2, true, false),
            super::Outcome::Replaced
        ));
        assert_eq!(std::fs::read(&entry).unwrap(), b"dream-v2");
    }

    #[test]
    fn exact_entry_with_a_contradictory_owner_record_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream").unwrap();
        std::fs::copy(&source, &entry).unwrap();
        std::fs::write(&marker, super::owner_record("not-the-entry-digest")).unwrap();
        let digest = super::digest_file(&source).unwrap();

        let outcome = super::create_regular_entry(&entry, &marker, &source, &digest, true, false);
        assert!(matches!(outcome, super::Outcome::Error(_)));
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            super::owner_record("not-the-entry-digest")
        );
    }

    #[test]
    fn failed_replacement_restores_the_owned_entry_and_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream-v2").unwrap();
        std::fs::write(&entry, b"dream-v1").unwrap();
        let old_digest = super::digest_file(&entry).unwrap();
        let source_digest = super::digest_file(&source).unwrap();
        std::fs::write(&marker, super::owner_record(&old_digest)).unwrap();

        let error = super::replace_owned_regular_entry_with(
            &entry,
            &marker,
            &source,
            &source_digest,
            &old_digest,
            || Err("injected failure".to_string()),
        )
        .unwrap_err();

        assert!(error.contains("injected failure"), "{error}");
        assert!(error.contains("restored"), "{error}");
        assert_eq!(std::fs::read(&entry).unwrap(), b"dream-v1");
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            super::owner_record(&old_digest)
        );
    }

    #[test]
    fn racing_entry_is_never_overwritten_during_replacement_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream-v2").unwrap();
        std::fs::write(&entry, b"dream-v1").unwrap();
        let old_digest = super::digest_file(&entry).unwrap();
        let source_digest = super::digest_file(&source).unwrap();
        std::fs::write(&marker, super::owner_record(&old_digest)).unwrap();

        let error = super::replace_owned_regular_entry_with(
            &entry,
            &marker,
            &source,
            &source_digest,
            &old_digest,
            || {
                std::fs::write(&entry, b"racing executable").unwrap();
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(std::fs::read(&entry).unwrap(), b"racing executable");
        assert!(error.contains("recovery directory"), "{error}");
        assert!(error.contains("command-entry"), "{error}");
    }

    #[test]
    fn racing_marker_is_preserved_and_old_pair_remains_recoverable() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream-v2").unwrap();
        std::fs::write(&entry, b"dream-v1").unwrap();
        let old_digest = super::digest_file(&entry).unwrap();
        let source_digest = super::digest_file(&source).unwrap();
        std::fs::write(&marker, super::owner_record(&old_digest)).unwrap();

        let error = super::replace_owned_regular_entry_with(
            &entry,
            &marker,
            &source,
            &source_digest,
            &old_digest,
            || {
                std::fs::write(&marker, b"somebody else's marker").unwrap();
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(std::fs::read(&entry).unwrap(), b"dream-v1");
        assert_eq!(std::fs::read(&marker).unwrap(), b"somebody else's marker");
        assert!(error.contains("recovery directory"), "{error}");
        assert!(error.contains("ownership-record"), "{error}");
    }

    #[test]
    fn force_never_replaces_an_unowned_regular_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream").unwrap();
        std::fs::write(&entry, b"somebody else's erl").unwrap();
        let digest = super::digest_file(&source).unwrap();

        let outcome = super::create_regular_entry(&entry, &marker, &source, &digest, true, false);
        assert!(matches!(outcome, super::Outcome::Error(_)));
        assert_eq!(std::fs::read(&entry).unwrap(), b"somebody else's erl");
    }

    #[test]
    fn force_never_replaces_an_entry_with_a_mismatched_owner_record() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream-v2").unwrap();
        std::fs::write(&entry, b"unrelated erl").unwrap();
        std::fs::write(
            &marker,
            super::owner_record(&super::digest_file(&source).unwrap()),
        )
        .unwrap();
        let digest = super::digest_file(&source).unwrap();

        let outcome = super::create_regular_entry(&entry, &marker, &source, &digest, true, false);
        assert!(matches!(outcome, super::Outcome::Error(_)));
        assert_eq!(std::fs::read(&entry).unwrap(), b"unrelated erl");
    }

    #[test]
    fn regular_entry_list_does_not_touch_the_filesystem() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream").unwrap();
        let digest = super::digest_file(&source).unwrap();

        assert!(matches!(
            super::create_regular_entry(&entry, &marker, &source, &digest, false, true),
            super::Outcome::WouldCreate
        ));
        assert!(!entry.exists());
        assert!(!marker.exists());
    }

    #[test]
    fn failed_owner_record_creation_removes_only_the_entry_just_created() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("dreamvm-test-source");
        let entry = tmp.path().join("erl-test-entry");
        let marker = tmp.path().join("erl-test-owner");
        std::fs::write(&source, b"dream").unwrap();
        std::fs::write(&marker, b"racing owner record").unwrap();
        let digest = super::digest_file(&source).unwrap();

        let outcome = super::create_regular_entry(&entry, &marker, &source, &digest, false, false);

        assert!(matches!(outcome, super::Outcome::Error(_)));
        assert!(!entry.exists());
        assert_eq!(std::fs::read(&marker).unwrap(), b"racing owner record");
    }

    #[test]
    fn hard_link_failure_falls_back_to_a_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        std::fs::write(&source, b"portable entry").unwrap();

        super::hard_link_or_copy_with(&source, &destination, |_, _| {
            Err(std::io::Error::other("hard links unavailable"))
        })
        .unwrap();

        assert_eq!(std::fs::read(destination).unwrap(), b"portable entry");
    }

    #[test]
    fn copy_fallback_never_overwrites_a_racing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        std::fs::write(&source, b"DREAM").unwrap();
        std::fs::write(&destination, b"not ours").unwrap();

        let error = super::hard_link_or_copy_with(&source, &destination, |_, _| {
            Err(std::io::Error::other("destination appeared"))
        })
        .unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(destination).unwrap(), b"not ours");
    }
}

/// Arguments for the `link` subcommand.
#[derive(Args, Debug)]
pub(crate) struct LinkArgs {
    /// Directory in which to create the command entries.
    ///
    /// Defaults to the directory of the running executable
    /// (`std::env::current_exe()` parent).
    #[arg(value_name = "DIR")]
    pub dir: Option<PathBuf>,

    /// Replace stale entries previously created by DREAM.
    ///
    /// Unowned files are never replaced.
    #[arg(long)]
    pub force: bool,

    /// Print what would be created without touching the filesystem (dry-run).
    #[arg(long)]
    pub list: bool,
}

/// Outcome for one command entry.
#[derive(Debug)]
enum Outcome {
    /// A correct entry is already in place.
    Exists,
    /// Created a new entry.
    Created,
    /// Adopted an exact existing entry by recording DREAM ownership.
    #[cfg(any(not(unix), test))]
    Adopted,
    /// Replaced a stale entry (requires --force).
    Replaced,
    /// Would create (dry-run / --list mode).
    WouldCreate,
    /// Would adopt an exact existing entry (dry-run / --list mode).
    #[cfg(any(not(unix), test))]
    WouldAdopt,
    /// Would replace (dry-run / --list mode).
    WouldReplace,
    /// Error; details in the message string.
    Error(String),
}

/// Run the `link` subcommand.
pub(crate) fn run(args: &LinkArgs) -> ExitCode {
    let dir = match resolve_dir(args.dir.as_deref()) {
        Ok(d) => d,
        Err(msg) => {
            eprintln!("dreamvm link: {msg}");
            return ExitCode::FAILURE;
        }
    };

    let executable = match std::env::current_exe().and_then(|path| path.canonicalize()) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("dreamvm link: cannot resolve the current executable: {error}");
            return ExitCode::FAILURE;
        }
    };

    #[cfg(unix)]
    let target = relative_symlink_target(&dir, &executable);
    #[cfg(not(unix))]
    let target = executable.clone();

    #[cfg(not(unix))]
    let source_digest = match digest_file(&executable) {
        Ok(digest) => digest,
        Err(error) => {
            eprintln!(
                "dreamvm link: cannot read the current executable {}: {error}",
                executable.display()
            );
            return ExitCode::FAILURE;
        }
    };

    let mut had_error = false;
    for &name in COMPAT_BASENAMES {
        let path = entry_path(&dir, name);
        #[cfg(unix)]
        let outcome = create_symlink(&path, &target, args.force, args.list);
        #[cfg(not(unix))]
        let outcome = create_regular_entry(
            &path,
            &owner_marker_path(&dir, name),
            &executable,
            &source_digest,
            args.force,
            args.list,
        );
        match &outcome {
            Outcome::Error(msg) => {
                eprintln!("dreamvm link: {name}: {msg}");
                had_error = true;
            }
            Outcome::Exists => println!("{name}: exists (ok)"),
            Outcome::Created => println!("{name}: created -> {}", target.display()),
            #[cfg(any(not(unix), test))]
            Outcome::Adopted => println!("{name}: adopted existing DREAM executable"),
            Outcome::Replaced => println!("{name}: replaced -> {}", target.display()),
            Outcome::WouldCreate => println!("{name}: would create -> {}", target.display()),
            #[cfg(any(not(unix), test))]
            Outcome::WouldAdopt => println!("{name}: would adopt existing DREAM executable"),
            Outcome::WouldReplace => println!("{name}: would replace -> {}", target.display()),
        }
    }

    if had_error {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn entry_path(directory: &Path, name: &str) -> PathBuf {
    directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

#[cfg(unix)]
fn relative_symlink_target(directory: &Path, executable: &Path) -> PathBuf {
    let mut directory_components = directory.components().peekable();
    let mut executable_components = executable.components().peekable();
    while directory_components.peek() == executable_components.peek() {
        directory_components.next();
        executable_components.next();
    }

    let mut target = PathBuf::new();
    for _ in directory_components {
        target.push("..");
    }
    for component in executable_components {
        target.push(component.as_os_str());
    }
    target
}

#[cfg(not(unix))]
fn owner_marker_path(directory: &Path, name: &str) -> PathBuf {
    directory.join(format!(".dreamvm-link-{name}.owner"))
}

/// Resolve the installation directory: explicit arg, or the parent of the
/// running binary.
fn resolve_dir(arg: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(d) = arg {
        // Explicit directory: it must already exist (we do not create it;
        // that is the installer's job).
        if d.is_dir() {
            return d
                .canonicalize()
                .map_err(|error| format!("cannot resolve {}: {error}", d.display()));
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
    parent
        .canonicalize()
        .map_err(|error| format!("cannot resolve {}: {error}", parent.display()))
}

/// Attempt to create, validate, or replace one Unix symlink.
#[cfg(unix)]
fn create_symlink(link_path: &Path, target: &Path, force: bool, list: bool) -> Outcome {
    use std::fs;
    use std::os::unix::fs::symlink;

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

#[cfg(any(not(unix), test))]
const OWNER_RECORD_HEADER: &str = "dreamvm-link-v1";

#[cfg(any(not(unix), test))]
fn create_regular_entry(
    entry_path: &Path,
    marker_path: &Path,
    source: &Path,
    source_digest: &str,
    force: bool,
    list: bool,
) -> Outcome {
    let metadata = match std::fs::symlink_metadata(entry_path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Outcome::Error(format!("cannot inspect the entry: {error}")),
    };

    let Some(metadata) = metadata else {
        match std::fs::symlink_metadata(marker_path) {
            Ok(_) => {
                return Outcome::Error(format!(
                    "ownership record {} exists without its command entry; remove it manually",
                    marker_path.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Outcome::Error(format!(
                    "cannot inspect ownership record {}: {error}",
                    marker_path.display()
                ));
            }
        }
        if list {
            return Outcome::WouldCreate;
        }
        if let Err(error) = hard_link_or_copy(source, entry_path) {
            return Outcome::Error(format!("cannot create the executable entry: {error}"));
        }
        if let Err(error) = create_owner_marker(marker_path, source_digest) {
            return Outcome::Error(cleanup_created_entry(
                entry_path,
                source_digest,
                &format!("cannot record DREAM ownership: {error}"),
            ));
        }
        return Outcome::Created;
    };

    if !metadata.file_type().is_file() {
        return Outcome::Error(format!(
            "a non-regular entry already exists at {}; remove it manually",
            entry_path.display()
        ));
    }

    let entry_digest = match digest_file(entry_path) {
        Ok(digest) => digest,
        Err(error) => {
            return Outcome::Error(format!("cannot read the existing entry: {error}"));
        }
    };
    if entry_digest == source_digest {
        return match owner_marker_matches(marker_path, &entry_digest) {
            Ok(true) => Outcome::Exists,
            Ok(false) => {
                if marker_path.exists() {
                    return Outcome::Error(format!(
                        "ownership record {} does not match the command entry; remove it manually",
                        marker_path.display()
                    ));
                }
                if list {
                    return Outcome::WouldAdopt;
                }
                match adopt_regular_entry(entry_path, marker_path, source_digest) {
                    Ok(()) => Outcome::Adopted,
                    Err(error) => Outcome::Error(format!(
                        "cannot record ownership of the existing DREAM executable: {error}"
                    )),
                }
            }
            Err(error) => Outcome::Error(error),
        };
    }

    let owned = match owner_marker_matches(marker_path, &entry_digest) {
        Ok(owned) => owned,
        Err(error) => return Outcome::Error(error),
    };
    if !owned {
        return Outcome::Error(format!(
            "an entry already exists at {}, but DREAM cannot establish ownership; remove it manually",
            entry_path.display()
        ));
    }
    if !force {
        return Outcome::Error("a stale DREAM entry exists; use --force to replace it".to_string());
    }
    if list {
        return Outcome::WouldReplace;
    }

    if let Err(error) = replace_owned_regular_entry(
        entry_path,
        marker_path,
        source,
        source_digest,
        &entry_digest,
    ) {
        return Outcome::Error(format!("cannot replace the stale DREAM entry: {error}"));
    }
    Outcome::Replaced
}

#[cfg(any(not(unix), test))]
fn digest_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(any(not(unix), test))]
fn owner_record(digest: &str) -> String {
    format!("{OWNER_RECORD_HEADER}\n{digest}\n")
}

#[cfg(any(not(unix), test))]
fn create_owner_marker(path: &Path, digest: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(owner_record(digest).as_bytes())
}

#[cfg(any(not(unix), test))]
fn adopt_regular_entry(entry_path: &Path, marker_path: &Path, digest: &str) -> Result<(), String> {
    create_owner_marker(marker_path, digest)
        .map_err(|error| format!("cannot create {}: {error}", marker_path.display()))?;

    match digest_file(entry_path) {
        Ok(actual) if actual == digest => Ok(()),
        Ok(_) => withdraw_owner_marker(marker_path, digest, "the command entry changed"),
        Err(error) => withdraw_owner_marker(
            marker_path,
            digest,
            &format!("cannot verify the command entry: {error}"),
        ),
    }
}

#[cfg(any(not(unix), test))]
fn owner_marker_matches(path: &Path, digest: &str) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(format!(
                "ownership record {} is not a regular file; refusing to replace the command entry",
                path.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "cannot inspect ownership record {}: {error}",
                path.display()
            ));
        }
    }
    let record = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read ownership record {}: {error}", path.display()))?;
    Ok(record == owner_record(digest))
}

#[cfg(any(not(unix), test))]
fn withdraw_owner_marker(path: &Path, digest: &str, reason: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let recovery = tempfile::Builder::new()
        .prefix(".dreamvm-link-recovery-")
        .tempdir_in(parent)
        .map_err(|error| format!("{reason}; cannot create a recovery directory: {error}"))?;
    let withdrawn = recovery.path().join("ownership-record");
    std::fs::rename(path, &withdrawn)
        .map_err(|error| format!("{reason}; cannot withdraw the ownership record: {error}"))?;

    let expected_record = owner_record(digest);
    let record = std::fs::read_to_string(&withdrawn);
    if matches!(record.as_deref(), Ok(actual) if actual == expected_record) {
        return Err(format!("{reason}; the new ownership record was removed"));
    }

    match copy_new(&withdrawn, path) {
        Ok(()) => Err(format!(
            "{reason}; a concurrently replaced ownership record was preserved"
        )),
        Err(error) => {
            let recovery_path = recovery.keep();
            Err(format!(
                "{reason}; could not restore a concurrently replaced ownership record ({error}); \
                 it remains in recovery directory {}",
                recovery_path.display()
            ))
        }
    }
}

#[cfg(any(not(unix), test))]
fn cleanup_created_entry(path: &Path, digest: &str, reason: &str) -> String {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let recovery = match tempfile::Builder::new()
        .prefix(".dreamvm-link-recovery-")
        .tempdir_in(parent)
    {
        Ok(recovery) => recovery,
        Err(error) => {
            return format!(
                "{reason}; cannot create a recovery directory, so the incomplete entry was left untouched: {error}"
            );
        }
    };
    let withdrawn = recovery.path().join("incomplete-command-entry");
    if let Err(error) = std::fs::rename(path, &withdrawn) {
        return format!("{reason}; cannot move the incomplete entry aside: {error}");
    }

    match digest_file(&withdrawn) {
        Ok(actual) if actual == digest => reason.to_string(),
        Ok(_) => match hard_link_or_copy(&withdrawn, path) {
            Ok(()) => format!("{reason}; a concurrently replaced command entry was preserved"),
            Err(error) => {
                let recovery_path = recovery.keep();
                format!(
                    "{reason}; a concurrently replaced command entry could not be restored ({error}); \
                     it remains at {}",
                    recovery_path.join("incomplete-command-entry").display()
                )
            }
        },
        Err(error) => {
            let recovery_path = recovery.keep();
            format!(
                "{reason}; the incomplete entry could not be verified ({error}); it remains at {}",
                recovery_path.join("incomplete-command-entry").display()
            )
        }
    }
}

#[cfg(any(not(unix), test))]
fn replace_owned_regular_entry(
    entry_path: &Path,
    marker_path: &Path,
    source: &Path,
    source_digest: &str,
    old_digest: &str,
) -> Result<(), String> {
    replace_owned_regular_entry_with(
        entry_path,
        marker_path,
        source,
        source_digest,
        old_digest,
        || Ok(()),
    )
}

#[cfg(any(not(unix), test))]
fn replace_owned_regular_entry_with(
    entry_path: &Path,
    marker_path: &Path,
    source: &Path,
    source_digest: &str,
    old_digest: &str,
    after_backup: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let parent = entry_path.parent().unwrap_or_else(|| Path::new("."));
    let recovery = tempfile::Builder::new()
        .prefix(".dreamvm-link-recovery-")
        .tempdir_in(parent)
        .map_err(|error| format!("cannot create a recovery directory: {error}"))?;
    let entry_backup = recovery.path().join("command-entry");
    let marker_backup = recovery.path().join("ownership-record");

    std::fs::rename(entry_path, &entry_backup)
        .map_err(|error| format!("cannot move the old command entry aside: {error}"))?;
    let mut marker_backed_up = false;
    let mut new_entry_created = false;
    let mut new_entry_digest = None;

    let result = (|| {
        let moved_digest = digest_file(&entry_backup)
            .map_err(|error| format!("cannot verify the moved command entry: {error}"))?;
        if moved_digest != old_digest {
            return Err("the command entry changed while replacement began".to_string());
        }

        std::fs::rename(marker_path, &marker_backup)
            .map_err(|error| format!("cannot move the ownership record aside: {error}"))?;
        marker_backed_up = true;
        let moved_record = std::fs::read_to_string(&marker_backup)
            .map_err(|error| format!("cannot verify the moved ownership record: {error}"))?;
        if moved_record != owner_record(old_digest) {
            return Err("the ownership record changed while replacement began".to_string());
        }

        after_backup()?;
        hard_link_or_copy(source, entry_path)
            .map_err(|error| format!("cannot install the new command entry: {error}"))?;
        new_entry_created = true;
        let installed_digest = digest_file(entry_path)
            .map_err(|error| format!("cannot verify the new command entry: {error}"))?;
        new_entry_digest = Some(installed_digest.clone());
        if installed_digest != source_digest {
            return Err(
                "the source executable changed while replacement was in progress".to_string(),
            );
        }
        create_owner_marker(marker_path, source_digest)
            .map_err(|error| format!("cannot create the new ownership record: {error}"))?;
        Ok(())
    })();

    match result {
        Ok(()) => Ok(()),
        Err(cause) => Err(rollback_regular_replacement(
            recovery,
            ReplacementRollback {
                entry_path,
                marker_path,
                entry_backup: &entry_backup,
                marker_backup: &marker_backup,
                new_entry_digest: new_entry_digest.as_deref(),
                marker_backed_up,
                new_entry_created,
            },
            &cause,
        )),
    }
}

#[cfg(any(not(unix), test))]
struct ReplacementRollback<'a> {
    entry_path: &'a Path,
    marker_path: &'a Path,
    entry_backup: &'a Path,
    marker_backup: &'a Path,
    new_entry_digest: Option<&'a str>,
    marker_backed_up: bool,
    new_entry_created: bool,
}

#[cfg(any(not(unix), test))]
fn rollback_regular_replacement(
    recovery: tempfile::TempDir,
    rollback: ReplacementRollback<'_>,
    cause: &str,
) -> String {
    let mut problems = Vec::new();

    if rollback.new_entry_created {
        let quarantined = recovery.path().join("incomplete-new-entry");
        match std::fs::rename(rollback.entry_path, &quarantined) {
            Ok(()) => match (digest_file(&quarantined), rollback.new_entry_digest) {
                (Ok(actual), Some(expected)) if actual == expected => {}
                (Ok(_), Some(_)) => match hard_link_or_copy(&quarantined, rollback.entry_path) {
                    Ok(()) => problems.push(
                        "the command entry changed concurrently; the racing entry was restored"
                            .to_string(),
                    ),
                    Err(error) => problems.push(format!(
                        "the command entry changed concurrently and could not be restored: {error}"
                    )),
                },
                (Err(error), _) => problems.push(format!(
                    "cannot verify the incomplete new command entry: {error}"
                )),
                (Ok(_), None) => problems.push(
                    "the incomplete new command entry could not be identified and was preserved"
                        .to_string(),
                ),
            },
            Err(error) => problems.push(format!(
                "cannot move the incomplete new command entry aside: {error}"
            )),
        }
    }

    if rollback.marker_backed_up {
        match copy_new(rollback.marker_backup, rollback.marker_path) {
            Ok(()) => {}
            Err(error) => problems.push(format!("cannot restore the ownership record: {error}")),
        }
    }
    match hard_link_or_copy(rollback.entry_backup, rollback.entry_path) {
        Ok(()) => {}
        Err(error) => problems.push(format!("cannot restore the command entry: {error}")),
    }

    if problems.is_empty() {
        return format!("{cause}; the original entry and ownership record were restored");
    }

    let recovery_path = recovery.keep();
    format!(
        "{cause}; {}; command-entry and ownership-record backups that could not be restored remain in recovery directory {}",
        problems.join("; "),
        recovery_path.display()
    )
}

#[cfg(any(not(unix), test))]
fn hard_link_or_copy(source: &Path, destination: &Path) -> std::io::Result<()> {
    hard_link_or_copy_with(source, destination, |source, destination| {
        std::fs::hard_link(source, destination)
    })
}

#[cfg(any(not(unix), test))]
fn hard_link_or_copy_with(
    source: &Path,
    destination: &Path,
    hard_link: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    match hard_link(source, destination) {
        Ok(()) => Ok(()),
        Err(_) => copy_new(source, destination),
    }
}

#[cfg(any(not(unix), test))]
fn copy_new(source: &Path, destination: &Path) -> std::io::Result<()> {
    let mut source_file = std::fs::File::open(source)?;
    let source_permissions = source_file.metadata()?.permissions();
    let mut destination_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    if let Err(error) = std::io::copy(&mut source_file, &mut destination_file)
        .and_then(|_| std::fs::set_permissions(destination, source_permissions))
    {
        drop(destination_file);
        let _ = std::fs::remove_file(destination);
        return Err(error);
    }
    Ok(())
}
