//! cgroup v2 memory limit detection.
//!
//! At daemon boot, DREAM reads the container's cgroup v2 `memory.max` limit
//! and uses it to scale advisory defaults for resource caps (max processes,
//! atom-table size). Without this, a 256 MiB pod would inherit the full
//! OTP defaults (1 048 576 processes, 1 048 576 atoms) and be OOM-killed
//! silently under load.
//!
//! OTP 26+ does the same: its `erl_misc_utils` reads `/proc/self/cgroup` and
//! the corresponding `memory.max` interface to cap the default `+P` and
//! related limits under container memory constraints.
//!
//! ## Path resolution (cgroup v2)
//!
//! 1. Read `/proc/self/cgroup`. The format for cgroup v2 is a single line:
//!    `0::<relative-path>` (e.g. `0::/system.slice/myapp.service`).
//! 2. The absolute memory controller path is
//!    `/sys/fs/cgroup/<relative-path>/memory.max`.
//!    For the root cgroup (`0::/`) this simplifies to `/sys/fs/cgroup/memory.max`.
//! 3. Read the file; parse:
//!    - `"max"` -> no limit.
//!    - A decimal integer -> limit in bytes.
//!
//! The function never fails or panics: any I/O error or parse failure returns
//! `None` (no limit), matching OTP's policy of degrading gracefully when the
//! cgroup interface is unavailable (non-Linux host, bare-metal without
//! a memory controller, read-denied in a hardened container, etc.).
//!
//! ## Advisory scaling
//!
//! | Memory limit  | max_processes cap | atom_table_size cap |
//! |---------------|-------------------|---------------------|
//! | < 64 MiB      |  16 384 (2^14)    |  131 072 (2^17)     |
//! | < 256 MiB     |  65 536 (2^16)    |  262 144 (2^18)     |
//! | < 1 GiB       | 262 144 (2^18)    |  524 288 (2^19)     |
//! | >= 1 GiB / no limit | OTP defaults (1 048 576 each) |     |
//!
//! These are *advisory caps*: explicit `+P` / `+t` flags and `dream.toml`
//! knobs always win. The cgroup detection only lowers the *built-in default*
//! so an operator who does not supply any knobs gets a memory-aware default
//! instead of the bare OTP default that would OOM-kill the pod.

use std::path::{Path, PathBuf};

/// The discovered cgroup v2 memory limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryLimit {
    /// The kernel reports no memory limit (the literal `"max"` in `memory.max`).
    Unlimited,
    /// A hard limit in bytes.
    Bytes(u64),
}

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// Read the cgroup v2 memory limit for the current process.
///
/// Returns `None` if detection fails for any reason (non-Linux, no cgroup v2
/// controller, read-denied in a hardened container). Callers must treat `None`
/// as "no limit discovered" and apply OTP defaults.
pub fn read_memory_limit() -> Option<MemoryLimit> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let (directory, mount) = cgroup_location(&cgroup, &mountinfo)?;
    read_memory_limit_at(&directory, &mount)
}

/// Read every visible ancestor, stopping at the cgroup mount boundary.
fn read_memory_limit_at(directory: &Path, mount: &Path) -> Option<MemoryLimit> {
    if !directory.starts_with(mount) {
        return None;
    }
    let mut limit = None;
    for ancestor in directory.ancestors() {
        // The hierarchy root has no memory.max. Unavailable interfaces do
        // not discard finite limits discovered elsewhere in the hierarchy.
        if let Ok(text) = std::fs::read_to_string(ancestor.join("memory.max")) {
            match parse_memory_max(text.trim()) {
                Some(MemoryLimit::Bytes(bytes)) => {
                    let bytes = match limit {
                        Some(MemoryLimit::Bytes(previous)) => bytes.min(previous),
                        _ => bytes,
                    };
                    limit = Some(MemoryLimit::Bytes(bytes));
                }
                Some(MemoryLimit::Unlimited) if limit.is_none() => {
                    limit = Some(MemoryLimit::Unlimited);
                }
                _ => {}
            }
        }
        if ancestor == mount {
            break;
        }
    }
    limit
}

/// Resolve membership against a visible cgroup2 mount, including bind mounts
/// rooted below the hierarchy root. Prefer the widest visible ancestor tree.
fn cgroup_location(cgroup: &str, mountinfo: &str) -> Option<(PathBuf, PathBuf)> {
    let path = Path::new(cgroup.lines().find_map(|line| line.strip_prefix("0::"))?);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    mountinfo
        .lines()
        .filter_map(|line| {
            let (fields, filesystem) = line.split_once(" - ")?;
            if filesystem.split_whitespace().next()? != "cgroup2" {
                return None;
            }
            let mut fields = fields.split_whitespace();
            let root = mountinfo_path(fields.nth(3)?);
            let mount = mountinfo_path(fields.next()?);
            if !root.is_absolute() || !mount.is_absolute() {
                return None;
            }
            let relative = path.strip_prefix(&root).ok()?;
            Some((root.components().count(), mount.join(relative), mount))
        })
        .min_by_key(|(depth, _, _)| *depth)
        .map(|(_, directory, mount)| (directory, mount))
}

