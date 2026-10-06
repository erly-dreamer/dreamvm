//! Process-owned `prim_file` positioned-I/O continuations.

use std::path::PathBuf;

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermIntegerSignMagnitude,
};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_process::{ProcessBifContext, SelectedLoaderFileSource};
use dreamvm_resources::async_bif::owning_pid_attribution;
use dreamvm_resources::native_trap::{BlockingSubmitError, trap_blocking_resume_future_with};
use dreamvm_term::{
    Pid, RegionSetNumber, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use erly_symbols::Atom;
use num_traits::ToPrimitive as _;

use crate::handles::{SelectedHandleFailure, selected_handle_from_resource};
use crate::pread_pwrite::{
    SelectedListTerminal, SelectedPosition, SelectedPositionedRequest, SelectedPositionedTerminal,
    run_selected_positioned,
};
use crate::trap::{FileReply, FileTrapTerminal, file_resume_recipe};

const BYTE_SLICE: usize = 64 * 1024;
const LIST_SLICE: usize = 256;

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

enum PathCollection {
    Pending,
    Complete(PathBuf),
    Invalid,
    Untranslatable,
}

#[derive(Clone, Copy)]
enum PathPolicy {
    Existing,
    #[cfg(unix)]
    NativeEncoded,
    Open(crate::NativeNameEncoding),
    SetCwd(crate::NativeNameEncoding),
    Mutation(crate::NativeNameEncoding),
    LoaderGetFile(crate::NativeNameEncoding),
}

enum PathPhase {
    Classify,
    Binary { offset: usize, len: usize },
    List,
    Done,
}

struct PathCollector {
    root: YieldingRootId,
    bytes: Vec<u8>,
    phase: PathPhase,
    policy: PathPolicy,
    binary: bool,
    parents: Vec<YieldingRootId>,
    preadmit_list: bool,
}

impl PathCollector {
    fn new(root: YieldingRootId) -> Self {
        Self {
            root,
            bytes: Vec::new(),
            phase: PathPhase::Classify,
            policy: PathPolicy::Existing,
            binary: false,
            parents: Vec::new(),
            preadmit_list: false,
        }
    }

    fn for_set_cwd(root: YieldingRootId, encoding: crate::NativeNameEncoding) -> Self {
        Self {
            root,
            bytes: Vec::new(),
            phase: PathPhase::Classify,
            policy: PathPolicy::SetCwd(encoding),
            binary: false,
            parents: Vec::new(),
            preadmit_list: false,
        }
    }

    fn for_mutation(root: YieldingRootId, encoding: crate::NativeNameEncoding) -> Self {
        Self {
            root,
            bytes: Vec::new(),
            phase: PathPhase::Classify,
            policy: PathPolicy::Mutation(encoding),
            binary: false,
            parents: Vec::new(),
            preadmit_list: false,
        }
    }

    fn for_loader_get_file(root: YieldingRootId, encoding: crate::NativeNameEncoding) -> Self {
        Self {
            root,
            bytes: Vec::new(),
            phase: PathPhase::Classify,
            policy: PathPolicy::LoaderGetFile(encoding),
            binary: false,
            parents: Vec::new(),
            preadmit_list: false,
        }
    }

    fn finish(&mut self) -> PathCollection {
        if self.binary
            && matches!(
                self.policy,
                PathPolicy::SetCwd(crate::NativeNameEncoding::Utf8)
            )
            && std::str::from_utf8(&self.bytes).is_err()
        {
            self.phase = PathPhase::Done;
            return PathCollection::Untranslatable;
        }
        #[cfg(unix)]
        if matches!(self.policy, PathPolicy::NativeEncoded) {
            let Some(first_nul) = native_encoded_path_len(&self.bytes) else {
                self.phase = PathPhase::Done;
                return PathCollection::Invalid;
            };
            self.bytes.truncate(first_nul);
        }
        if self.bytes.contains(&0) {
            self.phase = PathPhase::Done;
            return PathCollection::Invalid;
        }
        let bytes = std::mem::take(&mut self.bytes);
        self.phase = PathPhase::Done;
        match std::str::from_utf8(&bytes) {
            Ok(path) => PathCollection::Complete(PathBuf::from(path)),
            Err(_) => {
                #[cfg(unix)]
                {
                    use std::ffi::OsStr;
                    use std::os::unix::ffi::OsStrExt as _;
                    PathCollection::Complete(PathBuf::from(OsStr::from_bytes(&bytes)))
                }
                #[cfg(not(unix))]
                {
                    PathCollection::Invalid
                }
            }
        }
    }

    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<PathCollection, YieldingResumeFailure> {
        let mut budget = BYTE_SLICE;
        loop {
            match self.phase {
                PathPhase::Classify => {
                    if let Some(len) = context.binary_len(self.root)? {
                        self.binary = true;
                        self.phase = PathPhase::Binary { offset: 0, len };
                        continue;
                    }
                    #[cfg(unix)]
                    if matches!(self.policy, PathPolicy::NativeEncoded) {
                        context.release_root(self.root)?;
                        self.phase = PathPhase::Done;
                        return Ok(PathCollection::Invalid);
                    }
                    if let Some(atom) = context.atom_identity(self.root)? {
                        if matches!(
                            self.policy,
                            PathPolicy::Open(_) | PathPolicy::SetCwd(_) | PathPolicy::Mutation(_)
                        ) {
                            context.release_root(self.root)?;
                            self.phase = PathPhase::Done;
                            return Ok(PathCollection::Invalid);
                        }
                        let name = atom.as_str();
                        if matches!(
                            self.policy,
                            PathPolicy::LoaderGetFile(crate::NativeNameEncoding::Latin1)
                        ) {
                            self.bytes
                                .try_reserve_exact(name.chars().count())
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            for character in name.chars() {
                                let Ok(byte) = u8::try_from(character as u32) else {
                                    context.release_root(self.root)?;
                                    self.phase = PathPhase::Done;
                                    return Ok(PathCollection::Invalid);
                                };
                                self.bytes.push(byte);
                            }
                        } else {
                            self.bytes
                                .try_reserve_exact(name.len())
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.bytes.extend_from_slice(name.as_bytes());
                        }
                        context.release_root(self.root)?;
                        return Ok(self.finish());
                    }
                    self.phase = PathPhase::List;
                }
                PathPhase::Binary { offset, len } => {
                    let copy = len.min(budget);
                    self.bytes
                        .try_reserve_exact(copy)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let start = self.bytes.len();
                    self.bytes.resize(start + copy, 0);
                    if !context.copy_binary_window(self.root, offset, &mut self.bytes[start..])? {
                        context.release_root(self.root)?;
                        self.phase = PathPhase::Done;
                        return Ok(PathCollection::Invalid);
                    }
                    if copy == len {
                        context.release_root(self.root)?;
                        return Ok(self.finish());
                    }
                    self.phase = PathPhase::Binary {
                        offset: offset + copy,
                        len: len - copy,
                    };
                    return Ok(PathCollection::Pending);
                }
                PathPhase::List => {
                    for _ in 0..LIST_SLICE {
                        if self.preadmit_list {
                            // The codec must not lose a character or nested
                            // role when host capacity admission is refused.
                            self.bytes
                                .try_reserve(4)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.parents
                                .try_reserve(1)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                        }
                        match context.pop_list_root(self.root)? {
                            YieldingListCell::Nil => {
                                context.release_root(self.root)?;
                                if let Some(parent) = self.parents.pop() {
                                    self.root = parent;
                                    continue;
                                }
                                return Ok(self.finish());
                            }
                            YieldingListCell::Improper => {
                                context.release_root(self.root)?;
                                self.phase = PathPhase::Done;
                                return Ok(PathCollection::Invalid);
                            }
                            YieldingListCell::Cons { head } => {
                                let codepoint = context.small_integer(head)?;
                                if codepoint.is_none() && matches!(self.policy, PathPolicy::Open(_))
                                {
                                    self.parents
                                        .try_reserve(1)
                                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                                    self.parents.push(self.root);
                                    self.root = head;
                                    continue;
                                }
                                context.release_root(head)?;
                                let Some(character) = codepoint
                                    .and_then(|value| u32::try_from(value).ok())
                                    .and_then(char::from_u32)
                                    .filter(|character| *character != '\0')
                                else {
                                    context.release_root(self.root)?;
                                    self.phase = PathPhase::Done;
                                    return Ok(PathCollection::Invalid);
                                };
                                if matches!(
                                    self.policy,
                                    PathPolicy::Open(crate::NativeNameEncoding::Latin1)
                                        | PathPolicy::SetCwd(crate::NativeNameEncoding::Latin1)
                                        | PathPolicy::Mutation(crate::NativeNameEncoding::Latin1)
                                        | PathPolicy::LoaderGetFile(
                                            crate::NativeNameEncoding::Latin1
                                        )
                                ) {
                                    let Ok(byte) = u8::try_from(character as u32) else {
                                        context.release_root(self.root)?;
                                        self.phase = PathPhase::Done;
                                        return Ok(PathCollection::Invalid);
                                    };
                                    self.bytes
                                        .try_reserve(1)
                                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                                    self.bytes.push(byte);
                                } else {
                                    self.bytes
                                        .try_reserve(4)
                                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                                    let mut encoded = [0_u8; 4];
                                    self.bytes.extend_from_slice(
                                        character.encode_utf8(&mut encoded).as_bytes(),
                                    );
                                }
                            }
                        }
                    }
                    return Ok(PathCollection::Pending);
                }
                PathPhase::Done => return Err(YieldingResumeFailure::BackendInvariant),
            }
            budget = BYTE_SLICE;
        }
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
        match trap_blocking_resume_future_with(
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
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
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
        match trap_blocking_resume_future_with(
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
                    OnePathKind::ReadFile => match crate::ops::blocking_read_file(&path, &token) {
                        crate::ops::BlockingIo::Ok(bytes) => {
                            crate::reply::selected_ok_binary(bytes)
                        }
                        crate::ops::BlockingIo::Posix(error) => {
                            crate::reply::selected_error_posix(error)
                        }
                        crate::ops::BlockingIo::Closed => FileReply::error_named("closed"),
                    },
                    OnePathKind::LoaderReadFile => {
                        match crate::ops::blocking_read_file(&path, &token) {
                            crate::ops::BlockingIo::Ok(bytes) => {
                                crate::reply::selected_ok_binary(bytes)
                            }
                            crate::ops::BlockingIo::Posix(_) | crate::ops::BlockingIo::Closed => {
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
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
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
        match trap_blocking_resume_future_with(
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
                            return FileTrapTerminal::Return(crate::reply::selected_error_atom());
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
            || file_resume_recipe(FileTrapTerminal::Return(crate::reply::selected_error_atom())),
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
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
        match trap_blocking_resume_future_with(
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
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

// unix_prim_file.c has_invalid_null_termination walks only up to end_pos.
// The final byte is deliberately not tested after a preceding NUL. Retain
// that exact private-NIF acceptance rule while the syscall sees its prefix.
#[cfg(unix)]
fn native_encoded_path_len(bytes: &[u8]) -> Option<usize> {
    let first_nul = bytes.iter().position(|byte| *byte == 0)?;
    let last = bytes.len() - 1;
    bytes[first_nul..last]
        .iter()
        .all(|byte| *byte == 0)
        .then_some(first_nul)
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
        match trap_blocking_resume_future_with(
            move |_token| match run_metadata_operation(&path, operation) {
                Ok(()) => FileTrapTerminal::Return(FileReply::ok()),
                Err(error) => {
                    FileTrapTerminal::Return(FileReply::error(crate::errno::errno_to_atom(error)))
                }
            },
            file_resume_recipe,
            || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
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
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => Ok(i64::try_from(value).ok()),
        Ok(Ok(TermIntegerSignMagnitude::Negative(value))) => Ok(if value == (1_u64 << 63) {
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
        match trap_blocking_resume_future_with(
            move |_token| {
                let result = match kind {
                    PathPairKind::Rename => erly_file_host_core::fs_ops::rename(&from, &to),
                    PathPairKind::MakeLink => erly_file_host_core::fs_ops::make_link(&from, &to),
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
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

impl YieldingBifContinuation for CwdContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let kind = self.0;
        match trap_blocking_resume_future_with(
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
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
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
        match trap_blocking_resume_future_with(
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
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    PreadOne,
    PreadMany,
    PwriteOne,
    PwriteMany,
}

impl Operation {
    const fn arity(self) -> usize {
        match self {
            Self::PreadOne | Self::PwriteOne => 3,
            Self::PreadMany | Self::PwriteMany => 2,
        }
    }
}

struct PositionedSeed {
    operation: Operation,
    owner: Option<Pid>,
}

impl PositionedSeed {
    fn start(operation: Operation) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            operation,
            owner: owning_pid_attribution(),
        })
    }
}

impl YieldingBifSeed for PositionedSeed {
    fn root_seed_count(&self) -> usize {
        self.operation.arity()
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.operation.arity()).then_some(YieldingRootSeed::Argument(index))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !snapshots.is_empty() || roots.len() != self.operation.arity() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let byte_collector =
            (self.operation == Operation::PwriteOne).then(|| ByteCollector::new(roots[2]));
        Ok(Box::new(PositionedContinuation {
            operation: self.operation,
            owner: self.owner,
            roots: roots.to_vec().into_boxed_slice(),
            descriptor: DescriptorDecoder::new(roots[0], false),
            handle: None,
            byte_collector,
            scalar_bytes: None,
            pread_pairs: Vec::new(),
            pwrite_pairs: Vec::new(),
            current_offset: None,
            pending_head: None,
            pending_size: None,
            pending_bytes: None,
            list_terminal: None,
            finished: false,
            admission_refused: false,
        }))
    }
}

#[derive(Clone, Copy)]
enum BytePiece {
    Value(YieldingRootId),
    ListTail(YieldingRootId),
    Binary {
        root: YieldingRootId,
        offset: usize,
        len: usize,
    },
}

struct ByteCollector {
    stack: Vec<BytePiece>,
    bytes: Vec<u8>,
}

enum ByteCollection {
    Pending,
    Complete(Vec<u8>),
    Invalid,
}

impl ByteCollector {
    fn new(root: YieldingRootId) -> Self {
        Self {
            stack: vec![BytePiece::ListTail(root)],
            bytes: Vec::new(),
        }
    }

    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<ByteCollection, YieldingResumeFailure> {
        let mut budget = BYTE_SLICE;
        while budget != 0 {
            let Some(piece) = self.stack.pop() else {
                return Ok(ByteCollection::Complete(std::mem::take(&mut self.bytes)));
            };
            match piece {
                BytePiece::Binary { root, offset, len } => {
                    let copy = len.min(budget);
                    self.bytes
                        .try_reserve_exact(copy)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let start = self.bytes.len();
                    self.bytes.resize(start + copy, 0);
                    if !context.copy_binary_window(root, offset, &mut self.bytes[start..])? {
                        self.bytes.truncate(start);
                        return Ok(ByteCollection::Invalid);
                    }
                    budget -= copy;
                    if copy == len {
                        context.release_root(root)?;
                    } else {
                        self.stack.push(BytePiece::Binary {
                            root,
                            offset: offset + copy,
                            len: len - copy,
                        });
                    }
                }
                BytePiece::Value(root) | BytePiece::ListTail(root) => {
                    if let Some(len) = context.binary_len(root)? {
                        self.stack.push(BytePiece::Binary {
                            root,
                            offset: 0,
                            len,
                        });
                        continue;
                    }
                    if let Some(byte) = context.small_integer(root)? {
                        if matches!(piece, BytePiece::ListTail(_)) {
                            context.release_root(root)?;
                            return Ok(ByteCollection::Invalid);
                        }
                        let Ok(byte) = u8::try_from(byte) else {
                            context.release_root(root)?;
                            return Ok(ByteCollection::Invalid);
                        };
                        self.bytes
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        self.bytes.push(byte);
                        context.release_root(root)?;
                        budget -= 1;
                        continue;
                    }
                    match context.pop_list_root(root)? {
                        YieldingListCell::Cons { head } => {
                            self.stack
                                .try_reserve(2)
                                .map_err(|_| YieldingResumeFailure::Allocation)?;
                            self.stack.push(BytePiece::ListTail(root));
                            self.stack.push(BytePiece::Value(head));
                            budget -= 1;
                        }
                        YieldingListCell::Nil => {
                            context.release_root(root)?;
                            budget -= 1;
                        }
                        YieldingListCell::Improper => {
                            context.release_root(root)?;
                            return Ok(ByteCollection::Invalid);
                        }
                    }
                }
            }
        }
        Ok(ByteCollection::Pending)
    }

    fn release_pending(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        for piece in self.stack.drain(..) {
            let root = match piece {
                BytePiece::Value(root)
                | BytePiece::ListTail(root)
                | BytePiece::Binary { root, .. } => root,
            };
            context.release_root(root)?;
        }
        Ok(())
    }
}

struct PositionedContinuation {
    operation: Operation,
    owner: Option<Pid>,
    roots: Box<[YieldingRootId]>,
    descriptor: DescriptorDecoder,
    handle: Option<crate::handles::SelectedFileDescriptor>,
    byte_collector: Option<ByteCollector>,
    scalar_bytes: Option<Vec<u8>>,
    pread_pairs: Vec<(SelectedPosition, SelectedPosition)>,
    pwrite_pairs: Vec<(SelectedPosition, Vec<u8>)>,
    current_offset: Option<YieldingRootId>,
    pending_head: Option<YieldingRootId>,
    pending_size: Option<YieldingRootId>,
    pending_bytes: Option<Vec<u8>>,
    list_terminal: Option<SelectedListTerminal>,
    finished: bool,
    admission_refused: bool,
}

fn position(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<SelectedPosition, YieldingResumeFailure> {
    let value = match context.number(root)? {
        Some(RegionSetNumber::Small(value)) => u64::try_from(value)
            .map(SelectedPosition::Value)
            .unwrap_or(SelectedPosition::Einval),
        Some(RegionSetNumber::BigInt(value)) => value
            .to_u64()
            .map(SelectedPosition::Value)
            .unwrap_or(SelectedPosition::Einval),
        Some(RegionSetNumber::Float(_)) => SelectedPosition::Einval,
        None => SelectedPosition::Badarg,
    };
    Ok(value)
}

// The original FD and retained Data seats stay
// in the existing slab until decoding or exception publication commits.
struct DescriptorDecoder {
    root: YieldingRootId,
    data: Option<YieldingRootId>,
    valid_tag: Option<bool>,
    read_number: bool,
    released: bool,
}

enum DescriptorDecoded {
    Handle(crate::handles::SelectedFileDescriptor),
    Terminal(YieldingBifStep),
}

impl DescriptorDecoder {
    fn new(root: YieldingRootId, read_number: bool) -> Self {
        Self {
            root,
            data: None,
            valid_tag: None,
            read_number,
            released: false,
        }
    }

    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        owner: &Pid,
    ) -> Result<DescriptorDecoded, YieldingResumeFailure> {
        if self.valid_tag.is_none() {
            if context.tuple_arity(self.root)? != Some(3) {
                return finish_function_clause(context).map(DescriptorDecoded::Terminal);
            }
            let tag = context.retain_tuple_element(self.root, 0)?;
            let valid = context
                .atom_identity(tag)
                .map(|atom| atom.is_some_and(|atom| atom.as_str() == "file_descriptor"));
            let released = context.release_root(tag);
            self.valid_tag = Some(valid?);
            released?;
        }
        if self.valid_tag != Some(true) {
            return finish_function_clause(context).map(DescriptorDecoded::Terminal);
        }
        let data = match self.data {
            Some(data) => data,
            None => {
                let data = context.retain_tuple_element(self.root, 2)?;
                self.data = Some(data);
                data
            }
        };
        let fields = context.owner_resource_map_fields(data, owner, self.read_number)?;
        let Some(fields) = fields else {
            return self.badmatch(context, data);
        };
        if fields.owner_matches.is_none() {
            return self.badmatch(context, data);
        }
        if fields.owner_matches != Some(true) {
            return handle_failure(context, SelectedHandleFailure::NotController)
                .map(DescriptorDecoded::Terminal);
        }
        if self.read_number && !fields.buffer_present {
            return finish_reply(context, FileReply::error_named("ebadf"))
                .map(DescriptorDecoded::Terminal);
        }
        if self.read_number && fields.number.is_none() {
            return self.badmatch(context, data);
        }
        if !fields.resource_present {
            return self.badmatch(context, data);
        }
        let Some(reference) = fields.resource else {
            return finish_reply(context, FileReply::error_named("badarg"))
                .map(DescriptorDecoded::Terminal);
        };
        let handle = match selected_handle_from_resource(&reference, None) {
            Ok(handle) => handle,
            Err(_) => {
                return finish_reply(context, FileReply::error_named("badarg"))
                    .map(DescriptorDecoded::Terminal);
            }
        };
        let buffer = fields.buffer.and_then(|reference| {
            std::sync::Arc::downcast::<dreamvm_resources::prim_buffer::PrimBufferResource>(
                reference.clone_any_arc(),
            )
            .ok()
        });
        Ok(DescriptorDecoded::Handle(
            crate::handles::SelectedFileDescriptor {
                handle,
                read_state: crate::handles::SelectedReadState {
                    ahead: fields.number.flatten(),
                    buffer_present: fields.buffer_present,
                    buffer,
                },
            },
        ))
    }

    fn release(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if self.released {
            return Ok(());
        }
        if let Some(data) = self.data {
            context.release_root(data)?;
            self.data = None;
        }
        context.release_root(self.root)?;
        self.released = true;
        Ok(())
    }

    fn badmatch(
        &self,
        context: &mut YieldingResumeContext<'_>,
        data: YieldingRootId,
    ) -> Result<DescriptorDecoded, YieldingResumeFailure> {
        context.raise_error(&[data], |builder, roots| {
            let tag = builder.atom(Atom::known("badmatch"))?;
            let data = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let reason = builder.tuple(&[tag, data])?;
            builder.select_result(reason)
        })?;
        Ok(DescriptorDecoded::Terminal(YieldingBifStep::Complete {
            reductions: 1,
        }))
    }
}

fn finish_reply(
    context: &mut YieldingResumeContext<'_>,
    reply: FileReply,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.return_term(&[], move |builder, roots| {
        debug_assert!(roots.is_empty());
        let result = reply.build(builder)?;
        builder.select_result(result)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

fn finish_function_clause(
    context: &mut YieldingResumeContext<'_>,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.raise_error(&[], |builder, roots| {
        debug_assert!(roots.is_empty());
        let reason = builder.atom(Atom::known("function_clause"))?;
        builder.select_result(reason)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

fn handle_failure(
    context: &mut YieldingResumeContext<'_>,
    failure: SelectedHandleFailure,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    match failure {
        SelectedHandleFailure::FunctionClause => finish_function_clause(context),
        SelectedHandleFailure::NotController => {
            context.raise_error(&[], |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(Atom::known("not_on_controlling_process"))?;
                builder.select_result(reason)
            })?;
            Ok(YieldingBifStep::Complete { reductions: 1 })
        }
    }
}

fn resume_recipe(
    terminal: SelectedPositionedTerminal,
) -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
    match terminal {
        SelectedPositionedTerminal::Reply(reply) => {
            file_resume_recipe(FileTrapTerminal::Return(reply))
        }
        SelectedPositionedTerminal::FunctionClause => {
            file_resume_recipe(FileTrapTerminal::RaiseFunctionClause)
        }
    }
}

impl PositionedContinuation {
    fn ensure_handle(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        if self.handle.is_some() {
            return Ok(None);
        }
        let owner = self
            .owner
            .as_ref()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        match self.descriptor.resume(context, owner)? {
            DescriptorDecoded::Handle(handle) => self.handle = Some(handle),
            DescriptorDecoded::Terminal(step) => return Ok(Some(step)),
        }
        self.descriptor.release(context)?;
        Ok(None)
    }

    fn collect_scalar_bytes(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        let Some(collector) = self.byte_collector.as_mut() else {
            return Ok(None);
        };
        match collector.resume(context)? {
            ByteCollection::Pending => Ok(Some(YieldingBifStep::Yielded { reductions: 1 })),
            ByteCollection::Invalid => {
                collector.release_pending(context)?;
                Ok(Some(finish_reply(
                    context,
                    FileReply::error(Atom::known("badarg")),
                )?))
            }
            ByteCollection::Complete(bytes) => {
                self.scalar_bytes = Some(bytes);
                self.byte_collector = None;
                Ok(None)
            }
        }
    }

    fn retain_pair(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<bool, YieldingResumeFailure> {
        let cursor = self.roots[1];
        if self.pending_head.is_none() {
            match context.pop_list_root(cursor)? {
                YieldingListCell::Nil => {
                    context.release_root(cursor)?;
                    self.finished = true;
                    return Ok(false);
                }
                YieldingListCell::Improper => {
                    context.release_root(cursor)?;
                    self.list_terminal = Some(SelectedListTerminal::FunctionClause);
                    self.finished = true;
                    return Ok(false);
                }
                YieldingListCell::Cons { head } => self.pending_head = Some(head),
            }
        }
        let head = self
            .pending_head
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        if context.tuple_arity(head)? != Some(2) {
            context.release_root(head)?;
            self.pending_head = None;
            context.release_root(cursor)?;
            self.list_terminal = Some(SelectedListTerminal::FunctionClause);
            self.finished = true;
            return Ok(false);
        }
        if self.current_offset.is_none() {
            self.current_offset = Some(context.retain_tuple_element(head, 0)?);
        }
        if self.pending_size.is_none() {
            self.pending_size = Some(context.retain_tuple_element(head, 1)?);
        }
        Ok(true)
    }

    fn release_pair(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(root) = self.current_offset {
            context.release_root(root)?;
            self.current_offset = None;
        }
        if let Some(root) = self.pending_size {
            context.release_root(root)?;
            self.pending_size = None;
        }
        if let Some(root) = self.pending_head {
            context.release_root(root)?;
            self.pending_head = None;
        }
        Ok(())
    }

    fn parse_pread_list(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        for _ in 0..LIST_SLICE {
            self.pread_pairs
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            if !self.retain_pair(context)? {
                return Ok(None);
            }
            let offset = position(
                context,
                self.current_offset
                    .ok_or(YieldingResumeFailure::InvalidRoot)?,
            )?;
            let size = position(
                context,
                self.pending_size
                    .ok_or(YieldingResumeFailure::InvalidRoot)?,
            )?;
            // No fallible allocation follows the decoded pair before it becomes durable.
            self.pread_pairs.push((offset, size));
            self.release_pair(context)?;
        }
        Ok(Some(YieldingBifStep::Yielded { reductions: 1 }))
    }

    fn parse_pwrite_list(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<Option<YieldingBifStep>, YieldingResumeFailure> {
        self.pwrite_pairs
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        if self.pending_bytes.is_none() {
            if self.byte_collector.is_none() {
                if !self.retain_pair(context)? {
                    return Ok(None);
                }
                let data = self
                    .pending_size
                    .ok_or(YieldingResumeFailure::InvalidRoot)?;
                self.byte_collector = Some(ByteCollector::new(data));
                self.pending_size = None;
            }
            let collector = self
                .byte_collector
                .as_mut()
                .ok_or(YieldingResumeFailure::InvalidRoot)?;
            match collector.resume(context)? {
                ByteCollection::Pending => {
                    return Ok(Some(YieldingBifStep::Yielded { reductions: 1 }));
                }
                ByteCollection::Invalid => {
                    collector.release_pending(context)?;
                    self.byte_collector = None;
                    self.release_pair(context)?;
                    self.list_terminal = Some(SelectedListTerminal::Badarg);
                    self.finished = true;
                    return Ok(None);
                }
                ByteCollection::Complete(bytes) => {
                    self.pending_bytes = Some(bytes);
                    self.byte_collector = None;
                }
            }
        }
        let offset = position(
            context,
            self.current_offset
                .ok_or(YieldingResumeFailure::InvalidRoot)?,
        )?;
        let bytes = self
            .pending_bytes
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        self.pwrite_pairs.push((offset, bytes));
        self.release_pair(context)?;
        Ok(Some(YieldingBifStep::Yielded { reductions: 1 }))
    }

    fn submit(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        request: SelectedPositionedRequest,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match trap_blocking_resume_future_with(
            move |token| run_selected_positioned(request, token),
            resume_recipe,
            || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                self.admission_refused = true;
                context.raise_error(&[], |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(Atom::known("system_limit"))?;
                    builder.select_result(reason)
                })?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }

    fn run(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.admission_refused {
            context.raise_system_limit()?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        if self.operation == Operation::PwriteOne
            && let Some(step) = self.collect_scalar_bytes(context)?
        {
            return Ok(step);
        }
        if let Some(step) = self.ensure_handle(context)? {
            return Ok(step);
        }

        let handle = self
            .handle
            .as_ref()
            .cloned()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        match self.operation {
            Operation::PreadOne => {
                let offset = position(context, self.roots[1])?;
                let size = position(context, self.roots[2])?;
                self.submit(
                    context,
                    SelectedPositionedRequest::PreadOne {
                        handle,
                        offset,
                        size,
                    },
                )
            }
            Operation::PwriteOne => {
                let offset = position(context, self.roots[1])?;
                let data = self
                    .scalar_bytes
                    .take()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                self.submit(
                    context,
                    SelectedPositionedRequest::PwriteOne {
                        handle,
                        offset,
                        data,
                    },
                )
            }
            Operation::PreadMany => {
                if !self.finished
                    && let Some(step) = self.parse_pread_list(context)?
                {
                    return Ok(step);
                }
                if self.pread_pairs.is_empty()
                    && self.list_terminal == Some(SelectedListTerminal::FunctionClause)
                {
                    return finish_function_clause(context);
                }
                let pairs = std::mem::take(&mut self.pread_pairs);
                let terminal = self.list_terminal.take();
                self.submit(
                    context,
                    SelectedPositionedRequest::PreadMany {
                        handle,
                        pairs,
                        terminal,
                    },
                )
            }
            Operation::PwriteMany => {
                if !self.finished
                    && let Some(step) = self.parse_pwrite_list(context)?
                {
                    return Ok(step);
                }
                let pairs = std::mem::take(&mut self.pwrite_pairs);
                let terminal = self.list_terminal.take();
                self.submit(
                    context,
                    SelectedPositionedRequest::PwriteMany {
                        handle,
                        pairs,
                        terminal,
                    },
                )
            }
        }
    }
}

impl YieldingBifContinuation for PositionedContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.run(context)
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
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => {
            value <= std::ffi::c_int::MAX as u64
        }
        Ok(Ok(TermIntegerSignMagnitude::Negative(magnitude))) => {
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

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pread",
    arity = 3,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pread3_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PreadOne))
}

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pread",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pread2_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PreadMany))
}

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pwrite",
    arity = 3,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pwrite3_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PwriteOne))
}

#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "pwrite",
    arity = 2,
    cost = 10,
    charge_owner = "continuation"
)]
pub fn pwrite2_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(PositionedSeed::start(Operation::PwriteMany))
}

struct OpenSeed {
    owner: dreamvm_resources::ResourceOwner,
    encoding: crate::NativeNameEncoding,
}

impl YieldingBifSeed for OpenSeed {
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
        let [path, modes] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(OpenContinuation {
            owner: Some(self.owner),
            path: {
                let mut collector = PathCollector::for_mutation(*path, self.encoding);
                collector.policy = PathPolicy::Open(self.encoding);
                collector
            },
            collected_path: None,
            modes: *modes,
            flags: Default::default(),
            seen_mode: false,
            pending_head: None,
        }))
    }
}

struct OpenContinuation {
    owner: Option<dreamvm_resources::ResourceOwner>,
    path: PathCollector,
    collected_path: Option<PathBuf>,
    modes: YieldingRootId,
    flags: crate::handles::SelectedOpenModes,
    seen_mode: bool,
    pending_head: Option<YieldingRootId>,
}

impl YieldingBifContinuation for OpenContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.collected_path.is_none() {
            match self.path.resume(context)? {
                PathCollection::Pending => return Ok(YieldingBifStep::Yielded { reductions: 1 }),
                PathCollection::Invalid => {
                    return finish_reply(context, FileReply::error_named("badarg"));
                }
                PathCollection::Untranslatable => {
                    return finish_reply(context, FileReply::error_named("no_translation"));
                }
                PathCollection::Complete(path) => self.collected_path = Some(path),
            }
        }
        let mut proper = None;
        for _ in 0..LIST_SLICE {
            if self.pending_head.is_none() {
                match context.pop_list_root(self.modes)? {
                    YieldingListCell::Nil => {
                        proper = Some(true);
                        break;
                    }
                    YieldingListCell::Improper => {
                        if !self.seen_mode {
                            return finish_reply(context, FileReply::error_named("badarg"));
                        }
                        proper = Some(false);
                        break;
                    }
                    YieldingListCell::Cons { head } => {
                        self.seen_mode = true;
                        self.pending_head = Some(head);
                    }
                }
            }
            let head = self
                .pending_head
                .ok_or(YieldingResumeFailure::InvalidRoot)?;
            if let Some(atom) = context.atom_identity(head)? {
                match atom.as_str() {
                    "read_ahead" => {
                        self.flags
                            .displaced_ahead
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        self.flags.displaced_ahead.push(std::mem::replace(
                            &mut self.flags.read_ahead_source,
                            dreamvm_term::OwnedTerm::portable_small(64 * 1024)
                                .expect("read ahead immediate"),
                        ));
                    }
                    "read" => {
                        self.flags.read = true;
                        self.flags.data_readable = true;
                        self.flags.data_read_selected = true;
                    }
                    "write" => {
                        self.flags.write = true;
                        if !self.flags.data_read_selected {
                            self.flags.data_readable = false;
                        }
                    }
                    "append" => self.flags.append = true,
                    "exclusive" => self.flags.exclusive = true,
                    "sync" => self.flags.sync = true,
                    "directory" => self.flags.directory = true,
                    "skip_type_check" => self.flags.skip_type_check = true,
                    _ => {}
                }
            }
            if context.tuple_arity(head)? == Some(2) {
                let tag = context.retain_tuple_element(head, 0)?;
                let is_ahead = context.atom_identity(tag);
                let released = context.release_root(tag);
                let is_ahead = is_ahead?.is_some_and(|atom| atom.as_str() == "read_ahead");
                released?;
                if is_ahead {
                    self.flags
                        .displaced_ahead
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let value = context.retain_tuple_element(head, 1)?;
                    // Keep the original mode head if detach refuses, and release
                    // the temporary value seat after its exact source is restored.
                    let result = (|| {
                        let mut owned = context.take_owned_roots(&[value])?;
                        let source = owned.pop().ok_or(YieldingResumeFailure::InvalidRoot)?;
                        Ok::<_, YieldingResumeFailure>(source)
                    })();
                    let source = match result {
                        Ok(result) => result,
                        Err(error) => {
                            context.release_root(value)?;
                            return Err(error);
                        }
                    };
                    self.flags
                        .displaced_ahead
                        .push(std::mem::replace(&mut self.flags.read_ahead_source, source));
                }
            }
            context.release_root(head)?;
            self.pending_head = None;
        }
        let Some(proper) = proper else {
            return Ok(YieldingBifStep::Yielded { reductions: 1 });
        };
        context.release_root(self.modes)?;
        let path = self
            .collected_path
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let owner = self
            .owner
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let flags = std::mem::take(&mut self.flags);
        match trap_blocking_resume_future_with(
            move |token| crate::handles::selected_open(&path, flags, proper, owner, &token),
            file_resume_recipe,
            || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

/// Open a raw file owned by the calling process on the dirty-I/O pool.
/// The descriptor retains the controlling identity and closes on owner death.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "open",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_open_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("open caller terminal");
    }
    let owner = match dreamvm_resources::ResourceOwner::current() {
        Ok(owner)
            if owner.pid().exact_local_identity_key() == caller.exact_local_identity_key() =>
        {
            owner
        }
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("open owner terminal");
        }
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(OpenSeed {
        owner,
        encoding: crate::encoding::resolve_native_name_encoding(),
    }))
}

#[derive(Clone, Copy)]
enum HandleOperation {
    Close,
    Write,
    Read,
    ReadLine,
    Position,
    Truncate,
    Sync,
    Datasync,
    Advise,
    Allocate,
    ReadHandleInfo,
    ReadHandleInfoOptions,
    GetHandle,
}

struct HandleSeed {
    operation: HandleOperation,
    owner: Pid,
}

impl YieldingBifSeed for HandleSeed {
    fn root_seed_count(&self) -> usize {
        match self.operation {
            HandleOperation::Close
            | HandleOperation::ReadLine
            | HandleOperation::Truncate
            | HandleOperation::Sync
            | HandleOperation::Datasync
            | HandleOperation::ReadHandleInfo
            | HandleOperation::GetHandle => 1,
            HandleOperation::Write
            | HandleOperation::Read
            | HandleOperation::Position
            | HandleOperation::ReadHandleInfoOptions => 2,
            HandleOperation::Allocate => 3,
            HandleOperation::Advise => 4,
        }
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < self.root_seed_count()).then_some(YieldingRootSeed::Argument(index))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if roots.len() != self.root_seed_count() || !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(HandleContinuation {
            operation: self.operation,
            owner: self.owner,
            prepared_bytes: None,
            prepared_seek: None,
            prepared_size: None,
            prepared_range: None,
            prepared_advice: None,
            descriptor: DescriptorDecoder::new(
                roots[0],
                matches!(
                    self.operation,
                    HandleOperation::Read | HandleOperation::ReadLine
                ),
            ),
            handle: None,
            bytes: matches!(self.operation, HandleOperation::Write)
                .then(|| ByteCollector::new(roots[1])),
            size: matches!(
                self.operation,
                HandleOperation::Read | HandleOperation::Position
            )
            .then(|| roots[1]),
            range: matches!(
                self.operation,
                HandleOperation::Allocate | HandleOperation::Advise
            )
            .then(|| (roots[1], roots[2])),
            advice: matches!(self.operation, HandleOperation::Advise).then(|| roots[3]),
            metadata: match self.operation {
                HandleOperation::ReadHandleInfo => Some(MetadataOptions {
                    opts: None,
                    time: Some(MetadataTime::Local),
                }),
                HandleOperation::ReadHandleInfoOptions => Some(MetadataOptions {
                    opts: Some(roots[1]),
                    time: None,
                }),
                _ => None,
            },
        }))
    }
}

struct HandleContinuation {
    operation: HandleOperation,
    owner: Pid,
    descriptor: DescriptorDecoder,
    handle: Option<crate::handles::SelectedFileDescriptor>,
    bytes: Option<ByteCollector>,
    size: Option<YieldingRootId>,
    metadata: Option<MetadataOptions>,
    range: Option<(YieldingRootId, YieldingRootId)>,
    advice: Option<YieldingRootId>,
    prepared_bytes: Option<Option<Vec<u8>>>,
    prepared_seek: Option<(crate::handles::SelectedSeekMark, Option<RegionSetNumber>)>,
    prepared_size: Option<Option<RegionSetNumber>>,
    prepared_range: Option<(Option<RegionSetNumber>, Option<RegionSetNumber>)>,
    prepared_advice: Option<Option<Atom>>,
}

impl YieldingBifContinuation for HandleContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Some(options) = &mut self.metadata
            && options.time.is_none()
            && let Some(step) = options.parse_options(context)?
        {
            return Ok(step);
        }
        if self.handle.is_none() {
            match self.descriptor.resume(context, &self.owner)? {
                DescriptorDecoded::Handle(handle) => self.handle = Some(handle),
                DescriptorDecoded::Terminal(step) => return Ok(step),
            }
        }
        self.descriptor.release(context)?;
        if self.prepared_bytes.is_none() {
            let bytes = if let Some(collector) = self.bytes.as_mut() {
                match collector.resume(context)? {
                    ByteCollection::Pending => {
                        return Ok(YieldingBifStep::Yielded { reductions: 1 });
                    }
                    ByteCollection::Invalid => {
                        collector.release_pending(context)?;
                        None
                    }
                    ByteCollection::Complete(bytes) => Some(bytes),
                }
            } else {
                Some(Vec::new())
            };
            self.prepared_bytes = Some(bytes);
        }
        if self.prepared_seek.is_none() && matches!(self.operation, HandleOperation::Position) {
            use crate::handles::SelectedSeekMark;
            let root = self.size.ok_or(YieldingResumeFailure::InvalidRoot)?;
            let mark = |atom: Option<Atom>| match atom.as_ref().map(Atom::as_str) {
                Some("bof") => SelectedSeekMark::Bof,
                Some("cur") => SelectedSeekMark::Cur,
                Some("eof") => SelectedSeekMark::Eof,
                _ => SelectedSeekMark::Invalid,
            };
            let result = if context.tuple_arity(root)? == Some(2) {
                let origin = context.retain_tuple_element(root, 0)?;
                let offset = match context.retain_tuple_element(root, 1) {
                    Ok(offset) => offset,
                    Err(error) => {
                        context.release_root(origin)?;
                        return Err(error);
                    }
                };
                let result = (|| {
                    Ok::<_, YieldingResumeFailure>((
                        mark(context.atom_identity(origin)?),
                        context.number(offset)?,
                    ))
                })();
                let release_origin = context.release_root(origin);
                let release_offset = context.release_root(offset);
                let result = result?;
                release_origin?;
                release_offset?;
                result
            } else if let Some(atom) = context.atom_identity(root)? {
                match atom.as_str() {
                    "bof" | "cur" | "eof" => (mark(Some(atom)), Some(RegionSetNumber::Small(0))),
                    _ => (SelectedSeekMark::Bof, None),
                }
            } else {
                (SelectedSeekMark::Bof, context.number(root)?)
            };
            self.prepared_seek = Some(result);
        }
        if self.prepared_size.is_none()
            && !matches!(self.operation, HandleOperation::Position)
            && let Some(root) = self.size
        {
            self.prepared_size = Some(context.number(root)?);
        }
        if self.prepared_range.is_none()
            && let Some((offset, length)) = self.range
        {
            self.prepared_range = Some((context.number(offset)?, context.number(length)?));
        }
        if self.prepared_advice.is_none()
            && let Some(root) = self.advice
        {
            self.prepared_advice = Some(context.atom_identity(root)?);
        }
        // All decoded facts are now retained. Root withdrawal cannot make a
        // later allocation retry reconstruct an already consumed argument.
        if let Some(root) = self.size {
            context.release_root(root)?;
            self.size = None;
        }
        if let Some((offset, length)) = self.range {
            context.release_root(offset)?;
            context.release_root(length)?;
            self.range = None;
        }
        if let Some(root) = self.advice {
            context.release_root(root)?;
            self.advice = None;
        }
        let bytes = self
            .prepared_bytes
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let seek = self.prepared_seek.take();
        let size = self.prepared_size.take().flatten();
        let range = self.prepared_range.take();
        let advice = self.prepared_advice.take().flatten();
        let handle = self
            .handle
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let request = match self.operation {
            HandleOperation::Allocate => {
                let (offset, length) = range.ok_or(YieldingResumeFailure::InvalidRoot)?;
                crate::handles::SelectedHandleRequest::Allocate(handle, offset, length)
            }
            HandleOperation::Advise => {
                let (offset, length) = range.ok_or(YieldingResumeFailure::InvalidRoot)?;
                crate::handles::SelectedHandleRequest::Advise(handle, offset, length, advice)
            }
            HandleOperation::GetHandle => crate::handles::SelectedHandleRequest::GetHandle(handle),
            HandleOperation::ReadHandleInfo | HandleOperation::ReadHandleInfoOptions => {
                let time = self
                    .metadata
                    .as_ref()
                    .and_then(|options| options.time)
                    .ok_or(YieldingResumeFailure::InvalidRoot)?;
                crate::handles::SelectedHandleRequest::ReadHandleInfo(
                    handle,
                    time.host_format(),
                    matches!(time, MetadataTime::Badarg),
                )
            }
            HandleOperation::Position => {
                let (mark, offset) = seek.ok_or(YieldingResumeFailure::InvalidRoot)?;
                crate::handles::SelectedHandleRequest::Position(handle, mark, offset)
            }
            HandleOperation::Truncate => crate::handles::SelectedHandleRequest::Truncate(handle),
            HandleOperation::Sync => crate::handles::SelectedHandleRequest::Sync(handle, false),
            HandleOperation::Datasync => crate::handles::SelectedHandleRequest::Sync(handle, true),
            HandleOperation::Read => crate::handles::SelectedHandleRequest::Read(handle, size),
            HandleOperation::ReadLine => crate::handles::SelectedHandleRequest::ReadLine(handle),
            HandleOperation::Close => crate::handles::SelectedHandleRequest::Close(handle),
            HandleOperation::Write => crate::handles::SelectedHandleRequest::Write(handle, bytes),
        };
        match trap_blocking_resume_future_with(
            move |token| crate::handles::selected_handle_io(request, token),
            file_resume_recipe,
            || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

fn start_handle<'call>(
    operation: HandleOperation,
    caller: &Pid,
    call: &mut NativeCall<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("file caller terminal");
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(HandleSeed {
        operation,
        owner: caller.clone(),
    }))
}

/// Close the descriptor on the dirty-I/O pool under its controlling identity.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "close",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_close_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Close, caller, call, process)
}

/// Write rooted iodata through the descriptor's existing resource owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "write",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_write_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Write, caller, call, process)
}

/// Read through the descriptor's existing sequential read-ahead state.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_read_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Read, caller, call, process)
}

