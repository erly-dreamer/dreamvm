//! Process-owned `prim_file` path-family continuations: directory listing, working
//! directory, path mutation, metadata, name conversion, and loader file reads.

use std::path::PathBuf;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetIntegerSignMagnitude,
};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_process::{ProcessBifContext, SelectedLoaderFileSource};
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::{Pid, RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
use erly_symbols::Atom;

use crate::path_collector::{PathCollection, PathCollector, PathPolicy};
use crate::trap::{
    FileReply, FileTrapTerminal, LIST_SLICE, admit_blocking_trap, file_resume_recipe,
    finish_function_clause, finish_reply,
};

struct ListDirSeed {
    caller: Pid,
    invalid_name: crate::reply::InvalidName,
    encoding: crate::NativeNameEncoding,
    kind: ListDirKind,
    source: Option<SelectedLoaderFileSource>,
}

#[derive(Clone, Copy)]
enum ListDirKind {
    PrimFile,
    Loader,
}

impl YieldingBifSeed for ListDirSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(ListDirContinuation {
            caller: self.caller,
            invalid_name: self.invalid_name,
            encoding: self.encoding,
            path: match self.kind {
                ListDirKind::PrimFile => PathCollector::new(*path),
                ListDirKind::Loader => PathCollector::for_loader_get_file(*path, self.encoding),
            },
            kind: self.kind,
            source: self.source,
        }))
    }
}

struct ListDirContinuation {
    caller: Pid,
    invalid_name: crate::reply::InvalidName,
    encoding: crate::NativeNameEncoding,
    path: PathCollector,
    kind: ListDirKind,
    source: Option<SelectedLoaderFileSource>,
}

#[derive(Clone, Copy)]
enum CwdReplyKind {
    PrimFile,
    Loader,
}

struct CwdSeed(CwdReplyKind);

impl YieldingBifSeed for CwdSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(CwdContinuation(self.0)))
    }
}

struct CwdContinuation(CwdReplyKind);

struct SetCwdSeed {
    encoding: crate::NativeNameEncoding,
}

impl YieldingBifSeed for SetCwdSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SetCwdContinuation {
            path: PathCollector::for_set_cwd(*path, self.encoding),
        }))
    }
}

struct SetCwdContinuation {
    path: PathCollector,
}

impl YieldingBifContinuation for SetCwdContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let path = match self.path.resume(context)? {
            PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            PathCollection::Invalid => {
                return finish_reply(context, FileReply::error_named("badarg"));
            }
            PathCollection::Untranslatable => {
                return finish_reply(context, FileReply::error_named("no_translation"));
            }
            PathCollection::Complete(path) => path,
        };
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |_token| {
                    let reply = match std::env::set_current_dir(&path) {
                        Ok(()) => FileReply::ok(),
                        Err(error) => crate::reply::selected_error_posix(
                            erly_file_host_core::posix::io_error_to_posix(&error),
                        ),
                    };
                    FileTrapTerminal::Return(reply)
                },
                file_resume_recipe,
                || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
            ),
        )
    }
}

#[derive(Clone, Copy)]
enum OnePathKind {
    Delete,
    MakeDir,
    DelDir,
    Altname,
    ReadLink { accept_raw_names: bool },
    ReadFile,
    LoaderReadFile,
    LoaderReadFileInfo,
    ReadFileInfo,
    ReadLinkInfo,
}

struct OnePathSeed {
    kind: OnePathKind,
    encoding: crate::NativeNameEncoding,
}

impl YieldingBifSeed for OnePathSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let path = PathCollector::for_mutation(*path, self.encoding);
        Ok(Box::new(OnePathContinuation {
            kind: self.kind,
            encoding: self.encoding,
            path,
        }))
    }
}

struct OnePathContinuation {
    kind: OnePathKind,
    encoding: crate::NativeNameEncoding,
    path: PathCollector,
}

