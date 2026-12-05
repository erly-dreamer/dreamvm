//! `$ROOT` / `$Var` placeholder resolution for boot-script path lists.
//!
//! OTP `.boot` scripts store `{path, Paths}` entries with leading
//! substitution placeholders (`$ROOT/lib/kernel-x/ebin`,
//! `$MYAPP/ebin`). The running emulator expands them at boot time; see
//! `init.erl::fix_path/2` -> `add_var/2` (OTP
//! `erts/preloaded/src/init.erl`). This module reproduces that
//! expansion sans-io: the caller supplies the variable bindings (the
//! emulator root dir as `ROOT`, plus any `-boot_var Key Value`
//! bindings) through a lookup closure; this crate touches neither the
//! filesystem nor the process environment.
//!
//! # OTP rules (matched exactly, from `init.erl::add_var/2`)
//!
//! - Substitution is **anchored at the start of the string**. A path
//!   that does not begin with `$` is returned unchanged
//!   (`add_var(Path, _) -> Path`).
//! - The variable name runs from the `$` to the **first `/`** (or to
//!   end-of-string). `init.erl::extract_var/2` splits on `$/`.
//! - On a bound variable, the result is `Value ++ "/" ++ Rest`; OTP
//!   unconditionally re-inserts a `/` between the value and the
//!   remainder. So `$ROOT/lib` with `ROOT=/usr/lib/erlang` yields
//!   `/usr/lib/erlang/lib`, and a bare `$ROOT` (no trailing slash)
//!   yields `<value>/` (trailing slash, empty remainder).
//! - An **unbound** variable is an error: OTP calls
//!   `exit(cannot expand $Var in bootfile)`. We surface it as
//!   [`ResolveError::UnboundVariable`] rather than panicking.
//! - There is **no `${VAR}` brace form** and **no mid-string
//!   substitution**: only a single leading `$Var` prefix is expanded.
//!   The name is everything between the leading `$` and the first
//!   `/`, taken literally: `${VAR}/rest` looks up `{VAR}` and `$A$B/x`
//!   looks up `A$B`. A `$` in a path without a leading `$`, or in the
//!   suffix after the first `/`, is left untouched.
//! - Variable names are matched **case-sensitively** (OTP keys the
//!   `Vars` map on the exact binary).

use super::types::{BootScript, Instruction};

/// Error raised when a path placeholder cannot be resolved.
///
/// Mirrors OTP's `exit(cannot expand $Var in bootfile)` from
/// `init.erl::add_var/2`, surfaced as a value rather than a process
/// exit so the sans-io caller decides how to react.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    /// A path began with `$Var` but `Var` had no binding from the
    /// lookup closure.
    #[error("cannot expand ${var} in bootfile")]
    UnboundVariable {
        /// The unbound variable name (without the leading `$`).
        var: String,
    },
}

/// Resolve a single boot-script path string against `lookup`.
///
/// Reproduces `init.erl::add_var/2`. `lookup` receives a variable name
/// (no leading `$`) and returns its binding, or `None` if unbound.
/// Supply at minimum a `ROOT` binding (the emulator root dir); add a
/// binding per `-boot_var Key Value` flag the caller honours.
///
/// Returns the resolved path, or [`ResolveError::UnboundVariable`] when
/// a leading `$Var` has no binding; OTP terminates boot in that case.
///
/// ```
/// use erly_release::boot_script::resolve::resolve_path;
///
/// let root = "/usr/lib/erlang";
/// let lookup = |v: &str| (v == "ROOT").then_some(root);
/// assert_eq!(
///     resolve_path("$ROOT/lib/kernel/ebin", lookup).unwrap(),
///     "/usr/lib/erlang/lib/kernel/ebin"
/// );
/// // No placeholder: passthrough unchanged.
/// assert_eq!(
///     resolve_path("/opt/app/ebin", lookup).unwrap(),
///     "/opt/app/ebin"
/// );
/// ```
pub fn resolve_path<'a, F>(path: &str, lookup: F) -> Result<String, ResolveError>
where
    F: Fn(&str) -> Option<&'a str>,
{
    // OTP `add_var/2`: only a leading `$` triggers substitution.
    let Some(rest) = path.strip_prefix('$') else {
        return Ok(path.to_string());
    };

    // `extract_var/2`: variable name is everything up to the first `/`;
    // the remainder (after the `/`, or empty at end-of-string) is the
    // suffix.
    let (var, suffix) = match rest.split_once('/') {
        Some((var, suffix)) => (var, suffix),
        None => (rest, ""),
    };

    match lookup(var) {
        // `Value ++ "/" ++ Path` -- OTP always re-inserts the `/`.
        Some(value) => Ok(format!("{value}/{suffix}")),
        None => Err(ResolveError::UnboundVariable {
            var: var.to_string(),
        }),
    }
}

