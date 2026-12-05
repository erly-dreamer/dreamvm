//! Pretty-printer entry points.
//!
//! Emits syntactically-valid Erlang source for forms and expressions.
//! Round-trip is structural, not textual: re-parsing the printed
//! source through OTP's `erl_parse` yields a form list that compares
//! equal to the original after
//! [`for_equivalence`](crate::erl_ast::for_equivalence) normalisation
//! (anno-erased AST with characters read as integers; parenthesisation
//! differences ignored).

use std::fmt::{self, Write as _};

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;
use num_bigint::BigUint;

use crate::erl_ast::expr::{
    BinElement, BinOpKind, BinTypeSpec, Clause, Expr, MapEntry, MapEntryKind, Qualifier,
    ReceiveAfter, RecordFieldInit, RecordFieldInitName, RecordName, UnaryOpKind,
};
use crate::erl_ast::form::{
    Form, FunRef, FunctionType, Module, RecordFieldDecl, SpecTarget, TypeKind,
};
use crate::erl_ast::type_expr::{
    FunctionTypeShape, ListKind, TypeConstraint, TypeExpr, TypeRecordName,
};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Pretty-print a parsed [`Module`] back to Erlang source.
///
/// The printer expects the shapes [`parse_forms`](crate::erl_ast::parse_forms)
/// produces. A hand-built tree must keep them; for example, a
/// [`Form::Function`] with no clauses prints as a lone `.` that no
/// Erlang parser accepts.
pub fn print_module(module: &Module) -> String {
    let mut p = Printer::new();
    for form in &module.forms {
        p.print_form(form);
    }
    p.buf
}

/// Pretty-print a single [`Form`] back to Erlang source.
///
/// As with [`print_module`], the form must have a shape the parser
/// produces.
pub fn print_form(form: &Form) -> String {
    let mut p = Printer::new();
    p.print_form(form);
    p.buf
}

/// Pretty-print a borrowed type declaration as a complete Erlang attribute.
pub fn print_type_attribute(
    kind: TypeKind,
    name: &Atom,
    params: &[Atom],
    body: &TypeExpr,
) -> String {
    let mut p = Printer::new();
    p.print_type_attribute(kind, name, params.iter(), body);
    p.buf
}

/// Pretty-print a borrowed function specification as a complete attribute.
///
/// `module` supplies the qualifier for a remote `-spec`; `None` emits a
/// local specification.
pub fn print_spec_attribute(
    module: Option<&Atom>,
    name: &Atom,
    clauses: &[FunctionType],
) -> String {
    let mut p = Printer::new();
    p.print_spec_attribute(false, module, name, clauses);
    p.buf
}

/// Pretty-print a borrowed callback declaration as a complete attribute.
pub fn print_callback_attribute(name: &Atom, clauses: &[FunctionType]) -> String {
    let mut p = Printer::new();
    p.print_spec_attribute(true, None, name, clauses);
    p.buf
}

/// Pretty-print a borrowed type expression without a surrounding attribute.
pub fn print_type_expr(expr: &TypeExpr) -> String {
    let mut p = Printer::new();
    p.print_type_expr(expr);
    p.buf
}

/// Pretty-print a borrowed function type without a name or trailing period.
pub fn print_function_type(function_type: &FunctionType) -> String {
    let mut p = Printer::new();
    p.print_function_type_clause(function_type);
    p.buf
}

// ---------------------------------------------------------------------------
// Printer struct
// ---------------------------------------------------------------------------

struct Printer {
    buf: String,
}

impl Printer {
    fn new() -> Self {
        Printer { buf: String::new() }
    }

    fn push(&mut self, s: &str) {
        self.buf.push_str(s);
    }

    fn push_char(&mut self, c: char) {
        self.buf.push(c);
    }

    fn push_display(&mut self, value: impl fmt::Display) {
        write!(&mut self.buf, "{value}").expect("writing to String is infallible");
    }

    fn push_fmt(&mut self, args: fmt::Arguments<'_>) {
        self.buf
            .write_fmt(args)
            .expect("writing to String is infallible");
    }
}

// Atom-quoting rules (bare-atom predicate, reserved-word check, escape
// sequences) live once in `erly_symbols::atom_quoting` per ADR 0004.
// This crate calls `erly_symbols::push_atom_name` directly. Float-literal
// rendering follows the same discipline: it lives once in
// `erly_etf::push_float_literal`, next to the `EtfFloat` finiteness
// invariant it relies on.

/// Print an atom: bare if safe, quoted with `'...'` otherwise.
///
/// Delegates to the canonical `erly_symbols::push_atom_name` helper.
fn print_atom(p: &mut Printer, atom: &Atom) {
    erly_symbols::push_atom_name(&mut p.buf, atom.as_str());
}