impl YieldingBifContinuation for OnePathContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let path = match self.path.resume(context)? {
            PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            PathCollection::Invalid => {
                let reply = if matches!(
                    self.kind,
                    OnePathKind::LoaderReadFile | OnePathKind::LoaderReadFileInfo
                ) {
                    crate::reply::selected_error_atom()
                } else {
                    FileReply::error_named("badarg")
                };
                return finish_reply(context, reply);
            }
            PathCollection::Untranslatable => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            PathCollection::Complete(path) => path,
        };
        let kind = self.kind;
        let encoding = self.encoding;
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |token| {
                    let reply = match kind {
                        OnePathKind::Delete => {
                            selected_unit_reply(erly_file_host_core::fs_ops::delete(&path))
                        }
                        OnePathKind::MakeDir => {
                            selected_unit_reply(erly_file_host_core::fs_ops::make_dir(&path))
                        }
                        OnePathKind::DelDir => {
                            selected_unit_reply(erly_file_host_core::fs_ops::del_dir(&path))
                        }
                        // Pinned OTP's Unix efile_altname ignores the validated
                        // path and returns ENOTSUP without a filesystem query.
                        OnePathKind::Altname => FileReply::error_named("enotsup"),
                        OnePathKind::ReadLink { accept_raw_names } => {
                            match erly_file_host_core::fs_ops::read_link(&path) {
                                Ok(bytes) => crate::reply::selected_read_link_reply(
                                    bytes,
                                    accept_raw_names,
                                    encoding,
                                ),
                                Err(error) => crate::reply::selected_error_posix(error),
                            }
                        }
                        OnePathKind::ReadFile => {
                            match crate::ops::blocking_read_file(&path, &token) {
                                crate::ops::BlockingIo::Ok(bytes) => {
                                    crate::reply::selected_ok_binary(bytes)
                                }
                                crate::ops::BlockingIo::Posix(error) => {
                                    crate::reply::selected_error_posix(error)
                                }
                                crate::ops::BlockingIo::Closed => FileReply::error_named("closed"),
                            }
                        }
                        OnePathKind::LoaderReadFile => {
                            match crate::ops::blocking_read_file(&path, &token) {
                                crate::ops::BlockingIo::Ok(bytes) => {
                                    crate::reply::selected_ok_binary(bytes)
                                }
                                crate::ops::BlockingIo::Posix(_)
                                | crate::ops::BlockingIo::Closed => {
                                    crate::reply::selected_error_atom()
                                }
                            }
                        }
                        OnePathKind::ReadFileInfo => {
                            match erly_file_host_core::fs_ops::read_file_info(
                                &path,
                                erly_file::FileTimeFormat::Local,
                            ) {
                                Ok(info) => crate::reply::selected_ok_file_info(info),
                                Err(error) => crate::reply::selected_error_posix(error),
                            }
                        }
                        OnePathKind::LoaderReadFileInfo => {
                            match erly_file_host_core::fs_ops::read_file_info(
                                &path,
                                erly_file::FileTimeFormat::Local,
                            ) {
                                Ok(info) => crate::reply::selected_ok_file_info(info),
                                Err(_) => crate::reply::selected_error_atom(),
                            }
                        }
                        OnePathKind::ReadLinkInfo => {
                            match erly_file_host_core::fs_ops::read_link_info(
                                &path,
                                erly_file::FileTimeFormat::Local,
                            ) {
                                Ok(info) => crate::reply::selected_ok_file_info(info),
                                Err(error) => crate::reply::selected_error_posix(error),
                            }
                        }
                    };
                    FileTrapTerminal::Return(reply)
                },
                file_resume_recipe,
                move || {
                    let reply = if matches!(
                        kind,
                        OnePathKind::LoaderReadFile | OnePathKind::LoaderReadFileInfo
                    ) {
                        crate::reply::selected_error_atom()
                    } else {
                        FileReply::error_named("closed")
                    };
                    file_resume_recipe(FileTrapTerminal::Return(reply))
                },
            ),
        )
    }
}

struct LoaderGetFileSeed {
    caller: Pid,
    source: SelectedLoaderFileSource,
    encoding: crate::NativeNameEncoding,
}

impl YieldingBifSeed for LoaderGetFileSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(LoaderGetFileContinuation {
            caller: self.caller,
            source: self.source,
            encoding: self.encoding,
            path: PathCollector::for_loader_get_file(*path, self.encoding),
        }))
    }
}

struct LoaderGetFileContinuation {
    caller: Pid,
    source: SelectedLoaderFileSource,
    encoding: crate::NativeNameEncoding,
    path: PathCollector,
}

