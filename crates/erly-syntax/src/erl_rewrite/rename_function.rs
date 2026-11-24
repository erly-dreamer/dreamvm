//! `RenameFunction` pass.
//!
//! Renames a locally-defined function `from.name/from.arity` to
//! `to`/`from.arity`, updating every intra-module reference: the
//! definition form, the `-export` entry, a local `-spec` (and a
//! self-qualified remote spec), unqualified local calls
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
//! - **No capture (non-local).** If `to`/`from.arity` is *not* locally
//!   defined but resolves to a non-local binding the module actually
//!   calls unqualified -- an auto-imported `erlang` BIF, or a function
//!   brought in by `-import(M, [to/from.arity])` -- then introducing a
//!   local `to`/`from.arity` via the rename would silently redirect
//!   those call sites from the BIF / import to the renamed function. The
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

use crate::erl_ast::{Expr, Form, FunRef, Module, SpecTarget};
use erly_symbols::Atom;

use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::pass::Pass;
use crate::erl_rewrite::walk::walk_module_bodies_no_guards;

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

        // Refuse a rename whose target `To/A` would recapture unqualified
        // call sites that currently resolve to a *non-local* binding: an
        // auto-imported `erlang` BIF, or a function brought in by
        // `-import(M, [To/A])`. Introducing a local `To/A` via the rename
        // would silently redirect `To(...)` calls from that binding to the
        // renamed function -- a silent miscompile. (If `To/A` were locally
        // defined the collision check above would already have fired, so
        // here `To/A` is necessarily non-local.)
        let to_resolves_nonlocal =
            module.forms.iter().any(|f| {
                matches!(
                    f,
                    Form::Import { entries, .. }
                        if entries.iter().any(|e| e.name == self.to && e.arity == self.from.arity)
                )
            }) || crate::erl_rewrite::bif::is_auto_imported_bif(&self.to, self.from.arity);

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
            .map(|form| self.rename_form(form))
            .collect::<Vec<_>>();
        let module = Module {
            name: module.name,
            forms,
        };

        // Expression-level rename of call and fun-reference sites.
        walk_module_bodies_no_guards(module, &mut |expr| {
            if reject_nonlocal_capture && self.is_unqualified_target_call(&expr) {
                return Err(self.nonlocal_capture_error());
            }
            Ok(self.rename_expr(expr, &self_name))
        })
    }

    fn is_unqualified_target_call(&self, expr: &Expr) -> bool {
        matches!(
            expr,
            Expr::Call { callee, args, .. }
                if args.len() as u32 == self.from.arity
                    && matches!(
                        callee.as_ref(),
                        Expr::Atom { value, .. } if *value == self.to
                    )
        )
    }

    fn nonlocal_capture_error(&self) -> RewriteError {
        RewriteError::RenameConflict {
            pass: "RenameFunction",
            reason: format!(
                "renaming {}/{} to {}/{} would recapture unqualified call(s) to \
                 {}/{} that currently resolve to a non-local binding (an \
                 auto-imported BIF or an `-import`ed function); the rename would \
                 silently redirect them to the renamed local function",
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

    fn rename_form(&self, form: Form) -> Form {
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
                && matches!(target, SpecTarget::Local | SpecTarget::Remote { .. }) =>
            {
                Form::Spec {
                    target,
                    name: self.to.clone(),
                    arity,
                    clauses,
                    anno,
                }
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
