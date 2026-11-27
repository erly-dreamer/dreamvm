//! Real Chromium / Playwright LiveSocket qualification across stock Phoenix and DREAM.
#![forbid(unsafe_code)]

mod server_harness;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_test::toolchain::{ElixirInstallation, OtpInstallation};
use server_harness::{Server, ebins};

#[test]
fn structural_browser_preserves_keyed_focus_dirty_forms_and_real_navigation() {
    let root = PathBuf::from(
        std::env::var_os("DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT").expect(
            "prepare locked MIX_ENV=test parity fixture and set DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT",
        ),
    );
    let _ = std::env::var_os("DREAMVM_PLAYWRIGHT_MODULE")
        .expect("set DREAMVM_PLAYWRIGHT_MODULE to the installed Playwright module");
    let _ = std::env::var_os("DREAMVM_CHROMIUM")
        .expect("set DREAMVM_CHROMIUM to an installed Chromium executable");
    let otp = OtpInstallation::discover().unwrap();
    let elixir = ElixirInstallation::discover().unwrap();
    let pki = ClusterPki::generate("tokenboard-browser", 0);
    let deadline = Instant::now() + Duration::from_secs(240);
    for (stock, mode) in [
        (true, "websocket"),
        (false, "websocket"),
        (true, "longpoll"),
        (false, "longpoll"),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut command = if stock {
            let mut command = Command::new(elixir.executable("elixir").unwrap());
            for path in ebins(&root) {
                command.arg("-pa").arg(path);
            }
            command
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("beam/test_support/run_stock.exs"));
            command
        } else {
            Command::new(env!("CARGO_BIN_EXE_dreamvm-liveview-parity"))
        };
        command
            .env("TOKENBOARD_PORT", port.to_string())
            .env("TOKENBOARD_CERT", &pki.https.cert_pem)
            .env("TOKENBOARD_KEY", &pki.https.key_pem)
            .env("DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT", &root)
            .env("DREAMVM_OTP_ROOT", otp.root())
            .env("DREAMVM_ELIXIR_ROOT", elixir.root())
            .env("ERL_FLAGS", "+S 2:2");
        drop(listener);
        let mut server = Server::start(command);
        server.line("READY", deadline);
        let path = if stock {
            "/stock-structure"
        } else {
            "/structure"
        };
        let mut browser_cmd = Command::new("mise");
        browser_cmd
            .args(["exec", "--", "node"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/structural_browser.cjs"))
            .arg(format!("https://localhost:{port}{path}"))
            .arg(mode);
        let output = dreamvm_test::toolchain::output_bounded(
            &mut browser_cmd,
            deadline.saturating_duration_since(Instant::now()),
        );
        assert!(
            output.status.success(),
            "browser failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.lines().any(|line| line == "BROWSER_OK"), "{stdout}");
        assert!(
            stdout
                .lines()
                .any(|line| line == format!("OPAQUE_ROUTE_OK {mode}")),
            "{stdout}"
        );
        let owner = stdout
            .lines()
            .find_map(|line| line.strip_prefix("OWNER="))
            .expect("browser observed its actual channel");
        if stock {
            server.command(&format!("observe {owner}"));
        } else {
            server.command("pid");
        }
        assert_eq!(
            server.line("CHANNEL_PID=", deadline),
            format!("CHANNEL_PID={owner}")
        );
        server.command("retired");
        server.line("CHANNEL_RETIRED=", deadline);
        let stopped_by = Instant::now() + Duration::from_secs(5);
        server.command("quit");
        let outcome = server.line(if stock { "STOPPED" } else { "shutdown:" }, deadline);
        assert_eq!(
            outcome,
            if stock {
                "STOPPED"
            } else {
                "shutdown: Drained"
            },
        );
        server.wait(deadline);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
        assert!(
            Instant::now() < stopped_by,
            "normal Quit exceeded five seconds"
        );
    }
}