impl YieldingBifContinuation for LoaderGetFileContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let path = match self.path.resume(context)? {
            PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            PathCollection::Invalid => {
                return finish_reply(context, crate::reply::selected_error_atom());
            }
            PathCollection::Untranslatable => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            PathCollection::Complete(path) => path,
        };
        let source = self.source.clone();
        let encoding = self.encoding;
        let caller = self.caller.clone();
        let binary_target = self.path.binary;
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |token| {
                    let name = path.as_os_str().as_encoded_bytes();
                    let target = match (binary_target, encoding) {
                        (true, _) => String::new(),
                        (false, crate::NativeNameEncoding::Utf8) => std::str::from_utf8(name)
                            .expect("the atom/list collector emits valid UTF-8")
                            .to_owned(),
                        (false, crate::NativeNameEncoding::Latin1) => {
                            name.iter().map(|byte| char::from(*byte)).collect()
                        }
                    };
                    let basename = !name.contains(&b'/') && {
                        #[cfg(windows)]
                        {
                            !name.contains(&b'\\') && name.get(1) != Some(&b':')
                        }
                        #[cfg(not(windows))]
                        {
                            true
                        }
                    };
                    let search = basename && !source.paths().is_empty();
                    let count = if search { source.paths().len() } else { 1 };
                    let mut last_error = None;
                    for index in 0..count {
                        if token.is_cancelled() {
                            return FileTrapTerminal::Return(crate::reply::selected_error_atom());
                        }
                        let candidate = if search {
                            let mut joined = source.paths()[index].as_os_str().to_os_string();
                            joined.push("/");
                            joined.push(path.as_os_str());
                            PathBuf::from(joined)
                        } else {
                            path.clone()
                        };
                        let result = source
                            .read_virtual_file(&candidate)
                            .map(crate::ops::BlockingIo::Ok)
                            .unwrap_or_else(|| crate::ops::blocking_read_file(&candidate, &token));
                        match result {
                            crate::ops::BlockingIo::Ok(bytes) => {
                                let Some(full_name) = crate::reply::selected_decode_native_name(
                                    candidate.as_os_str().as_encoded_bytes(),
                                    encoding,
                                ) else {
                                    return FileTrapTerminal::Return(
                                        crate::reply::selected_error_atom(),
                                    );
                                };
                                return FileTrapTerminal::Return(FileReply::tuple([
                                    FileReply::ok(),
                                    FileReply::binary(bytes),
                                    full_name,
                                ]));
                            }
                            crate::ops::BlockingIo::Posix(reason) => {
                                let stop = reason == erly_file::PosixError::Emfile;
                                last_error = Some(reason);
                                if stop {
                                    break;
                                }
                            }
                            crate::ops::BlockingIo::Closed => {
                                return FileTrapTerminal::Return(
                                    crate::reply::selected_error_atom(),
                                );
                            }
                        }
                    }
                    let reply = crate::reply::selected_error_atom();
                    match last_error {
                        Some(reason)
                            if !matches!(
                                &reason,
                                erly_file::PosixError::Enoent
                                    | erly_file::PosixError::Enotdir
                                    | erly_file::PosixError::Einval
                            ) =>
                        {
                            FileTrapTerminal::LoaderFileError {
                                reply,
                                error: dreamvm_error::LoaderFileError::new(
                                    caller,
                                    target.into_boxed_str(),
                                    reason.to_atom_str().into(),
                                    dreamvm_error::LoaderFileOperation::GetFile,
                                ),
                            }
                        }
                        _ => FileTrapTerminal::Return(reply),
                    }
                },
                file_resume_recipe,
                || {
                    file_resume_recipe(
                        FileTrapTerminal::Return(crate::reply::selected_error_atom()),
                    )
                },
            ),
        )
    }
}

#[derive(Clone, Copy)]
enum MetadataTime {
    Local,
    Universal,
    Posix,
    Badarg,
}

impl MetadataTime {
    fn from_root(
        context: &mut YieldingResumeContext<'_>,
        value: YieldingRootId,
    ) -> Result<Self, YieldingResumeFailure> {
        let time = match context.atom_identity(value)? {
            Some(atom) if atom.as_str() == "local" => Self::Local,
            Some(atom) if atom.as_str() == "universal" => Self::Universal,
            Some(atom) if atom.as_str() == "posix" => Self::Posix,
            _ => Self::Badarg,
        };
        context.release_root(value)?;
        Ok(time)
    }

    fn host_format(self) -> erly_file::FileTimeFormat {
        match self {
            Self::Local => erly_file::FileTimeFormat::Local,
            Self::Universal => erly_file::FileTimeFormat::Universal,
            Self::Posix | Self::Badarg => erly_file::FileTimeFormat::Posix,
        }
    }
}

struct MetadataSeed {
    follow_links: bool,
    encoding: crate::NativeNameEncoding,
}

impl YieldingBifSeed for MetadataSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path, opts] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(MetadataContinuation {
            follow_links: self.follow_links,
            path: PathCollector::for_mutation(*path, self.encoding),
            options: MetadataOptions {
                opts: Some(*opts),
                time: None,
            },
        }))
    }
}

struct MetadataContinuation {
    follow_links: bool,
    path: PathCollector,
    options: MetadataOptions,
}

struct MetadataOptions {
    opts: Option<YieldingRootId>,
    time: Option<MetadataTime>,
}