/// Read a line, retaining unread bytes in the same descriptor owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_line",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_read_line_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::ReadLine, caller, call, process)
}

/// Perform the descriptor position operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "position",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_position_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Position, caller, call, process)
}

/// Perform the descriptor truncate operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "truncate",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_truncate_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Truncate, caller, call, process)
}

/// Perform the descriptor sync operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "sync",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_sync_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Sync, caller, call, process)
}

/// Perform the descriptor datasync operation through its current owner.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "datasync",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_datasync_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Datasync, caller, call, process)
}

/// Read metadata from the existing descriptor resource without reopening its path.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_handle_info",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_read_handle_info1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::ReadHandleInfo, caller, call, process)
}

/// Read metadata from the existing descriptor resource without reopening its path.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "read_handle_info",
    arity = 2,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_read_handle_info2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(
        HandleOperation::ReadHandleInfoOptions,
        caller,
        call,
        process,
    )
}

/// Return opaque native handle bytes under the descriptor's controlling identity.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "get_handle",
    arity = 1,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_get_handle_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::GetHandle, caller, call, process)
}

/// Recommend an access pattern for a controlled descriptor without changing its position.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "advise",
    arity = 4,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_advise_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Advise, caller, call, process)
}

/// Allocate a descriptor range without changing its current position.
/// Native allocation failures are returned as POSIX error tuples.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "allocate",
    arity = 3,
    cost = 5,
    charge_owner = "continuation",
    wants_process = true
)]
pub fn prim_file_allocate_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    start_handle(HandleOperation::Allocate, caller, call, process)
}

#[cfg(all(test, unix))]
mod metadata_path_tests {
    #[test]
    fn encoded_path_matches_pinned_private_nif_termination() {
        use super::native_encoded_path_len;
        assert_eq!(native_encoded_path_len(b"path\0"), Some(4));
        assert_eq!(native_encoded_path_len(b"path\0\0"), Some(4));
        // OTP stops before inspecting the final byte after a NUL.
        assert_eq!(native_encoded_path_len(b"path\0x"), Some(4));
        assert_eq!(native_encoded_path_len(b"path\0\0x"), Some(4));
        assert_eq!(native_encoded_path_len(b"path\0x\0"), None);
        assert_eq!(native_encoded_path_len(b"path"), None);
        assert_eq!(native_encoded_path_len(b""), None);
        assert_eq!(native_encoded_path_len(b"\0"), Some(0));
    }
}