fn mountinfo_path(field: &str) -> PathBuf {
    // proc mountinfo escapes whitespace and backslashes in path fields.
    PathBuf::from(
        field
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\"),
    )
}

/// Parse the content of a `memory.max` file.
///
/// Returns:
/// - `Some(MemoryLimit::Unlimited)` for the literal `"max"`.
/// - `Some(MemoryLimit::Bytes(n))` for a valid non-negative integer.
/// - `None` for an empty or unparseable value.
fn parse_memory_max(text: &str) -> Option<MemoryLimit> {
    if text.is_empty() {
        return None;
    }
    if text == "max" {
        return Some(MemoryLimit::Unlimited);
    }
    text.parse::<u64>().ok().map(MemoryLimit::Bytes)
}

/// Compute the advisory default max-process count given the discovered memory
/// limit. Returns the OTP default (`1 048 576`) when no limit is detected or
/// the limit is large enough that it does not constrain the default.
///
/// This is the same scaling OTP 26+ applies in `erl_misc_utils.c` for `+P`.
/// The explicit `+P N` flag always overrides this value.
pub fn advisory_max_processes(limit: Option<MemoryLimit>) -> u32 {
    match limit {
        None | Some(MemoryLimit::Unlimited) => 1_048_576,
        Some(MemoryLimit::Bytes(b)) if b < 64 * MIB => 16_384,
        Some(MemoryLimit::Bytes(b)) if b < 256 * MIB => 65_536,
        Some(MemoryLimit::Bytes(b)) if b < GIB => 262_144,
        Some(MemoryLimit::Bytes(_)) => 1_048_576,
    }
}

