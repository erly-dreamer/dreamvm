//! Rust host that boots Elixir inside an embedded DREAM VM, registers a
//! typed `PriceEngine` service, and compiles an Elixir module at runtime with
//! `Code.compile_string/1`. The module calls the Rust service through
//! `GenServer.call/2`, and recompiling it replaces the live code without
//! restarting the VM or the service.
//!
//! OTP and Elixir come from filesystem roots (`DREAM_OTP_ROOT`,
//! `DREAM_ELIXIR_ROOT`); the `owned` and `lent` modes show DREAM creating its
//! own Tokio runtime versus borrowing the host's handle.
//!
//! See the example `README.md` and `docs/reference/rust-sdk/embedding.md`.
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use dreamvm_native::prelude::*;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug)]
struct PhaseError {
    phase: &'static str,
    source: Error,
}

impl std::fmt::Display for PhaseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.phase, self.source)
    }
}

impl std::error::Error for PhaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

fn phase_error(phase: &'static str, source: Error) -> Error {
    Box::new(PhaseError { phase, source })
}

/// How long to wait for one `GenServer.call/2` round trip through Elixir into
/// the Rust service. Milliseconds of real work; the rest is headroom.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long to wait for `Code.compile_string/1`. This one runs the Elixir
/// compiler inside the VM, so it is seconds of real work rather than
/// milliseconds, and it is the deadline worth thinking about.
const COMPILE_TIMEOUT: Duration = Duration::from_secs(10);

/// Multiply both deadlines by [`timeout_scale`].
fn scaled(base: Duration) -> Duration {
    base.mul_f64(timeout_scale())
}

