//! Local-filesystem disk usage via `/proc/mounts` and `statvfs(2)`.
//!
//! OTP's `disksup` shells out to `df` and parses the columnar output.
//! DREAM ships no `df` and spawns no port; instead it enumerates
//! `/proc/mounts` and `statvfs(2)`-es each local mount directly, the
//! native equivalent of `df -l -x squashfs` (local mounts, `squashfs`
//! skipped).
//!
//! Sizes are in KiB (1024-byte blocks), matching `df -k`; contrast
//! `memsup`, which reports bytes. `Capacity` is the integer percent
//! used, computed with the same formula GNU coreutils `df` uses so the
//! value matches `df`'s: `ceil(100 * used / (used + available))` where
//! `used = blocks - bfree` and `available = bavail` (the
//! available-to-unprivileged count). This is not `used / total`; `df`
//! excludes root-reserved blocks from the denominator.
//!
//! `statvfs` is a single fast syscall through the workspace `rustix`
//! crate (safe, no `unsafe`). Network filesystems are skipped, as `df -l`
//! skips them, so a hung remote mount cannot stall the enumeration.

use std::io;
use std::path::Path;

use dreamvm_resources::cancel::CancelToken;

/// Filesystem types we do NOT enumerate. This matches what OTP's
/// `df -lk -x squashfs` actually lists on Linux, verified against `df` itself:
///
/// - **Network filesystems** are excluded by `df -l` (local-only) and skipped
///   here primarily so a hung NFS/CIFS mount cannot stall the `statvfs`
///   enumeration. A mount of any other type whose device is `host:path` is
///   remote too (see [`is_remote_device`]).
/// - **`autofs`** trigger points are dummy mounts for `df`. A `statvfs` on one
///   triggers the automount and blocks while an unreachable share is mounted.
/// - **`squashfs`** is OTP's explicit `-x squashfs`.
///
/// Crucially we do *NOT* exclude pseudo/in-memory types like `tmpfs`,
/// `devtmpfs` or `overlay`: real `df -l` lists those (they report non-zero
/// block counts), so excluding them would diverge from C BEAM's `disksup`.
/// The genuinely-empty pseudo mounts (`proc`, `sysfs`, `cgroup`, ...) report
/// zero total blocks and are dropped by the `total_kib > 0` filter in
/// [`enumerate_local_disks`], exactly as `df` hides zero-block filesystems
/// unless `-a` is given. An unknown type is treated as a real mount
/// (fail-open toward reporting, matching `df`).
fn is_skipped_fstype(fstype: &str) -> bool {
    // Network filesystems -- df -l excludes these; hung-mount statvfs safety.
    const NETWORK: &[&str] = &[
        "nfs",
        "nfs4",
        "cifs",
        "smbfs",
        "smb3",
        "afs",
        "ncpfs",
        "9p",
        "ceph",
        "glusterfs",
        "lustre",
        "ocfs2",
        "gfs2",
    ];
    if NETWORK.contains(&fstype) || matches!(fstype, "squashfs" | "autofs") {
        return true;
    }
    // fuse network backends (e.g. fuse.sshfs, fuse.s3fs) -- a hung remote fuse
    // can block statvfs; skip the network-backed fuse subtypes.
    matches!(
        fstype,
        "fuse.sshfs" | "fuse.s3fs" | "fuse.curlftpfs" | "fuse.glusterfs"
    )
}

/// Whether a mount's device names a remote filesystem, as gnulib's
/// `ME_REMOTE` (which `df -l` uses) decides: an NFS-style `host:path`.
///
/// Remote FUSE filesystems such as `rclone` or `gcsfuse` have no distinctive
/// type, but their device is `remote:path`. A `//host/share` device counts only
/// for `smbfs`, `smb3` and `cifs`, which the type list already skips.
fn is_remote_device(device: &str) -> bool {
    device.contains(':')
}

/// One enumerated local mount before statvfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// Mount point path as the kernel wrote it, unescaped; the `Id` in
    /// disksup's tuples is its display text. The bytes need not be UTF-8.
    pub mount_point: Vec<u8>,
    /// Filesystem type from `/proc/mounts` field 3.
    pub fstype: String,
}

