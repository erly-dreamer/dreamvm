//! The `kernel` logger settings OTP refuses at boot.
//!
//! OTP logs a refused term and repeats it in the boot error, and the term can
//! hold a secret. Checking first reports the mistake by its shape instead.
//!
//! These are the checks of `logger` and `logger_server`. What a handler or
//! formatter module accepts as its own configuration is left to that module.

use std::collections::HashSet;

use erly_etf::Term;
use erly_release::config::describe_redacted_term;

use super::{DaemonError, EnvTuple};

/// Refuses the `kernel` logger settings OTP would, without repeating them.
pub(super) fn check_kernel_logger_env(env: &[EnvTuple]) -> Result<(), DaemonError> {
    let value = |name: &str| dreamvm_host_runtime::config::kernel_env_value(env, name);
    let check = |name: &str, check: fn(&Term) -> Result<(), String>| {
        value(name).map_or(Ok(()), check).map_err(|problem| {
            DaemonError::usage(format!("invalid kernel {name} configuration: {problem}"))
        })
    };
    // `logger:get_primary_metadata/0` reads the old name only without the new.
    let metadata = if value("logger_metadata").is_some() {
        "logger_metadata"
    } else {
        "logger_default_metadata"
    };
    check(metadata, |term| map(term).map(drop))?;
    check("error_logger", check_error_logger)?;
    check("logger", check_logger)
}

/// The log level `term` names.
pub(super) fn log_level(term: &Term) -> Option<&str> {
    atom(term)
        .filter(|level| dreamvm_host_runtime::logging::Threshold::from_atom_name(level).is_some())
}

fn expected(what: &str, got: &Term) -> String {
    format!("expected {what}, got {}", describe_redacted_term(got))
}

fn atom(term: &Term) -> Option<&str> {
    match term {
        Term::Atom(atom) => Some(atom.as_str()),
        _ => None,
    }
}

fn map(term: &Term) -> Result<&[(Term, Term)], String> {
    match term {
        Term::Map(pairs) => Ok(pairs),
        other => Err(expected("a map", other)),
    }
}

fn list(term: &Term) -> Result<&[Term], String> {
    match term {
        Term::Nil => Ok(&[]),
        Term::List { elements, tail } if **tail == Term::Nil => Ok(elements),
        other => Err(expected("a proper list", other)),
    }
}

/// `logger:get_logger_type/1`.
fn check_error_logger(term: &Term) -> Result<(), String> {
    let accepted = match term {
        Term::Tuple(file) => match &file[..] {
            [kind, name] => {
                atom(kind) == Some("file") && matches!(name, Term::Nil | Term::List { .. })
            }
            _ => false,
        },
        other => matches!(atom(other), Some("tty" | "false" | "silent")),
    };
    if accepted {
        Ok(())
    } else {
        Err(expected("tty, false, silent or {file, Name}", term))
    }
}

/// `logger:internal_init_logger/0`, then `logger:add_handlers/1`.
fn check_logger(term: &Term) -> Result<(), String> {
    let mut handlers = HashSet::new();
    let (mut filters, mut proxies) = (0, 0);
    for (index, entry) in list(term)?.iter().enumerate() {
        let parts = match entry {
            Term::Tuple(parts) => &parts[..],
            _ => &[],
        };
        let kind = parts.first().and_then(atom);
        let checked = match (kind, parts) {
            (Some("handler"), [_, id, module, config]) => check_handler(id, module, config)
                .and_then(|()| {
                    if handlers.insert(id) {
                        Ok(())
                    } else {
                        Err("the handler is already configured".to_owned())
                    }
                }),
            (Some("handler"), [_, id, module])
                if atom(id) == Some("default") && atom(module) == Some("undefined") =>
            {
                Ok(())
            }
            (Some("filters"), [_, default, list]) => {
                filters += 1;
                check_filter_default(default).and_then(|()| check_filters(list))
            }
            (Some("module_level"), [_, level, modules]) => check_module_level(level, modules),
            (Some("proxy"), [_, options]) => {
                proxies += 1;
                map(options).map(drop)
            }
            _ => Err(expected(
                "a handler, filters, module_level or proxy entry",
                entry,
            )),
        };
        checked.map_err(|problem| format!("entry {}: {problem}", index + 1))?;
    }
    if filters > 1 || proxies > 1 {
        return Err("filters and proxy can each occur only once".to_owned());
    }
    Ok(())
}

/// `logger_server:add_handler/3`.
fn check_handler(id: &Term, module: &Term, config: &Term) -> Result<(), String> {
    for (what, term) in [("handler id", id), ("handler module", module)] {
        if atom(term).is_none() {
            return Err(expected(&format!("an atom as the {what}"), term));
        }
    }
    for (key, value) in map(config)? {
        match atom(key) {
            Some("level") => check_level(value)?,
            Some("filters") => check_filters(value)?,
            Some("filter_default") => check_filter_default(value)?,
            Some("formatter") => match value {
                Term::Tuple(parts) if parts.len() == 2 && atom(&parts[0]).is_some() => {}
                other => return Err(expected("{Module, Config} as the formatter", other)),
            },
            _ => {}
        }
    }
    Ok(())
}