/// Print a string literal `"..."` in ASCII, escaping quotes, backslashes,
/// control characters, and non-ASCII codepoints.
///
/// The output always stays a string literal, never an integer list: a
/// string is the only list spelling a binary segment accepts
/// (`<<"\x{E9}"/utf8>>`).
fn print_string(p: &mut Printer, codepoints: &[u32]) {
    p.push_char('"');
    for &cp in codepoints {
        match cp {
            0x22 => p.push("\\\""),
            0x5C => p.push("\\\\"),
            0x08 => p.push("\\b"),
            0x09 => p.push("\\t"),
            0x0A => p.push("\\n"),
            0x0C => p.push("\\f"),
            0x0D => p.push("\\r"),
            0x20..=0x7E => p.push_char(char::from(cp as u8)),
            other => p.push_fmt(format_args!("\\x{{{other:X}}}")),
        }
    }
    p.push_char('"');
}

/// Print a BigInt as a decimal string, with optional `-` prefix.
fn print_bigint(p: &mut Printer, big: &BigInt) {
    if big.sign == Sign::Negative {
        p.push_char('-');
    }

    let value = BigUint::from_bytes_le(&big.digits);
    let mut decimal_digits = value.to_radix_be(10);
    for digit in &mut decimal_digits {
        *digit += b'0';
    }
    let decimal = std::str::from_utf8(&decimal_digits).expect("base-10 digits are ASCII");
    p.push(decimal);
}

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

