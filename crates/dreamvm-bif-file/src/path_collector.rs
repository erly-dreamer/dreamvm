//! Rooted, sliced path encoding shared by the path-taking `prim_file` continuations.

use std::path::PathBuf;

use dreamvm_error::{
    YieldingListCell, YieldingResumeContext, YieldingResumeFailure, YieldingRootId,
};

use crate::trap::{BYTE_SLICE, LIST_SLICE};

pub(crate) enum PathCollection {
    Pending,
    Complete(PathBuf),
    Invalid,
    Untranslatable,
}

#[derive(Clone, Copy)]
pub(crate) enum PathPolicy {
    Existing,
    #[cfg(unix)]
    NativeEncoded,
    Open(crate::NativeNameEncoding),
    SetCwd(crate::NativeNameEncoding),
    Mutation(crate::NativeNameEncoding),
    LoaderGetFile(crate::NativeNameEncoding),
}

pub(crate) enum PathPhase {
    Classify,
    Binary { offset: usize, len: usize },
    List,
    Done,
}

pub(crate) struct PathCollector {
    pub(crate) root: YieldingRootId,
    bytes: Vec<u8>,
    phase: PathPhase,
    pub(crate) policy: PathPolicy,
    pub(crate) binary: bool,
    parents: Vec<YieldingRootId>,
    pub(crate) preadmit_list: bool,
}

impl PathCollector {
    pub(crate) fn new(root: YieldingRootId) -> Self {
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

    pub(crate) fn for_set_cwd(root: YieldingRootId, encoding: crate::NativeNameEncoding) -> Self {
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

    pub(crate) fn for_mutation(root: YieldingRootId, encoding: crate::NativeNameEncoding) -> Self {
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

    pub(crate) fn for_loader_get_file(
        root: YieldingRootId,
        encoding: crate::NativeNameEncoding,
    ) -> Self {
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

    pub(crate) fn resume(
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
