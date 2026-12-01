//! `RenameFunction` pass.
//!
//! Renames a locally-defined function `from.name/from.arity` to
//! `to`/`from.arity`, updating every intra-module reference: the
//! definition form, the `-export` entry, the `-on_load` target, a local
//! `-spec` (and a self-qualified remote spec), unqualified local calls
//! (`from.name(...)`), self-qualified calls (`ThisModule:from.name(...)`),
//! and fun references (`fun from.name/A` and `fun ThisModule:from.name/A`).
//!
//! Arity is preserved. Changing arity is a *signature* change, not a
//! rename -- it would require rewriting every callsite's argument list,
//! which is not a mechanical substitution -- so it is out of scope; the
//! pass renames the name at a fixed arity.
//!
//! ## Safety / hygiene
//!
//! - **Target must be locally defined.** The pass first confirms the
//!   module defines a `Form::Function` matching `from`. If it does not,
//!   the pass is a no-op and rewrites nothing: an unqualified call
//!   `from.name(...)` whose target is *not* a local function resolves to
//!   an auto-imported BIF or an `-import`ed function, and renaming those
//!   would be wrong. Gating on a visible local definition guarantees an
//!   unqualified call of the matching name/arity is the function we are
//!   renaming (a local definition shadows the auto-imported BIF and
//!   cannot coexist with an `-import` of the same name/arity).
//! - **No capture (local).** If the module already defines
//!   `to`/`from.arity`, the rename would produce two definitions of the
//!   same function -- a name capture. The pass refuses with
//!   [`RewriteError::RenameConflict`] rather than merging them.
//! - **No capture (import).** If the module has
//!   `-import(M, [to/from.arity])`, the rename would define an imported
//!   function locally, which the Erlang linter rejects whether or not
//!   anything calls it. The pass refuses with
//!   [`RewriteError::RenameConflict`].
//! - **No capture (BIF).** If `to`/`from.arity` is an auto-imported
//!   `erlang` BIF that the module actually uses unqualified -- as a call
//!   (including in a guard or a record field default) or a `fun to/A`
//!   reference -- then introducing a local `to`/`from.arity` via the rename
//!   would silently redirect those uses from the BIF to the renamed
//!   function. Renaming onto `is_integer/1` and the other modern type
//!   tests is likewise refused while the module calls the legacy spelling
//!   (`integer/1`), which a local definition would override. The
//!   pass refuses with [`RewriteError::RenameConflict`] rather than
//!   silently recapturing them. The auto-import set is transcribed from
//!   OTP's `erl_internal:bif/2` (see [`crate::erl_rewrite::bif`]).
//! - **Unqualified calls are unambiguously function calls.** `f(...)`
//!   with an atom callee is always a function-name call; a variable in
//!   call position is `F(...)` (an `Expr::Var` callee), which this pass
//!   never touches. So there is no variable-capture hazard.
//!
//! Single-module by construction: callers in other modules that call
//! `ThisModule:from.name/A` are not visible here.

use crate::erl_ast::{Expr, Form, FunRef, Module, SpecTarget, expect_integer_i64};
use erly_etf::Term;
use erly_symbols::Atom;

use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::pass::Pass;
use crate::erl_rewrite::walk::{
    walk_module_bodies_and_record_defaults, walk_module_exprs_and_guards,
};

/// Renames a local function's name, preserving arity and updating every
/// intra-module reference.
pub struct RenameFunction {
    /// The function to rename (name + arity).
    pub from: FunRef,
    /// The new name; arity is preserved from `from`.
    pub to: Atom,
}

impl Pass for RenameFunction {
    fn name(&self) -> &'static str {
        "RenameFunction"
    }

    fn run(&self, module: Module) -> Result<Module, RewriteError> {
        // A rename to the same name is a no-op.
        if self.to == self.from.name {
            return Ok(module);
        }

        // Gate on a visible local definition; without one, rewriting
        // callsites could rename a BIF or imported call.
        let defined = module.forms.iter().any(|f| self.is_from_definition(f));
        if !defined {
            return Ok(module);
        }

        // Refuse a rename that would collide with an existing function
        // of the target name and the same arity (a capture).
        let collides = module.forms.iter().any(|f| match f {
            Form::Function { name, arity, .. } => *name == self.to && *arity == self.from.arity,
            _ => false,
        });
        if collides {
            return Err(RewriteError::RenameConflict {
                pass: "RenameFunction",
                reason: format!(
                    "module already defines {}/{}; renaming {}/{} to it would create a \
                     duplicate definition",
                    self.to, self.from.arity, self.from.name, self.from.arity
                ),
            });
        }

        // An explicit `-import(M, [To/A])` cannot coexist with a local
        // definition of `To/A` whether or not anything calls it
        // (`erl_lint` reports `define_import`), so refuse outright.
        let imports_target = module.forms.iter().any(|f| {
            matches!(
                f,
                Form::Import { entries, .. }
                    if entries.iter().any(|e| e.name == self.to && e.arity == self.from.arity)
            )
        });
        if imports_target {
            return Err(RewriteError::RenameConflict {
                pass: "RenameFunction",
                reason: format!(
                    "module imports {}/{}; renaming {}/{} to it would define an imported \
                     function locally",
                    self.to, self.from.arity, self.from.name, self.from.arity
                ),
            });
        }

        // Refuse a rename whose target `To/A` is an auto-imported `erlang`
        // BIF the module actually calls unqualified (in a body, a fun
        // reference, or a guard): introducing a local `To/A` would silently
        // redirect those uses from the BIF to the renamed function. (If
        // `To/A` were locally defined the collision check above would
        // already have fired, so here `To/A` is necessarily non-local.)
        let to_resolves_nonlocal =
            crate::erl_rewrite::bif::is_auto_imported_bif(&self.to, self.from.arity);

        self.apply_rename(module, to_resolves_nonlocal)
    }
}