impl BootScript {
    /// Resolve every `$ROOT` / `$Var` placeholder in this script's
    /// `path` instructions against `lookup`, returning the script with
    /// the placeholders expanded.
    ///
    /// Consumes `self` and rewrites only the path strings that begin with
    /// `$`. A real `.boot` script is hundreds of instructions, most of
    /// them [`Instruction::PrimLoad`] module lists and
    /// [`Instruction::Apply`] calls with `Term` arguments; taking `&self`
    /// would deep-copy every one of them to change the handful that hold
    /// a placeholder. A caller that needs the unresolved script keeps a
    /// clone.
    ///
    /// Only [`Instruction::Path`] entries carry placeholders; every other
    /// instruction passes through untouched. Resolution follows
    /// `init.erl::fix_path/2` -> `add_var/2` exactly (see the
    /// [module docs](super::resolve) for the rules). The first unbound
    /// variable stops resolution with
    /// [`ResolveError::UnboundVariable`], matching OTP's boot-time
    /// `exit`.
    ///
    /// `lookup` must supply at least a `ROOT` binding; see
    /// [`resolve_path`] for the closure contract.
    ///
    /// ```
    /// use erly_release::boot_script::{BootScript, Instruction};
    ///
    /// let script = BootScript {
    ///     name: "Erlang/OTP".into(),
    ///     vsn: "15".into(),
    ///     instructions: vec![Instruction::Path(vec![
    ///         "$ROOT/lib/kernel/ebin".into(),
    ///         "/abs/path/ebin".into(),
    ///     ])],
    /// };
    /// let resolved = script
    ///     .resolve_paths(|v| (v == "ROOT").then_some("/usr/lib/erlang"))
    ///     .unwrap();
    /// assert_eq!(
    ///     resolved.instructions,
    ///     vec![Instruction::Path(vec![
    ///         "/usr/lib/erlang/lib/kernel/ebin".into(),
    ///         "/abs/path/ebin".into(),
    ///     ])]
    /// );
    /// ```
    pub fn resolve_paths<'a, F>(mut self, lookup: F) -> Result<BootScript, ResolveError>
    where
        F: Fn(&str) -> Option<&'a str>,
    {
        for instruction in &mut self.instructions {
            if let Instruction::Path(paths) = instruction {
                for path in paths.iter_mut().filter(|p| p.starts_with('$')) {
                    *path = resolve_path(path, &lookup)?;
                }
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::boot_script::types::{ApplyMfa, Instruction};
    use erly_symbols::Atom;

    /// The canonical install-prefix binding used across the story
    /// tests: a typical Linux OTP root.
    const ROOT: &str = "/usr/lib/erlang";

    fn root_only(var: &str) -> Option<&'static str> {
        (var == "ROOT").then_some(ROOT)
    }

    #[test]
    fn root_prefix_expands_to_install_dir() {
        // The bread-and-butter case: a kernel ebin path off $ROOT.
        assert_eq!(
            resolve_path("$ROOT/lib/kernel-9.2/ebin", root_only).unwrap(),
            "/usr/lib/erlang/lib/kernel-9.2/ebin"
        );
    }

    #[test]
    fn path_without_placeholder_passes_through_unchanged() {
        // OTP `add_var(Path, _) -> Path`: no leading `$`, no change.
        assert_eq!(
            resolve_path("/opt/custom/app-1.0/ebin", root_only).unwrap(),
            "/opt/custom/app-1.0/ebin"
        );
    }

    #[test]
    fn custom_boot_var_expands_from_lookup() {
        // A `-boot_var MYAPP /srv/myapp` style binding.
        let lookup = |v: &str| match v {
            "ROOT" => Some(ROOT),
            "MYAPP" => Some("/srv/myapp"),
            _ => None,
        };
        assert_eq!(
            resolve_path("$MYAPP/ebin", lookup).unwrap(),
            "/srv/myapp/ebin"
        );
    }

    #[test]
    fn unbound_variable_is_an_error_matching_otp_exit() {
        // OTP: exit(cannot expand $NOPE in bootfile). We surface it as
        // a value instead of terminating.
        let err = resolve_path("$NOPE/ebin", root_only).unwrap_err();
        assert_eq!(
            err,
            ResolveError::UnboundVariable {
                var: "NOPE".to_string()
            }
        );
        assert_eq!(err.to_string(), "cannot expand $NOPE in bootfile");
    }

    #[test]
    fn bare_variable_with_no_suffix_gets_a_trailing_slash() {
        // `extract_var` returns an empty Path; `Value ++ "/" ++ ""`
        // leaves a trailing slash. We match OTP byte-for-byte here even
        // though the trailing slash looks odd.
        assert_eq!(
            resolve_path("$ROOT", root_only).unwrap(),
            "/usr/lib/erlang/"
        );
    }

    #[test]
    fn variable_name_terminates_at_first_slash_only() {
        // Only the segment up to the first `/` is the variable; deeper
        // `/` are part of the suffix and are NOT re-substituted.
        assert_eq!(
            resolve_path("$ROOT/a/b/c", root_only).unwrap(),
            "/usr/lib/erlang/a/b/c"
        );
    }

    #[test]
    fn no_brace_form_brace_becomes_part_of_var_name() {
        // OTP has no `${VAR}` syntax. `extract_var` would read the
        // brace into the variable name, so `${ROOT}` looks up the
        // (unbound) variable literally named `{ROOT}`.
        let err = resolve_path("${ROOT}/ebin", root_only).unwrap_err();
        assert_eq!(
            err,
            ResolveError::UnboundVariable {
                var: "{ROOT}".to_string()
            }
        );
    }

    #[test]
    fn mid_string_dollar_is_not_a_placeholder() {
        // Substitution is anchored at start-of-string. A `$` elsewhere
        // is literal.
        assert_eq!(
            resolve_path("/opt/$ROOT/ebin", root_only).unwrap(),
            "/opt/$ROOT/ebin"
        );
    }

    #[test]
    fn variable_names_are_case_sensitive() {
        // OTP keys the Vars map on the exact binary; `$root` != `$ROOT`.
        let err = resolve_path("$root/ebin", root_only).unwrap_err();
        assert_eq!(
            err,
            ResolveError::UnboundVariable {
                var: "root".to_string()
            }
        );
    }

    #[test]
    fn resolve_paths_expands_path_instructions_and_passes_the_rest_through() {
        // A realistic OTP-shaped slice: a path list mixing $ROOT and
        // an absolute path, bracketed by non-path instructions that
        // must pass through untouched.
        let script = BootScript {
            name: "Erlang/OTP".to_string(),
            vsn: "15.2".to_string(),
            instructions: vec![
                Instruction::PreLoaded(vec![Atom::known("init")]),
                Instruction::Path(vec![
                    "$ROOT/lib/kernel-9.2/ebin".to_string(),
                    "$ROOT/lib/stdlib-6.2/ebin".to_string(),
                    "/home/me/proj/_build/default/lib/app/ebin".to_string(),
                ]),
                Instruction::Apply(ApplyMfa {
                    module: Atom::known("application"),
                    function: Atom::known("start_boot"),
                    args: vec![],
                }),
            ],
        };

        let resolved = script.resolve_paths(root_only).unwrap();

        assert_eq!(
            resolved.instructions,
            vec![
                // PreLoaded passes through unchanged.
                Instruction::PreLoaded(vec![Atom::known("init")]),
                Instruction::Path(vec![
                    "/usr/lib/erlang/lib/kernel-9.2/ebin".to_string(),
                    "/usr/lib/erlang/lib/stdlib-6.2/ebin".to_string(),
                    // Absolute path passed through unchanged.
                    "/home/me/proj/_build/default/lib/app/ebin".to_string(),
                ]),
                // Apply passes through unchanged.
                Instruction::Apply(ApplyMfa {
                    module: Atom::known("application"),
                    function: Atom::known("start_boot"),
                    args: vec![],
                }),
            ]
        );
        // Name/Vsn preserved.
        assert_eq!(resolved.name, "Erlang/OTP");
        assert_eq!(resolved.vsn, "15.2");
    }

    #[test]
    fn resolve_paths_stops_at_the_first_unbound_variable() {
        let script = BootScript {
            name: "Erlang/OTP".to_string(),
            vsn: "15.2".to_string(),
            instructions: vec![
                Instruction::Path(vec![
                    "$ROOT/lib/kernel/ebin".to_string(),
                    "$FIRST/ebin".to_string(),
                ]),
                Instruction::Path(vec!["$SECOND/ebin".to_string()]),
            ],
        };
        assert_eq!(
            script.resolve_paths(root_only).unwrap_err(),
            ResolveError::UnboundVariable {
                var: "FIRST".to_string()
            }
        );
    }
}
