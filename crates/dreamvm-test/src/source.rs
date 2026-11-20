//! Inline Erlang and Elixir source run through OTP's own modules inside DREAM.
//!
//! Every stage is an ordinary exported call on a running node: `erl_scan`,
//! `erl_parse`, `compile:forms/2`, `erl_eval`, and `'Elixir.Code'`. Values
//! cross the boundary as [`OwnedTerm`]s, so tokens, forms, and bindings reach
//! the next stage exactly as OTP produced them.

use std::time::{Duration, Instant};

use dreamvm_host_runtime::{EvalError, Node};
use dreamvm_nif::{Bytes, Encode, OwnedTerm};
use erly_symbols::Atom;

use crate::TestVmError;

/// An Erlang module compiled in memory by OTP compiler modules running on DREAM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// The module name the source declared (`-module(Name).`).
    pub module: String,
    /// The `.beam` image, loadable with [`Vm::load_beam`](crate::Vm::load_beam).
    pub bytes: Vec<u8>,
}

/// One source operation against a running node, sharing a single deadline
/// across all of its stages.
pub(crate) struct SourceCall<'a> {
    node: &'a Node,
    timeout: Duration,
    deadline: Instant,
}

impl<'a> SourceCall<'a> {
    pub(crate) fn new(node: &'a Node, timeout: Duration) -> Self {
        Self {
            node,
            timeout,
            deadline: Instant::now() + timeout,
        }
    }

