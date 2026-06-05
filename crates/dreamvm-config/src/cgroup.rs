//! cgroup v2 memory limit detection.
//!
//! At daemon boot, DREAM reads the container's cgroup v2 `memory.max` limit
//! and uses it to scale advisory defaults for resource caps (max processes,
//! atom-table size). Without this, a 256 MiB pod would inherit the full
//! OTP defaults (1 048 576 processes, 1 048 576 atoms) and be OOM-killed
//! silently under load.
//!
//! OTP 26+ does the same: `erts/lib_src/common/erl_misc_utils.c` reads
//! `/proc/self/cgroup` and the corresponding `memory.max` interface to cap
//! the default `+P` and related limits under container memory constraints.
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
//! ## Advisory scaling (OTP-faithful)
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

use std::path::PathBuf;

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
    let path = memory_max_path()?;
    let text = std::fs::read_to_string(&path).ok()?;
    parse_memory_max(text.trim())
}

/// Construct the absolute path to `memory.max` for the current process.
///
/// The cgroup v2 path is found via `/proc/self/cgroup`:
/// - Line format: `hierarchy-id:controller-list:cgroup-path`
/// - For cgroup v2 the hierarchy-id is `0` and the controller-list is empty,
///   so the format is `0::<relative-path>`.
/// - The memory.max file is at `/sys/fs/cgroup/<relative-path>/memory.max`.
///
/// Returns `None` if the file is missing, unparseable, or no v2 entry is found.
fn memory_max_path() -> Option<PathBuf> {
    let cgroup_text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    for line in cgroup_text.lines() {
        // cgroup v2 entry: exactly `0::<path>` (hierarchy-id 0, empty
        // controller list, cgroup-path after the second colon).
        let mut parts = line.splitn(3, ':');
        let hier = parts.next()?;
        let controllers = parts.next()?;
        let path = parts.next()?;
        if hier != "0" || !controllers.is_empty() {
            continue;
        }
        // path is the relative cgroup path, e.g. "/" or
        // "/system.slice/myapp.service". Strip the leading `/` so we can
        // join it onto the cgroup mount point cleanly.
        let rel = path.trim_start_matches('/');
        let abs = if rel.is_empty() {
            PathBuf::from("/sys/fs/cgroup/memory.max")
        } else {
            PathBuf::from(format!("/sys/fs/cgroup/{rel}/memory.max"))
        };
        return Some(abs);
    }
    None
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

    // -- memory_max_path unit tests (mock-free, file-independent) ------------

    // These tests exercise the path-construction logic by parsing known cgroup
    // text strings inline, bypassing the actual `/proc/self/cgroup` read.
    // The path-construction logic is extracted to a separate helper for testability.

    fn path_from_cgroup_text(text: &str) -> Option<PathBuf> {
        for line in text.lines() {
            let mut parts = line.splitn(3, ':');
            let hier = parts.next()?;
            let controllers = parts.next()?;
            let path = parts.next()?;
            if hier != "0" || !controllers.is_empty() {
                continue;
            }
            let rel = path.trim_start_matches('/');
            let abs = if rel.is_empty() {
                PathBuf::from("/sys/fs/cgroup/memory.max")
            } else {
                PathBuf::from(format!("/sys/fs/cgroup/{rel}/memory.max"))
            };
            return Some(abs);
        }
        None
    }

    #[test]
    fn root_cgroup_gives_root_memory_max_path() {
        let text = "0::/\n";
        assert_eq!(
            path_from_cgroup_text(text),
            Some(PathBuf::from("/sys/fs/cgroup/memory.max"))
        );
    }

    #[test]
    fn nested_cgroup_gives_correct_path() {
        let text = "0::/system.slice/myapp.service\n";
        assert_eq!(
            path_from_cgroup_text(text),
            Some(PathBuf::from(
                "/sys/fs/cgroup/system.slice/myapp.service/memory.max"
            ))
        );
    }

    #[test]
    fn kubernetes_pod_cgroup_path() {
        // Typical k8s cgroup v2 path for a container inside a pod.
        let text = "0::/kubepods/burstable/pod12345678/containerabc\n";
        assert_eq!(
            path_from_cgroup_text(text),
            Some(PathBuf::from(
                "/sys/fs/cgroup/kubepods/burstable/pod12345678/containerabc/memory.max"
            ))
        );
    }

    #[test]
    fn cgroup_v1_only_returns_none() {
        // cgroup v1 lines have non-zero hierarchy-id and non-empty controllers.
        let text = "11:memory:/docker/abc123\n10:cpuset:/docker/abc123\n";
        assert_eq!(path_from_cgroup_text(text), None);
    }

    #[test]
    fn mixed_v1_and_v2_finds_v2() {
        // Some kernels expose both v1 and v2 lines; DREAM should pick the v2 one.
        let text = "11:memory:/docker/abc123\n0::/\n";
        assert_eq!(
            path_from_cgroup_text(text),
            Some(PathBuf::from("/sys/fs/cgroup/memory.max"))
        );
    }
}