impl Printer {
    fn print_form(&mut self, form: &Form) {
        match form {
            Form::Module { name, .. } => {
                self.push("-module(");
                print_atom(self, name);
                self.push(").\n");
            }
            Form::Export { entries, .. } => {
                self.push("-export([");
                self.print_fun_refs(entries);
                self.push("]).\n");
            }
            Form::Import {
                module, entries, ..
            } => {
                self.push("-import(");
                print_atom(self, module);
                self.push(", [");
                self.print_fun_refs(entries);
                self.push("]).\n");
            }
            Form::ImportRecord {
                module, entries, ..
            } => {
                self.push("-import_record(");
                print_atom(self, module);
                self.push(", [");
                for (i, entry) in entries.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    print_atom(self, entry);
                }
                self.push("]).\n");
            }
            Form::ExportRecord { entries, .. } => {
                self.push("-export_record([");
                for (i, entry) in entries.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    print_atom(self, entry);
                }
                self.push("]).\n");
            }
            Form::File { path, line, .. } => {
                self.push("-file(\"");
                // Escape the path string.
                for c in path.chars() {
                    match c {
                        '"' => self.push("\\\""),
                        '\\' => self.push("\\\\"),
                        other => self.push_char(other),
                    }
                }
                self.push("\", ");
                self.push_display(line);
                self.push(").\n");
            }
            Form::Behaviour {
                name,
                attribute_atom,
                ..
            } => {
                self.push_char('-');
                print_atom(self, attribute_atom);
                self.push_char('(');
                print_atom(self, name);
                self.push(").\n");
            }
            Form::Compile { options, .. } => {
                self.push("-compile(");
                self.print_term(options);
                self.push(").\n");
            }
            Form::Record { name, fields, .. } => {
                self.push("-record(");
                print_atom(self, name);
                self.push(", {");
                for (i, field) in fields.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_record_field_decl(field);
                }
                self.push("}).\n");
            }
            Form::NativeRecord { name, fields, .. } => {
                self.push("-record #");
                print_atom(self, name);
                self.push_char('{');
                for (i, field) in fields.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_record_field_decl(field);
                }
                self.push("}.\n");
            }
            Form::Type {
                kind,
                name,
                params,
                body,
                ..
            } => {
                self.print_type_attribute(*kind, name, params.iter().map(|tv| &tv.name), body);
            }
            Form::Spec {
                target,
                name,
                arity: _,
                clauses,
                ..
            } => {
                let module = match target {
                    SpecTarget::Remote { module } => Some(module),
                    _ => None,
                };
                self.print_spec_attribute(
                    matches!(target, SpecTarget::Callback),
                    module,
                    name,
                    clauses,
                );
            }
            Form::Function { name, clauses, .. } => {
                for (i, clause) in clauses.iter().enumerate() {
                    if i > 0 {
                        self.push(";\n");
                    }
                    print_atom(self, name);
                    self.print_function_clause(clause);
                }
                self.push(".\n");
            }
            Form::WildAttribute { name, value, .. } => {
                self.push_char('-');
                print_atom(self, name);
                self.push_char('(');
                self.print_term(value);
                self.push(").\n");
            }
            Form::Eof { .. } => {
                // Eof is not printed -- it's a parser sentinel.
            }
        }
    }

    fn print_type_attribute<'a>(
        &mut self,
        kind: TypeKind,
        name: &Atom,
        params: impl IntoIterator<Item = &'a Atom>,
        body: &TypeExpr,
    ) {
        match kind {
            TypeKind::Type => self.push("-type "),
            TypeKind::Opaque => self.push("-opaque "),
            TypeKind::Nominal => self.push("-nominal "),
        }
        print_atom(self, name);
        self.push_char('(');
        for (i, name) in params.into_iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            // Type variable names are atoms that look like variables
            // (capitalised or `_`-prefixed). Print raw so `A` stays
            // `A` and does not become `'A'`.
            self.push(name.as_str());
        }
        self.push(") :: ");
        self.print_type_expr(body);
        self.push(".\n");
    }

    fn print_spec_attribute(
        &mut self,
        callback: bool,
        module: Option<&Atom>,
        name: &Atom,
        clauses: &[FunctionType],
    ) {
        self.push(if callback { "-callback " } else { "-spec " });
        if let Some(module) = module {
            print_atom(self, module);
            self.push_char(':');
        }
        print_atom(self, name);
        for (i, clause) in clauses.iter().enumerate() {
            // Continuation clauses are bare signatures: the named target
            // (`f` / `m:f`) is consumed once by the grammar, and each
            // `;`-separated continuation is a `fun_type` starting with
            // its parameter list (`erl_parse.yrl` `type_spec -> spec_fun
            // type_sigs`).
            if i > 0 {
                self.push(";\n      ");
            }
            self.print_function_type_clause(clause);
        }
        self.push(".\n");
    }

    fn print_fun_refs(&mut self, refs: &[FunRef]) {
        for (i, fr) in refs.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            print_atom(self, &fr.name);
            self.push_char('/');
            self.push_display(fr.arity);
        }
    }

    fn print_record_field_decl(&mut self, field: &RecordFieldDecl) {
        print_atom(self, &field.name);
        if let Some(ref default) = field.default {
            self.push(" = ");
            self.print_expr(&default.value);
        }
        if let Some(ref ty) = field.field_type {
            self.push(" :: ");
            self.print_type_expr(ty);
        }
    }

    fn print_function_type_clause(&mut self, ft: &FunctionType) {
        self.push_char('(');
        for (i, arg) in ft.args.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.print_type_expr(arg);
        }
        self.push(") -> ");
        self.print_type_expr(&ft.result);
        if !ft.constraints.is_empty() {
            self.push(" when ");
            for (i, c) in ft.constraints.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.print_type_constraint(c);
            }
        }
    }

    fn print_type_constraint(&mut self, c: &TypeConstraint) {
        // Both shapes (`is_subtype(Var, Type)` and `Var :: Type`) are
        // stored as `is_subtype` on the wire (the absform grammar in
        // OTP's `erl_parse.yrl`). We emit the shorthand `Var :: Type`
        // which OTP accepts.
        if c.name.as_str() == "is_subtype" && c.args.len() == 2 {
            self.print_type_expr(&c.args[0]);
            self.push(" :: ");
            self.print_type_expr(&c.args[1]);
        } else {
            // Fallback: emit as a call.
            print_atom(self, &c.name);
            self.push_char('(');
            for (i, arg) in c.args.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.print_type_expr(arg);
            }
            self.push_char(')');
        }
    }

    fn print_function_clause(&mut self, clause: &Clause) {
        self.push_char('(');
        for (i, pat) in clause.patterns.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.print_expr(pat);
        }
        self.push_char(')');
        self.print_guard_seq(&clause.guards);
        self.push(" ->\n    ");
        self.print_body(&clause.body);
    }

    fn print_guard_seq(&mut self, guards: &[Vec<Expr>]) {
        if guards.is_empty() {
            return;
        }
        self.push(" when ");
        for (i, guard_group) in guards.iter().enumerate() {
            if i > 0 {
                self.push("; ");
            }
            for (j, test) in guard_group.iter().enumerate() {
                if j > 0 {
                    self.push(", ");
                }
                self.print_expr(test);
            }
        }
    }

    fn print_body(&mut self, exprs: &[Expr]) {
        for (i, e) in exprs.iter().enumerate() {
            if i > 0 {
                self.push(",\n    ");
            }
            self.print_expr(e);
        }
    }

    // ------------------------------------------------------------------
    // Raw Term printer -- used for Compile and WildAttribute values
    // ------------------------------------------------------------------

    fn print_term(&mut self, term: &Term) {
        match term {
            Term::SmallInteger(n) => self.push_display(n),
            Term::Integer(n) => self.push_display(n),
            Term::BigInt(big) => print_bigint(self, big),
            Term::Float(f) => erly_etf::push_float_literal(&mut self.buf, *f),
            Term::Atom(a) => print_atom(self, a),
            Term::Nil => self.push("[]"),
            // ETF allows `LIST_EXT` with zero elements and a non-nil tail.
            // Erlang syntax requires at least one element before `|`, so
            // `[ | foo]` does not lex. Print the tail on its own instead:
            // an empty list prepended to X is X, so the rendering is exact
            // rather than a fallback.
            Term::List { elements, tail } if elements.is_empty() => match tail.as_ref() {
                Term::Nil => self.push("[]"),
                other => self.print_term(other),
            },
            Term::List { elements, tail } => {
                self.push_char('[');
                for (i, e) in elements.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_term(e);
                }
                match tail.as_ref() {
                    Term::Nil => {}
                    other => {
                        self.push(" | ");
                        self.print_term(other);
                    }
                }
                self.push_char(']');
            }
            Term::Tuple(elems) => {
                self.push_char('{');
                for (i, e) in elems.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_term(e);
                }
                self.push_char('}');
            }
            Term::Binary(bytes) => {
                // Emit as a list of integers (safest representation).
                self.push("<<");
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.push_display(b);
                }
                self.push(">>");
            }
            Term::Map(pairs) => {
                self.push("#{");
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_term(k);
                    self.push(" => ");
                    self.print_term(v);
                }
                self.push_char('}');
            }
            Term::NativeRecord(record) => {
                // OTP canonical rendering per io_lib.erl:write_record/4:
                //   #Module:Name{field1 = Value1,field2 = Value2}
                // This matches `erlang:term_to_string` / `io:write` output
                // so re-parsed source can round-trip through erl_parse.
                self.push_char('#');
                print_atom(self, &record.module);
                self.push_char(':');
                print_atom(self, &record.name);
                self.push_char('{');
                for (i, (field_name, value)) in record.fields.iter().enumerate() {
                    if i > 0 {
                        self.push_char(',');
                    }
                    print_atom(self, field_name);
                    self.push(" = ");
                    self.print_term(value);
                }
                self.push_char('}');
            }
            // For Pid, Port, Ref, Export, NewFun, BitBinary: emit a
            // placeholder -- these cannot appear in attribute values
            // in well-formed Dbgi, but we must not panic.
            Term::Pid(_) => self.push("<pid>"),
            Term::Port(_) => self.push("<port>"),
            Term::Reference(_) => self.push("<ref>"),
            Term::Export(e) => {
                // fun M:F/A
                self.push("fun ");
                print_atom(self, &e.module);
                self.push_char(':');
                print_atom(self, &e.function);
                self.push_char('/');
                self.push_display(e.arity);
            }
            Term::NewFun(_) => self.push("<fun>"),
            Term::BitBinary(bb) => {
                let bytes = bb.bytes();
                let bits_in_last_byte = bb.bits_in_last_byte();
                self.push("<<");
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    if i == bytes.len() - 1 && bits_in_last_byte != 8 {
                        // The final byte's significant bits are its high
                        // bits; the segment value is those bits alone.
                        let value = b >> (8 - bits_in_last_byte);
                        self.push_fmt(format_args!("{value}:{bits_in_last_byte}"));
                    } else {
                        self.push_display(b);
                    }
                }
                self.push(">>");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