/// Compute the advisory default atom-table size given the discovered memory
/// limit. Returns the OTP default (`1 048 576`) when no limit is detected or
/// the limit is large enough.
pub fn advisory_atom_table_size(limit: Option<MemoryLimit>) -> u64 {
    match limit {
        None | Some(MemoryLimit::Unlimited) => 1_048_576,
        Some(MemoryLimit::Bytes(b)) if b < 64 * MIB => 131_072,
        Some(MemoryLimit::Bytes(b)) if b < 256 * MIB => 262_144,
        Some(MemoryLimit::Bytes(b)) if b < GIB => 524_288,
        Some(MemoryLimit::Bytes(_)) => 1_048_576,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_limit_constrains_unlimited_or_larger_child() {
        let tree = tempfile::tempdir().unwrap();
        let mount = tree.path().join("cgroup");
        let parent = mount.join("service");
        let child = parent.join("worker");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(parent.join("memory.max"), "134217728\n").unwrap();
        // The real cgroup hierarchy root has no memory.max.
        for child_limit in ["max", "268435456"] {
            std::fs::write(child.join("memory.max"), child_limit).unwrap();
            let limit = read_memory_limit_at(&child, &mount);
            assert_eq!(limit, Some(MemoryLimit::Bytes(128 * MIB)));
            assert_eq!(advisory_max_processes(limit), 65_536);
            assert_eq!(advisory_atom_table_size(limit), 262_144);
        }
    }

    // -- parse_memory_max tests -----------------------------------------------

    #[test]
    fn max_literal_is_unlimited() {
        assert_eq!(parse_memory_max("max"), Some(MemoryLimit::Unlimited));
    }

    #[test]
    fn numeric_bytes_parse() {
        assert_eq!(
            parse_memory_max("268435456"),
            Some(MemoryLimit::Bytes(268_435_456))
        );
    }

    #[test]
    fn zero_bytes_parse() {
        // Zero is a valid (if unusual) limit.
        assert_eq!(parse_memory_max("0"), Some(MemoryLimit::Bytes(0)));
    }

    #[test]
    fn empty_string_returns_none() {
        assert_eq!(parse_memory_max(""), None);
    }

    #[test]
    fn garbage_returns_none() {
        assert_eq!(parse_memory_max("not-a-number"), None);
        assert_eq!(parse_memory_max("-1"), None);
    }

    // -- advisory_max_processes tests -----------------------------------------

    #[test]
    fn no_limit_gives_otp_default() {
        assert_eq!(advisory_max_processes(None), 1_048_576);
        assert_eq!(
            advisory_max_processes(Some(MemoryLimit::Unlimited)),
            1_048_576
        );
    }

    #[test]
    fn small_pod_gets_lower_default() {
        // 128 MiB pod
        let limit = Some(MemoryLimit::Bytes(128 * 1024 * 1024));
        assert_eq!(advisory_max_processes(limit), 65_536);
    }

    #[test]
    fn very_small_pod_gets_minimum_default() {
        // 32 MiB pod
        let limit = Some(MemoryLimit::Bytes(32 * 1024 * 1024));
        assert_eq!(advisory_max_processes(limit), 16_384);
    }

    #[test]
    fn medium_pod_gets_medium_default() {
        // 512 MiB pod
        let limit = Some(MemoryLimit::Bytes(512 * 1024 * 1024));
        assert_eq!(advisory_max_processes(limit), 262_144);
    }

    #[test]
    fn large_pod_gives_otp_default() {
        // 2 GiB pod
        let limit = Some(MemoryLimit::Bytes(2 * 1024 * 1024 * 1024));
        assert_eq!(advisory_max_processes(limit), 1_048_576);
    }

    // -- advisory_atom_table_size tests --------------------------------------

    #[test]
    fn no_limit_gives_otp_default_atom() {
        assert_eq!(advisory_atom_table_size(None), 1_048_576);
        assert_eq!(
            advisory_atom_table_size(Some(MemoryLimit::Unlimited)),
            1_048_576
        );
    }

    #[test]
    fn small_pod_atom_table_is_scaled() {
        let limit = Some(MemoryLimit::Bytes(128 * 1024 * 1024));
        assert_eq!(advisory_atom_table_size(limit), 262_144);
    }

    #[test]
    fn very_small_pod_atom_table_minimum() {
        let limit = Some(MemoryLimit::Bytes(32 * 1024 * 1024));
        assert_eq!(advisory_atom_table_size(limit), 131_072);
    }

    // Exercise the same membership/mount parser used by read_memory_limit.
    const MOUNTINFO: &str = "47 45 0:29 / /sys/fs/cgroup rw - cgroup2 cgroup2 rw\n";

    #[test]
    fn membership_resolves_root_nested_and_mixed_hierarchies() {
        for (text, relative) in [
            ("0::/\n", ""),
            (
                "0::/system.slice/myapp.service\n",
                "system.slice/myapp.service",
            ),
            (
                "0::/kubepods/burstable/pod123/containerabc\n",
                "kubepods/burstable/pod123/containerabc",
            ),
            ("11:memory:/docker/abc\n0::/\n", ""),
        ] {
            assert_eq!(
                cgroup_location(text, MOUNTINFO),
                Some((
                    Path::new("/sys/fs/cgroup").join(relative),
                    PathBuf::from("/sys/fs/cgroup")
                ))
            );
        }
        assert_eq!(cgroup_location("11:memory:/docker/abc\n", MOUNTINFO), None);
        assert_eq!(cgroup_location("0::/../outside\n", MOUNTINFO), None);
        assert_eq!(cgroup_location("0::/\n", ""), None);
    }

    #[test]
    fn subtree_mount_maps_membership_and_decodes_path_escapes() {
        let mounts = "47 45 0:29 /service /custom\\040mount rw - cgroup2 cgroup2 rw\n";
        assert_eq!(
            cgroup_location("0::/service/worker\n", mounts),
            Some((
                PathBuf::from("/custom mount/worker"),
                PathBuf::from("/custom mount")
            ))
        );
        assert_eq!(cgroup_location("0::/other/worker\n", mounts), None);
        // A full mount exposes more ancestors than a subtree bind mount.
        assert_eq!(
            cgroup_location("0::/service/worker\n", &format!("{mounts}{MOUNTINFO}")),
            Some((
                PathBuf::from("/sys/fs/cgroup/service/worker"),
                PathBuf::from("/sys/fs/cgroup")
            ))
        );
    }

    #[test]
    fn ancestor_scan_stops_at_mount_and_keeps_smallest_limit() {
        let tree = tempfile::tempdir().unwrap();
        let mount = tree.path().join("mount");
        let child = mount.join("worker");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(tree.path().join("memory.max"), "1").unwrap();
        std::fs::write(mount.join("memory.max"), "268435456").unwrap();
        std::fs::write(child.join("memory.max"), "67108864").unwrap();
        assert_eq!(
            read_memory_limit_at(&child, &mount),
            Some(MemoryLimit::Bytes(64 * MIB))
        );
        std::fs::write(child.join("memory.max"), "max").unwrap();
        std::fs::write(mount.join("memory.max"), "max").unwrap();
        assert_eq!(
            read_memory_limit_at(&child, &mount),
            Some(MemoryLimit::Unlimited)
        );
        std::fs::remove_file(child.join("memory.max")).unwrap();
        std::fs::write(mount.join("memory.max"), "invalid").unwrap();
        assert_eq!(read_memory_limit_at(&child, &mount), None);
    }
}