impl MetadataOptions {
    fn parse_options(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        let opts = self.opts.ok_or(YieldingResumeFailure::BackendInvariant)?;
        for _ in 0..LIST_SLICE {
            match context.pop_list_root(opts)? {
                YieldingListCell::Nil => {
                    context.release_root(opts)?;
                    self.opts = None;
                    self.time = Some(MetadataTime::Local);
                    return Ok(None);
                }
                YieldingListCell::Improper => {
                    context.release_root(opts)?;
                    self.opts = None;
                    return finish_function_clause(context).map(Some);
                }
                YieldingListCell::Cons { head } => {
                    // prim_file.erl's proplist_get_value/3 stops at the first
                    // matching bare key or {Key, Value} tuple. An improper
                    // tail after that match is never examined.
                    if context
                        .atom_identity(head)?
                        .is_some_and(|atom| atom.as_str() == "time")
                    {
                        context.release_root(head)?;
                        context.release_root(opts)?;
                        self.opts = None;
                        self.time = Some(MetadataTime::Badarg);
                        return Ok(None);
                    }
                    if context.tuple_arity(head)? == Some(2) {
                        let key = context.retain_tuple_element(head, 0)?;
                        let is_time = context
                            .atom_identity(key)?
                            .is_some_and(|atom| atom.as_str() == "time");
                        context.release_root(key)?;
                        if is_time {
                            let value = context.retain_tuple_element(head, 1)?;
                            let time = MetadataTime::from_root(context, value)?;
                            context.release_root(head)?;
                            context.release_root(opts)?;
                            self.opts = None;
                            self.time = Some(time);
                            return Ok(None);
                        }
                    }
                    context.release_root(head)?;
                }
            }
        }
        Ok(Some(YieldingBifStep::Yielded { reductions: 1 }))
    }
}

impl YieldingBifContinuation for MetadataContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.options.time.is_none()
            && let Some(step) = self.options.parse_options(context)?
        {
            return Ok(step);
        }
        let path = match self.path.resume(context)? {
            PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            PathCollection::Invalid => {
                return finish_reply(context, FileReply::error_named("badarg"));
            }
            PathCollection::Untranslatable => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            PathCollection::Complete(path) => path,
        };
        let time = self
            .options
            .time
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let fmt = time.host_format();
        let badarg_on_success = matches!(time, MetadataTime::Badarg);
        let follow_links = self.follow_links;
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |_token| {
                    let result = if follow_links {
                        erly_file_host_core::fs_ops::read_file_info(&path, fmt)
                    } else {
                        erly_file_host_core::fs_ops::read_link_info(&path, fmt)
                    };
                    let reply = match result {
                        Ok(_) if badarg_on_success => FileReply::error_named("badarg"),
                        Ok(info) => crate::reply::selected_ok_file_info(info),
                        Err(error) => crate::reply::selected_error_posix(error),
                    };
                    FileTrapTerminal::Return(reply)
                },
                file_resume_recipe,
                || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
            ),
        )
    }
}

// OTP erl_unicode.c prim_file_internal_name2native_1 converts character
// lists using the filename encoding, but treats binary names as raw bytes.
// The existing Open collector has the same nested-list and NUL policy.
#[cfg(unix)]
struct NameToNativeSeed(crate::NativeNameEncoding);

#[cfg(unix)]
impl YieldingBifSeed for NameToNativeSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [root] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let mut path = PathCollector::new(*root);
        path.policy = PathPolicy::Open(self.0);
        path.preadmit_list = true;
        Ok(Box::new(NameToNativeContinuation {
            path,
            bytes: None,
            terminated: false,
            invalid: false,
        }))
    }
}

#[cfg(unix)]
struct NameToNativeContinuation {
    path: PathCollector,
    bytes: Option<Vec<u8>>,
    terminated: bool,
    invalid: bool,
}

#[cfg(unix)]
impl YieldingBifContinuation for NameToNativeContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        use std::os::unix::ffi::OsStringExt as _;

        if self.bytes.is_none() && !self.invalid {
            match self.path.resume(context)? {
                PathCollection::Pending => {
                    return Ok(YieldingBifStep::Yielded { reductions: 1 });
                }
                PathCollection::Invalid => self.invalid = true,
                PathCollection::Untranslatable => {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
                PathCollection::Complete(path) => {
                    self.bytes = Some(path.into_os_string().into_vec());
                }
            }
        }
        if self.invalid {
            context.raise_badarg()?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        let bytes = self
            .bytes
            .as_mut()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if !self.terminated {
            bytes
                .try_reserve_exact(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            bytes.push(0);
            self.terminated = true;
        }
        // Keep the completed source until publication succeeds. A rejected
        // destination retries the same bytes, without another conversion or NUL.
        let mut output = Vec::new();
        output
            .try_reserve_exact(bytes.len())
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        output.extend_from_slice(bytes);
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(output))?;
            builder.select_result(result)
        })?;
        Ok(YieldingBifStep::Complete { reductions: 1 })
    }
}

/// Encode a Unix filename for OTP's native file leaves and add one NUL byte.
///
/// Binary names preserve their bytes. Nested proper character lists use the
/// VM's filename encoding. Atoms, NUL characters, invalid codepoints, improper
/// lists, and binary elements inside lists raise `badarg`.
#[cfg(unix)]
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "internal_name2native",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn prim_file_internal_name2native_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(NameToNativeSeed(
        crate::encoding::resolve_native_name_encoding(),
    )))
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum MetadataOperation {
    Owner { uid: i32, gid: i32 },
    Permissions(u32),
    Time { accessed: i64, modified: i64 },
}

#[cfg(unix)]
struct MetadataWriteSeed(MetadataOperation);

