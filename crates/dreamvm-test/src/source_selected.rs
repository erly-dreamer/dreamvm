//! Inline source execution through the selected owned-term boundary.
//!
//! Compiler inputs are portable ETF values. The live path encodes the same
//! semantic values directly into its destination scheduler; neither path
//! constructs a legacy heap term.

use dreamvm_etf::owned_to_etf;
use dreamvm_nif::{Encode, OwnedTerm, SelectedEncodeContext};
use dreamvm_term::{BuiltTerm, OwnedTermRolePath, RegionSetTermBuildRejection};
use erly_etf::Term as EtfTerm;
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

/// A source argument is either a portable syntax value or an exact owned
/// binding supplied by the caller.
pub(crate) enum SourceArg {
    Portable(EtfTerm),
    Owned(OwnedTerm),
    Bindings(Vec<(String, OwnedTerm)>),
}

impl SourceArg {
    pub(crate) fn into_etf(self) -> Result<EtfTerm, TestVmError> {
        match self {
            Self::Portable(value) => Ok(value),
            Self::Owned(value) => owned_to_etf(value).map_err(TestVmError::Etf),
            Self::Bindings(bindings) => {
                let mut elements = Vec::with_capacity(bindings.len());
                for (name, value) in bindings {
                    elements.push(EtfTerm::Tuple(vec![
                        atom(&name),
                        owned_to_etf(value).map_err(TestVmError::Etf)?,
                    ]));
                }
                Ok(list(elements))
            }
        }
    }
}

/// Typed encoder for one portable source argument on a live scheduler.
pub(crate) struct SourceEncode(pub(crate) SourceArg);

impl Encode for SourceEncode {
    fn selected_owned_role_count(&self) -> usize {
        match &self.0 {
            SourceArg::Portable(_) => 0,
            SourceArg::Owned(value) => value.selected_owned_role_count(),
            SourceArg::Bindings(bindings) => bindings.iter().fold(0usize, |total, (_, value)| {
                total.saturating_add(value.selected_owned_role_count())
            }),
        }
    }

    fn encode_selected<'build>(
        &self,
        context: &mut SelectedEncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match &self.0 {
            SourceArg::Portable(value) => encode_portable(value, context),
            SourceArg::Owned(value) => value.encode_selected(context),
            SourceArg::Bindings(bindings) => {
                let mut result = context.nil()?;
                for (name, value) in bindings.iter().rev() {
                    let name = context.atom(Atom::known(name))?;
                    let value = value.encode_selected(context)?;
                    let pair = context.tuple(&[name, value])?;
                    result = context.cons(pair, result)?;
                }
                Ok(result)
            }
        }
    }
}

fn encode_portable<'build>(
    value: &EtfTerm,
    context: &mut SelectedEncodeContext<'build, '_>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match value {
        EtfTerm::SmallInteger(n) => context.signed(i64::from(*n)),
        EtfTerm::Integer(n) => context.signed(i64::from(*n)),
        EtfTerm::BigInt(value) => {
            let sign = match value.sign {
                erly_etf::Sign::Positive => num_bigint::Sign::Plus,
                erly_etf::Sign::Negative => num_bigint::Sign::Minus,
            };
            context.bigint(num_bigint::BigInt::from_bytes_le(sign, &value.digits))
        }
        EtfTerm::Float(value) => context.float(value.value()),
        EtfTerm::Atom(atom) => context.atom(atom.clone()),
        EtfTerm::Nil => context.nil(),
        EtfTerm::Binary(bytes) => context.binary(bytes.clone()),
        EtfTerm::Tuple(fields) => {
            let fields = fields
                .iter()
                .map(|field| encode_portable(field, context))
                .collect::<Result<Vec<_>, _>>()?;
            context.tuple(&fields)
        }
        EtfTerm::List { elements, tail } => {
            let mut result = encode_portable(tail, context)?;
            for element in elements.iter().rev() {
                let head = encode_portable(element, context)?;
                result = context.cons(head, result)?;
            }
            Ok(result)
        }
        // Inline source only creates the variants above. Bindings use an
        // OwnedTerm role so the live VM accepts the complete selected domain.
        _ => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
    }
}

