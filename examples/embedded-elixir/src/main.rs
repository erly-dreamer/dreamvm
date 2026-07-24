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
//! See the example `README.md` and `docs/rust-interop/14-embedding.md`.
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use dreamvm_native::prelude::*;

type Error = Box<dyn std::error::Error + Send + Sync>;

const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const COMPILE_TIMEOUT: Duration = Duration::from_secs(10);

const FIRST_PRICING_MODULE: &str = r#"
defmodule EmbeddedElixir.Pricing do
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
    ) -> TypedCallReply<PricingReply> {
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
        .library_dirs([otp_root.join("lib"), elixir_root.join("lib")])
        .start_application("elixir"))
}

fn compile_elixir_blocking(node: &Node, source: &str) -> Result<(), Error> {
    let _: OwnedTerm = node.eval_blocking(
        "Elixir.Code",
        "compile_string",
        &[source.to_owned()],
        COMPILE_TIMEOUT,
    )?;
    Ok(())
}

async fn compile_elixir(node: &Node, source: &str) -> Result<(), Error> {
    let _: OwnedTerm = node
        .eval(
            "Elixir.Code",
            "compile_string",
            &[source.to_owned()],
            COMPILE_TIMEOUT,
        )
        .await?;
    Ok(())
}

fn quote_blocking(node: &Node) -> Result<i64, Error> {
    Ok(node.eval_blocking(
        "Elixir.EmbeddedElixir.Pricing",
        "quote",
        &[21_i64],
        CALL_TIMEOUT,
    )?)
}

async fn quote(node: &Node) -> Result<i64, Error> {
    Ok(node
        .eval(
            "Elixir.EmbeddedElixir.Pricing",
            "quote",
            &[21_i64],
            CALL_TIMEOUT,
        )
        .await?)
}

fn run_owned() -> Result<RunReport, Error> {
    let vm = Vm::start_blocking(elixir_config()?)?;
    let node = vm.node();

    // Elixir sees the Rust service as an ordinary registered GenServer. The
    // enum codecs keep its request and reply protocol typed in Rust.
    let _engine = node.spawn_service_blocking(
        ServiceSpec::typed(|| PriceEngine { factor: 2 }).registered(atom("price_engine")),
    )?;

    compile_elixir_blocking(node, FIRST_PRICING_MODULE)?;
    let before_reload = quote_blocking(node)?;

    // Code.compile_string/1 replaces the module generation in this VM. The
    // next call uses the new Elixir code and the same live Rust service.
    compile_elixir_blocking(node, RELOADED_PRICING_MODULE)?;
    let after_reload = quote_blocking(node)?;

    Ok(RunReport {
        before_reload,
        after_reload,
        shutdown: vm.stop_blocking(),
    })
}

async fn run_lent() -> Result<RunReport, Error> {
    let vm = Vm::start(elixir_config()?.tokio_handle(tokio::runtime::Handle::current())).await?;
    let node = vm.node();

    let _engine = node
        .spawn_service(
            ServiceSpec::typed(|| PriceEngine { factor: 2 }).registered(atom("price_engine")),
        )
        .await?;

    compile_elixir(node, FIRST_PRICING_MODULE).await?;
    let before_reload = quote(node).await?;
    compile_elixir(node, RELOADED_PRICING_MODULE).await?;
    let after_reload = quote(node).await?;

    Ok(RunReport {
        before_reload,
        after_reload,
        shutdown: vm.stop().await?,
    })
}

fn main() -> Result<(), Error> {
    let mode = RuntimeMode::parse(std::env::args_os().nth(1))?;
    let report = match mode {
        RuntimeMode::Owned => run_owned()?,
        RuntimeMode::Lent => tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(run_lent())?,
    };

    if report.shutdown != ShutdownOutcome::Drained {
        return Err(io::Error::other(format!(
            "DREAM stopped without a clean drain: {:?}",
            report.shutdown
        ))
        .into());
    }

    println!("mode: {}", mode.as_str());
    println!("before reload: {}", report.before_reload);
    println!("after reload: {}", report.after_reload);
    println!("shutdown: {:?}", report.shutdown);
    Ok(())
}