impl RenameFunction {
    /// Perform the definition-, attribute-, and expression-level rename.
    ///
    /// When the target resolves to a non-local binding, the expression walk
    /// rejects a capturing call before rewriting that node. Detection shares
    /// the rename traversal instead of rebuilding the module once to inspect
    /// it and again to apply the rename.
    fn apply_rename(
        &self,
        module: Module,
        reject_nonlocal_capture: bool,
    ) -> Result<Module, RewriteError> {
        let self_name = module.name.clone();

        // Attribute / definition-level rename.
        let forms = module
            .forms
            .into_iter()
            .map(|form| self.rename_form(form, &self_name))
            .collect::<Vec<_>>();
        let module = Module {
            name: module.name,
            forms,
        };

        // Guard sequences are not rewritten, but a guard call of the target
        // would also be recaptured (`erl_lint` rejects a local function that
        // clashes with a guard BIF), so scan them without changing them.
        let module = if reject_nonlocal_capture || self.legacy_test_alias().is_some() {
            walk_module_exprs_and_guards(module, &mut |expr| {
                if (reject_nonlocal_capture && self.is_unqualified_target_use(&expr))
                    || self.is_legacy_alias_call(&expr)
                {
                    return Err(self.nonlocal_capture_error());
                }
                Ok(expr)
            })?
        } else {
            module
        };

        // Expression-level rename of call and fun-reference sites (including
        // `-record` and native record field default expressions).
        walk_module_bodies_and_record_defaults(module, &mut |expr| {
            Ok(self.rename_expr(expr, &self_name))
        })
    }

    /// The pre-`is_` spelling of the type test the target names, when the
    /// target is the modern spelling of one of OTP's legacy guard tests
    /// (`integer/1` for `is_integer/1`, and so on; `erl_internal:old_type_test/2`).
    fn legacy_test_alias(&self) -> Option<&str> {
        let old = self.to.as_str().strip_prefix("is_")?;
        let arity = if old == "record" { 2 } else { 1 };
        let is_legacy = matches!(
            old,
            "integer"
                | "float"
                | "number"
                | "atom"
                | "list"
                | "tuple"
                | "pid"
                | "reference"
                | "port"
                | "binary"
                | "record"
                | "function"
        );
        (is_legacy && arity == self.from.arity).then_some(old)
    }

    /// A call of the legacy spelling of the target's type test. A local
    /// definition of the modern spelling overrides it in guards, which the
    /// Erlang linter rejects. Guard position is not distinguished from body
    /// position: a body call of a same-named local function is refused too.
    fn is_legacy_alias_call(&self, expr: &Expr) -> bool {
        let Some(old) = self.legacy_test_alias() else {
            return false;
        };
        matches!(
            expr,
            Expr::Call { callee, args, .. }
                if args.len() as u32 == self.from.arity
                    && matches!(callee.as_ref(), Expr::Atom { value, .. } if value.as_str() == old)
        )
    }