/// How much slower this build and this machine are than the release build on an
/// idle host that the deadlines above are written for.
///
/// Every operation the example times runs BEAM code inside the embedded VM, so
/// an unoptimized build pays for an unoptimized interpreter on all of it. The
/// gap is not subtle: `Code.compile_string/1` costs milliseconds-to-a-second in
/// a release build and 6.7-8.1s in a debug build on a busy machine, against a
/// 10s base. Sharing a machine with other jobs stretches it further, and the
/// two effects multiply.
///
/// So the default scale tracks the build, which is knowable here, and
/// `DREAM_EXAMPLE_TIMEOUT_SCALE` (a positive multiplier) covers the load, which
/// is not. Raise it on a loaded CI host or a slow machine rather than editing
/// the constants, so the numbers above keep describing the work instead of the
/// worst environment anyone has run this in.
fn timeout_scale() -> f64 {
    std::env::var("DREAM_EXAMPLE_TIMEOUT_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(if cfg!(debug_assertions) { 6.0 } else { 1.0 })
}

const FIRST_PRICING_MODULE: &str = r#"
defmodule EmbeddedElixir.Pricing do
  def inspect_service do
    pid = Process.whereis(:price_engine)
    try do
      :ok = :sys.suspend(pid, 2_000)
      {:status, ^pid, {:module, :dreamvm_native_service},
       [[_ | _], :suspended, :undefined, [], :"$opaque"]} =
        :sys.get_status(pid, 2_000)

      true
    after
      :ok = :sys.resume(pid, 2_000)
    end
  end

  def quote(subtotal) do
    {:scaled, value} = GenServer.call(:price_engine, {:scale, subtotal})
    value + 1
  end
end
"#;

const RELOADED_PRICING_MODULE: &str = r#"
defmodule EmbeddedElixir.Pricing do
  def quote(subtotal) do
    {:scaled, value} = GenServer.call(:price_engine, {:scale, subtotal})
    value + 5
  end
end
"#;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[reply(PricingReply)]
enum PricingCall {
    Scale(i64),
}

#[derive(Clone, Debug, Decode, Encode)]
enum PricingReply {
    Scaled(i64),
}

struct PriceEngine {
    factor: i64,
}

impl TypedGenServer for PriceEngine {
    type Calls = PricingCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<PricingCall> for PriceEngine {
    fn handle_call(
        &mut self,
        request: PricingCall,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<PricingReply, Self> {
        let PricingCall::Scale(value) = request;
        TypedCallReply::Reply(PricingReply::Scaled(value * self.factor))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RuntimeMode {
    Owned,
    Lent,
}

impl RuntimeMode {
    fn parse(value: Option<OsString>) -> Result<Self, io::Error> {
        match value.as_deref().and_then(|value| value.to_str()) {
            None | Some("owned") => Ok(Self::Owned),
            Some("lent") => Ok(Self::Lent),
            Some(other) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown runtime mode {other:?}; expected `owned` or `lent`"),
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Owned => "owned",
            Self::Lent => "lent",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct RunReport {
    sys_inspected: bool,
    before_reload: i64,
    after_reload: i64,
    shutdown: ShutdownOutcome,
}

fn required_root(variable: &str) -> Result<PathBuf, io::Error> {
    std::env::var_os(variable).map(PathBuf::from).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "{variable} is not set; point it at the matching installation root (for this checkout, `mise where erlang` or `mise where elixir`)"
            ),
        )
    })
}

fn elixir_config() -> Result<VmConfig, Error> {
    let otp_root = required_root("DREAM_OTP_ROOT")?;
    let elixir_root = required_root("DREAM_ELIXIR_ROOT")?;

    // Filesystem libraries are the development path: recompiling a module
    // changes the live VM without rebuilding the Rust executable. Production
    // applications can pass the same config an immutable Elixir bundle.
    Ok(VmConfig::new()
        .library_dir(otp_root.join("lib"))
        .library_dir(elixir_root.join("lib"))
        .start_application("elixir"))
}

fn compile_elixir_blocking(node: &Node, source: &str) -> Result<(), Error> {
    let _: Vec<(Atom, Bytes)> = node.eval_blocking(
        "Elixir.Code",
        "compile_string",
        &[source.to_owned()],
        scaled(COMPILE_TIMEOUT),
    )?;
    Ok(())
}

async fn compile_elixir(node: &Node, source: &str) -> Result<(), Error> {
    let _: Vec<(Atom, Bytes)> = node
        .eval(
            "Elixir.Code",
            "compile_string",
            vec![source.to_owned()],
            scaled(COMPILE_TIMEOUT),
        )
        .await?;
    Ok(())
}

fn quote_blocking(node: &Node) -> Result<i64, Error> {
    Ok(node.eval_blocking(
        "Elixir.EmbeddedElixir.Pricing",
        "quote",
        &[21_i64],
        scaled(CALL_TIMEOUT),
    )?)
}

async fn quote(node: &Node) -> Result<i64, Error> {
    Ok(node
        .eval(
            "Elixir.EmbeddedElixir.Pricing",
            "quote",
            vec![21_i64],
            scaled(CALL_TIMEOUT),
        )
        .await?)
}

fn run_owned() -> Result<RunReport, Error> {
    let config = elixir_config().map_err(|error| phase_error("owned configuration", error))?;
    let vm = Vm::start_blocking(config)
        .map_err(|error| phase_error("owned VM startup", error.into()))?;
    let node = vm.node();

    // Elixir sees the Rust service as an ordinary registered GenServer. The
    // enum codecs keep its request and reply protocol typed in Rust.
    let _engine = node
        .spawn_service_blocking(
            ServiceSpec::typed(|| PriceEngine { factor: 2 }).registered(atom("price_engine")),
        )
        .map_err(|error| phase_error("owned PriceEngine startup", error.into()))?;

    compile_elixir_blocking(node, FIRST_PRICING_MODULE).map_err(|error| {
        phase_error(
            "owned initial compile (Elixir.Code.compile_string/1)",
            error,
        )
    })?;
    // This isolated evaluation is an operator client of the original Rust
    // service. Its system requests do not adopt the service's process scope.
    let sys_inspected = node
        .eval_blocking(
            "Elixir.EmbeddedElixir.Pricing",
            "inspect_service",
            &[] as &[i64],
            scaled(CALL_TIMEOUT),
        )
        .map_err(|error| {
            phase_error(
                "owned service inspection (EmbeddedElixir.Pricing.inspect_service/0)",
                error.into(),
            )
        })?;
    let before_reload = quote_blocking(node).map_err(|error| {
        phase_error(
            "owned quote before reload (EmbeddedElixir.Pricing.quote/1)",
            error,
        )
    })?;

    // Code.compile_string/1 replaces the module generation in this VM. The
    // next call uses the new Elixir code and the same live Rust service.
    compile_elixir_blocking(node, RELOADED_PRICING_MODULE).map_err(|error| {
        phase_error("owned reload compile (Elixir.Code.compile_string/1)", error)
    })?;
    let after_reload = quote_blocking(node).map_err(|error| {
        phase_error(
            "owned quote after reload (EmbeddedElixir.Pricing.quote/1)",
            error,
        )
    })?;

    Ok(RunReport {
        sys_inspected,
        before_reload,
        after_reload,
        shutdown: vm.stop_blocking(),
    })
}

async fn run_lent() -> Result<RunReport, Error> {
    let config = elixir_config().map_err(|error| phase_error("lent configuration", error))?;
    let vm = Vm::start(config.tokio_handle(tokio::runtime::Handle::current()))
        .await
        .map_err(|error| phase_error("lent VM startup", error.into()))?;
    let node = vm.node();

    let _engine = node
        .spawn_service(
            ServiceSpec::typed(|| PriceEngine { factor: 2 }).registered(atom("price_engine")),
        )
        .await
        .map_err(|error| phase_error("lent PriceEngine startup", error.into()))?;

    compile_elixir(node, FIRST_PRICING_MODULE)
        .await
        .map_err(|error| {
            phase_error("lent initial compile (Elixir.Code.compile_string/1)", error)
        })?;
    let sys_inspected = node
        .eval(
            "Elixir.EmbeddedElixir.Pricing",
            "inspect_service",
            Vec::<i64>::new(),
            scaled(CALL_TIMEOUT),
        )
        .await
        .map_err(|error| {
            phase_error(
                "lent service inspection (EmbeddedElixir.Pricing.inspect_service/0)",
                error.into(),
            )
        })?;
    let before_reload = quote(node).await.map_err(|error| {
        phase_error(
            "lent quote before reload (EmbeddedElixir.Pricing.quote/1)",
            error,
        )
    })?;
    compile_elixir(node, RELOADED_PRICING_MODULE)
        .await
        .map_err(|error| {
            phase_error("lent reload compile (Elixir.Code.compile_string/1)", error)
        })?;
    let after_reload = quote(node).await.map_err(|error| {
        phase_error(
            "lent quote after reload (EmbeddedElixir.Pricing.quote/1)",
            error,
        )
    })?;

    Ok(RunReport {
        sys_inspected,
        before_reload,
        after_reload,
        shutdown: vm
            .stop()
            .await
            .map_err(|error| phase_error("lent VM shutdown", error.into()))?,
    })
}

fn run_main() -> Result<(), Error> {
    let mode = RuntimeMode::parse(std::env::args_os().nth(1))?;
    let report = match mode {
        RuntimeMode::Owned => run_owned()?,
        RuntimeMode::Lent => tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|error| phase_error("lent host runtime startup", error.into()))?
            .block_on(run_lent())?,
    };

    if report.shutdown != ShutdownOutcome::Drained {
        return Err(io::Error::other(format!(
            "DREAM stopped without a clean drain: {:?}",
            report.shutdown
        ))
        .into());
    }

    if !report.sys_inspected {
        return Err(io::Error::other("native service status inspection failed").into());
    }

    println!("mode: {}", mode.as_str());
    println!("sys inspection: {}", report.sys_inspected);
    println!("before reload: {}", report.before_reload);
    println!("after reload: {}", report.after_reload);
    println!("shutdown: {:?}", report.shutdown);
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run_main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