#[cfg(unix)]
impl YieldingBifSeed for MetadataWriteSeed {
    fn root_seed_count(&self) -> usize {
        1
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [path] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let mut path = PathCollector::new(*path);
        path.policy = PathPolicy::NativeEncoded;
        Ok(Box::new(MetadataWriteContinuation {
            operation: self.0,
            path,
        }))
    }
}

#[cfg(unix)]
struct MetadataWriteContinuation {
    operation: MetadataOperation,
    path: PathCollector,
}

#[cfg(unix)]
impl YieldingBifContinuation for MetadataWriteContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let path = match self.path.resume(context)? {
            PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            PathCollection::Invalid => {
                return finish_reply(context, FileReply::error_named("einval"));
            }
            PathCollection::Untranslatable => return Err(YieldingResumeFailure::BackendInvariant),
            PathCollection::Complete(path) => path,
        };
        let operation = self.operation;
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |_token| match run_metadata_operation(&path, operation) {
                    Ok(()) => FileTrapTerminal::Return(FileReply::ok()),
                    Err(error) => FileTrapTerminal::Return(FileReply::error(
                        crate::errno::errno_to_atom(error),
                    )),
                },
                file_resume_recipe,
                || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
            ),
        )
    }
}

// Each private NIF performs exactly one operation. The OTP wrapper owns
// ordering and partial failures; do not call the combined write-info helper.
#[cfg(unix)]
fn run_metadata_operation(
    path: &std::path::Path,
    operation: MetadataOperation,
) -> rustix::io::Result<()> {
    use rustix::fs::{AtFlags, CWD, Gid, Mode, Timestamps, Uid, chmodat, chownat, utimensat};
    match operation {
        MetadataOperation::Owner { uid, gid } => chownat(
            CWD,
            path,
            (uid != -1).then(|| Uid::from_raw(uid as u32)),
            (gid != -1).then(|| Gid::from_raw(gid as u32)),
            AtFlags::empty(),
        ),
        MetadataOperation::Permissions(permissions) => {
            // unix_prim_file.c masks out immutable/type/sticky bits and
            // retries without set-id bits after any first chmod failure.
            let mode = permissions & 0o6777;
            chmodat(CWD, path, Mode::from_bits_truncate(mode), AtFlags::empty()).or_else(|_| {
                chmodat(
                    CWD,
                    path,
                    Mode::from_bits_truncate(mode & !0o6000),
                    AtFlags::empty(),
                )
            })
        }
        MetadataOperation::Time { accessed, modified } => utimensat(
            CWD,
            path,
            &Timestamps {
                last_access: rustix::fs::Timespec {
                    tv_sec: accessed,
                    tv_nsec: 0,
                },
                last_modification: rustix::fs::Timespec {
                    tv_sec: modified,
                    tv_nsec: 0,
                },
            },
            AtFlags::empty(),
        ),
    }
}

#[cfg(unix)]
fn metadata_integer(args: &BifArgs<'_>, index: usize) -> Result<Option<i64>, ExceptionSpec> {
    match args.with_term_ref(index, |term| term.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => Ok(i64::try_from(value).ok()),
        Ok(Ok(RegionSetIntegerSignMagnitude::Negative(value))) => Ok(if value == (1_u64 << 63) {
            Some(i64::MIN)
        } else {
            i64::try_from(value).ok().and_then(i64::checked_neg)
        }),
        Ok(Ok(_)) => Ok(None),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(unix)]
fn start_metadata<'call>(
    call: &mut NativeCall<'call>,
    operation: Result<Option<MetadataOperation>, ExceptionSpec>,
) -> NativeOutcome<'call> {
    match operation {
        Ok(Some(operation)) => {
            NativeOutcome::YieldingBifStart(YieldingBifStart::new(MetadataWriteSeed(operation)))
        }
        Ok(None) => call
            .raise(ExceptionSpec::Badarg)
            .expect("rejected metadata leaves the exception terminal available"),
        Err(exception) => call
            .raise(exception)
            .expect("metadata projection failure leaves the exception terminal available"),
    }
}

/// Set one encoded Unix path's owner and group through OTP's private NIF.
#[cfg(unix)]
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "set_owner_nif",
    arity = 3,
    cost = 5,
    charge_owner = "continuation",
    visibility = "private_nif"
)]
pub fn prim_file_set_owner_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operation = (|| {
        let Some(uid) = metadata_integer(&args, 1)?.and_then(|value| i32::try_from(value).ok())
        else {
            return Ok(None);
        };
        let Some(gid) = metadata_integer(&args, 2)?.and_then(|value| i32::try_from(value).ok())
        else {
            return Ok(None);
        };
        Ok(Some(MetadataOperation::Owner { uid, gid }))
    })();
    start_metadata(call, operation)
}

