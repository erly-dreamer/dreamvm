//! Selected lexical file entry and host-only directory/read workers.

use std::io::{ErrorKind, Read as _};
use std::path::Path;

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall};
use dreamvm_resources::cancel::CancelToken;
use erly_file::PosixError;
use erly_file_host_core::posix::io_error_to_posix;

/// Selected lexical `file:native_name_encoding/0` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "file", name = "native_name_encoding", arity = 0, cost = 1)]
pub fn bif_file_native_name_encoding_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let atom = match crate::encoding::resolve_native_name_encoding() {
        crate::NativeNameEncoding::Utf8 => erly_symbols::Atom::known("utf8"),
        crate::NativeNameEncoding::Latin1 => erly_symbols::Atom::known("latin1"),
    };
    call.return_atom(args, atom).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected filename-encoding return leaves the exception terminal available")
    })
}

pub(crate) enum BlockingIo<T> {
    Ok(T),
    Posix(PosixError),
    Closed,
}

pub(crate) fn blocking_read_file(path: &Path, token: &CancelToken) -> BlockingIo<Vec<u8>> {
    if token.is_cancelled() {
        return BlockingIo::Closed;
    }
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
    };
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        if token.is_cancelled() {
            return BlockingIo::Closed;
        }
        match file.read(&mut chunk) {
            Ok(0) => return BlockingIo::Ok(bytes),
            Ok(read) => bytes.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
        }
    }
}

fn blocking_list_dir(path: &Path, token: &CancelToken) -> BlockingIo<Vec<Vec<u8>>> {
    if token.is_cancelled() {
        return BlockingIo::Closed;
    }
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        if token.is_cancelled() {
            return BlockingIo::Closed;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return BlockingIo::Posix(io_error_to_posix(&error)),
        };
        names.push(os_name_bytes(&entry.file_name()));
    }
    BlockingIo::Ok(names)
}

/// Complete one selected directory listing as a host-only resume terminal.
///
/// The worker retains only the canonical caller identity and raw filesystem
/// bytes. Filename warnings stay as purpose-specific descriptions until the
/// scheduler prepares their current group-leader and timestamp metadata.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn blocking_selected_list_dir(
    path: &Path,
    caller: &dreamvm_term::Pid,
    invalid_name: crate::reply::InvalidName,
    encoding: crate::NativeNameEncoding,
    token: &CancelToken,
) -> crate::trap::FileTrapTerminal {
    match blocking_list_dir(path, token) {
        BlockingIo::Ok(names) => {
            let result = crate::reply::selected_list_dir_reply_in_encoding(
                names,
                invalid_name,
                encoding,
                |raw_name| dreamvm_error::FilenameWarning::new(caller.clone(), raw_name),
            );
            crate::trap::FileTrapTerminal::PrimFileListDir {
                reply: result.reply,
                warnings: result.warnings,
            }
        }
        BlockingIo::Posix(posix) => {
            crate::trap::FileTrapTerminal::Return(crate::reply::selected_error_posix(posix))
        }
        BlockingIo::Closed => crate::trap::FileTrapTerminal::Return(
            crate::reply::selected_error_named_reason("closed"),
        ),
    }
}

/// Complete one loader host listing with OTP's bare error and logger policy.
///
/// Successful listings share `prim_file:list_dir/1`'s selected filename
/// conversion and warning transaction. The loader's `check_file_result/3`
/// then collapses a translation failure to bare `error`.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn blocking_selected_loader_list_dir(
    path: &Path,
    caller: &dreamvm_term::Pid,
    target: String,
    source: &dreamvm_process::SelectedLoaderFileSource,
    invalid_name: crate::reply::InvalidName,
    encoding: crate::NativeNameEncoding,
    token: &CancelToken,
) -> crate::trap::FileTrapTerminal {
    if token.is_cancelled() {
        return crate::trap::FileTrapTerminal::Return(crate::reply::selected_error_atom());
    }
    if let Some(virtual_names) = source.list_virtual_dir(path) {
        let reply = match virtual_names {
            Some(names) => {
                let names = names.into_iter().map(|name| {
                    crate::trap::FileReply::list(
                        name.chars()
                            .map(|character| crate::trap::FileReply::integer(u32::from(character))),
                    )
                });
                crate::trap::FileReply::ok_value(crate::trap::FileReply::list(names))
            }
            None => crate::reply::selected_error_atom(),
        };
        return crate::trap::FileTrapTerminal::Return(reply);
    }
    match blocking_list_dir(path, token) {
        BlockingIo::Ok(names) => {
            let result = crate::reply::selected_list_dir_reply_in_encoding(
                names,
                invalid_name,
                encoding,
                |raw_name| dreamvm_error::FilenameWarning::new(caller.clone(), raw_name),
            );
            if matches!(
                &result.reply,
                crate::trap::FileReply::Tuple(fields)
                    if matches!(fields.first(), Some(crate::trap::FileReply::Atom(atom)) if atom.as_str() == "error")
            ) {
                crate::trap::FileTrapTerminal::Return(crate::reply::selected_error_atom())
            } else {
                crate::trap::FileTrapTerminal::PrimFileListDir {
                    reply: result.reply,
                    warnings: result.warnings,
                }
            }
        }
        BlockingIo::Posix(reason) => {
            let reply = crate::reply::selected_error_atom();
            if matches!(
                &reason,
                erly_file::PosixError::Enoent
                    | erly_file::PosixError::Enotdir
                    | erly_file::PosixError::Einval
            ) {
                crate::trap::FileTrapTerminal::Return(reply)
            } else {
                crate::trap::FileTrapTerminal::LoaderFileError {
                    reply,
                    error: dreamvm_error::LoaderFileError::new(
                        caller.clone(),
                        target.into_boxed_str(),
                        reason.to_atom_str().into(),
                        dreamvm_error::LoaderFileOperation::ListDir,
                    ),
                }
            }
        }
        BlockingIo::Closed => {
            crate::trap::FileTrapTerminal::Return(crate::reply::selected_error_atom())
        }
    }
}

#[cfg(unix)]
fn os_name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    name.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_name_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    name.to_string_lossy().into_owned().into_bytes()
}
