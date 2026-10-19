//! Destination-owned file replies and cancellable dirty-I/O resumes.
//!
//! Workers retain semantic file replies. The resumed process builds them
//! through its canonical term destination, including ordered filename warning
//! publication for directory calls. Cancellation uses the shared worker token;
//! no worker constructs an owning VM term or stages a raw trap send.

use dreamvm_error::{
    FilenameWarning, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe,
    RootlessReturnPlan, YieldingBifStep, YieldingResumeContext, YieldingResumeFailure,
};
use dreamvm_term::{BuiltTerm, OwnedBinaryBytes, RegionSetTermBuildRejection, TermBuilder};
use erly_symbols::Atom;

use crate::handles::SelectedHandleFailure;

/// Process-independent semantic graph for one selected file reply.
///
/// Blocking workers return this host-owned description rather than building a
/// process-local `Term`. The selected resume recipe consumes it under the
/// exact destination's term builder.
#[derive(Clone, Debug)]
pub(crate) enum FileReply {
    Atom(Atom),
    Integer(i64),
    UnsignedInteger(u64),
    Binary(Vec<u8>),
    Tuple(Vec<Self>),
    List(Vec<Self>),
}

impl FileReply {
    pub(crate) fn atom(name: &str) -> Self {
        Self::Atom(Atom::from_utf8(name.as_bytes()).expect("file reply atom"))
    }

    pub(crate) fn integer(value: impl Into<i64>) -> Self {
        Self::Integer(value.into())
    }

    pub(crate) fn unsigned_integer(value: impl Into<u64>) -> Self {
        Self::UnsignedInteger(value.into())
    }

    pub(crate) fn binary(bytes: Vec<u8>) -> Self {
        Self::Binary(bytes)
    }

    pub(crate) fn tuple(fields: impl IntoIterator<Item = Self>) -> Self {
        Self::Tuple(fields.into_iter().collect())
    }

    pub(crate) fn list(items: impl IntoIterator<Item = Self>) -> Self {
        Self::List(items.into_iter().collect())
    }

    pub(crate) fn ok() -> Self {
        Self::atom("ok")
    }

    pub(crate) fn ok_value(value: Self) -> Self {
        Self::tuple([Self::ok(), value])
    }

    pub(crate) fn error(reason: Atom) -> Self {
        Self::tuple([Self::atom("error"), Self::Atom(reason)])
    }

    pub(crate) fn error_named(reason: &str) -> Self {
        Self::tuple([Self::atom("error"), Self::atom(reason)])
    }

    pub(crate) fn charlist(bytes: &[u8]) -> Self {
        let codepoints: Vec<Self> = match std::str::from_utf8(bytes) {
            Ok(value) => value
                .chars()
                .map(|value| Self::integer(i64::from(value as u32)))
                .collect(),
            Err(_) => bytes
                .iter()
                .map(|value| Self::integer(i64::from(*value)))
                .collect(),
        };
        Self::List(codepoints)
    }

    pub(crate) fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Atom(atom) => builder.atom(atom),
            Self::Integer(value) => builder.signed_integer(value),
            Self::UnsignedInteger(value) => builder.unsigned_integer(value),
            Self::Binary(bytes) => builder.binary(OwnedBinaryBytes::from_vec(bytes)),
            Self::Tuple(fields) => {
                let mut built = Vec::new();
                built
                    .try_reserve_exact(fields.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for field in fields {
                    built.push(field.build(builder)?);
                }
                builder.tuple(&built)
            }
            Self::List(items) => {
                let mut tail = builder.nil()?;
                for item in items.into_iter().rev() {
                    let head = item.build(builder)?;
                    tail = builder.cons(head, tail)?;
                }
                Ok(tail)
            }
        }
    }

    pub(crate) fn build_ref<'build>(
        &self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Atom(atom) => builder.atom(atom.clone()),
            Self::Integer(value) => builder.signed_integer(*value),
            Self::UnsignedInteger(value) => builder.unsigned_integer(*value),
            Self::Binary(bytes) => builder.binary(OwnedBinaryBytes::from_vec(bytes.clone())),
            Self::Tuple(fields) => {
                let mut built = Vec::new();
                built
                    .try_reserve_exact(fields.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for field in fields {
                    built.push(field.build_ref(builder)?);
                }
                builder.tuple(&built)
            }
            Self::List(items) => {
                let mut tail = builder.nil()?;
                for item in items.iter().rev() {
                    let head = item.build_ref(builder)?;
                    tail = builder.cons(head, tail)?;
                }
                Ok(tail)
            }
        }
    }
}

