use std::time::Duration;

use dreamvm_native::prelude::*;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Product)]
struct Multiply {
    value: u64,
    by: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Product {
    value: u64,
}

struct Multiplier;

impl TypedGenServer for Multiplier {
    type Calls = Multiply;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<Multiply> for Multiplier {
    fn handle_call(&mut self, request: Multiply) -> TypedCallReply<Product> {
        TypedCallReply::Reply(Product {
            value: request.value * request.by,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RunReport {
    product: Product,
    shutdown: ShutdownOutcome,
}

async fn run() -> Result<RunReport, Error> {
    let tokio = tokio::runtime::Handle::current();

    // VM startup and process spawning wait on the scheduler. Keep both off the
    // async workers while DREAM borrows this Tokio runtime.
    let (dream, multiplier) = tokio::task::spawn_blocking(move || -> Result<_, Error> {
        let dream = Dream::start(DreamConfig::new().tokio_handle(tokio))?;
        let name = Atom::from_utf8(b"multiplier")?;
        let multiplier = dream.node().spawn_typed_gen_server(name, Multiplier)?;
        Ok((dream, multiplier))
    })
    .await??;

    // Calls from a Tokio task use the async method and an explicit deadline.
    let product = multiplier
        .call(Multiply { value: 6, by: 7 }, Duration::from_secs(1))
        .await?;

    // stop() drains and joins synchronously, so it belongs on the blocking
    // pool as well. DREAM leaves the borrowed Tokio runtime running.
    let shutdown = tokio::task::spawn_blocking(move || dream.stop()).await?;

    Ok(RunReport { product, shutdown })
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Error> {
    let report = run().await?;
    if report.shutdown != ShutdownOutcome::Drained {
        return Err(std::io::Error::other(format!(
            "DREAM stopped without a clean drain: {:?}",
            report.shutdown
        ))
        .into());
    }

    println!("product: {}", report.product.value);
    println!("shutdown: {:?}", report.shutdown);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lends_tokio_without_blocking_its_workers() {
        assert_eq!(
            run().await.expect("example runs"),
            RunReport {
                product: Product { value: 42 },
                shutdown: ShutdownOutcome::Drained,
            }
        );
    }
}