    fn apply(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<OwnedTerm, TestVmError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(TestVmError::CallTimeout {
                timeout: self.timeout,
            });
        }
        self.node
            .eval_blocking(module, function, args, remaining)
            .map_err(|error| match error {
                EvalError::Timeout => TestVmError::CallTimeout {
                    timeout: self.timeout,
                },
                EvalError::Undef {
                    module: missing, ..
                } if missing == module => TestVmError::ModuleNotOnCodePath(missing),
                other => TestVmError::Eval(other),
            })
    }

    pub(crate) fn compile_erl(&self, source: &str) -> Result<Compiled, TestVmError> {
        let mut forms = Vec::new();
        for tokens in split_forms(self.scan(source)?.decode::<Vec<OwnedTerm>>()?) {
            let parsed = self.apply("erl_parse", "parse_form", &[owned(&tokens)?])?;
            forms.push(self.ok_value(&parsed, "erl_parse:parse_form/1")?);
        }
        let options = [atom("binary"), atom("return_errors"), atom("deterministic")];
        let compiled = self.apply("compile", "forms", &[owned(&forms)?, owned(&options)?])?;
        if let Ok((tag, module, bytes)) = compiled.decode::<(Atom, Atom, Bytes)>()
            && tag.as_str() == "ok"
        {
            return Ok(Compiled {
                module: module.as_str().to_owned(),
                bytes: bytes.into_vec(),
            });
        }
        match compiled.decode::<(Atom, Vec<(OwnedTerm, Vec<OwnedTerm>)>, OwnedTerm)>() {
            Ok((tag, errors, _warnings)) if tag.as_str() == "error" => {
                let rendered: Vec<String> = errors
                    .iter()
                    .flat_map(|(_file, infos)| infos)
                    .map(|info| self.render_error_info(info))
                    .collect();
                Err(TestVmError::ErlCompile(rendered.join("\n")))
            }
            _ => Err(TestVmError::ErlCompile(format!(
                "compile:forms/2 returned {compiled:?}"
            ))),
        }
    }

    pub(crate) fn eval_erl(
        &self,
        source: &str,
        bindings: &[(&str, OwnedTerm)],
    ) -> Result<OwnedTerm, TestVmError> {
        let tokens = self.scan(source)?;
        let parsed = self.apply("erl_parse", "parse_exprs", &[tokens])?;
        let expressions = self.ok_value(&parsed, "erl_parse:parse_exprs/1")?;
        // `erl_eval` bindings are an orddict: sorted by variable name.
        let mut sorted = bindings_list(bindings)?;
        sorted.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        let result = self.apply("erl_eval", "exprs", &[expressions, owned(&sorted)?])?;
        match result.decode::<(Atom, OwnedTerm, OwnedTerm)>() {
            Ok((tag, value, _bindings)) if tag.as_str() == "value" => Ok(value),
            _ => Err(TestVmError::ErlEval(format!(
                "erl_eval:exprs/2 returned {result:?}"
            ))),
        }
    }

    pub(crate) fn eval_ex(
        &self,
        source: &str,
        bindings: &[(&str, OwnedTerm)],
    ) -> Result<OwnedTerm, TestVmError> {
        let args = [
            owned(&source.to_owned())?,
            owned(&bindings_list(bindings)?)?,
        ];
        let result = self.apply("Elixir.Code", "eval_string", &args)?;
        result
            .decode::<(OwnedTerm, OwnedTerm)>()
            .map(|(value, _bindings)| value)
            .map_err(|_| TestVmError::ErlEval(format!("Code.eval_string/2 returned {result:?}")))
    }

    /// `erl_scan:string/1` on the source as a charlist; returns the token list.
    fn scan(&self, source: &str) -> Result<OwnedTerm, TestVmError> {
        let chars: Vec<u32> = source.chars().map(u32::from).collect();
        let scanned = self.apply("erl_scan", "string", &[owned(&chars)?])?;
        match scanned.decode::<(Atom, OwnedTerm, OwnedTerm)>() {
            Ok((tag, tokens, _end)) if tag.as_str() == "ok" => Ok(tokens),
            Ok((tag, info, _end)) if tag.as_str() == "error" => {
                Err(TestVmError::ErlSyntax(self.render_error_info(&info)))
            }
            _ => Err(TestVmError::ErlSyntax(format!(
                "erl_scan:string/1 returned {scanned:?}"
            ))),
        }
    }

    /// Unwrap `{ok, Value}` or render `{error, ErrorInfo}` as a syntax error.
    fn ok_value(&self, result: &OwnedTerm, operation: &str) -> Result<OwnedTerm, TestVmError> {
        match result.decode::<(Atom, OwnedTerm)>() {
            Ok((tag, value)) if tag.as_str() == "ok" => Ok(value),
            Ok((tag, info)) if tag.as_str() == "error" => {
                Err(TestVmError::ErlSyntax(self.render_error_info(&info)))
            }
            _ => Err(TestVmError::ErlSyntax(format!(
                "{operation} returned {result:?}"
            ))),
        }
    }

    /// Render an OTP `{Location, Module, Descriptor}` with the reporting
    /// module's own `format_error/1`, prefixed by `Line` or `Line:Column`.
    fn render_error_info(&self, info: &OwnedTerm) -> String {
        let Ok((location, module, descriptor)) = info.decode::<(OwnedTerm, Atom, OwnedTerm)>()
        else {
            return format!("{info:?}");
        };
        let location = location
            .decode::<i64>()
            .map(|line| line.to_string())
            .or_else(|_| {
                location
                    .decode::<(i64, i64)>()
                    .map(|(line, column)| format!("{line}:{column}"))
            })
            .unwrap_or_else(|_| format!("{location:?}"));
        let message = self
            .apply(
                module.as_str(),
                "format_error",
                std::slice::from_ref(&descriptor),
            )
            .and_then(|chars| self.apply("unicode", "characters_to_binary", &[chars]))
            .ok()
            .and_then(|text| text.decode::<String>().ok())
            .unwrap_or_else(|| format!("{descriptor:?}"));
        format!("{location}: {message}")
    }
}

/// Group scanned tokens into forms, each ending at its `{dot, Anno}` token.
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

fn bindings_list(bindings: &[(&str, OwnedTerm)]) -> Result<Vec<(Atom, OwnedTerm)>, TestVmError> {
    bindings
        .iter()
        .map(|(name, value)| Ok((name.parse::<Atom>()?, value.clone())))
        .collect()
}

fn atom(name: &str) -> Atom {
    Atom::known(name)
}

fn owned<T: Encode>(value: &T) -> Result<OwnedTerm, TestVmError> {
    OwnedTerm::encode(value).map_err(TestVmError::Encode)
}