pub(crate) trait TermCall {
    fn call_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<SourceArg>,
    ) -> Result<OwnedTerm, TestVmError>;
}

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn integer(value: i64) -> EtfTerm {
    match u8::try_from(value) {
        Ok(value) => EtfTerm::SmallInteger(value),
        Err(_) => EtfTerm::Integer(i32::try_from(value).expect("source codepoint fits i32")),
    }
}

fn list(elements: Vec<EtfTerm>) -> EtfTerm {
    if elements.is_empty() {
        return EtfTerm::Nil;
    }
    EtfTerm::List {
        elements,
        tail: Box::new(EtfTerm::Nil),
    }
}

fn portable(args: Vec<EtfTerm>) -> Vec<SourceArg> {
    args.into_iter().map(SourceArg::Portable).collect()
}

fn erl_string(source: &str) -> EtfTerm {
    list(
        source
            .chars()
            .map(|ch| integer(i64::from(ch as u32)))
            .collect(),
    )
}

fn to_vec(value: &EtfTerm) -> Vec<EtfTerm> {
    match value {
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => {
            elements.clone()
        }
        _ => Vec::new(),
    }
}

fn tagged<'a>(value: &'a EtfTerm, tag: &str) -> Option<&'a [EtfTerm]> {
    let EtfTerm::Tuple(fields) = value else {
        return None;
    };
    match fields.first() {
        Some(EtfTerm::Atom(atom)) if atom.as_str() == tag => Some(fields),
        _ => None,
    }
}

fn project(value: &OwnedTerm) -> Result<EtfTerm, TestVmError> {
    owned_to_etf(value.clone()).map_err(TestVmError::Etf)
}

fn tuple_field(source: OwnedTerm, tag: &str, field: usize) -> Result<OwnedTerm, TestVmError> {
    let tag_path = OwnedTermRolePath::root()
        .tuple_field(0)
        .map_err(|error| TestVmError::ErlEval(format!("tuple tag path: {error:?}")))?;
    let value_path = OwnedTermRolePath::root()
        .tuple_field(field)
        .map_err(|error| TestVmError::ErlEval(format!("tuple value path: {error:?}")))?;
    let selection = source
        .select_same_backing_roles(vec![tag_path, value_path].into_boxed_slice())
        .map_err(|failure| {
            TestVmError::ErlEval(format!("tuple result: {:?}", failure.rejection))
        })?;
    let mut roles = selection.into_roles().into_iter();
    let actual = roles.next().expect("tag role was selected");
    let value = roles.next().expect("value role was selected");
    if actual
        .as_portable_atom()
        .is_some_and(|atom| atom.as_str() == tag)
    {
        Ok(value)
    } else {
        Err(TestVmError::ErlEval(format!(
            "expected {{{tag}, ...}} result"
        )))
    }
}

fn io_bytes(value: &EtfTerm, out: &mut Vec<u8>) -> Option<()> {
    match value {
        EtfTerm::Nil => Some(()),
        EtfTerm::Binary(bytes) => {
            out.extend_from_slice(bytes);
            Some(())
        }
        EtfTerm::SmallInteger(byte) => {
            out.push(*byte);
            Some(())
        }
        EtfTerm::Integer(byte) => {
            out.push(u8::try_from(*byte).ok()?);
            Some(())
        }
        EtfTerm::List { elements, tail } => {
            for element in elements {
                io_bytes(element, out)?;
            }
            io_bytes(tail, out)
        }
        _ => None,
    }
}

fn location_number(value: &EtfTerm) -> Option<i64> {
    match value {
        EtfTerm::SmallInteger(value) => Some(i64::from(*value)),
        EtfTerm::Integer(value) => Some(i64::from(*value)),
        _ => None,
    }
}

