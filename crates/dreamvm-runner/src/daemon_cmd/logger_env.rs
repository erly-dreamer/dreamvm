//! The `kernel` logger settings OTP refuses at boot.
//!
//! OTP logs a refused term and repeats it in the boot error, and the term can
//! hold a secret. Checking first reports the mistake by its shape instead.
//!
//! These are the checks of `logger`, `logger_server` and, for the proxy,
//! `logger_olp`. What a handler or formatter module accepts as its own
//! configuration is left to that module.

use std::collections::HashSet;

use erly_etf::{Term, compare_terms};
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
                check_proxy(options)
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

/// `logger_olp:check_opts/1`, over `logger_proxy:get_default_config/0`.
fn check_proxy(options: &Term) -> Result<(), String> {
    let [mut sync, mut drop, mut flush] = [500, 1000, 5000].map(Term::Integer);
    for (key, value) in map(options)? {
        let integer = matches!(
            value,
            Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
        );
        // An unknown key can be a secret too, so only a known one is named.
        let (accepted, what) = match atom(key) {
            Some(
                name @ ("sync_mode_qlen"
                | "drop_mode_qlen"
                | "flush_qlen"
                | "burst_limit_max_count"
                | "burst_limit_window_time"
                | "overload_kill_qlen"
                | "overload_kill_mem_size"),
            ) => (integer, format!("an integer as {name}")),
            Some(name @ ("burst_limit_enable" | "overload_kill_enable")) => (
                matches!(atom(value), Some("true" | "false")),
                format!("a boolean as {name}"),
            ),
            Some(name @ "overload_kill_restart_after") => (
                integer || atom(value) == Some("infinity"),
                format!("an integer or infinity as {name}"),
            ),
            _ => return Err(expected("a proxy option as the key", key)),
        };
        if !accepted {
            return Err(expected(&what, value));
        }
        match atom(key) {
            Some("sync_mode_qlen") => sync = value.clone(),
            Some("drop_mode_qlen") => drop = value.clone(),
            Some("flush_qlen") => flush = value.clone(),
            _ => {}
        }
    }
    let ordered = compare_terms(&drop, &Term::Integer(1)).is_gt()
        && compare_terms(&sync, &drop).is_le()
        && compare_terms(&drop, &flush).is_le();
    if ordered {
        Ok(())
    } else {
        Err(
            "expected sync_mode_qlen =< drop_mode_qlen =< flush_qlen, with drop_mode_qlen above 1"
                .to_owned(),
        )
    }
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

/// `logger:set_module_level/2`, which takes one module or a list of them.
fn check_module_level(level: &Term, modules: &Term) -> Result<(), String> {
    if atom(modules).is_none() {
        for module in list(modules)? {
            if atom(module).is_none() {
                return Err(expected("a module", module));
            }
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
                 {module_level, debug, [m, n]}, {module_level, all, []}, \
                 {module_level, debug, m}, {proxy, #{}}]",
            ),
            (
                "logger",
                "[{proxy, #{sync_mode_qlen => -1, drop_mode_qlen => 2, flush_qlen => 2, \
                 burst_limit_enable => true, burst_limit_max_count => 1, \
                 burst_limit_window_time => 1, overload_kill_enable => false, \
                 overload_kill_qlen => 99999999999999999999, overload_kill_mem_size => 1, \
                 overload_kill_restart_after => infinity}}]",
            ),
            (
                "logger",
                "[{proxy, #{flush_qlen => 99999999999999999999, \
                 overload_kill_restart_after => 0}}]",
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
                ("logger", "[{module_level, all, {SECRET}}]"),
                ("logger", "[{module_level, all, [{SECRET}]}]"),
                ("logger", "[{proxy, SECRET}]"),
                ("logger", "[{proxy, #{SECRET => 1}}]"),
                ("logger", "[{proxy, #{sync_mode_qlen => SECRET}}]"),
                ("logger", "[{proxy, #{burst_limit_enable => SECRET}}]"),
                (
                    "logger",
                    "[{proxy, #{overload_kill_restart_after => SECRET}}]",
                ),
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

    /// The levels are compared after the proxy's own defaults fill them in.
    #[test]
    fn proxy_levels_out_of_order_are_refused_without_their_values() {
        for levels in [
            "sync_mode_qlen => 471100815",
            "drop_mode_qlen => 471100815",
            "drop_mode_qlen => 499",
            "flush_qlen => 999",
            "sync_mode_qlen => 0, drop_mode_qlen => 1",
            "drop_mode_qlen => 99999999999999999999",
        ] {
            let error = check("logger", &format!("[{{proxy, #{{{levels}}}}}]")).expect_err(levels);
            let shown = format!("{error} {error:?}");
            assert!(shown.contains("flush_qlen, with"), "{shown}");
            assert!(!shown.contains("471100815"), "{shown}");
        }
    }
}