/// Set one encoded Unix path's permissions through OTP's private NIF.
#[cfg(unix)]
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "set_permissions_nif",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    visibility = "private_nif"
)]
pub fn prim_file_set_permissions_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operation = metadata_integer(&args, 1).map(|value| {
        value
            .and_then(|value| u32::try_from(value).ok())
            .map(MetadataOperation::Permissions)
    });
    start_metadata(call, operation)
}

/// Set access and modification seconds through OTP's private Unix NIF.
/// The creation time is validated but Unix does not apply it.
#[cfg(unix)]
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "set_time_nif",
    arity = 4,
    cost = 5,
    charge_owner = "continuation",
    visibility = "private_nif"
)]
pub fn prim_file_set_time_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let operation = (|| {
        let Some(accessed) = metadata_integer(&args, 1)? else {
            return Ok(None);
        };
        let Some(modified) = metadata_integer(&args, 2)? else {
            return Ok(None);
        };
        let Some(_created) = metadata_integer(&args, 3)? else {
            return Ok(None);
        };
        Ok(Some(MetadataOperation::Time { accessed, modified }))
    })();
    start_metadata(call, operation)
}

fn selected_unit_reply(result: Result<(), erly_file::PosixError>) -> FileReply {
    match result {
        Ok(()) => FileReply::ok(),
        Err(error) => crate::reply::selected_error_posix(error),
    }
}

#[derive(Clone, Copy)]
enum PathPairKind {
    Rename,
    MakeLink,
    MakeSymlink,
}

struct PathPairSeed {
    kind: PathPairKind,
    encoding: crate::NativeNameEncoding,
}

impl YieldingBifSeed for PathPairSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 2).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [from, to] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(PathPairContinuation {
            kind: self.kind,
            from: PathCollector::for_mutation(*from, self.encoding),
            to: PathCollector::for_mutation(*to, self.encoding),
            from_path: None,
        }))
    }
}

struct PathPairContinuation {
    kind: PathPairKind,
    from: PathCollector,
    to: PathCollector,
    from_path: Option<PathBuf>,
}

impl YieldingBifContinuation for PathPairContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.from_path.is_none() {
            self.from_path = match self.from.resume(context)? {
                PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
                PathCollection::Invalid => {
                    context.release_root(self.to.root)?;
                    return finish_reply(context, FileReply::error_named("badarg"));
                }
                PathCollection::Untranslatable => {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
                PathCollection::Complete(path) => Some(path),
            };
        }
        let to = match self.to.resume(context)? {
            PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            PathCollection::Invalid => {
                return finish_reply(context, FileReply::error_named("badarg"));
            }
            PathCollection::Untranslatable => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            PathCollection::Complete(path) => path,
        };
        let from = self
            .from_path
            .take()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let kind = self.kind;
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |_token| {
                    let result = match kind {
                        PathPairKind::Rename => erly_file_host_core::fs_ops::rename(&from, &to),
                        PathPairKind::MakeLink => {
                            erly_file_host_core::fs_ops::make_link(&from, &to)
                        }
                        PathPairKind::MakeSymlink => {
                            erly_file_host_core::fs_ops::make_symlink(&from, &to)
                        }
                    };
                    FileTrapTerminal::Return(match result {
                        Ok(()) => FileReply::ok(),
                        Err(error) => crate::reply::selected_error_posix(error),
                    })
                },
                file_resume_recipe,
                || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
            ),
        )
    }
}

impl YieldingBifContinuation for CwdContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let kind = self.0;
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |_token| {
                    let reply = match erly_file_host_core::fs_ops::cwd_raw() {
                        Ok(path) => {
                            crate::reply::selected_ok_charlist(path.as_os_str().as_encoded_bytes())
                        }
                        Err(error) => match kind {
                            CwdReplyKind::PrimFile => crate::reply::selected_error_posix(
                                erly_file_host_core::posix::io_error_to_posix(&error),
                            ),
                            CwdReplyKind::Loader => crate::reply::selected_error_atom(),
                        },
                    };
                    FileTrapTerminal::Return(reply)
                },
                file_resume_recipe,
                move || {
                    let reply = match kind {
                        CwdReplyKind::PrimFile => FileReply::error_named("closed"),
                        CwdReplyKind::Loader => crate::reply::selected_error_atom(),
                    };
                    file_resume_recipe(FileTrapTerminal::Return(reply))
                },
            ),
        )
    }
}

