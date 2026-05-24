//! Application-callback-module detector.
//!
//! Checks whether the module under upgrade is declared as the application's
//! `{mod, {Module, Args}}` callback in its `.app` resource. When it is, the
//! upgrade may change the application lifecycle behaviour (`start/2`,
//! `stop/1`, `config_change/3`, `prep_stop/1`) and an operator review is
//! warranted.
//!
//! OTP reference: the `mod` property in a `.app` file names the module OTP
//! calls at application start (`Module:start/2`) and stop (`Module:stop/1`).
//! It also receives `config_change/3` and `prep_stop/1` calls during upgrade
//! when those callbacks are defined. See `lib/sasl/src/release_handler.erl`
//! and `erts/doc/guides/app.md` for the authoritative documentation.

use rizer_app_resource::App;
use rizer_symbols::Atom;

use crate::report::{Finding, FindingKind, Severity};

/// Check whether `module_atom` is the application callback declared in
/// `app.mod_callback`.
///
/// Returns:
/// - `Some(Finding)` with `ApplicationCallbackModuleUpgraded` when the
///   module matches.
/// - `None` when the app is a library application (`mod_callback` is
///   `None`) or the module does not match. No skipped-check finding is
///   emitted in the `None` case because the input itself was present; the
///   check simply found nothing to report.
pub(crate) fn check(app: &App, module_atom: &Atom) -> Option<Finding> {
    let mod_callback = app.mod_callback.as_ref()?;

    if &mod_callback.module != module_atom {
        return None;
    }

    let app_name = app.name.as_str().to_string();
    let module_name = module_atom.as_str().to_string();

    Some(Finding {
        severity: Severity::Risky,
        kind: FindingKind::ApplicationCallbackModuleUpgraded {
            app: app.name.clone(),
            module: module_atom.clone(),
        },
        message: format!(
            "module `{module_name}` is the `mod` callback for application `{app_name}`; \
             upgrading it may change `start/2`, `stop/1`, `config_change/3`, or \
             `prep_stop/1` behaviour across the release upgrade -- verify the upgrade \
             plan accounts for application lifecycle callback changes"
        ),
    })
}

#[cfg(test)]
mod tests {
    use rizer_app_resource::{App, ModCallback};
    use rizer_etf::Term;
    use rizer_symbols::Atom;

    use super::*;
    use crate::report::FindingKind;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn app_with_mod_callback(app_name: &str, callback_module: &str) -> App {
        App {
            name: atom(app_name),
            description: None,
            id: None,
            vsn: None,
            modules: vec![],
            registered: vec![],
            applications: vec![],
            optional_applications: vec![],
            env: vec![],
            mod_callback: Some(ModCallback {
                module: atom(callback_module),
                args: Term::Nil,
            }),
            start_phases: None,
            included_applications: vec![],
            max_p: None,
            max_t: None,
            runtime_dependencies: vec![],
            other: vec![],
        }
    }

    fn library_app(app_name: &str) -> App {
        App {
            name: atom(app_name),
            description: None,
            id: None,
            vsn: None,
            modules: vec![],
            registered: vec![],
            applications: vec![],
            optional_applications: vec![],
            env: vec![],
            mod_callback: None,
            start_phases: None,
            included_applications: vec![],
            max_p: None,
            max_t: None,
            runtime_dependencies: vec![],
            other: vec![],
        }
    }

    #[test]
    fn fires_when_module_matches_mod_callback() {
        let app = app_with_mod_callback("my_app", "my_app_app");
        let module = atom("my_app_app");
        let finding = check(&app, &module).expect("finding must fire when modules match");
        assert_eq!(finding.severity, Severity::Risky);
        assert!(
            matches!(
                &finding.kind,
                FindingKind::ApplicationCallbackModuleUpgraded {
                    app,
                    module,
                } if app.as_str() == "my_app" && module.as_str() == "my_app_app"
            ),
            "unexpected kind: {:?}",
            finding.kind
        );
        assert!(
            finding.message.contains("my_app_app"),
            "message must name the module"
        );
        assert!(
            finding.message.contains("my_app"),
            "message must name the application"
        );
    }

    #[test]
    fn no_finding_when_module_differs() {
        let app = app_with_mod_callback("my_app", "my_app_app");
        let module = atom("my_app_worker");
        assert!(
            check(&app, &module).is_none(),
            "no finding when upgraded module is not the app callback"
        );
    }

    #[test]
    fn no_finding_for_library_app_with_no_mod_callback() {
        let app = library_app("my_lib");
        let module = atom("my_lib");
        assert!(
            check(&app, &module).is_none(),
            "no finding for library app (mod_callback absent)"
        );
    }
}