    /// An unqualified call or `fun To/A` reference that resolves to the
    /// non-local binding of the target name.
    fn is_unqualified_target_use(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Call { callee, args, .. } => {
                args.len() as u32 == self.from.arity && Self::is_atom(callee, &self.to)
            }
            Expr::LocalFun {
                module: None,
                name,
                arity,
                ..
            } => {
                Self::is_atom(name, &self.to)
                    && matches!(
                        arity.as_ref(),
                        Expr::Integer { value, .. } if *value == self.from.arity as i64
                    )
            }
            _ => false,
        }
    }

    fn nonlocal_capture_error(&self) -> RewriteError {
        RewriteError::RenameConflict {
            pass: "RenameFunction",
            reason: format!(
                "renaming {}/{} to {}/{} would recapture unqualified use(s) of \
                 {}/{} that currently resolve to an auto-imported BIF or a legacy \
                 guard test; the rename would silently redirect them to the \
                 renamed local function",
                self.from.name, self.from.arity, self.to, self.from.arity, self.to, self.from.arity
            ),
        }
    }

    fn is_from_definition(&self, form: &Form) -> bool {
        matches!(
            form,
            Form::Function { name, arity, .. }
                if *name == self.from.name && *arity == self.from.arity
        )
    }

    fn rename_form(&self, form: Form, self_name: &Atom) -> Form {
        match form {
            Form::Function {
                name,
                arity,
                clauses,
                anno,
            } if name == self.from.name && arity == self.from.arity => Form::Function {
                name: self.to.clone(),
                arity,
                clauses,
                anno,
            },
            Form::Export { entries, anno } => Form::Export {
                entries: entries.into_iter().map(|e| self.rename_funref(e)).collect(),
                anno,
            },
            // Local `-spec f/A` and self-qualified remote `-spec M:f/A`.
            // A `Callback` spec is a behaviour callback declaration, not
            // a reference to this function, so it is left alone.
            Form::Spec {
                target,
                name,
                arity,
                clauses,
                anno,
            } if name == self.from.name
                && arity == self.from.arity
                && match &target {
                    SpecTarget::Local => true,
                    SpecTarget::Remote { module } => module == self_name,
                    SpecTarget::Callback => false,
                } =>
            {
                Form::Spec {
                    target,
                    name: self.to.clone(),
                    arity,
                    clauses,
                    anno,
                }
            }
            // `-on_load(from/0)`: the attribute value is `{Name, 0}`.
            Form::WildAttribute {
                name,
                mut value,
                anno,
            } if name.as_str() == "on_load" && self.from.arity == 0 => {
                if let Term::Tuple(items) = &mut value
                    && let [Term::Atom(a), zero] = items.as_mut_slice()
                    && *a == self.from.name
                    && expect_integer_i64(zero, "on_load").is_ok_and(|n| n == 0)
                {
                    *a = self.to.clone();
                }
                Form::WildAttribute { name, value, anno }
            }
            other => other,
        }
    }

    fn rename_funref(&self, e: FunRef) -> FunRef {
        if e.name == self.from.name && e.arity == self.from.arity {
            FunRef {
                name: self.to.clone(),
                arity: e.arity,
            }
        } else {
            e
        }
    }

    /// Rewrite call and fun-reference expression nodes. Runs at the
    /// `Call` node so both the callee and the enclosing argument count
    /// are in scope for the arity check.
    fn rename_expr(&self, expr: Expr, self_name: &Atom) -> Expr {
        match expr {
            Expr::Call { callee, args, anno } => {
                let matches_arity = args.len() as u32 == self.from.arity;
                let callee = if matches_arity {
                    self.rename_callee(*callee, self_name)
                } else {
                    *callee
                };
                Expr::Call {
                    callee: Box::new(callee),
                    args,
                    anno,
                }
            }
            // `fun from.name/A` (module None) and `fun Self:from.name/A`
            // (module Some(Self)). The function-name slot is `name`.
            Expr::LocalFun {
                module,
                name,
                arity,
                anno,
            } if self.fun_ref_matches(&module, &name, &arity, self_name) => Expr::LocalFun {
                module,
                name: Box::new(self.atom_to(name.anno())),
                arity,
                anno,
            },
            other => other,
        }
    }

    fn rename_callee(&self, callee: Expr, self_name: &Atom) -> Expr {
        match callee {
            // Unqualified local call `from.name(...)`.
            Expr::Atom { value, anno } if value == self.from.name => self.atom_to(&anno),
            // Self-qualified call `Self:from.name(...)`.
            Expr::Remote {
                module,
                function,
                anno,
            } if Self::is_atom(&module, self_name) && Self::is_atom(&function, &self.from.name) => {
                Expr::Remote {
                    module,
                    function: Box::new(self.atom_to(function.anno())),
                    anno,
                }
            }
            other => other,
        }
    }

    /// Whether a `LocalFun` names `from` in the local or self-qualified
    /// form at the matching arity.
    fn fun_ref_matches(
        &self,
        module: &Option<Box<Expr>>,
        name: &Expr,
        arity: &Expr,
        self_name: &Atom,
    ) -> bool {
        let module_ok = match module {
            None => true,
            Some(m) => Self::is_atom(m, self_name),
        };
        let name_ok = Self::is_atom(name, &self.from.name);
        let arity_ok =
            matches!(arity, Expr::Integer { value, .. } if *value == self.from.arity as i64);
        module_ok && name_ok && arity_ok
    }

    fn is_atom(expr: &Expr, expected: &Atom) -> bool {
        matches!(expr, Expr::Atom { value, .. } if value == expected)
    }

    /// Build an `Expr::Atom` naming `to` at the given source position.
    fn atom_to(&self, anno: &crate::erl_ast::Anno) -> Expr {
        Expr::Atom {
            value: self.to.clone(),
            anno: anno.clone(),
        }
    }
}