pub(crate) enum FileTrapTerminal {
    OpenDescriptor {
        handle: dreamvm_term::ResourceRef,
        owner: dreamvm_term::Pid,
        buffer: Option<dreamvm_term::ResourceRef>,
        read_ahead: dreamvm_term::OwnedTerm,
    },
    Return(FileReply),
    LoaderFileError {
        reply: FileReply,
        error: dreamvm_error::LoaderFileError,
    },
    PrimFileListDir {
        reply: FileReply,
        warnings: Vec<FilenameWarning>,
    },
    RaiseFunctionClause,
    RaiseBadarith,
    RaiseBadarg,
    RaiseBuildFdDataFunctionClause,
}

struct FileResumeRecipe {
    terminal: FileTrapTerminal,
}

struct FileListDirReturnPlan {
    reply: FileReply,
}

struct FileLoaderReturnPlan {
    reply: FileReply,
}

impl dreamvm_error::RootlessReturnPlan for FileLoaderReturnPlan {
    fn prepare_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
    {
        dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = self.reply.build_ref(builder)?;
            builder.select_result(result)
        })
    }
}

impl RootlessReturnPlan for FileListDirReturnPlan {
    fn prepare_plan(
        &self,
    ) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection>
    {
        dreamvm_term::PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = self.reply.build_ref(builder)?;
            builder.select_result(result)
        })
    }
}

impl ResumeRecipe for FileResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.terminal {
            FileTrapTerminal::OpenDescriptor {
                handle,
                owner,
                buffer,
                read_ahead,
            } => context.return_owned_term_build(read_ahead, move |builder, roots| {
                let handle = builder.resource_magic_reference(handle)?;
                let owner = builder.pid(owner)?;
                let data = if let Some(buffer) = buffer {
                    let ahead = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let buffer = builder.resource_magic_reference(buffer)?;
                    builder.ordered_atom_map(&[
                        (Atom::known("handle"), handle),
                        (Atom::known("owner"), owner),
                        (Atom::known("r_ahead_size"), ahead),
                        (Atom::known("r_buffer"), buffer),
                    ])?
                } else {
                    builder.ordered_atom_map(&[
                        (Atom::known("handle"), handle),
                        (Atom::known("owner"), owner),
                    ])?
                };
                let tag = builder.atom(Atom::known("file_descriptor"))?;
                let module = builder.atom(Atom::known("prim_file"))?;
                let fd = builder.tuple(&[tag, module, data])?;
                let ok = builder.atom(Atom::known("ok"))?;
                let result = builder.tuple(&[ok, fd])?;
                builder.select_result(result)
            }),
            FileTrapTerminal::Return(reply) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let result = reply.build(builder)?;
                builder.select_result(result)
            }),
            FileTrapTerminal::LoaderFileError { reply, error } => {
                context.return_loader_file_error(error, Box::new(FileLoaderReturnPlan { reply }))
            }
            FileTrapTerminal::PrimFileListDir { reply, warnings } => context
                .return_prim_file_list_dir(warnings, Box::new(FileListDirReturnPlan { reply })),
            FileTrapTerminal::RaiseBuildFdDataFunctionClause => {
                use dreamvm_error::{
                    Class, ExceptionFlags, OwnedException, OwnedExceptionTermLayout,
                    ResumeFailureKind, StackTrace,
                };
                use dreamvm_term::{OwnedTerm, OwnedTermCohort};
                let mut terms = Vec::new();
                terms
                    .try_reserve_exact(4)
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
                terms.push(OwnedTerm::portable_atom(Atom::known("function_clause")));
                terms.push(OwnedTerm::portable_atom(Atom::known("prim_file")));
                terms.push(OwnedTerm::portable_atom(Atom::known("build_fd_data")));
                terms.push(OwnedTerm::portable_small(5).expect("frame arity fits immediate"));
                let layout = OwnedExceptionTermLayout {
                    synthetic_top_frame: true,
                    ..Default::default()
                }
                .validated()
                .expect("one synthetic frame schema");
                let terms = OwnedTermCohort::new(terms)
                    .map_err(|_| ResumeFailure::new(ResumeFailureKind::Build, false))?;
                let exception = OwnedException::from_term_cohort(
                    Class::Error,
                    ExceptionFlags::generic_error(),
                    StackTrace::empty(),
                    false,
                    layout,
                    terms,
                )
                .expect("exact exception roles");
                context.raise_owned_exception(exception)
            }
            FileTrapTerminal::RaiseBadarg => {
                context.raise_term(dreamvm_error::Class::Error, |builder, _| {
                    let reason = builder.atom(Atom::known("badarg"))?;
                    builder.select_result(reason)
                })
            }
            FileTrapTerminal::RaiseBadarith => {
                context.raise_term(dreamvm_error::Class::Error, |builder, _| {
                    let reason = builder.atom(Atom::known("badarith"))?;
                    builder.select_result(reason)
                })
            }
            FileTrapTerminal::RaiseFunctionClause => {
                context.raise_term(dreamvm_error::Class::Error, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(Atom::known("function_clause"))?;
                    builder.select_result(reason)
                })
            }
        }
    }
}

