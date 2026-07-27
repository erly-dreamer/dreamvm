//! Progress-checked write loops shared by bulk file operations.

use erly_file::PosixError;

/// Write every byte in `data`, rejecting a non-empty zero-progress write.
///
/// `std::io::Write::write_all` classifies the same condition as
/// `ErrorKind::WriteZero`; erly's file boundary maps that kind to `enospc`.
/// Keeping the mapping here avoids spinning a dirty-I/O worker forever when a
/// writer returns success without consuming input.
pub(crate) fn write_all_with(
    data: &[u8],
    mut write: impl FnMut(&[u8]) -> Result<usize, PosixError>,
) -> Result<(), PosixError> {
    let mut written = 0;
    while written < data.len() {
        let advanced = write(&data[written..])?;
        if advanced == 0 {
            return Err(PosixError::Enospc);
        }
        debug_assert!(advanced <= data.len() - written);
        written += advanced;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_writes_advance_until_the_chunk_is_complete() {
        let mut calls = 0;
        let result = write_all_with(b"abcdef", |remaining| {
            calls += 1;
            Ok(remaining.len().min(2))
        });
        assert_eq!(result, Ok(()));
        assert_eq!(calls, 3);
    }

    #[test]
    fn zero_progress_is_a_typed_error_instead_of_a_spin() {
        let result = write_all_with(b"x", |_| Ok(0));
        assert_eq!(result, Err(PosixError::Enospc));
    }
}
