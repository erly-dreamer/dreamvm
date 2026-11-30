//! Phoenix development reload through the DREAM executable.
//!
//! The test starts `mix phx.server` through the release DREAM binary,
//! changes an Elixir module on disk, and sends another HTTP request. The
//! response can contain the second revision only if `Phoenix.CodeReloader`
//! notices the change, runs Mix inside DREAM, and loads the new module before
//! the router dispatches the request.
#![cfg(acceptance)]

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod harness;

use dreamvm_acceptance::https::{HttpResponse, parse_http_response};
use dreamvm_acceptance::prerequisite::unavailable;
use dreamvm_test::toolchain::free_port;

struct TempProject(tempfile::TempDir);

impl TempProject {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("dreamvm-phoenix-reload-")
            .tempdir()
            .expect("create reload temp directory");
        std::fs::create_dir_all(dir.path().join("source")).expect("create reload source directory");
        std::fs::create_dir_all(dir.path().join("home")).expect("create reload home directory");
        std::fs::create_dir_all(dir.path().join("cache")).expect("create reload cache directory");
        Self(dir)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

struct Server {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Server {
    fn diagnostics(&mut self) -> String {
        let status = self.child.try_wait().map_or_else(
            |error| format!("cannot read server status: {error}"),
            |status| {
                status.map_or_else(
                    || "server is still running".to_owned(),
                    |status| status.to_string(),
                )
            },
        );
        let stdout = std::fs::read_to_string(&self.stdout).unwrap_or_default();
        let stderr = std::fs::read_to_string(&self.stderr).unwrap_or_default();
        format!("{status}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("acceptance crate lives below the workspace root")
        .to_path_buf()
}

fn write_probe(source: &Path, generation: &str) {
    let module = format!(
        r#"defmodule DreamAcceptance.ReloadProbe do
  def snapshot do
    %{{generation: "{generation}", resource: File.read!(System.fetch_env!("DREAMVM_ACCEPTANCE_RELOAD_RESOURCE")) |> String.trim()}}
  end
end
"#
    );
    std::fs::write(source.join("reload_probe.ex"), module).expect("write reload probe source");
}

fn run_host_mix(project: &Path, temporary: &Path, args: &[&str]) {
    let output = Command::new("mise")
        .current_dir(project)
        .env("MIX_ENV", "dev")
        .env("MIX_BUILD_PATH", temporary.join("build"))
        .env("DREAMVM_ACCEPTANCE_RELOAD_SOURCE", temporary.join("source"))
        .env(
            "DREAMVM_ACCEPTANCE_RELOAD_RESOURCE",
            temporary.join("resource.txt"),
        )
        .env("ERL_FLAGS", "+S 4:4")
        .arg("exec")
        .arg("--")
        .arg("mix")
        .args(args)
        .output()
        .expect("start pinned host Mix");
    assert!(
        output.status.success(),
        "host Mix {:?} failed ({}):\nstdout:\n{}\nstderr:\n{}",
        args,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn pinned_mix_home() -> Option<PathBuf> {
    let output = Command::new("mise")
        .args(["exec", "--", "printenv", "MIX_HOME"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    path.is_dir().then_some(path)
}

fn start_server(
    binary: &Path,
    project: &Path,
    temporary: &Path,
    mix_home: &Path,
    port: u16,
) -> Server {
    let stdout_path = temporary.join("server.stdout");
    let stderr_path = temporary.join("server.stderr");
    let stdout = File::create(&stdout_path).expect("create server stdout log");
    let stderr = File::create(&stderr_path).expect("create server stderr log");
    let child = Command::new(binary)
        .current_dir(project)
        .env("MIX_ENV", "dev")
        .env("MIX_BUILD_PATH", temporary.join("build"))
        .env("DREAMVM_ACCEPTANCE_RELOAD_SOURCE", temporary.join("source"))
        .env(
            "DREAMVM_ACCEPTANCE_RELOAD_RESOURCE",
            temporary.join("resource.txt"),
        )
        .env("DREAMVM_ACCEPTANCE_RELOAD_PORT", port.to_string())
        .env("HOME", temporary.join("home"))
        .env("MIX_HOME", mix_home)
        .env("XDG_CACHE_HOME", temporary.join("cache"))
        .env("PATH", "")
        .args(["mix", "phx.server", "--no-compile"])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("start assembled Phoenix development server");
    Server {
        child,
        stdout: stdout_path,
        stderr: stderr_path,
    }
}

/// One `GET /api/reload`, bounded as a whole by `deadline`: the connect, the
/// write and every read draw their timeout from the time left, so a stalled
/// server cannot hold the caller past it. The response is read to EOF and framed
/// (`Connection: close`), so a truncated one is an error.
fn http_get(port: u16, deadline: Instant) -> Result<HttpResponse, String> {
    let left = |what: &str| {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(format!("request deadline passed before {what}"))
        } else {
            Ok(left)
        }
    };
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream =
        TcpStream::connect_timeout(&address, left("connect")?.min(Duration::from_millis(250)))
            .map_err(|e| format!("connect: {e}"))?;
    stream
        .set_write_timeout(Some(left("write")?))
        .map_err(|e| format!("write timeout: {e}"))?;
    stream
        .write_all(
            b"GET /api/reload HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept: application/json\r\n\r\n",
        )
        .map_err(|e| format!("write: {e}"))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        stream
            .set_read_timeout(Some(left("read")?))
            .map_err(|e| format!("read timeout: {e}"))?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(format!("read: {e}")),
        }
    }
    parse_http_response(&raw)
}

fn wait_for_generation(server: &mut Server, port: u16, generation: &str) {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last_response = String::new();
    while Instant::now() < deadline {
        let request_deadline = deadline.min(Instant::now() + Duration::from_secs(20));
        match http_get(port, request_deadline) {
            Ok(response) => {
                let json: Option<serde_json::Value> = serde_json::from_slice(&response.body).ok();
                if response.status == 200
                    && json.as_ref().is_some_and(|j| {
                        j["generation"] == generation && j["resource"] == generation
                    })
                {
                    return;
                }
                last_response = format!("{} {}", response.status, response.body_string());
            }
            Err(e) => last_response = format!("request failed: {e}"),
        }
        if server
            .child
            .try_wait()
            .expect("read server status")
            .is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!(
        "Phoenix did not serve {generation:?} after request-driven reload.\nlast response:\n{last_response}\n{}",
        server.diagnostics()
    );
}

#[test]
fn mix_server_reloads_changed_elixir_on_request() {
    let binary = harness::dream_cli_bin();
    if Command::new("mise").arg("--version").output().is_err() {
        unavailable("mise is required to prepare the Phoenix development fixture");
        return;
    }
    let Some(mix_home) = pinned_mix_home() else {
        unavailable("the pinned Mix home is required to run the Phoenix development fixture");
        return;
    };

    let temporary = TempProject::new();
    let project = workspace_root().join("acceptance/phoenix_app");
    let source = temporary.path().join("source");
    let resource = temporary.path().join("resource.txt");
    let port = free_port();

    write_probe(&source, "one");
    std::fs::write(&resource, "one\n").expect("write first reload resource");
    run_host_mix(&project, temporary.path(), &["deps.compile"]);
    run_host_mix(&project, temporary.path(), &["compile"]);

    let mut server = start_server(&binary, &project, temporary.path(), &mix_home, port);
    wait_for_generation(&mut server, port, "one");

    // Mix detects stale Elixir sources through filesystem timestamps. Cross a
    // full timestamp tick so the test also works on one-second filesystems.
    std::thread::sleep(Duration::from_millis(1_100));
    write_probe(&source, "two");
    std::fs::write(&resource, "two\n").expect("write second reload resource");
    wait_for_generation(&mut server, port, "two");
}
