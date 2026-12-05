#![forbid(unsafe_code)]

//! Compile Erlang source text and load it into a running VM.
//!
//! [`Node::compile_and_load_blocking`] runs the same OTP stages as compiling a
//! self-contained module: `erl_scan:string/1`, `erl_parse:parse_form/1` for
//! each form, `compile:forms/2`, and `erlang:load_module/2`. Like
//! `compile:forms/2` itself, the pipeline has no preprocessing pass, so the
//! input must not rely on `-include` file resolution or macro expansion. The
//! OTP `stdlib` and `compiler` applications must be on the VM's code path.

use std::time::{Duration, Instant};

use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

use crate::sdk::{EvalError, Node};

/// The pipeline stage a [`CompileError`] comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompileStage {
    /// `erl_scan:string/1`.
    Scan,
    /// `erl_parse:parse_form/1`.
    Parse,
    /// `compile:forms/2`.
    Compile,
    /// `erlang:load_module/2`.
    Load,
}

/// Why [`Node::compile_and_load_blocking`] did not load a module.
#[derive(Debug, thiserror::Error)]
pub enum CompileError {
    /// A stage could not run: no OTP compiler on the code path, a timeout, or
    /// a stopped VM.
    #[error("{stage:?} stage failed to run: {source}")]
    Eval {
        /// The stage.
        stage: CompileStage,
        /// Why it did not run.
        #[source]
        source: EvalError,
    },
    /// The scanner rejected the text: `{error, ErrorInfo, Location}`.
    #[error("scan error: {reply:?}")]
    Scan {
        /// The scanner's reply.
        reply: OwnedTerm,
    },
    /// A form did not parse: `{error, ErrorInfo}`.
    #[error("parse error: {reply:?}")]
    Parse {
        /// The parser's reply.
        reply: OwnedTerm,
    },
    /// The compiler reported errors.
    #[error("compile errors: {errors:?}")]
    Compiler {
        /// `[{File, [ErrorInfo]}]`.
        errors: OwnedTerm,
        /// `[{File, [ErrorInfo]}]`.
        warnings: OwnedTerm,
    },
    /// Loading failed: `{error, Reason}`, such as `not_purged`.
    #[error("load error: {reply:?}")]
    Load {
        /// The loader's reply.
        reply: OwnedTerm,
    },
    /// A stage replied with a shape its OTP contract does not allow.
    #[error("{stage:?} stage replied unexpectedly: {reply:?}")]
    Protocol {
        /// The stage.
        stage: CompileStage,
        /// The reply.
        reply: OwnedTerm,
    },
}

impl Node {
    /// Compiles one module from Erlang source and loads it, returning its name.
    ///
    /// One deadline covers every stage. Compiler warnings do not fail the load.
    ///
    /// # Errors
    ///
    /// Returns [`CompileError`] for a scan, parse, compile, or load error, or
    /// if a stage could not run within `timeout`.
    pub fn compile_and_load_blocking(
        &self,
        source: &str,
        timeout: Duration,
    ) -> Result<Atom, CompileError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let run = |stage, module: &str, function: &str, args: &[OwnedTerm]| {
            let left = deadline.saturating_duration_since(Instant::now());
            self.eval_blocking::<OwnedTerm, OwnedTerm>(module, function, args, left)
                .map_err(|source| CompileError::Eval { stage, source })
        };
        let run_lists = |stage, module: &str, function: &str, args: &[Vec<OwnedTerm>]| {
            let left = deadline.saturating_duration_since(Instant::now());
            self.eval_blocking::<Vec<OwnedTerm>, OwnedTerm>(module, function, args, left)
                .map_err(|source| CompileError::Eval { stage, source })
        };
        let protocol = |stage, reply| CompileError::Protocol { stage, reply };

        let chars: Vec<i64> = source.chars().map(|c| i64::from(u32::from(c))).collect();
        let left = deadline.saturating_duration_since(Instant::now());
        let scanned: OwnedTerm = self
            .eval_blocking("erl_scan", "string", &[chars], left)
            .map_err(|source| CompileError::Eval {
                stage: CompileStage::Scan,
                source,
            })?;
        let tokens = match scanned.decode::<(Atom, Vec<OwnedTerm>, OwnedTerm)>() {
            // Single decode on the expected shape; only the failure paths
            // re-inspect the tag for its classification.
            Ok((tag, tokens, _)) if tag.as_str() == "ok" => tokens,
            _ => match tag_of(&scanned).as_deref() {
                Some("error") => return Err(CompileError::Scan { reply: scanned }),
                _ => return Err(protocol(CompileStage::Scan, scanned)),
            },
        };