fn check_level(term: &Term) -> Result<(), String> {
    if log_level(term).is_some() {
        Ok(())
    } else {
        Err(expected("a log level", term))
    }
}

fn check_module_level(level: &Term, modules: &Term) -> Result<(), String> {
    for module in list(modules)? {
        if atom(module).is_none() {
            return Err(expected("a list of modules", module));
        }
    }
    check_level(level)
}

fn check_filter_default(term: &Term) -> Result<(), String> {
    match atom(term) {
        Some("log" | "stop") => Ok(()),
        _ => Err(expected("log or stop as the filter default", term)),
    }
}

/// `logger_server:check_filters/1`: `{Id, {Fun, Arg}}` with a `Fun/2`.
fn check_filters(term: &Term) -> Result<(), String> {
    for filter in list(term)? {
        let accepted = match filter {
            Term::Tuple(parts) => match &parts[..] {
                [id, Term::Tuple(call)] => {
                    let takes_two = match call.first() {
                        Some(Term::Export(fun)) => fun.arity == 2,
                        Some(Term::NewFun(_)) => true,
                        _ => false,
                    };
                    atom(id).is_some() && call.len() == 2 && takes_two
                }
                _ => false,
            },
            _ => false,
        };
        if !accepted {
            return Err(expected("a filter {Id, {Fun, Arg}}", filter));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, value: &str) -> Result<(), DaemonError> {
        let term = erly_etf::consult::parse_term(format!("{value}.").as_bytes()).expect(value);
        let key = Term::Atom(name.parse().unwrap());
        check_kernel_logger_env(&[("kernel".to_owned(), key, term)])
    }

    #[test]
    fn settings_otp_accepts_pass() {
        for (name, value) in [
            ("logger", "[]"),
            (
                "logger",
                "[{handler, default, undefined}, {handler, h, logger_std_h, #{}}]",
            ),
            (
                "logger",
                "[{handler, default, logger_std_h, #{level => error, filter_default => stop, \
                 filters => [{d, {fun logger_filters:domain/2, {log, sub, [otp]}}}], \
                 formatter => {logger_formatter, #{}}, config => #{type => standard_error}, \
                 \"own\" => 1}}]",
            ),
            (
                "logger",
                "[{filters, log, [{f, {fun logger_filters:progress/2, stop}}]}, \
                 {module_level, debug, [m, n]}, {module_level, all, []}, {proxy, #{}}]",
            ),
            ("logger_metadata", "#{k => v}"),
            ("logger_default_metadata", "#{}"),
            ("error_logger", "tty"),
            ("error_logger", "false"),
            ("error_logger", "silent"),
            ("error_logger", "{file, \"log\"}"),
        ] {
            check(name, value).unwrap_or_else(|error| panic!("{name} {value}: {error}"));
        }
    }

    #[test]
    fn a_refused_setting_is_reported_by_its_shape() {
        for secret in [
            "hunter2",
            "\"hunter2\"",
            "<<\"hunter2\">>",
            "{hunter2, hunter2, hunter2}",
        ] {
            for (name, value) in [
                ("logger", "SECRET"),
                ("logger", "[SECRET]"),
                ("logger", "[{handler, {SECRET}, m, #{}}]"),
                ("logger", "[{handler, h, {SECRET}, #{}}]"),
                ("logger", "[{handler, h, m, SECRET}]"),
                ("logger", "[{handler, h, m, #{level => SECRET}}]"),
                ("logger", "[{handler, h, m, #{filters => SECRET}}]"),
                ("logger", "[{handler, h, m, #{filter_default => SECRET}}]"),
                ("logger", "[{handler, h, m, #{formatter => SECRET}}]"),
                (
                    "logger",
                    "[{handler, hunter2, m, #{}}, {handler, hunter2, m, #{}}]",
                ),
                ("logger", "[{filters, SECRET, []}]"),
                ("logger", "[{filters, log, [{f, SECRET}]}]"),
                ("logger", "[{filters, log, []}, {filters, log, []}]"),
                (
                    "logger",
                    "[{filters, log, [{f, {fun m:hunter2/1, SECRET}}]}]",
                ),
                ("logger", "[{module_level, SECRET, []}]"),
                ("logger", "[{module_level, all, [{SECRET}]}]"),
                ("logger", "[{proxy, SECRET}]"),
                ("logger_metadata", "SECRET"),
                ("logger_default_metadata", "SECRET"),
                ("error_logger", "SECRET"),
                ("error_logger", "{file, {SECRET}}"),
            ] {
                let value = value.replace("SECRET", secret);
                let error = check(name, &value).expect_err(&value);
                let shown = format!("{error} {error:?}");
                assert!(shown.contains(&format!("kernel {name} ")), "{shown}");
                assert!(!shown.contains("hunter2"), "{shown}");
            }
        }
    }
}
