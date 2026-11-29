//! The fetcher: an `Async` process that downloads documents.
//!
//! Downloads spend most of their time waiting on the network, so this process
//! is an async Rust future. DREAM's scheduler polls it, with Tokio available
//! for timers and I/O, and each `.await` frees the scheduler to run other
//! processes until the awaited operation is ready.

use std::collections::HashMap;
use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::process::AsyncProcessSpec;

use crate::protocol::{FetchDocument, FetchedDocument};

/// The registered name of the fetcher.
pub const FETCHER: &str = "document_fetcher";

pub fn fetcher_spec() -> AsyncProcessSpec {
    ProcessSpec::async_task(|mut ctx| async move {
        ctx.ready();
        // How many times each document has been requested.
        let mut downloads: HashMap<String, u32> = HashMap::new();

        while let Some(delivery) = ctx.recv::<FetchDocument>().await {
            if let Delivery::Call { msg, from } = delivery {
                let attempt = downloads.entry(msg.doc_id.clone()).or_default();
                *attempt += 1;
                let body = download(&msg.doc_id, *attempt).await;
                let _ = ctx.reply(from, FetchedDocument { body });
            }
        }
        Ok(())
    })
    .registered(atom(FETCHER))
}

/// Stands in for an object-store GET so the example runs offline.
///
/// The first download of `invoice-7` is cut short, the way a dropped
/// connection truncates a response. Later downloads return the whole file.
async fn download(doc_id: &str, attempt: u32) -> Bytes {
    tokio::time::sleep(Duration::from_millis(5)).await;
    let pdf = format!("%PDF-1.7\n1 0 obj << /Title ({doc_id}) >> endobj\n%%EOF\n");
    if doc_id == "invoice-7" && attempt == 1 {
        Bytes::copy_from_slice(&pdf.as_bytes()[..20])
    } else {
        Bytes::from(pdf.into_bytes())
    }
}
