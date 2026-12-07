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
    /// [`Node::compile_and_load`] could not run its blocking worker to a
    /// result: the worker thread did not start, or it ended without reporting.
    /// No stage is implied, and the VM is not necessarily stopped.
    #[error("compile worker failed: {reason}")]
    Worker {
        /// What went wrong with the worker.
        reason: String,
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

        let chars: Vec<i64> = source.chars().map(|c| i64::from(u32::from(c))).collect();
        let left = deadline.saturating_duration_since(Instant::now());
        let scanned: OwnedTerm = self
            .eval_blocking("erl_scan", "string", &[chars], left)
            .map_err(|source| CompileError::Eval {
                stage: CompileStage::Scan,
                source,
            })?;
        let tokens = scan_reply(scanned)?;

        let mut forms = Vec::new();
        for form_tokens in split_forms(tokens) {
            let parsed = run_lists(
                CompileStage::Parse,
                "erl_parse",
                "parse_form",
                &[form_tokens],
            )?;
            forms.push(parse_reply(parsed)?);
        }

        let options = ["binary", "return_errors", "return_warnings"]
            .map(|option| OwnedTerm::from_atom(Atom::known(option)))
            .to_vec();
        let compiled = run_lists(CompileStage::Compile, "compile", "forms", &[forms, options])?;
        let (module, binary) = compile_reply(compiled)?;

        let load_args = [OwnedTerm::from_atom(module.clone()), binary];
        let loaded = run(CompileStage::Load, "erlang", "load_module", &load_args)?;
        load_reply(loaded, &module)?;
        Ok(module)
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
    /// Returns [`CompileError`] as [`Self::compile_and_load_blocking`] does, and
    /// [`CompileError::Worker`] when the blocking worker itself fails.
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
        .map_err(worker_failure)?
    }
}

fn worker_failure(error: crate::oneshot::SpawnBlockingError) -> CompileError {
    CompileError::Worker {
        reason: error.to_string(),
    }
}

fn protocol(stage: CompileStage, reply: OwnedTerm) -> CompileError {
    CompileError::Protocol { stage, reply }
}

/// `erl_scan:string/1` replies `{ok, Tokens, End}` or `{error, Info, End}`.
fn scan_reply(reply: OwnedTerm) -> Result<Vec<OwnedTerm>, CompileError> {
    if let Ok((tag, tokens, _)) = reply.decode::<(Atom, Vec<OwnedTerm>, OwnedTerm)>()
        && tag.as_str() == "ok"
    {
        return Ok(tokens);
    }
    Err(match reply.decode::<(Atom, OwnedTerm, OwnedTerm)>() {
        Ok((tag, _, _)) if tag.as_str() == "error" => CompileError::Scan { reply },
        _ => protocol(CompileStage::Scan, reply),
    })
}

/// `erl_parse:parse_form/1` replies `{ok, Form}` or `{error, Info}`.
fn parse_reply(reply: OwnedTerm) -> Result<OwnedTerm, CompileError> {
    match reply.decode::<(Atom, OwnedTerm)>() {
        Ok((tag, form)) if tag.as_str() == "ok" => Ok(form),
        Ok((tag, _)) if tag.as_str() == "error" => Err(CompileError::Parse { reply }),
        _ => Err(protocol(CompileStage::Parse, reply)),
    }
}

/// `compile:forms/2` with `return_errors` and `return_warnings` replies
/// `{ok, Module, Binary, Warnings}` or `{error, Errors, Warnings}`.
fn compile_reply(reply: OwnedTerm) -> Result<(Atom, OwnedTerm), CompileError> {
    if let Ok((tag, module, binary, _warnings)) =
        reply.decode::<(Atom, Atom, OwnedTerm, OwnedTerm)>()
        && tag.as_str() == "ok"
    {
        return Ok((module, binary));
    }
    Err(match reply.decode::<(Atom, OwnedTerm, OwnedTerm)>() {
        Ok((tag, errors, warnings)) if tag.as_str() == "error" => {
            CompileError::Compiler { errors, warnings }
        }
        _ => protocol(CompileStage::Compile, reply),
    })
}

/// `erlang:load_module/2` replies `{module, Module}` or `{error, Reason}`.
fn load_reply(reply: OwnedTerm, module: &Atom) -> Result<(), CompileError> {
    match reply.decode::<(Atom, OwnedTerm)>() {
        Ok((tag, name)) if tag.as_str() == "module" && name.as_atom().as_ref() == Some(module) => {
            Ok(())
        }
        Ok((tag, _)) if tag.as_str() == "error" => Err(CompileError::Load { reply }),
        _ => Err(protocol(CompileStage::Load, reply)),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oneshot::SpawnBlockingError;

    fn term<T: dreamvm_nif::core_codec::BeamEncode>(value: &T) -> OwnedTerm {
        OwnedTerm::encode(value).expect("encodable test reply")
    }

    fn atom(name: &str) -> Atom {
        Atom::known(name)
    }

    #[test]
    fn an_error_tag_with_the_wrong_tuple_width_is_a_protocol_error() {
        // `erl_scan` errors are three-element tuples, `erl_parse` and
        // `load_module` errors are two-element ones, `compile:forms/2` errors
        // carry errors and warnings. Another width is not that stage's reply.
        let two = term(&(atom("error"), 1_i64));
        let three = term(&(atom("error"), 1_i64, 2_i64));
        let four = term(&(atom("error"), 1_i64, 2_i64, 3_i64));
        assert!(matches!(
            scan_reply(two.clone()),
            Err(CompileError::Protocol {
                stage: CompileStage::Scan,
                ..
            })
        ));
        assert!(matches!(
            scan_reply(four.clone()),
            Err(CompileError::Protocol {
                stage: CompileStage::Scan,
                ..
            })
        ));
        assert!(matches!(
            scan_reply(three.clone()),
            Err(CompileError::Scan { .. })
        ));
        assert!(matches!(
            parse_reply(three.clone()),
            Err(CompileError::Protocol {
                stage: CompileStage::Parse,
                ..
            })
        ));
        assert!(matches!(
            parse_reply(two.clone()),
            Err(CompileError::Parse { .. })
        ));
        assert!(matches!(
            load_reply(three.clone(), &atom("m")),
            Err(CompileError::Protocol {
                stage: CompileStage::Load,
                ..
            })
        ));
        assert!(matches!(
            load_reply(two, &atom("m")),
            Err(CompileError::Load { .. })
        ));
        assert!(matches!(
            compile_reply(four),
            Err(CompileError::Protocol {
                stage: CompileStage::Compile,
                ..
            })
        ));
        assert!(matches!(
            compile_reply(three),
            Err(CompileError::Compiler { .. })
        ));
    }

    #[test]
    fn a_load_reply_must_name_the_compiled_module() {
        let loaded = term(&(atom("module"), atom("m")));
        assert!(load_reply(loaded.clone(), &atom("m")).is_ok());
        assert!(matches!(
            load_reply(loaded, &atom("other")),
            Err(CompileError::Protocol {
                stage: CompileStage::Load,
                ..
            })
        ));
    }

    #[test]
    fn worker_failure_is_not_reported_as_a_stopped_vm() {
        for error in [
            SpawnBlockingError::Panicked,
            SpawnBlockingError::SpawnFailed(std::io::Error::other("no threads")),
        ] {
            let expected = error.to_string();
            match worker_failure(error) {
                CompileError::Worker { reason } => assert_eq!(reason, expected),
                other => panic!("worker failure misclassified as {other:?}"),
            }
        }
    }
}