fn render_error_info(call: &mut impl TermCall, info: &EtfTerm) -> String {
    let EtfTerm::Tuple(fields) = info else {
        return format!("{info:?}");
    };
    if fields.len() != 3 {
        return format!("{info:?}");
    }
    let (location, module, description) = (&fields[0], &fields[1], &fields[2]);
    let line = match location {
        EtfTerm::Integer(line) => line.to_string(),
        EtfTerm::SmallInteger(line) => line.to_string(),
        EtfTerm::Tuple(pair) if pair.len() == 2 => {
            match (location_number(&pair[0]), location_number(&pair[1])) {
                (Some(line), Some(column)) => format!("{line}:{column}"),
                _ => format!("{location:?}"),
            }
        }
        _ => format!("{location:?}"),
    };
    let EtfTerm::Atom(module) = module else {
        return format!("{line}: {description:?}");
    };
    let message = call
        .call_terms(
            module.as_str(),
            "format_error",
            portable(vec![description.clone()]),
        )
        .ok()
        .and_then(|result| project(&result).ok())
        .and_then(|result| {
            let mut bytes = Vec::new();
            io_bytes(&result, &mut bytes).map(|()| bytes)
        })
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_else(|| format!("{description:?}"));
    format!("{line}: {message}")
}

fn render_compile_errors(call: &mut impl TermCall, errors: &EtfTerm) -> String {
    let mut rendered = Vec::new();
    for per_file in to_vec(errors) {
        let EtfTerm::Tuple(fields) = &per_file else {
            rendered.push(format!("{per_file:?}"));
            continue;
        };
        if fields.len() != 2 {
            rendered.push(format!("{per_file:?}"));
            continue;
        }
        for info in to_vec(&fields[1]) {
            rendered.push(render_error_info(call, &info));
        }
    }
    if rendered.is_empty() {
        format!("{errors:?}")
    } else {
        rendered.join("\n")
    }
}

fn scan(call: &mut impl TermCall, source: &str) -> Result<Vec<EtfTerm>, TestVmError> {
    let scanned =
        project(&call.call_terms("erl_scan", "string", portable(vec![erl_string(source)]))?)?;
    if let Some(error) = tagged(&scanned, "error") {
        return Err(TestVmError::ErlSyntax(render_error_info(call, &error[1])));
    }
    let ok = tagged(&scanned, "ok")
        .ok_or_else(|| TestVmError::ErlSyntax(format!("erl_scan:string/1 returned {scanned:?}")))?;
    Ok(to_vec(&ok[1]))
}