/// Parse `/proc/mounts`, returning the local mounts to `statvfs`.
///
/// `/proc/mounts` line format (`man 5 proc`, fstab(5) layout):
/// `device mountpoint fstype options dump pass`. The kernel octal-escapes
/// spaces, tabs, newlines, and backslashes as `\040`, `\011`, `\012`, and
/// `\134`; we decode those four forms so paths match what `df` prints. Network
/// filesystems are filtered here. Pseudo filesystems remain until
/// [`enumerate_local_disks`] drops rows whose `statvfs` block count is zero.
pub fn parse_mounts(contents: &[u8]) -> Vec<Mount> {
    contents
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let mut fields = line
                .split(u8::is_ascii_whitespace)
                .filter(|field| !field.is_empty());
            let device = String::from_utf8_lossy(fields.next()?);
            let mount_point = unescape_mount(fields.next()?);
            let fstype = String::from_utf8_lossy(fields.next()?).into_owned();
            if is_skipped_fstype(&fstype) || is_remote_device(&device) {
                return None;
            }
            Some(Mount {
                mount_point,
                fstype,
            })
        })
        .collect()
}

/// Unescape the octal escapes the kernel writes in `/proc/mounts` mount paths
/// (`\040` space, `\011` tab, `\012` newline, `\134` backslash).
fn unescape_mount(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let decoded = match raw.get(i..i + 4) {
            Some(b"\\040") => Some(b' '),
            Some(b"\\011") => Some(b'\t'),
            Some(b"\\012") => Some(b'\n'),
            Some(b"\\134") => Some(b'\\'),
            _ => None,
        };
        if let Some(decoded) = decoded {
            out.push(decoded);
            i += 4;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    out
}

/// A disk usage row, mirroring disksup's `get_disk_info` 4-tuple. `get_disk_data`
/// drops `available_kib`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskUsage {
    /// Mount point (`Id`).
    pub id: String,
    /// Total size in KiB (`ceil(f_blocks * f_frsize / 1024)`).
    pub total_kib: u128,
    /// Available-to-unprivileged size in KiB
    /// (`ceil(f_bavail * f_frsize / 1024)`).
    pub available_kib: u128,
    /// Integer percent used, computed like GNU `df`.
    pub capacity: u64,
}

/// Compute the `df`-equivalent capacity percent from raw statvfs block counts.
///
/// GNU coreutils `df`: `pct = ceil(100 * used / (used + available))` with
/// `used = f_blocks - f_bfree`, `available = f_bavail`. A filesystem with zero
/// total blocks reports 0 (df prints `-`/`0%` there). Saturates at 100.
///
/// # Panics
///
/// Never panics. `pct.min(100)` is at most 100 before the `u64` conversion,
/// which always fits.
pub fn df_capacity(blocks: u64, bfree: u64, bavail: u64) -> u64 {
    let used = u128::from(blocks.saturating_sub(bfree));
    let denom = used + u128::from(bavail);
    if denom == 0 {
        return 0;
    }
    // ceil(100 * used / denom) via integer arithmetic.
    let pct = (used * 100).div_ceil(denom);
    u64::try_from(pct.min(100)).expect("capacity is bounded to 100")
}

/// Convert statvfs block counts (`f_blocks`/`f_bavail`, in `f_frsize` units) to
/// KiB, matching GNU `df -k`'s 1024-byte blocks:
/// `ceil(count * frsize / 1024)`.
fn blocks_to_kib(count: u64, frsize: u64) -> u128 {
    // count * frsize is bytes; GNU df rounds a partial 1024-byte reporting
    // block upward. Use u128 to avoid overflow on a very large filesystem
    // before the divide.
    (u128::from(count) * u128::from(frsize)).div_ceil(1024)
}