impl YieldingBifContinuation for ListDirContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let path = match self.path.resume(context)? {
            PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
            PathCollection::Invalid => {
                let reply = match self.kind {
                    ListDirKind::PrimFile => FileReply::error(Atom::known("badarg")),
                    ListDirKind::Loader => crate::reply::selected_error_atom(),
                };
                return finish_reply(context, reply);
            }
            PathCollection::Untranslatable => {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            PathCollection::Complete(path) => path,
        };
        let caller = self.caller.clone();
        let invalid_name = self.invalid_name;
        let encoding = self.encoding;
        let kind = self.kind;
        let source = self.source.clone();
        let target = if matches!(kind, ListDirKind::Loader) {
            let bytes = path.as_os_str().as_encoded_bytes();
            if self.path.binary {
                String::new()
            } else {
                match encoding {
                    crate::NativeNameEncoding::Utf8 => std::str::from_utf8(bytes)
                        .expect("the loader list collector emits valid UTF-8")
                        .to_owned(),
                    crate::NativeNameEncoding::Latin1 => {
                        bytes.iter().map(|byte| char::from(*byte)).collect()
                    }
                }
            }
        } else {
            String::new()
        };
        admit_blocking_trap(
            context,
            trap_blocking_resume_future_with(
                move |token| match kind {
                    ListDirKind::PrimFile => crate::ops::blocking_selected_list_dir(
                        &path,
                        &caller,
                        invalid_name,
                        encoding,
                        &token,
                    ),
                    ListDirKind::Loader => crate::ops::blocking_selected_loader_list_dir(
                        &path,
                        &caller,
                        target,
                        source
                            .as_ref()
                            .expect("loader listing retains its virtual source snapshot"),
                        invalid_name,
                        encoding,
                        &token,
                    ),
                },
                file_resume_recipe,
                move || {
                    let reply = match kind {
                        ListDirKind::PrimFile => FileReply::error_named("closed"),
                        ListDirKind::Loader => crate::reply::selected_error_atom(),
                    };
                    file_resume_recipe(FileTrapTerminal::Return(reply))
                },
            ),
        )
    }
}

/// Selected lexical `prim_file:list_dir/1` provider.
///
/// The process-owned continuation projects the filename into host bytes before
/// dirty-I/O admission. The worker and resume recipe therefore retain no
/// resident word or lexical capability while the process is parked.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "list_dir",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn list_dir_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
            .expect("a mismatched selected file caller leaves the exception terminal available");
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(ListDirSeed {
        caller: caller.clone(),
        invalid_name: crate::reply::list_dir_invalid_name(),
        encoding: crate::encoding::resolve_native_name_encoding(),
        kind: ListDirKind::PrimFile,
        source: None,
    }))
}

/// Selected lexical `prim_file:list_dir_all/1` provider.
///
/// OTP retains undecodable names as binaries for this form, independent of
/// the filename warning policy. It shares the rooted path collector and
/// process-owned terminal with `list_dir/1`.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "list_dir_all",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn list_dir_all_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
            .expect("a mismatched selected file caller leaves the exception terminal available");
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(ListDirSeed {
        caller: caller.clone(),
        invalid_name: crate::reply::InvalidName::KeepAsBinary,
        encoding: crate::encoding::resolve_native_name_encoding(),
        kind: ListDirKind::PrimFile,
        source: None,
    }))
}

/// List a host or `.ez` directory for OTP's loader with its bare error contract.
///
/// The interpreter resolves embedded archive directories first. The host
/// continuation keeps its path rooted until projection, then lets the dirty
/// worker query its frozen archive snapshot before the host filesystem. It
/// publishes filename warnings or an uncommon POSIX logger event before the
/// caller's return.
#[dreamvm_bif_macro::bif(
    module = "erl_prim_loader",
    name = "list_dir",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn erl_prim_loader_list_dir_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("a mismatched loader caller leaves the exception terminal available");
    }
    let Some(source) = process.take_loader_file_source() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("a missing loader snapshot leaves the exception terminal available");
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(ListDirSeed {
        caller: caller.clone(),
        invalid_name: crate::reply::list_dir_invalid_name(),
        encoding: crate::encoding::resolve_native_name_encoding(),
        kind: ListDirKind::Loader,
        source: Some(source),
    }))
}

/// Query the host cwd on the blocking pool and build the OTP reply in the
/// resumed caller. No process-owned value crosses the worker boundary.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "get_cwd",
    arity = 0,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn prim_file_get_cwd_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(CwdSeed(CwdReplyKind::PrimFile)))
}

/// Set the Unix working directory after the bytecode wrapper's filename
/// translatability and encoding checks, then build its reply at the caller.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "set_cwd",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn prim_file_set_cwd_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SetCwdSeed {
        encoding: crate::encoding::resolve_native_name_encoding(),
    }))
}

fn start_one_path<'call>(kind: OnePathKind) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(OnePathSeed {
        kind,
        encoding: crate::encoding::resolve_native_name_encoding(),
    }))
}

/// Delete one path after the rooted filename projection completes.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "delete",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_delete_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::Delete)
}

/// Create one directory without recursively creating parents.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "make_dir",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_make_dir_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::MakeDir)
}

/// Remove one empty directory through the shared POSIX host adapter.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "del_dir",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_del_dir_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::DelDir)
}

/// Validate the path before the Unix NIF's dirty-I/O ENOTSUP result.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "altname",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn prim_file_altname_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::Altname)
}

/// Read a symlink target, reporting an undecodable native name as `einval`.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_link",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_read_link_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::ReadLink {
        accept_raw_names: false,
    })
}

