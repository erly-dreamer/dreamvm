//! `RenameModule` pass.
//!
//! Rewrites a module's `-module(_)` attribute from `from` to `to` and
//! updates every *same-module* reference that names `from` in a module
//! position: qualified self-calls (`from:f(...)`), qualified fun
//! references (`fun from:f/A`), and self-qualified `-spec from:f/A`
//! declarations.
//!
//! Only module *positions* are rewritten. A literal atom equal to `from`
//! that appears in a data position (`X = from`, `apply(from, f, [])`, a
//! `{module, from}` tuple a caller hand-crafted) is left untouched: at
//! the abstract-form level there is no way to distinguish "the atom that
//! happens to equal the module name" from "an intentional reference to
//! the module", so rewriting data-position atoms would fabricate intent.
//! This matches the scope-doc resolution "do not rewrite literal
//! `{module, OldName}` tuples".
//!
//! `?MODULE` is already preprocessor-expanded to the literal module atom
//! by the time we see the abstract form, so the only same-module
//! references are the literal `from:...` positions this pass rewrites.
//!
//! Single-module by construction (per the `Pass` contract): callsites in
//! *other* modules that name `from` are not visible here and are the
//! caller's responsibility to update via a separate invocation.

use crate::erl_ast::{Expr, Form, Module, SpecTarget};
use erly_symbols::Atom;

use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::pass::Pass;
use crate::erl_rewrite::walk::walk_form_bodies_and_record_defaults;

/// Renames the module `from` to `to`, updating the `-module` attribute
/// and every same-module reference in a module position.
///
/// A no-op when `from == to` or when the module's own name is not
/// `from` and no `from:`-qualified reference appears.
pub struct RenameModule {
    /// The current module name to rename away from.
    pub from: Atom,
    /// The new module name.
    pub to: Atom,
}

impl Pass for RenameModule {
    fn name(&self) -> &'static str {
        "RenameModule"
    }

    fn run(&self, module: Module) -> Result<Module, RewriteError> {
        if self.from == self.to {
            return Ok(module);
        }

        let name = if module.name == self.from {
            self.to.clone()
        } else {
            module.name
        };

        // Fuse form-level renaming with the expression walk so the module's
        // form vector is collected once. Record field defaults are walked
        // too: a `from:f()` self-call there is a module-position reference
        // the same way a body call is.
        let mut rename_expr = |expr| Ok(self.rename_expr(expr));
        let forms = module
            .forms
            .into_iter()
            .map(|form| {
                walk_form_bodies_and_record_defaults(self.rename_form(form), &mut rename_expr)
            })
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Module { name, forms })
    }
}

impl RenameModule {
    fn rename_form(&self, form: Form) -> Form {
        match form {
            Form::Module { name, anno } if name == self.from => Form::Module {
                name: self.to.clone(),
                anno,
            },
            // Self-qualified `-spec from:f/A`. A `Callback` spec names a
            // behaviour callback, not this module, so it is left alone;
            // a `Remote` spec whose module is some *other* module is a
            // reference we do not own and also left alone.
            Form::Spec {
                target: SpecTarget::Remote { module },
                name,
                arity,
                clauses,
                anno,
            } if module == self.from => Form::Spec {
                target: SpecTarget::Remote {
                    module: self.to.clone(),
                },
                name,
                arity,
                clauses,
                anno,
            },
            other => other,
        }
    }

    /// Rewrite a single `Expr` node, renaming `from` in module-qualified
    /// callee and fun-reference positions only.
    fn rename_expr(&self, expr: Expr) -> Expr {
        match expr {
            // `from:function(...)` remote callee -> `to:function(...)`.
            Expr::Remote {
                module,
                function,
                anno,
            } => Expr::Remote {
                module: Box::new(self.rename_module_atom(*module)),
                function,
                anno,
            },
            // `fun from:f/A` -> `fun to:f/A`. The two-position `fun f/A`
            // form carries `module = None` and is unaffected.
            Expr::LocalFun {
                module: Some(module),
                name,
                arity,
                anno,
            } => Expr::LocalFun {
                module: Some(Box::new(self.rename_module_atom(*module))),
                name,
                arity,
                anno,
            },
            other => other,
        }
    }

    /// Rename a module-position atom if it equals `from`; pass any other
    /// expression (a variable module, a computed module) through
    /// unchanged.
    fn rename_module_atom(&self, expr: Expr) -> Expr {
        match expr {
            Expr::Atom { value, anno } if value == self.from => Expr::Atom {
                value: self.to.clone(),
                anno,
            },
            other => other,
        }
    }
}