        let mut forms = Vec::new();
        for form_tokens in split_forms(tokens) {
            let parsed = run_lists(
                CompileStage::Parse,
                "erl_parse",
                "parse_form",
                &[form_tokens],
            )?;
            match parsed.decode::<(Atom, OwnedTerm)>() {
                Ok((tag, form)) if tag.as_str() == "ok" => forms.push(form),
                _ => match tag_of(&parsed).as_deref() {
                    Some("error") => return Err(CompileError::Parse { reply: parsed }),
                    _ => return Err(protocol(CompileStage::Parse, parsed)),
                },
            }
        }

        let options = ["binary", "return_errors", "return_warnings"]
            .map(|option| OwnedTerm::from_atom(Atom::known(option)))
            .to_vec();
        let compiled = run_lists(CompileStage::Compile, "compile", "forms", &[forms, options])?;
        let (module, binary) = match compiled.decode::<(Atom, Atom, OwnedTerm, OwnedTerm)>() {
            Ok((tag, module, binary, _warnings)) if tag.as_str() == "ok" => (module, binary),
            _ => match tag_of(&compiled).as_deref() {
                Some("ok") => return Err(protocol(CompileStage::Compile, compiled)),
                Some("error") => match compiled.decode::<(Atom, OwnedTerm, OwnedTerm)>() {
                    Ok((_, errors, warnings)) => {
                        return Err(CompileError::Compiler { errors, warnings });
                    }
                    Err(_) => return Err(protocol(CompileStage::Compile, compiled)),
                },
                _ => return Err(protocol(CompileStage::Compile, compiled)),
            },
        };

        let load_args = [OwnedTerm::from_atom(module.clone()), binary];
        let loaded = run(CompileStage::Load, "erlang", "load_module", &load_args)?;
        match loaded.decode::<(Atom, OwnedTerm)>() {
            Ok((tag, name))
                if tag.as_str() == "module" && name.as_atom() == Some(module.clone()) =>
            {
                Ok(module)
            }
            _ => match tag_of(&loaded).as_deref() {
                Some("error") => Err(CompileError::Load { reply: loaded }),
                _ => Err(protocol(CompileStage::Load, loaded)),
            },
        }
    }

    /// Async [`Self::compile_and_load_blocking`].
    ///
    /// The one-deadline clock starts when the blocking worker enters the
    /// pipeline, so queueing for a worker thread (the async dispatch, and any
    /// wait once the blocking pool is at its thread limit) is outside the
    /// `timeout` budget.
    ///
    /// # Errors
    ///
    /// Returns [`CompileError`] as [`Self::compile_and_load_blocking`] does.
    pub async fn compile_and_load(
        &self,
        source: impl Into<String>,
        timeout: Duration,
    ) -> Result<Atom, CompileError> {
        let node = self.clone();
        let source = source.into();
        crate::oneshot::spawn_blocking_async(move || {
            node.compile_and_load_blocking(&source, timeout)
        })
        .await
        .map_err(|_| CompileError::Eval {
            stage: CompileStage::Scan,
            source: EvalError::VmStopped,
        })?
    }
}

/// The first element of a tagged tuple reply, such as `ok` or `error`.
fn tag_of(reply: &OwnedTerm) -> Option<String> {
    for arity in 2..=4 {
        let tag = match arity {
            2 => reply.decode::<(Atom, OwnedTerm)>().map(|t| t.0),
            3 => reply.decode::<(Atom, OwnedTerm, OwnedTerm)>().map(|t| t.0),
            _ => reply
                .decode::<(Atom, OwnedTerm, OwnedTerm, OwnedTerm)>()
                .map(|t| t.0),
        };
        if let Ok(tag) = tag {
            return Some(tag.as_str().to_owned());
        }
    }
    None
}

/// Splits scanned tokens into forms, each ending with its `{dot, Anno}` token.
fn split_forms(tokens: Vec<OwnedTerm>) -> Vec<Vec<OwnedTerm>> {
    let mut forms = Vec::new();
    let mut form = Vec::new();
    for token in tokens {
        let is_dot = token
            .decode::<(Atom, OwnedTerm)>()
            .is_ok_and(|(category, _)| category.as_str() == "dot");
        form.push(token);
        if is_dot {
            forms.push(std::mem::take(&mut form));
        }
    }
    if !form.is_empty() {
        forms.push(form);
    }
    forms
}