/// Build a [`DiskUsage`] from a mount point and a raw statvfs result.
///
/// Split out from the syscall so the KiB + capacity arithmetic is unit-testable
/// against fixed block counts (the values themselves are nondeterministic on a
/// live host, but the transform is deterministic).
pub fn usage_from_statvfs(
    id: String,
    blocks: u64,
    bfree: u64,
    bavail: u64,
    frsize: u64,
) -> DiskUsage {
    DiskUsage {
        id,
        total_kib: blocks_to_kib(blocks, frsize),
        available_kib: blocks_to_kib(bavail, frsize),
        capacity: df_capacity(blocks, bfree, bavail),
    }
}

/// `statvfs(2)` a single path and build its [`DiskUsage`].
///
/// Uses `rustix::fs::statvfs` (safe POSIX wrapper, the workspace dep). A
/// zero-`f_blocks` mount (some pseudo mounts slip past the fstype filter)
/// yields a zeroed row, which the caller filters for the `get_disk_data`
/// enumeration but keeps for an explicit `get_disk_info(Path)`.
/// # Errors
///
/// Returns the `io::Error` produced by `rustix::fs::statvfs` when the
/// `statvfs(2)` call on `path` fails (e.g. the path does not exist or is
/// not accessible). On a non-Linux target this always returns
/// `io::ErrorKind::Unsupported`.
#[cfg(target_os = "linux")]
pub fn statvfs_usage(path: &Path) -> io::Result<DiskUsage> {
    let st = rustix::fs::statvfs(path).map_err(io::Error::from)?;
    Ok(usage_from_statvfs(
        path.to_string_lossy().into_owned(),
        st.f_blocks,
        st.f_bfree,
        st.f_bavail,
        st.f_frsize,
    ))
}

#[cfg(not(target_os = "linux"))]
pub fn statvfs_usage(_path: &Path) -> io::Result<DiskUsage> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "disksup statvfs is Linux-only",
    ))
}

/// Read `/proc/mounts`, statvfs each local mount, and return the usage rows for
/// every mount whose `statvfs` succeeds and reports a non-zero total. This is
/// the native equivalent of `df -lk -x squashfs` that disksup parses.
///
/// On a non-Linux host or a `/proc/mounts` read failure, returns an empty vec
/// so the BIF can emit OTP's `dummy_reply` shape.
pub fn enumerate_local_disks() -> Vec<DiskUsage> {
    enumerate_local_disks_cancellable(&CancelToken::never())
}

/// Read and stat local mounts with cooperative cancellation between syscalls.
///
/// The `/proc/mounts` read and each `statvfs` call are individually bounded
/// kernel operations. Callers offload this function and cancellation limits
/// abandoned work to the current syscall rather than the remaining mount set.
///
/// A cancelled scan returns the rows completed before cancellation, in the same
/// shape as a finished scan; callers that cancel discard the result.
#[doc(hidden)]
pub fn enumerate_local_disks_cancellable(cancel: &CancelToken) -> Vec<DiskUsage> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    if cancel.is_cancelled() {
        return Vec::new();
    }
    let Ok(contents) = std::fs::read("/proc/mounts") else {
        return Vec::new();
    };
    enumerate_mounts_with(cancel, &contents, statvfs_usage)
}