/// Read a symlink target, retaining an undecodable name as a raw binary.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_link_all",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_read_link_all_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::ReadLink {
        accept_raw_names: true,
    })
}

/// Read a whole file as bytes through the cancellable dirty-I/O worker.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_file",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn prim_file_read_file_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::ReadFile)
}

/// Read a host file for the loader, collapsing failures to its bare `error`.
#[dreamvm_bif_macro::bif(
    module = "erl_prim_loader",
    name = "read_file",
    arity = 1,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn erl_prim_loader_read_file_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::LoaderReadFile)
}

/// Search one frozen loader path and read the first matching host or archive
/// candidate on the cancellable worker.
#[dreamvm_bif_macro::bif(
    module = "erl_prim_loader",
    name = "get_file",
    arity = 1,
    cost = 10,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn erl_prim_loader_get_file_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
            .expect("a mismatched loader caller leaves the exception terminal available");
    }
    let Some(source) = process.take_loader_file_source() else {
        return call
            .raise(dreamvm_bif_traits::ExceptionSpec::RustPanic)
            .expect("a missing loader snapshot leaves the exception terminal available");
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(LoaderGetFileSeed {
        caller: caller.clone(),
        source,
        encoding: crate::encoding::resolve_native_name_encoding(),
    }))
}

/// Stat one host file for the loader, collapsing failures to bare `error`.
#[dreamvm_bif_macro::bif(
    module = "erl_prim_loader",
    name = "read_file_info",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn erl_prim_loader_read_file_info_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::LoaderReadFileInfo)
}

/// Stat one path using OTP's default local-time metadata format.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_file_info",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_read_file_info1_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::ReadFileInfo)
}

/// Lstat one path using OTP's default local-time metadata format.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_link_info",
    arity = 1,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_read_link_info1_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_one_path(OnePathKind::ReadLinkInfo)
}

fn start_metadata_with_options<'call>(follow_links: bool) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(MetadataSeed {
        follow_links,
        encoding: crate::encoding::resolve_native_name_encoding(),
    }))
}

/// Stat one path with OTP's first-match `{time, Value}` option rules.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_file_info",
    arity = 2,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_read_file_info2_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_metadata_with_options(true)
}

/// Lstat one path with OTP's first-match `{time, Value}` option rules.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_link_info",
    arity = 2,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_read_link_info2_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_metadata_with_options(false)
}

fn start_path_pair<'call>(kind: PathPairKind) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(PathPairSeed {
        kind,
        encoding: crate::encoding::resolve_native_name_encoding(),
    }))
}

/// Rename a path after both rooted filenames pass OTP's encoding checks.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "rename",
    arity = 2,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_rename_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_path_pair(PathPairKind::Rename)
}

/// Make a hard link with two rooted path arguments.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "make_link",
    arity = 2,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_make_link_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_path_pair(PathPairKind::MakeLink)
}

/// Make a symbolic link with two rooted path arguments.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "make_symlink",
    arity = 2,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn prim_file_make_symlink_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    start_path_pair(PathPairKind::MakeSymlink)
}

/// Unix rejects every C-int drive index after OTP's `enif_get_int` check.
///
/// `prim_file:get_cwd/1` validates the drive spelling in its bytecode. This
/// private NIF only checks the integer domain and returns the Unix host result.
#[cfg(unix)]
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "get_device_cwd_nif",
    arity = 1,
    cost = 1,
    visibility = "private_nif"
)]
pub fn prim_file_get_device_cwd_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let in_c_int_range = match args.with_term_ref(0, |drive| drive.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => {
            value <= std::ffi::c_int::MAX as u64
        }
        Ok(Ok(RegionSetIntegerSignMagnitude::Negative(magnitude))) => {
            magnitude <= u64::from(std::ffi::c_int::MAX as u32) + 1
        }
        Ok(Ok(_)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_device_cwd_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_device_cwd_raise(call, ExceptionSpec::RustPanic),
    };
    if !in_c_int_range {
        return selected_device_cwd_raise(call, ExceptionSpec::Badarg);
    }
    match call.return_built(args, &[], |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let enotsup = builder.atom(Atom::known("enotsup"))?;
        let reply = builder.tuple(&[error, enotsup])?;
        builder.select(reply)
    }) {
        Ok(outcome) => outcome,
        Err(
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ),
        ) => selected_device_cwd_raise(call, ExceptionSpec::SystemLimit),
        Err(_) => selected_device_cwd_raise(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(unix)]
fn selected_device_cwd_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected device cwd projection leaves the exception terminal available")
}

/// The loader's cwd query uses the same host operation and returns the bare
/// `error` atom for every host failure.
#[dreamvm_bif_macro::bif(
    module = "erl_prim_loader",
    name = "get_cwd",
    arity = 0,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn erl_prim_loader_get_cwd_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(CwdSeed(CwdReplyKind::Loader)))
}
