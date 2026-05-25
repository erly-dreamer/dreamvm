//! `app` subcommand dispatch and renderers.
//!
//! Wraps `Session::{which_applications, loaded_applications,
//! supervision_tree, application_master}`.

use std::io::Write;

use rizer_cluster::app::{
    ApplicationEntry, ChildKind, ChildModules, ChildPidState, ChildSpec, SupervisorRef,
};

use crate::args::{AppListArgs, AppMasterArgs, AppTreeArgs};
use crate::connect::with_session;
use crate::error::{CliError, EXIT_SUCCESS, session_error_to_cli};
use crate::parse::{parse_pid, str_to_atom};
use crate::render::{Tabular, format_pid, format_term};

// ---------------------------------------------------------------------------
// app list
// ---------------------------------------------------------------------------

/// Run `app list`.
pub fn run_list(args: &AppListArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let apps: Vec<ApplicationEntry> = if args.loaded {
                session
                    .loaded_applications(rpc_timeout)
                    .map_err(session_error_to_cli)?
            } else {
                session
                    .which_applications(rpc_timeout)
                    .map_err(session_error_to_cli)?
            };

            let mut table = Tabular::new(vec![
                "name".to_owned(),
                "version".to_owned(),
                "description".to_owned(),
            ]);
            for app in &apps {
                table.push_row(vec![
                    app.name.as_str().to_owned(),
                    app.version.clone(),
                    app.description.clone(),
                ]);
            }
            table.render(stdout).ok();
            Ok(EXIT_SUCCESS)
        },
    )
}

// ---------------------------------------------------------------------------
// app tree
// ---------------------------------------------------------------------------

/// Run `app tree`.
pub fn run_tree(args: &AppTreeArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(&args.conn, stderr, |session, peer_creation, rpc_timeout| {
        let root = resolve_supervisor_ref(&args.supervisor, &args.conn.node, peer_creation)?;
        let tree = session
            .supervision_tree(root, rpc_timeout)
            .map_err(session_error_to_cli)?;

        let mut table = Tabular::new(vec![
            "id".to_owned(),
            "type".to_owned(),
            "pid".to_owned(),
            "modules".to_owned(),
        ]);
        for child in &tree.children {
            table.push_row(vec![
                format_term(&child.id),
                format_child_kind(child.kind),
                format_child_pid(&child.pid),
                format_modules(child),
            ]);
        }
        table.render(stdout).ok();
        Ok(EXIT_SUCCESS)
    })
}

fn resolve_supervisor_ref(
    s: &str,
    node: &str,
    peer_creation: u32,
) -> Result<SupervisorRef, CliError> {
    // If it looks like a PID (<X.N.M>), parse as pid. Otherwise treat as atom.
    if s.starts_with('<') {
        let node_atom = str_to_atom(node)?;
        let pid = parse_pid(s, node_atom, peer_creation)?;
        Ok(SupervisorRef::Pid(pid))
    } else {
        let atom = str_to_atom(s)?;
        Ok(SupervisorRef::Name(atom))
    }
}

fn format_child_pid(state: &ChildPidState) -> String {
    match state {
        ChildPidState::Running(pid) => format_pid(pid),
        ChildPidState::Restarting => "restarting".to_owned(),
        ChildPidState::Undefined => "-".to_owned(),
    }
}

fn format_child_kind(kind: ChildKind) -> String {
    match kind {
        ChildKind::Worker => "worker".to_owned(),
        ChildKind::Supervisor => "supervisor".to_owned(),
    }
}

fn format_modules(child: &ChildSpec) -> String {
    match &child.modules {
        ChildModules::Dynamic => "dynamic".to_owned(),
        ChildModules::Static(mods) => mods
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(","),
    }
}

// ---------------------------------------------------------------------------
// app master
// ---------------------------------------------------------------------------

/// Run `app master`.
pub fn run_master(args: &AppMasterArgs, stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    with_session(
        &args.conn,
        stderr,
        |session, _peer_creation, rpc_timeout| {
            let app_atom = str_to_atom(&args.app)?;
            let master_opt = session
                .application_master(app_atom, rpc_timeout)
                .map_err(session_error_to_cli)?;
            match master_opt {
                Some(pid) => {
                    writeln!(stdout, "{}", format_pid(&pid)).ok();
                    Ok(EXIT_SUCCESS)
                }
                None => Err(CliError::not_found(format!(
                    "no master process found for application {:?}",
                    args.app
                ))),
            }
        },
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::format_child_pid;
    use rizer_cluster::app::ChildPidState;
    use rizer_symbols::{Atom, Pid};

    fn test_pid() -> Pid {
        let node = Atom::from_utf8(b"rizer@host").expect("valid atom");
        Pid::new(node, 1, 0, 1)
    }

    #[test]
    fn format_child_pid_running_is_pid_string() {
        let pid = test_pid();
        let s = format_child_pid(&ChildPidState::Running(pid));
        // format_pid produces a string containing '<' and '>'.
        assert!(s.contains('<') && s.contains('>'), "pid string: {s}");
    }

    #[test]
    fn format_child_pid_restarting_renders_as_restarting() {
        let s = format_child_pid(&ChildPidState::Restarting);
        assert_eq!(s, "restarting");
    }

    #[test]
    fn format_child_pid_undefined_renders_as_dash() {
        let s = format_child_pid(&ChildPidState::Undefined);
        assert_eq!(s, "-");
    }
}