pub(crate) fn file_resume_recipe(terminal: FileTrapTerminal) -> Box<dyn ResumeRecipe + Send> {
    Box::new(FileResumeRecipe { terminal })
}

/// Finish one blocking-worker admission for a yielding file BIF.
///
/// A worker that was admitted becomes the BIF's trap. A saturated or closed
/// pool raises `error:system_limit` through the destination's canonical
/// system-limit terminal and completes the BIF.
///
/// # Errors
///
/// Returns the destination's failure when it rejects the terminal.
pub(crate) fn admit_blocking_trap(
    context: &mut dreamvm_error::YieldingResumeContext<'_>,
    submitted: Result<
        dreamvm_error::TrapFuture,
        dreamvm_resources::native_trap::BlockingSubmitError,
    >,
) -> Result<dreamvm_error::YieldingBifStep, dreamvm_error::YieldingResumeFailure> {
    match submitted {
        Ok(future) => Ok(dreamvm_error::YieldingBifStep::Trap {
            future,
            reductions: 1,
        }),
        Err(_) => {
            context.raise_system_limit()?;
            Ok(dreamvm_error::YieldingBifStep::Complete { reductions: 1 })
        }
    }
}

/// Raise `error:{badmatch, Data}` for a retained argument root.
///
/// # Errors
///
/// Returns the destination's failure when the build or publication fails.
pub(crate) fn raise_badmatch(
    context: &mut dreamvm_error::YieldingResumeContext<'_>,
    data: dreamvm_error::YieldingRootId,
) -> Result<(), dreamvm_error::YieldingResumeFailure> {
    context.raise_error(&[data], |builder, roots| {
        let tag = builder.atom(Atom::known("badmatch"))?;
        let value = builder.existing(
            roots
                .first()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let reason = builder.tuple(&[tag, value])?;
        builder.select_result(reason)
    })
}

pub(crate) const BYTE_SLICE: usize = 64 * 1024;
pub(crate) const LIST_SLICE: usize = 256;

pub(crate) fn finish_reply(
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

pub(crate) fn finish_function_clause(
    context: &mut YieldingResumeContext<'_>,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    context.raise_error(&[], |builder, roots| {
        debug_assert!(roots.is_empty());
        let reason = builder.atom(Atom::known("function_clause"))?;
        builder.select_result(reason)
    })?;
    Ok(YieldingBifStep::Complete { reductions: 1 })
}

pub(crate) fn handle_failure(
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