/// Stat every parsed mount in the raw `/proc/mounts` bytes.
///
/// The kernel writes mount paths as raw bytes. Each path reaches `stat` as the
/// bytes it was written in, so a mount whose name is not UTF-8 is measured like
/// any other; only the row's `id` text is lossy.
fn enumerate_mounts_with(
    cancel: &CancelToken,
    contents: &[u8],
    mut stat: impl FnMut(&Path) -> io::Result<DiskUsage>,
) -> Vec<DiskUsage> {
    use std::os::unix::ffi::OsStrExt;

    let mut disks = Vec::new();
    for mount in parse_mounts(contents) {
        if cancel.is_cancelled() {
            break;
        }
        if let Ok(usage) = stat(Path::new(std::ffi::OsStr::from_bytes(&mount.mount_point)))
            && usage.total_kib > 0
        {
            disks.push(usage);
        }
    }
    disks
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_resources::cancel::CancelOnDrop;

    const MOUNTS_SNAPSHOT: &str = "\
proc /proc proc rw,nosuid,nodev,noexec,relatime 0 0
sysfs /sys sysfs rw,nosuid,nodev,noexec,relatime 0 0
overlay / overlay rw,relatime 0 0
tmpfs /dev/shm tmpfs rw,nosuid,nodev 0 0
/dev/sda2 /home ext4 rw,relatime 0 0
server:/export /mnt/nfs nfs4 rw,relatime 0 0
/dev/sdb1 /mnt/with\\040space ext4 rw 0 0
remote:bucket /mnt/s3 fuse.s3fs rw 0 0
";

    #[test]
    fn parse_mounts_keeps_df_local_filesystems_and_skips_network() {
        // Mirrors what `df -lk -x squashfs` lists: real block-backed mounts
        // (ext4, overlay, tmpfs) are kept; network FS are skipped. The
        // genuinely-empty pseudo mounts (proc/sysfs) survive parse_mounts but
        // are dropped later by the total_kib > 0 filter, exactly as df hides
        // zero-block filesystems.
        let mounts = parse_mounts(MOUNTS_SNAPSHOT.as_bytes());
        let points: Vec<&[u8]> = mounts.iter().map(|m| m.mount_point.as_slice()).collect();
        assert!(
            points.contains(&&b"/"[..]),
            "root overlay kept (df lists it)"
        );
        assert!(points.contains(&&b"/home"[..]), "home ext4 kept");
        assert!(
            points.contains(&&b"/dev/shm"[..]),
            "tmpfs kept (df lists it)"
        );
        // proc/sysfs pass the type filter (df drops them by zero blocks, not
        // by type), so they remain here -- their statvfs total is 0.
        assert!(points.contains(&&b"/proc"[..]));
        // Network filesystems are skipped (hung-mount safety / df -l).
        assert!(!points.contains(&&b"/mnt/nfs"[..]), "nfs4 skipped");
        assert!(
            !points.contains(&&b"/mnt/s3"[..]),
            "fuse.s3fs (network) skipped"
        );
    }

    #[test]
    fn parse_mounts_skips_automount_triggers_and_remote_devices_of_any_type() {
        let mounts = parse_mounts(
            b"\
/dev/sda1 / ext4 rw 0 0
systemd-1 /mnt/nas autofs rw,relatime,pipe_ino=1,direct 0 0
nas:/export /mnt/nfs-as-ext ext4 rw 0 0
rclone:remote /mnt/rclone fuse.rclone rw 0 0
//server/share /mnt/smb cifs rw 0 0
//local/path /mnt/two-slashes ext4 rw 0 0
/dev/sdb1 /srv ext4 rw 0 0
",
        );
        let points: Vec<&[u8]> = mounts.iter().map(|m| m.mount_point.as_slice()).collect();
        // A leading `//` is remote only for the SMB types the list skips.
        assert_eq!(points, [&b"/"[..], b"/mnt/two-slashes", b"/srv"]);
    }

    #[test]
    fn parse_mounts_unescapes_octal_paths() {
        let mounts = parse_mounts(MOUNTS_SNAPSHOT.as_bytes());
        assert!(
            mounts.iter().any(|m| m.mount_point == b"/mnt/with space"),
            "octal \\040 unescaped to a space, got {:?}",
            mounts.iter().map(|m| &m.mount_point).collect::<Vec<_>>()
        );
    }

    #[test]
    fn mount_unescape_preserves_utf8_and_leaves_malformed_escapes_literal() {
        assert_eq!(
            unescape_mount("/mnt/café\\040disk".as_bytes()),
            "/mnt/café disk".as_bytes(),
            "unescaped UTF-8 bytes must retain their original spelling"
        );
        assert_eq!(
            unescape_mount("/mnt/\\12ö".as_bytes()),
            "/mnt/\\12ö".as_bytes(),
            "a short octal-looking sequence must remain literal"
        );
    }

    #[test]
    fn df_capacity_matches_coreutils_ceil_used_over_used_plus_avail() {
        // 1000 total blocks, 250 free, 200 available-to-unprivileged.
        // used = 1000 - 250 = 750; denom = 750 + 200 = 950.
        // ceil(100 * 750 / 950) = ceil(78.94...) = 79.
        assert_eq!(df_capacity(1000, 250, 200), 79);
        // A full disk: 0 free, 0 avail -> 100%.
        assert_eq!(df_capacity(1000, 0, 0), 100);
        // An empty disk: bfree == blocks, bavail near blocks -> 0% (used = 0).
        assert_eq!(df_capacity(1000, 1000, 950), 0);
        // Zero-block pseudo mount -> 0, no divide-by-zero.
        assert_eq!(df_capacity(0, 0, 0), 0);
        // OTP performs these additions as arbitrary-precision Erlang integer
        // arithmetic after parsing `df`; the Rust transform must likewise
        // keep the mathematical ratio rather than overflow.
        assert_eq!(df_capacity(u64::MAX, 0, u64::MAX), 50);
    }

    #[test]
    fn kib_conversion_uses_1024_byte_blocks() {
        // 1,000,000 blocks of 4096 bytes = 4,096,000,000 bytes = 4,000,000 KiB.
        let u = usage_from_statvfs("/".into(), 1_000_000, 100_000, 90_000, 4096);
        assert_eq!(u.total_kib, 4_000_000);
        // available 90_000 blocks * 4096 / 1024 = 360_000 KiB.
        assert_eq!(u.available_kib, 360_000);
        assert_eq!(u.id, "/");
    }

    #[test]
    fn kib_conversion_retains_the_exact_statvfs_product() {
        let expected = u128::from(u64::MAX) * 2;
        let usage = usage_from_statvfs("/huge".into(), u64::MAX, 0, u64::MAX, 2 * 1024);
        assert_eq!(usage.total_kib, expected);
        assert_eq!(usage.available_kib, expected);
    }

    #[test]
    fn kib_conversion_rounds_fractional_reporting_units_up_like_gnu_df() {
        let usage = usage_from_statvfs("/small".into(), 1, 0, 3, 512);
        assert_eq!(usage.total_kib, 1);
        assert_eq!(usage.available_kib, 2);
    }

    #[test]
    fn mount_enumeration_stops_before_the_next_stat_after_cancellation() {
        let cancel = CancelToken::new();
        let mut guard = Some(CancelOnDrop::new(cancel.clone()));
        let mut calls = 0;
        let disks = enumerate_mounts_with(&cancel, MOUNTS_SNAPSHOT.as_bytes(), |mount| {
            calls += 1;
            if calls == 1 {
                drop(guard.take());
            }
            Ok(usage_from_statvfs(
                mount.to_string_lossy().into_owned(),
                1,
                0,
                1,
                1024,
            ))
        });

        assert_eq!(calls, 1);
        assert_eq!(disks.len(), 1);
    }

    #[test]
    fn a_non_utf8_mount_path_reaches_stat_as_its_native_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let mut mounts = b"/dev/sda1 / ext4 rw 0 0\n".to_vec();
        mounts.extend_from_slice(b"none /mnt/\xe9t\xe9 tmpfs rw 0 0\n");
        mounts.extend_from_slice(b"/dev/sda2 /home ext4 rw 0 0\n");
        let mut looked_up = Vec::new();
        let disks = enumerate_mounts_with(&CancelToken::never(), &mounts, |mount| {
            looked_up.push(mount.as_os_str().as_bytes().to_vec());
            Ok(usage_from_statvfs(
                mount.to_string_lossy().into_owned(),
                1,
                0,
                1,
                1024,
            ))
        });
        assert_eq!(
            looked_up,
            [&b"/"[..], b"/mnt/\xe9t\xe9", b"/home"],
            "the native bytes are looked up unchanged"
        );
        let ids: Vec<&str> = disks.iter().map(|disk| disk.id.as_str()).collect();
        assert_eq!(ids, ["/", "/mnt/\u{fffd}t\u{fffd}", "/home"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn statvfs_reads_a_real_local_directory() {
        let usage = statvfs_usage(Path::new(".")).expect("the crate directory is stat-able");
        assert_eq!(usage.id, ".");
        assert!(usage.total_kib > 0);
    }
}
