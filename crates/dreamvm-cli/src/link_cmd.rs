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
            "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "elixir", "elixirc", "iex",
            "mix",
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
    /// Defaults to the directory of the running `dreamvm` binary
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
    /// Replaced a stale entry (requires --force).
    Replaced,
    /// Would create (dry-run / --list mode).
    WouldCreate,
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
            let cleanup = std::fs::remove_file(entry_path);
            return Outcome::Error(match cleanup {
                Ok(()) => format!("cannot record DREAM ownership: {error}"),
                Err(cleanup) => format!(
                    "cannot record DREAM ownership ({error}) or remove the incomplete entry ({cleanup})"
                ),
            });
        }
        return Outcome::Created;
    };

    if metadata.file_type().is_dir() {
        return Outcome::Error(format!(
            "a directory already exists at {}; remove it manually",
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
        return Outcome::Exists;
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

    if let Err(error) = replace_with_copy(source, entry_path) {
        return Outcome::Error(format!("cannot replace the stale DREAM entry: {error}"));
    }
    if let Err(error) = replace_owner_marker(marker_path, source_digest) {
        return Outcome::Error(format!(
            "replaced the command entry but could not update its ownership record: {error}"
        ));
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
    if let Err(error) = file.write_all(owner_record(digest).as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

#[cfg(any(not(unix), test))]
fn replace_owner_marker(path: &Path, digest: &str) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut replacement = tempfile::NamedTempFile::new_in(parent)?;
    replacement.write_all(owner_record(digest).as_bytes())?;
    replacement
        .persist(path)
        .map(|_| ())
        .map_err(|error| error.error)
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
fn replace_with_copy(source: &Path, destination: &Path) -> std::io::Result<()> {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let replacement = tempfile::NamedTempFile::new_in(parent)?;
    std::fs::copy(source, replacement.path())?;
    replacement
        .persist(destination)
        .map(|_| ())
        .map_err(|error| error.error)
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