impl Printer {
    fn print_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Atom { value, .. } => print_atom(self, value),
            Expr::Integer { value, .. } => {
                self.push_display(value);
            }
            Expr::BigInteger { value, .. } => {
                print_bigint(self, value);
            }
            Expr::Float { value, .. } => erly_etf::push_float_literal(&mut self.buf, *value),
            Expr::Char { value, .. } => {
                // Print chars as decimal integers. That is DREAM's own
                // printer policy (`erl_pp` prints character literals such
                // as `$A` / `$\n`); the equivalence relation equates
                // Char{10} to Integer{10} because this print -> re-parse
                // cycle yields Integer.
                self.push_display(value);
            }
            Expr::String { value, .. } => {
                print_string(self, value);
            }
            Expr::Var { name, .. } => {
                // Variable names are capitalised atoms or start with `_`.
                // Print the raw atom string -- no quoting.
                self.push(name.as_str());
            }
            Expr::Nil { .. } => {
                self.push("[]");
            }
            Expr::Tuple { elements, .. } => {
                self.push_char('{');
                for (i, e) in elements.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_expr(e);
                }
                self.push_char('}');
            }
            Expr::Cons { head, tail, .. } => {
                self.push_char('[');
                self.print_expr(head);
                self.print_cons_tail(tail);
                self.push_char(']');
            }
            Expr::Map { entries, .. } => {
                self.push("#{");
                self.print_map_entries(entries);
                self.push_char('}');
            }
            Expr::MapUpdate { base, entries, .. } => {
                self.print_expr(base);
                self.push("#{");
                self.print_map_entries(entries);
                self.push_char('}');
            }
            Expr::Bin { elements, .. } => {
                self.push("<<");
                for (i, el) in elements.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_bin_element(el);
                }
                self.push(">>");
            }
            Expr::Record {
                base, name, fields, ..
            } => {
                if let Some(b) = base {
                    self.print_expr(b);
                }
                self.push_char('#');
                self.print_record_name(name);
                self.push_char('{');
                for (i, f) in fields.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_record_field_init(f);
                }
                self.push_char('}');
            }
            Expr::RecordFieldAccess {
                base, name, field, ..
            } => {
                self.print_expr(base);
                self.push_char('#');
                self.print_record_name(name);
                self.push_char('.');
                print_atom(self, field);
            }
            Expr::RecordIndex { name, field, .. } => {
                self.push_char('#');
                print_atom(self, name);
                self.push_char('.');
                print_atom(self, field);
            }
            Expr::BinOp {
                op, left, right, ..
            } => {
                self.push_char('(');
                self.print_expr(left);
                self.push_char(')');
                self.push_char(' ');
                self.push(binop_str(*op));
                self.push_char(' ');
                self.push_char('(');
                self.print_expr(right);
                self.push_char(')');
            }
            Expr::UnaryOp { op, operand, .. } => {
                self.push(unaryop_str(*op));
                self.push_char(' ');
                self.push_char('(');
                self.print_expr(operand);
                self.push_char(')');
            }
            Expr::Match { pattern, expr, .. } => {
                self.print_expr(pattern);
                self.push(" = ");
                self.print_expr(expr);
            }
            Expr::Call { callee, args, .. } => {
                self.print_expr(callee);
                self.push_char('(');
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_expr(arg);
                }
                self.push_char(')');
            }
            Expr::Remote {
                module, function, ..
            } => {
                self.print_expr(module);
                self.push_char(':');
                self.print_expr(function);
            }
            Expr::LocalFun {
                module,
                name,
                arity,
                ..
            } => {
                self.push("fun ");
                if let Some(m) = module {
                    self.print_expr(m);
                    self.push_char(':');
                }
                self.print_expr(name);
                self.push_char('/');
                self.print_expr(arity);
            }
            Expr::LambdaFun { clauses, .. } => {
                self.push("fun");
                for (i, clause) in clauses.iter().enumerate() {
                    if i > 0 {
                        self.push(";");
                    }
                    self.push_char('\n');
                    self.push("    ");
                    self.print_lambda_clause(clause);
                }
                self.push("\nend");
            }
            Expr::NamedFun { name, clauses, .. } => {
                self.push("fun");
                for (i, clause) in clauses.iter().enumerate() {
                    if i > 0 {
                        self.push(";");
                    }
                    self.push_char('\n');
                    self.push("    ");
                    // The binder is a variable (`fun Fact(N) -> ...`).
                    self.push(name.as_str());
                    self.print_lambda_clause(clause);
                }
                self.push("\nend");
            }
            Expr::Case {
                subject, clauses, ..
            } => {
                self.push("case ");
                self.print_expr(subject);
                self.push(" of\n");
                for (i, clause) in clauses.iter().enumerate() {
                    if i > 0 {
                        self.push(";\n");
                    }
                    self.push("    ");
                    self.print_case_clause(clause);
                }
                self.push("\nend");
            }
            Expr::If { clauses, .. } => {
                self.push("if\n");
                for (i, clause) in clauses.iter().enumerate() {
                    if i > 0 {
                        self.push(";\n");
                    }
                    self.push("    ");
                    self.print_if_clause(clause);
                }
                self.push("\nend");
            }
            Expr::Receive {
                clauses,
                after_clause,
                ..
            } => {
                self.push("receive\n");
                for (i, clause) in clauses.iter().enumerate() {
                    if i > 0 {
                        self.push(";\n");
                    }
                    self.push("    ");
                    self.print_case_clause(clause);
                }
                if let Some(after) = after_clause {
                    if !clauses.is_empty() {
                        self.push_char('\n');
                    }
                    self.print_receive_after(after);
                }
                self.push("\nend");
            }
            Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                ..
            } => {
                self.push("try\n    ");
                self.print_body(body);
                if !of_clauses.is_empty() {
                    self.push("\nof\n");
                    for (i, clause) in of_clauses.iter().enumerate() {
                        if i > 0 {
                            self.push(";\n");
                        }
                        self.push("    ");
                        self.print_case_clause(clause);
                    }
                }
                if !catch_clauses.is_empty() {
                    self.push("\ncatch\n");
                    for (i, clause) in catch_clauses.iter().enumerate() {
                        if i > 0 {
                            self.push(";\n");
                        }
                        self.push("    ");
                        self.print_catch_clause(clause);
                    }
                }
                if !after_body.is_empty() {
                    self.push("\nafter\n    ");
                    self.print_body(after_body);
                }
                self.push("\nend");
            }
            Expr::Catch { expr, .. } => {
                self.push("catch ");
                self.print_expr(expr);
            }
            Expr::Block { body, .. } => {
                self.push("begin\n    ");
                self.print_body(body);
                self.push("\nend");
            }
            Expr::Maybe {
                body, else_clauses, ..
            } => {
                self.push("maybe\n    ");
                self.print_body(body);
                if !else_clauses.is_empty() {
                    self.push("\nelse\n");
                    for (i, clause) in else_clauses.iter().enumerate() {
                        if i > 0 {
                            self.push(";\n");
                        }
                        self.push("    ");
                        self.print_case_clause(clause);
                    }
                }
                self.push("\nend");
            }
            Expr::MaybeMatch { pattern, expr, .. } => {
                self.print_expr(pattern);
                self.push(" ?= ");
                self.print_expr(expr);
            }
            Expr::Lc {
                elements,
                qualifiers,
                ..
            } => {
                self.push_char('[');
                for (i, e) in elements.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_expr(e);
                }
                self.push(" || ");
                self.print_qualifiers(qualifiers);
                self.push_char(']');
            }
            Expr::Bc {
                element,
                qualifiers,
                ..
            } => {
                self.push("<<");
                self.print_expr(element);
                self.push(" || ");
                self.print_qualifiers(qualifiers);
                self.push(">>");
            }
            Expr::Mc {
                entries,
                qualifiers,
                ..
            } => {
                self.push("#{");
                self.print_map_entries(entries);
                self.push(" || ");
                self.print_qualifiers(qualifiers);
                self.push_char('}');
            }
        }
    }

    fn print_cons_tail(&mut self, mut tail: &Expr) {
        while let Expr::Cons {
            head, tail: rest, ..
        } = tail
        {
            self.push(", ");
            self.print_expr(head);
            tail = rest;
        }
        if !matches!(tail, Expr::Nil { .. }) {
            self.push(" | ");
            self.print_expr(tail);
        }
    }

    fn print_map_entries(&mut self, entries: &[MapEntry]) {
        for (i, e) in entries.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.print_expr(&e.key);
            match e.kind {
                MapEntryKind::Assoc => self.push(" => "),
                MapEntryKind::Exact => self.push(" := "),
            }
            self.print_expr(&e.value);
        }
    }

    fn print_bin_element(&mut self, el: &BinElement) {
        self.print_bin_operand(&el.value);
        if let Some(ref sz) = el.size {
            self.push_char(':');
            self.print_bin_operand(sz);
        }
        if !el.type_specs.is_empty() {
            self.push_char('/');
            for (i, spec) in el.type_specs.iter().enumerate() {
                if i > 0 {
                    self.push_char('-');
                }
                self.print_bin_type_spec(spec);
            }
        }
    }

    /// Print a segment value or size. The grammar admits only a primary
    /// expression there (`<<X:8>>`, `<<"ab">>`), so anything else, including
    /// a negative number, is parenthesised: `<<(X + 1):(N * 8)>>`.
    fn print_bin_operand(&mut self, expr: &Expr) {
        let primary = match expr {
            Expr::Integer { value, .. } => *value >= 0,
            Expr::BigInteger { value, .. } => value.sign != Sign::Negative,
            Expr::Float { value, .. } => value.value() >= 0.0,
            Expr::Atom { .. }
            | Expr::Char { .. }
            | Expr::String { .. }
            | Expr::Var { .. }
            | Expr::Nil { .. }
            | Expr::Tuple { .. }
            | Expr::Cons { .. }
            | Expr::Bin { .. } => true,
            _ => false,
        };
        if primary {
            self.print_expr(expr);
        } else {
            self.push_char('(');
            self.print_expr(expr);
            self.push_char(')');
        }
    }

    fn print_bin_type_spec(&mut self, spec: &BinTypeSpec) {
        match spec {
            BinTypeSpec::Type { name } => print_atom(self, name),
            BinTypeSpec::Endianness { name } => print_atom(self, name),
            BinTypeSpec::Sign { name } => print_atom(self, name),
            BinTypeSpec::Unit { size } => {
                self.push("unit:");
                self.push_display(size);
            }
        }
    }

    fn print_record_field_init(&mut self, f: &RecordFieldInit) {
        match &f.name {
            RecordFieldInitName::Named(name) => print_atom(self, name),
            RecordFieldInitName::Wildcard => self.push_char('_'),
        }
        self.push(" = ");
        self.print_expr(&f.value);
    }

    fn print_record_name(&mut self, name: &RecordName) {
        match name {
            RecordName::Local { name } => print_atom(self, name),
            RecordName::Remote { module, name } => {
                print_atom(self, module);
                self.push_char(':');
                print_atom(self, name);
            }
            RecordName::Wildcard => self.push_char('_'),
        }
    }

    fn print_type_record_name(&mut self, name: &TypeRecordName) {
        match name {
            TypeRecordName::Local { name } => print_atom(self, name),
            TypeRecordName::Remote { module, name } => {
                print_atom(self, module);
                self.push_char(':');
                print_atom(self, name);
            }
        }
    }

    fn print_lambda_clause(&mut self, clause: &Clause) {
        self.push_char('(');
        for (i, pat) in clause.patterns.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.print_expr(pat);
        }
        self.push_char(')');
        self.print_guard_seq(&clause.guards);
        self.push(" ->\n        ");
        self.print_body(&clause.body);
    }

    fn print_case_clause(&mut self, clause: &Clause) {
        // Pattern (single for case/receive).
        if let Some(pat) = clause.patterns.first() {
            self.print_expr(pat);
        }
        self.print_guard_seq(&clause.guards);
        self.push(" ->\n        ");
        self.print_body(&clause.body);
    }

    fn print_if_clause(&mut self, clause: &Clause) {
        // `if` clauses have no patterns: the guard sequence is the
        // condition, with no `when` keyword. The caller separates clauses
        // with `;\n`; within this clause, guards are separated by `; `
        // and the tests within a guard by `, `.
        for (i, guard_group) in clause.guards.iter().enumerate() {
            if i > 0 {
                self.push("; ");
            }
            for (j, test) in guard_group.iter().enumerate() {
                if j > 0 {
                    self.push(", ");
                }
                self.print_expr(test);
            }
        }
        self.push(" ->\n        ");
        self.print_body(&clause.body);
    }

    fn print_catch_clause(&mut self, clause: &Clause) {
        // The parser stores every catch pattern as the tuple
        // `{Class, Reason, Stack}`, with `throw` for an unqualified pattern
        // and `_` for an absent stacktrace. Print it back as
        // `Class:Reason:Stack`; the tuple itself would be read as a thrown
        // tuple.
        match clause.patterns.first() {
            Some(Expr::Tuple { elements, .. }) if elements.len() == 3 => {
                self.print_expr(&elements[0]);
                self.push_char(':');
                self.print_expr(&elements[1]);
                if !matches!(&elements[2], Expr::Var { name, .. } if name.as_str() == "_") {
                    self.push_char(':');
                    self.print_expr(&elements[2]);
                }
            }
            Some(pat) => self.print_expr(pat),
            None => {}
        }
        self.print_guard_seq(&clause.guards);
        self.push(" ->\n        ");
        self.print_body(&clause.body);
    }

    fn print_receive_after(&mut self, after: &ReceiveAfter) {
        self.push("after\n    ");
        self.print_expr(&after.timeout);
        self.push(" ->\n        ");
        self.print_body(&after.body);
    }

    fn print_qualifiers(&mut self, qualifiers: &[Qualifier]) {
        for (i, q) in qualifiers.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.print_qualifier(q);
        }
    }

    fn print_qualifier(&mut self, q: &Qualifier) {
        match q {
            Qualifier::Generate {
                strict,
                pattern,
                expr,
                ..
            } => {
                self.print_expr(pattern);
                if *strict {
                    self.push(" <:- ");
                } else {
                    self.push(" <- ");
                }
                self.print_expr(expr);
            }
            Qualifier::BinGenerate {
                strict,
                pattern,
                expr,
                ..
            } => {
                self.print_expr(pattern);
                if *strict {
                    self.push(" <:= ");
                } else {
                    self.push(" <= ");
                }
                self.print_expr(expr);
            }
            Qualifier::MapGenerate {
                strict,
                key_pattern,
                value_pattern,
                expr,
                ..
            } => {
                self.print_expr(key_pattern);
                self.push(" := ");
                self.print_expr(value_pattern);
                if *strict {
                    self.push(" <:- ");
                } else {
                    self.push(" <- ");
                }
                self.print_expr(expr);
            }
            Qualifier::Zip { qualifiers, .. } => {
                for (i, q) in qualifiers.iter().enumerate() {
                    if i > 0 {
                        self.push(" && ");
                    }
                    self.print_qualifier(q);
                }
            }
            Qualifier::Filter { expr, .. } => {
                self.print_expr(expr);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Operator names
// ---------------------------------------------------------------------------

fn binop_str(op: BinOpKind) -> &'static str {
    match op {
        BinOpKind::Add => "+",
        BinOpKind::Sub => "-",
        BinOpKind::Mul => "*",
        BinOpKind::Div => "/",
        BinOpKind::IntDiv => "div",
        BinOpKind::Rem => "rem",
        BinOpKind::Band => "band",
        BinOpKind::Bor => "bor",
        BinOpKind::Bxor => "bxor",
        BinOpKind::Bsl => "bsl",
        BinOpKind::Bsr => "bsr",
        BinOpKind::And => "and",
        BinOpKind::Or => "or",
        BinOpKind::Xor => "xor",
        BinOpKind::AndAlso => "andalso",
        BinOpKind::OrElse => "orelse",
        BinOpKind::ListAppend => "++",
        BinOpKind::ListSubtract => "--",
        BinOpKind::Eq => "==",
        BinOpKind::Ne => "/=",
        BinOpKind::Le => "=<",
        BinOpKind::Lt => "<",
        BinOpKind::Ge => ">=",
        BinOpKind::Gt => ">",
        BinOpKind::ExactEq => "=:=",
        BinOpKind::ExactNe => "=/=",
        BinOpKind::Send => "!",
    }
}

fn unaryop_str(op: UnaryOpKind) -> &'static str {
    match op {
        UnaryOpKind::Plus => "+",
        UnaryOpKind::Minus => "-",
        UnaryOpKind::Not => "not",
        UnaryOpKind::Bnot => "bnot",
    }
}

// ---------------------------------------------------------------------------
// Type expressions
// ---------------------------------------------------------------------------

impl Printer {
    fn print_type_expr(&mut self, te: &TypeExpr) {
        match te {
            TypeExpr::Var { name, .. } => {
                // Type vars are atoms but represent variables -- print raw.
                self.push(name.as_str());
            }
            TypeExpr::Atom { value, .. } => {
                print_atom(self, value);
            }
            TypeExpr::Integer { value, .. } => {
                self.push_display(value);
            }
            TypeExpr::BigInteger { value, .. } => {
                print_bigint(self, value);
            }
            TypeExpr::Char { value, .. } => {
                // Print as the decimal integer value. That is DREAM's own
                // printer policy (not `erl_pp`, which prints `$A`-style
                // literals); the equivalence relation equates Char{97} to
                // Integer{97} because this print -> re-parse cycle yields
                // Integer.
                self.push_display(value);
            }
            TypeExpr::Range { low, high, .. } => {
                self.print_type_expr(low);
                self.push("..");
                self.print_type_expr(high);
            }
            TypeExpr::Binary {
                base_size, unit, ..
            } => {
                self.push("<<_:");
                self.print_type_expr(base_size);
                self.push(", _:_*");
                self.print_type_expr(unit);
                self.push(">>");
            }
            TypeExpr::Union { variants, .. } => {
                for (i, v) in variants.iter().enumerate() {
                    if i > 0 {
                        self.push(" | ");
                    }
                    // An annotated member needs its own grouping: `|`
                    // outranks `::` on re-parse (erl_parse.yrl), so an
                    // ungrouped annotation consumes the following union
                    // into its body. `1 | V :: 2 | 3` re-parses as two
                    // members with `2 | 3` inside the annotation; the
                    // grouped `1 | (V :: 2) | 3` re-parses as the three
                    // members the AST carried.
                    if matches!(v, TypeExpr::Annotated { .. }) {
                        self.push_char('(');
                        self.print_type_expr(v);
                        self.push_char(')');
                    } else {
                        self.print_type_expr(v);
                    }
                }
            }
            TypeExpr::Annotated { name, body, .. } => {
                self.push(name.as_str());
                self.push(" :: ");
                self.print_type_expr(body);
            }
            TypeExpr::Tuple { elements, .. } => {
                self.push_char('{');
                for (i, e) in elements.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_type_expr(e);
                }
                self.push_char('}');
            }
            TypeExpr::Map { entries, .. } => {
                self.push("#{");
                for (i, e) in entries.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_type_expr(&e.key);
                    match e.kind {
                        MapEntryKind::Assoc => self.push(" => "),
                        MapEntryKind::Exact => self.push(" := "),
                    }
                    self.print_type_expr(&e.value);
                }
                self.push_char('}');
            }
            TypeExpr::Record {
                name,
                field_overrides,
                ..
            } => {
                self.push_char('#');
                self.print_type_record_name(name);
                self.push_char('{');
                for (i, e) in field_overrides.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    // field_overrides carries MapTypeEntry, key is the field name type.
                    self.print_type_expr(&e.key);
                    self.push(" :: ");
                    self.print_type_expr(&e.value);
                }
                self.push_char('}');
            }
            TypeExpr::List {
                element, list_kind, ..
            } => match list_kind {
                ListKind::Proper => {
                    self.push_char('[');
                    self.print_type_expr(element);
                    self.push_char(']');
                }
                ListKind::Nonempty => {
                    self.push_char('[');
                    self.print_type_expr(element);
                    self.push(", ...]");
                }
            },
            TypeExpr::Call {
                module, name, args, ..
            } => {
                if let Some(m) = module {
                    print_atom(self, m);
                    self.push_char(':');
                }
                print_atom(self, name);
                self.push_char('(');
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.print_type_expr(arg);
                }
                self.push_char(')');
            }
            TypeExpr::Fun { spec, .. } => {
                self.push("fun(");
                match spec {
                    FunctionTypeShape::Any => {
                        // fun()
                    }
                    FunctionTypeShape::AnyArity { result } => {
                        self.push("(...) -> ");
                        self.print_type_expr(result);
                    }
                    FunctionTypeShape::Fixed { args, result } => {
                        self.push_char('(');
                        for (i, arg) in args.iter().enumerate() {
                            if i > 0 {
                                self.push(", ");
                            }
                            self.print_type_expr(arg);
                        }
                        self.push(") -> ");
                        self.print_type_expr(result);
                    }
                }
                self.push_char(')');
            }
        }
    }
}
