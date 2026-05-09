//! `app` subcommand dispatch and renderers.
//!
//! Wraps `Session::{which_applications, loaded_applications,
//! supervision_tree, application_master}`.

use std::io::Write;

use rizer_cluster::{
    Session,
    app::{ApplicationEntry, ChildKind, ChildSpec, SupervisorRef},
};
use rizer_erldist_blocking::DistConnection;
use rizer_symbols::Pid;

use crate::args::{AppListArgs, AppMasterArgs, AppTreeArgs};
use crate::connect::open;
use crate::error::{CliError, EXIT_SUCCESS, session_error_to_cli};
use crate::parse::{parse_pid, str_to_atom};
use crate::render::Tabular;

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
                format!("{:?}", child.id),
                format_child_kind(child.kind),
                child
                    .pid
                    .as_ref()
                    .map(format_pid)
                    .unwrap_or_else(|| "-".to_owned()),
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

fn format_child_kind(kind: ChildKind) -> String {
    match kind {
        ChildKind::Worker => "worker".to_owned(),
        ChildKind::Supervisor => "supervisor".to_owned(),
    }
}

fn format_pid(pid: &Pid) -> String {
    // OTP pid_to_list/1 frame: <NodeIdTag.Id.Serial>; remote pids show as
    // local (NodeIdTag = 0) from the remote node's perspective. Creation
    // lives on the connection.
    let id = pid.id();
    let serial = pid.serial();
    format!("<0.{id}.{serial}>")
}

fn format_modules(child: &ChildSpec) -> String {
    if child.modules.is_empty() {
        "dynamic".to_owned()
    } else {
        child
            .modules
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(",")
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
// Helper: open connection + session
// ---------------------------------------------------------------------------

fn with_session<F>(conn: &crate::args::ConnectionArgs, stderr: &mut dyn Write, f: F) -> u8
where
    F: FnOnce(&mut Session<DistConnection>, u32, std::time::Duration) -> Result<u8, CliError>,
{
    let (mut dist_conn, mut rpc, rpc_timeout) = match open(conn) {
        Ok(t) => t,
        Err(e) => {
            writeln!(stderr, "error: {e}").ok();
            return e.code;
        }
    };
    let peer_creation = dist_conn.peer().creation;
    let mut session = Session::new(&mut rpc, &mut dist_conn);
    match f(&mut session, peer_creation, rpc_timeout) {
        Ok(code) => code,
        Err(e) => {
            writeln!(stderr, "error: {e}").ok();
            e.code
        }
    }
}
