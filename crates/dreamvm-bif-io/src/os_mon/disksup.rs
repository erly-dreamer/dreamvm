//! Local-filesystem disk usage on Linux and Darwin.
//!
//! OTP's `disksup` shells out to `df` and parses the columnar output.
//! On Linux, DREAM reads `/proc/mounts` and calls `statvfs(2)` on each
//! eligible local mount, equivalent to `df -lk -x squashfs`. On Darwin,
//! DREAM reads `/bin/df` for the same UFS, HFS, and APFS mount types as OTP.
//! An explicit path uses the same usage provider as enumeration.
//!
//! Sizes are in KiB (1024-byte blocks), matching `df -k`; contrast
//! `memsup`, which reports bytes. For `statvfs` rows, capacity is the
//! integer percentage rounded up from `100 * used / (used + available)`.
//! Reserved blocks are excluded from the available count.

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

/// Whether a mount's device names a remote filesystem, as gnulib's `ME_REMOTE`
/// (which `df -l` uses) decides: a device containing `:`, as in NFS `host:path`.
/// This is a deliberate match of GNU `df`, so a device whose name merely holds a
/// colon is also treated as remote and skipped.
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
    /// Device field from `/proc/mounts` field 1 (`tmpfs`, `/dev/sda1`, ...).
    pub device: String,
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
            let device = String::from_utf8_lossy(fields.next()?).into_owned();
            let mount_point = unescape_mount(fields.next()?);
            let fstype = String::from_utf8_lossy(fields.next()?).into_owned();
            if is_skipped_fstype(&fstype) || is_remote_device(&device) {
                return None;
            }
            Some(Mount {
                device,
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
    /// Total size in KiB.
    pub total_kib: u128,
    /// Available-to-unprivileged size in KiB. May be negative if reserved
    /// blocks exceed free blocks.
    pub available_kib: i128,
    /// Integer percent used.
    pub capacity: u64,
}

/// Reinterpret an unsigned `f_bavail` the way GNU `df` does: a set top bit
/// means the provider reported a negative count (reserved blocks exceed free
/// blocks).
fn signed_bavail(bavail: u64) -> i128 {
    i128::from(i64::from_ne_bytes(bavail.to_ne_bytes()))
}

/// Compute the `df`-equivalent capacity percent from raw statvfs block counts.
///
/// GNU coreutils `df`: `pct = ceil(100 * used / (used + available))` with
/// `used = f_blocks - f_bfree`, `available = f_bavail` read as a signed count.
/// A negative `available` shrinks the denominator, so an overrun filesystem
/// reports more than 100% (90 used, -5 available is 106%). A filesystem with a
/// non-positive denominator reports 0 (`df` prints `-` there).
///
/// # Panics
///
/// Never panics for any `u64` inputs; the percentage of a `u64` ratio fits a
/// `u64` unless the denominator is below 1, which returns 0 first.
pub fn df_capacity(blocks: u64, bfree: u64, bavail: u64) -> u64 {
    let used = i128::from(blocks.saturating_sub(bfree));
    let denom = used + signed_bavail(bavail);
    if denom <= 0 {
        return 0;
    }
    // ceil(100 * used / denom) via integer arithmetic.
    let pct = (used * 100 + denom - 1) / denom;
    u64::try_from(pct).unwrap_or(u64::MAX)
}

/// Convert statvfs block counts (`f_blocks`/`f_bavail`, in `f_frsize` units) to
/// KiB, matching GNU `df -k`'s 1024-byte blocks: `ceil(count * frsize / 1024)`
/// of the magnitude, with the sign applied afterwards as `df` prints it.
fn blocks_to_kib(count: i128, frsize: u64) -> i128 {
    // count * frsize is bytes; GNU df rounds a partial 1024-byte reporting
    // block upward. |count| < 2^63 and frsize < 2^64 fit i128 before the divide.
    let kib = (count.unsigned_abs() * u128::from(frsize)).div_ceil(1024);
    let kib = i128::try_from(kib).unwrap_or(i128::MAX);
    if count < 0 { -kib } else { kib }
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
        total_kib: blocks_to_kib(i128::from(blocks), frsize).unsigned_abs(),
        available_kib: blocks_to_kib(signed_bavail(bavail), frsize),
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
/// not accessible).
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

/// `stat(2)` the mount point for its device id, then [`statvfs_usage`] it.
#[cfg(target_os = "linux")]
fn stat_mount(path: &Path) -> io::Result<(u64, DiskUsage)> {
    let dev = rustix::fs::stat(path).map_err(io::Error::from)?.st_dev;
    Ok((dev, statvfs_usage(path)?))
}

/// Filesystem usage on targets without a disksup implementation.
///
/// # Errors
///
/// Returns `Unsupported` on this target.
#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub fn statvfs_usage(_path: &Path) -> io::Result<DiskUsage> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "disksup statvfs requires Linux or Darwin",
    ))
}