fn split_forms(tokens: Vec<EtfTerm>) -> Vec<Vec<EtfTerm>> {
    let mut forms = Vec::new();
    let mut form = Vec::new();
    for token in tokens {
        let is_dot = tagged(&token, "dot").is_some();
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

pub(crate) fn compile_erl(call: &mut impl TermCall, source: &str) -> Result<Compiled, TestVmError> {
    let mut forms = Vec::new();
    for tokens in split_forms(scan(call, source)?) {
        let parsed =
            project(&call.call_terms("erl_parse", "parse_form", portable(vec![list(tokens)]))?)?;
        if let Some(error) = tagged(&parsed, "error") {
            return Err(TestVmError::ErlSyntax(render_error_info(call, &error[1])));
        }
        let ok = tagged(&parsed, "ok").ok_or_else(|| {
            TestVmError::ErlSyntax(format!("erl_parse:parse_form/1 returned {parsed:?}"))
        })?;
        forms.push(ok[1].clone());
    }
    let options = list(vec![
        atom("binary"),
        atom("return_errors"),
        atom("deterministic"),
    ]);
    let compiled =
        project(&call.call_terms("compile", "forms", portable(vec![list(forms), options]))?)?;
    if let Some(error) = tagged(&compiled, "error") {
        return Err(TestVmError::ErlCompile(render_compile_errors(
            call, &error[1],
        )));
    }
    let ok = tagged(&compiled, "ok")
        .filter(|fields| fields.len() >= 3)
        .ok_or_else(|| TestVmError::ErlCompile(format!("compile:forms/2 returned {compiled:?}")))?;
    let EtfTerm::Atom(module) = &ok[1] else {
        return Err(TestVmError::ErlCompile(format!(
            "compile:forms/2 module name was not an atom: {:?}",
            ok[1]
        )));
    };
    let EtfTerm::Binary(bytes) = &ok[2] else {
        return Err(TestVmError::ErlCompile(
            "compile:forms/2 did not return a binary image".into(),
        ));
    };
    Ok(Compiled {
        module: module.as_str().to_owned(),
        bytes: bytes.clone(),
    })
}

pub(crate) fn load_module(
    call: &mut impl TermCall,
    compiled: &Compiled,
) -> Result<(), TestVmError> {
    let outcome = project(&call.call_terms(
        "erlang",
        "load_module",
        portable(vec![
            atom(&compiled.module),
            EtfTerm::Binary(compiled.bytes.clone()),
        ]),
    )?)?;
    if tagged(&outcome, "module").is_some() {
        Ok(())
    } else {
        Err(TestVmError::ErlCompile(format!(
            "erlang:load_module/2 rejected the compiled image: {outcome:?}"
        )))
    }
}

fn syntax_result_value(
    call: &mut impl TermCall,
    source: OwnedTerm,
    operation: &str,
) -> Result<OwnedTerm, TestVmError> {
    let tag_path = OwnedTermRolePath::root()
        .tuple_field(0)
        .map_err(|error| TestVmError::ErlEval(format!("tuple tag path: {error:?}")))?;
    let tag = source
        .clone()
        .select_same_backing_roles(vec![tag_path].into_boxed_slice());
    let ok = match tag {
        Ok(selection) => selection
            .into_roles()
            .into_iter()
            .next()
            .expect("one tag role was selected")
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "ok"),
        Err(failure)
            if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath =>
        {
            false
        }
        Err(failure) => {
            return Err(TestVmError::ErlEval(format!(
                "tuple result: {:?}",
                failure.rejection
            )));
        }
    };
    if ok {
        return tuple_field(source, "ok", 1);
    }
    let result = project(&source)?;
    if let Some(error) = tagged(&result, "error") {
        return Err(TestVmError::ErlSyntax(render_error_info(call, &error[1])));
    }
    Err(TestVmError::ErlSyntax(format!(
        "{operation} returned {result:?}"
    )))
}

pub(crate) fn eval_erl(
    call: &mut impl TermCall,
    source: &str,
    bindings: &[(&str, OwnedTerm)],
) -> Result<OwnedTerm, TestVmError> {
    let scanned = call.call_terms("erl_scan", "string", portable(vec![erl_string(source)]))?;
    let tokens = syntax_result_value(call, scanned, "erl_scan:string/1")?;
    let parsed = call.call_terms("erl_parse", "parse_exprs", vec![SourceArg::Owned(tokens)])?;
    let expressions = syntax_result_value(call, parsed, "erl_parse:parse_exprs/1")?;
    let mut sorted = bindings.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let binding = SourceArg::Bindings(
        sorted
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    );
    tuple_field(
        call.call_terms(
            "erl_eval",
            "exprs",
            vec![SourceArg::Owned(expressions), binding],
        )?,
        "value",
        1,
    )
}

pub(crate) fn eval_ex(
    call: &mut impl TermCall,
    source: &str,
    bindings: &[(&str, OwnedTerm)],
) -> Result<OwnedTerm, TestVmError> {
    let binding = SourceArg::Bindings(
        bindings
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect(),
    );
    let result = call.call_terms(
        "Elixir.Code",
        "eval_string",
        vec![
            SourceArg::Portable(EtfTerm::Binary(source.as_bytes().to_vec())),
            binding,
        ],
    )?;
    let path = OwnedTermRolePath::root()
        .tuple_field(0)
        .map_err(|error| TestVmError::ErlEval(format!("Elixir result path: {error:?}")))?;
    result
        .select_same_backing_roles(vec![path].into_boxed_slice())
        .map(|selection| {
            selection
                .into_roles()
                .into_iter()
                .next()
                .expect("one selected role")
        })
        .map_err(|failure| {
            TestVmError::ErlEval(format!(
                "Code.eval_string/2 returned {:?}",
                failure.rejection
            ))
        })
}
