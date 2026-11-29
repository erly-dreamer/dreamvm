//! Messages exchanged by the three processes in the ingestion pipeline.

use dreamvm::prelude::*;

/// Asks the fetcher to download one document from object storage.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[term(tuple)]
#[reply(FetchedDocument)]
pub struct FetchDocument {
    pub doc_id: String,
}

/// The downloaded bytes.
#[derive(Clone, Debug, Encode, Decode)]
#[term(tuple)]
pub struct FetchedDocument {
    pub body: Bytes,
}

/// Asks the hasher to check that `body` is a complete PDF and compute its
/// digest.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[term(tuple)]
#[reply(DigestReport)]
pub struct VerifyDigest {
    pub body: Bytes,
}

/// The hasher's answer for a complete document.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
pub struct DigestReport {
    pub digest: u64,
    /// The thread ceiling DREAM reported when the hasher, while hashing, asked
    /// for a second `Thread` process and was refused.
    pub second_thread_refused_at: Option<usize>,
}

/// Everything the coordinator receives in its mailbox.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[reply(IngestReceipt)]
pub enum CoordinatorMessage {
    /// A call: fetch, verify, and record one document.
    Ingest(String),
    /// A plain message from a hasher that has started and is ready for work.
    HasherReady(Pid),
}

/// What the coordinator recorded for one ingested document.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
pub struct IngestReceipt {
    pub doc_id: String,
    pub size: u64,
    pub digest: u64,
    /// How many download-and-verify rounds the job needed.
    pub attempts: u32,
    /// Exit reasons of hasher workers that crashed during this job.
    pub worker_exits: Vec<String>,
    /// Copied from the hasher's `DigestReport`.
    pub second_thread_refused_at: Option<usize>,
}