/// Filesystem usage and mount point for a path, as reported by Darwin `df`.
///
/// # Errors
///
/// Returns an I/O error if `df` fails or returns no matching mount.
#[cfg(target_vendor = "apple")]
pub fn statvfs_usage(path: &Path) -> io::Result<DiskUsage> {
    disk_info_for_path_cancellable(path, &CancelToken::never())
}

/// Filesystem usage and mount point for a path, with cancellable child I/O.
///
/// # Errors
///
/// Returns an I/O error if `df` fails, returns no matching mount, or is cancelled.
#[cfg(target_vendor = "apple")]
pub fn disk_info_for_path_cancellable(path: &Path, cancel: &CancelToken) -> io::Result<DiskUsage> {
    darwin_df(Some(path), cancel)?
        .into_iter()
        .next()
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}

#[cfg(target_vendor = "apple")]
fn darwin_df(path: Option<&Path>, cancel: &CancelToken) -> io::Result<Vec<DiskUsage>> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let check_cancel = || {
        if cancel.is_cancelled() {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    // OTP selects these types for both enumeration and an explicit path.
    // The POSIX columns retain the usage figures that df computes for APFS.
    let mut cmd = Command::new("/bin/df");
    cmd.args(["-kP", "-T", "ufs,hfs,apfs"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) {
        cmd.arg("--").arg(path);
    }
    #[cfg(feature = "ports")]
    let mut child = crate::port::spawn_command_cloexec(&mut cmd)?;
    #[cfg(not(feature = "ports"))]
    let mut child = cmd.spawn()?;
    let result = (|| {
        let mut stdout = child.stdout.take().expect("piped df stdout");
        let period = Duration::from_millis(20);
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 20_000_000,
        };
        let mut output = Vec::new();
        let mut buf = [0; 8192];
        loop {
            check_cancel()?;
            let mut fds = [PollFd::new(&stdout, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) => {}
                Err(e) => return Err(e.into()),
            }
            check_cancel()?;
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => output.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        loop {
            check_cancel()?;
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(io::Error::other("df failed"));
                }
                return Ok(parse_darwin_df(cancel, &output));
            }
            std::thread::sleep(period);
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Return usage rows for eligible local mounts with non-zero totals.
///
/// An unsupported host or a failed mount listing returns an empty vector
/// so the BIF can emit OTP's fallback reply.
pub fn enumerate_local_disks() -> Vec<DiskUsage> {
    enumerate_local_disks_cancellable(&CancelToken::never())
}

/// Read and stat local mounts with cooperative cancellation between syscalls.
///
/// Cancellation is checked between Linux mounts and while Darwin runs `df`.
///
/// A cancelled scan returns the rows completed before cancellation, in the same
/// shape as a finished scan; callers that cancel discard the result.
#[doc(hidden)]
pub fn enumerate_local_disks_cancellable(cancel: &CancelToken) -> Vec<DiskUsage> {
    if cancel.is_cancelled() {
        return Vec::new();
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(contents) = std::fs::read("/proc/mounts") else {
            return Vec::new();
        };
        enumerate_mounts_with(cancel, &contents, stat_mount)
    }
    #[cfg(target_vendor = "apple")]
    {
        darwin_df(None, cancel).unwrap_or_default()
    }
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    Vec::new()
}

/// Parse POSIX `df -kP` rows. The last column is the entire mount path.
#[cfg(any(target_vendor = "apple", test))]
fn parse_darwin_df(cancel: &CancelToken, contents: &[u8]) -> Vec<DiskUsage> {
    contents
        .split(|byte| *byte == b'\n')
        .skip(1)
        .take_while(|_| !cancel.is_cancelled())
        .filter_map(|mut row| {
            let [device, total, used, available, capacity] = std::array::from_fn(|_| {
                row = row.trim_ascii_start();
                let end = row
                    .iter()
                    .position(u8::is_ascii_whitespace)
                    .unwrap_or(row.len());
                let (field, rest) = row.split_at(end);
                row = rest;
                field
            });
            let mount = row.trim_ascii_start();
            if device == b"devfs" || !mount.starts_with(b"/") {
                return None;
            }
            let total_kib = std::str::from_utf8(total).ok()?.parse().ok()?;
            if total_kib == 0 {
                return None;
            }
            std::str::from_utf8(used).ok()?.parse::<u128>().ok()?;
            Some(DiskUsage {
                id: String::from_utf8_lossy(mount).into_owned(),
                total_kib,
                available_kib: std::str::from_utf8(available).ok()?.parse().ok()?,
                capacity: std::str::from_utf8(capacity.strip_suffix(b"%")?)
                    .ok()?
                    .parse()
                    .ok()?,
            })
        })
        .collect()
}

/// Stat every parsed mount in the raw `/proc/mounts` bytes and keep one row per
/// live device, as GNU `df` selects mounts.
///
/// The kernel writes mount paths as raw bytes. Each path reaches `stat` as the
/// bytes it was written in, so a mount whose name is not UTF-8 is measured like
/// any other; only the row's `id` text is lossy. `stat` answers the mount's
/// `st_dev` and its usage; rows that report zero blocks are dropped after the
/// device selection, so a pseudo mount never hides a real one.
#[cfg(any(target_os = "linux", test))]
fn enumerate_mounts_with(
    cancel: &CancelToken,
    contents: &[u8],
    mut stat: impl FnMut(&Path) -> io::Result<(u64, DiskUsage)>,
) -> Vec<DiskUsage> {
    struct Entry {
        mount: Mount,
        dev: u64,
        usage: DiskUsage,
    }

    let mut entries: Vec<Option<Entry>> = Vec::new();
    for mount in parse_mounts(contents) {
        if cancel.is_cancelled() {
            break;
        }
        let Ok((dev, usage)) = stat(&mount_path(&mount.mount_point)) else {
            continue;
        };
        // A later mount on the same directory hides the earlier one.
        for earlier in entries.iter_mut() {
            if earlier
                .as_ref()
                .is_some_and(|e| e.mount.mount_point == mount.mount_point)
            {
                *earlier = None;
            }
        }
        // A device mounted more than once (bind mounts, `/dev` and `/dev/shm`)
        // reports once, under the mount `df` prefers.
        let same_dev = entries
            .iter_mut()
            .find(|e| e.as_ref().is_some_and(|e| e.dev == dev));
        if let Some(slot) = same_dev {
            if prefers_new_mount(&slot.as_ref().expect("matched above").mount, &mount) {
                *slot = None;
            } else {
                continue;
            }
        }
        entries.push(Some(Entry { mount, dev, usage }));
    }
    entries
        .into_iter()
        .flatten()
        .map(|entry| entry.usage)
        .filter(|usage| usage.total_kib > 0)
        .collect()
}

/// A mount point's path from the bytes the kernel wrote. Only Unix paths hold
/// arbitrary bytes.
#[cfg(any(target_os = "linux", test))]
fn mount_path(bytes: &[u8]) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        std::path::PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// GNU `df`'s choice between two mounts of one device: a real device name
/// (contains `/`) beats a pseudo name such as `tmpfs`, then the mount nearer
/// the root (shorter path) wins, and the earlier mount wins a tie.
#[cfg(any(target_os = "linux", test))]
fn prefers_new_mount(old: &Mount, new: &Mount) -> bool {
    let (old_real, new_real) = (old.device.contains('/'), new.device.contains('/'));
    if new_real != old_real {
        return new_real;
    }
    new.mount_point.len() < old.mount_point.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_resources::cancel::CancelOnDrop;

    #[test]
    fn darwin_df_preserves_mount_paths_and_skips_invalid_rows() {
        let contents = b"\
Filesystem 1024-blocks Used Available Capacity Mounted on

/dev/disk1 100 39 61 39% /
devfs 200 200 0 100% /dev
malformed
/dev/disk2 30 10 20 33%
/dev/disk2 bad 10 20 33% /bad
/dev/disk2 30 10 20 33 /bad
/dev/disk2 30 bad 20 33% /bad
/dev/disk2 30 10 20 33% relative
/dev/disk3 0 0 0 100% /empty
/dev/disk4 50 42 -2 105% /Volumes/My Disk
";
        assert_eq!(
            parse_darwin_df(&CancelToken::never(), contents),
            [
                DiskUsage {
                    id: "/".into(),
                    total_kib: 100,
                    available_kib: 61,
                    capacity: 39
                },
                DiskUsage {
                    id: "/Volumes/My Disk".into(),
                    total_kib: 50,
                    available_kib: -2,
                    capacity: 105,
                },
            ]
        );
        assert!(parse_darwin_df(&CancelToken::never(), b"").is_empty());

        let cancel = CancelToken::new();
        drop(CancelOnDrop::new(cancel.clone()));
        assert!(parse_darwin_df(&cancel, contents).is_empty());
    }

    /// `df -l` (gnulib `ME_REMOTE`) drops every device whose name contains a colon, not
    /// only `host:path` with a bare host: GNU `df -l` omits a tmpfs mounted from
    /// `/dev/x:1` as well as one from `host:path`, and a `//host/share` name is
    /// remote only for the SMB filesystem types.
    #[test]
    fn a_device_name_with_a_colon_is_remote_as_df_decides() {
        assert!(is_remote_device("host:path"));
        assert!(is_remote_device("/dev/x:1"));
        assert!(!is_remote_device("/dev/sda1"));
        assert!(!is_remote_device("//host/share"));
    }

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
        let max_avail = i64::MAX as u64;
        assert_eq!(df_capacity(max_avail, 0, max_avail), 50);
    }

    #[test]
    fn overrun_filesystem_keeps_negative_availability_and_exceeds_100_percent() {
        // 90 used, -5 available, 1 KiB blocks: GNU df prints -5 and 106%.
        let negative = u64::MAX - 4; // -5 as the unsigned statvfs field
        assert_eq!(df_capacity(100, 10, negative), 106);
        let usage = usage_from_statvfs("/full".into(), 100, 10, negative, 1024);
        assert_eq!(usage.available_kib, -5);
        assert_eq!(usage.capacity, 106);
        // The magnitude rounds up before the sign applies, as df prints it.
        let usage = usage_from_statvfs("/full".into(), 100, 10, negative, 512);
        assert_eq!(usage.available_kib, -3);
        // A non-positive denominator has no percentage.
        assert_eq!(df_capacity(100, 10, u64::MAX - 89), 0);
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
        let max_avail = i64::MAX as u64;
        let usage = usage_from_statvfs("/huge".into(), u64::MAX, 0, max_avail, 2 * 1024);
        assert_eq!(usage.total_kib, expected);
        assert_eq!(usage.available_kib, i128::from(i64::MAX) * 2);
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
            Ok((
                calls,
                usage_from_statvfs(mount.to_string_lossy().into_owned(), 1, 0, 1, 1024),
            ))
        });

        assert_eq!(calls, 1);
        assert_eq!(disks.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_mount_path_reaches_stat_as_its_native_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let mut mounts = b"/dev/sda1 / ext4 rw 0 0\n".to_vec();
        mounts.extend_from_slice(b"none /mnt/\xe9t\xe9 tmpfs rw 0 0\n");
        mounts.extend_from_slice(b"/dev/sda2 /home ext4 rw 0 0\n");
        let mut looked_up = Vec::new();
        let disks = enumerate_mounts_with(&CancelToken::never(), &mounts, |mount| {
            looked_up.push(mount.as_os_str().as_bytes().to_vec());
            Ok((
                u64::try_from(looked_up.len()).expect("small"),
                usage_from_statvfs(mount.to_string_lossy().into_owned(), 1, 0, 1, 1024),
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

    /// Enumerate `mounts`, answering each mount point's device id from `devs`.
    /// The `n`th mount statted (1-based, in `/proc/mounts` order) reports `n`
    /// blocks of 1 KiB, so a row's `total_kib` names the mount line it came from.
    fn enumerate_usage_with_devs(mounts: &str, devs: &[(&str, u64)]) -> Vec<DiskUsage> {
        let mut statted = 0;
        enumerate_mounts_with(&CancelToken::never(), mounts.as_bytes(), |path| {
            let name = path.to_str().expect("test paths are UTF-8");
            let dev = devs
                .iter()
                .find_map(|(mount, dev)| (*mount == name).then_some(*dev))
                .expect("every test mount has a device id");
            statted += 1;
            Ok((
                dev,
                usage_from_statvfs(name.to_owned(), statted, 0, 1, 1024),
            ))
        })
    }

    /// The mount points [`enumerate_usage_with_devs`] reports.
    fn enumerate_with_devs(mounts: &str, devs: &[(&str, u64)]) -> Vec<String> {
        enumerate_usage_with_devs(mounts, devs)
            .into_iter()
            .map(|disk| disk.id)
            .collect()
    }

    #[test]
    fn mounts_sharing_a_device_report_once_under_the_shorter_mount() {
        // `/dev` and `/dev/shm` are different tmpfs instances on some hosts and
        // one device on others; a shared device id reports the mount nearer
        // the root.
        let ids = enumerate_with_devs(
            "devtmpfs /dev devtmpfs rw 0 0\ntmpfs /dev/shm tmpfs rw 0 0\n",
            &[("/dev", 5), ("/dev/shm", 5)],
        );
        assert_eq!(ids, ["/dev"]);
        // Distinct devices stay distinct.
        let ids = enumerate_with_devs(
            "devtmpfs /dev devtmpfs rw 0 0\ntmpfs /dev/shm tmpfs rw 0 0\n",
            &[("/dev", 5), ("/dev/shm", 6)],
        );
        assert_eq!(ids, ["/dev", "/dev/shm"]);
    }

    #[test]
    fn bind_mounts_report_once_whichever_order_the_kernel_lists_them() {
        let ids = enumerate_with_devs(
            "/dev/sda1 /srv/bind ext4 rw 0 0\n/dev/sda1 /data ext4 rw 0 0\n",
            &[("/srv/bind", 8), ("/data", 8)],
        );
        assert_eq!(ids, ["/data"]);
        let ids = enumerate_with_devs(
            "/dev/sda1 /data ext4 rw 0 0\n/dev/sda1 /srv/bind ext4 rw 0 0\n",
            &[("/srv/bind", 8), ("/data", 8)],
        );
        assert_eq!(ids, ["/data"]);
    }

    #[test]
    fn a_real_device_name_beats_a_pseudo_name_on_the_same_device() {
        let ids = enumerate_with_devs(
            "tmpfs /a tmpfs rw 0 0\n/dev/sda1 /deeper/b ext4 rw 0 0\n",
            &[("/a", 9), ("/deeper/b", 9)],
        );
        assert_eq!(ids, ["/deeper/b"]);
    }

    #[test]
    fn an_overmounted_directory_reports_only_the_mount_on_top() {
        let rows = enumerate_usage_with_devs(
            "/dev/sda1 /mnt ext4 rw 0 0\n/dev/sdb1 /mnt ext4 rw 0 0\n/dev/sdc1 /home ext4 rw 0 0\n",
            &[("/mnt", 1), ("/home", 3)],
        );
        // The second `/mnt` line (2 KiB), not the first (1 KiB), is the mount on top.
        let rows: Vec<_> = rows.iter().map(|d| (d.id.as_str(), d.total_kib)).collect();
        assert_eq!(rows, [("/mnt", 2), ("/home", 3)]);
    }

    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    #[test]
    fn statvfs_reads_a_real_local_directory() {
        let usage = statvfs_usage(Path::new(".")).expect("the crate directory is stat-able");
        #[cfg(target_os = "linux")]
        assert_eq!(usage.id, ".");
        #[cfg(target_vendor = "apple")]
        assert!(Path::new(&usage.id).is_absolute());
        assert!(usage.total_kib > 0);
    }
}
