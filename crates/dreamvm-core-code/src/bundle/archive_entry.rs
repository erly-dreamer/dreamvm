use std::fmt;
use std::io::{self, Read};

/// Maximum inflated size of one entry read from a code-source archive.
///
/// This applies to embedded runtime archives, primary escript archives, and
/// `.ez` application archives. It is a correctness bound: ZIP metadata and
/// compressed input must not be able to request an unbounded allocation.
pub const MAX_ARCHIVE_ENTRY_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug)]
pub(crate) enum ArchiveEntryReadError {
    Io(io::Error),
    TooLarge { size: u64, limit: u64 },
    Allocation,
}

impl fmt::Display for ArchiveEntryReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::TooLarge { size, limit } => {
                write!(f, "archive entry is {size} bytes; limit is {limit} bytes")
            }
            Self::Allocation => f.write_str("archive entry allocation failed"),
        }
    }
}

pub(crate) fn read_archive_entry(
    reader: &mut impl Read,
    declared_size: u64,
) -> Result<Vec<u8>, ArchiveEntryReadError> {
    read_archive_entry_with_limit(reader, declared_size, MAX_ARCHIVE_ENTRY_BYTES)
}

/// Read one archive entry, treating `declared_size` as a capacity hint and an
/// early reject bound rather than an integrity promise.
///
/// `declared_size` seeds the initial reservation and rejects entries that
/// declare more than `limit` bytes before reading. The hard bound while
/// reading is `limit` alone: a source that inflates past the declared size is
/// cut off at the cap and reported as [`ArchiveEntryReadError::TooLarge`].
/// A successful read therefore makes no claim that the returned length equals
/// `declared_size`; callers that need declared-vs-actual or digest checks
/// apply them to the returned bytes themselves.
pub(super) fn read_archive_entry_with_limit(
    reader: &mut impl Read,
    declared_size: u64,
    limit: u64,
) -> Result<Vec<u8>, ArchiveEntryReadError> {
    if declared_size > limit {
        return Err(ArchiveEntryReadError::TooLarge {
            size: declared_size,
            limit,
        });
    }

    let initial_capacity =
        usize::try_from(declared_size).map_err(|_| ArchiveEntryReadError::TooLarge {
            size: declared_size,
            limit,
        })?;
    let limit = usize::try_from(limit).map_err(|_| ArchiveEntryReadError::Allocation)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(initial_capacity)
        .map_err(|_| ArchiveEntryReadError::Allocation)?;

    let mut chunk = [0u8; 8192];
    loop {
        let remaining = limit.saturating_sub(bytes.len());
        if remaining == 0 {
            let mut extra = [0u8; 1];
            let read = reader.read(&mut extra).map_err(ArchiveEntryReadError::Io)?;
            if read != 0 {
                return Err(ArchiveEntryReadError::TooLarge {
                    size: limit as u64 + 1,
                    limit: limit as u64,
                });
            }
            break;
        }

        let read_len = remaining.min(chunk.len());
        let read = reader
            .read(&mut chunk[..read_len])
            .map_err(ArchiveEntryReadError::Io)?;
        if read == 0 {
            break;
        }
        let needed = bytes.len() + read;
        if bytes.capacity() < needed {
            let target_capacity = bytes
                .capacity()
                .max(1)
                .saturating_mul(2)
                .max(needed)
                .min(limit);
            bytes
                .try_reserve_exact(target_capacity - bytes.len())
                .map_err(|_| ArchiveEntryReadError::Allocation)?;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }

    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn rejects_an_oversized_declared_entry_before_reading() {
        struct Unreadable;
        impl Read for Unreadable {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("oversized entries must be rejected before reading")
            }
        }
        assert!(matches!(
            read_archive_entry_with_limit(&mut Unreadable, 9, 8),
            Err(ArchiveEntryReadError::TooLarge { size: 9, limit: 8 })
        ));
    }

    #[test]
    fn bounds_inflation_when_the_declared_size_is_too_small() {
        assert!(matches!(
            read_archive_entry_with_limit(&mut Cursor::new([0u8; 9]), 1, 8),
            Err(ArchiveEntryReadError::TooLarge { size: 9, limit: 8 })
        ));
    }

    #[test]
    fn reads_an_entry_within_the_bound() {
        assert_eq!(
            read_archive_entry_with_limit(&mut Cursor::new(b"beam"), 4, 8).unwrap(),
            b"beam"
        );
        assert_eq!(
            read_archive_entry_with_limit(&mut Cursor::new(b"12345678"), 8, 8).unwrap(),
            b"12345678"
        );
    }
}
