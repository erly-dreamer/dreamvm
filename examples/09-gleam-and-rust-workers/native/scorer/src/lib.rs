//! The Rust scorer that the Gleam search app starts under its OTP supervisor.
//!
//! Gleam custom types reach Erlang as tagged tuples: `Document(id, text)` is
//! `{document, Id, Text}`. The `#[term(tuple)]` structs below use that same
//! shape, so Gleam values decode straight into Rust types and Rust replies
//! decode straight into Gleam types.

mod bm25;

use dreamvm::prelude::*;

use bm25::Index;

/// `{scorer_options, ReportTo}`: the start argument from the supervisor.
#[derive(Decode)]
#[term(tuple)]
pub struct ScorerOptions {
    /// Registered name that receives the final index stats on shutdown.
    report_to: Atom,
}

/// `Document(id, text)` in Gleam.
#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
pub struct Document {
    pub id: String,
    pub text: String,
}

/// `RankQuery(text, limit)` in Gleam.
#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
pub struct RankQuery {
    pub text: String,
    pub limit: u32,
}

/// `ScoredDoc(id, score)` in Gleam.
#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
pub struct ScoredDoc {
    pub id: String,
    pub score: f64,
}

/// `ScorerStopped(documents, queries)` in Gleam: sent once, on shutdown.
#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
pub struct ScorerStopped {
    pub documents: u64,
    pub queries: u64,
}

/// The calls Gleam makes: `Index(Document)` is `{index, {document, ...}}`.
#[derive(Clone, Debug, Decode, Encode, Request)]
#[reply(ScorerReply)]
pub enum ScorerCall {
    Index(Document),
    Search(RankQuery),
}

/// The replies: `Indexed(count)` or `Ranked(List(ScoredDoc))` in Gleam.
#[derive(Clone, Debug, Decode, Encode)]
pub enum ScorerReply {
    Indexed(u64),
    Ranked(Vec<ScoredDoc>),
}

/// A long-lived process that owns the index. Calls run one at a time, so the
/// index needs no lock.
struct Bm25Scorer {
    index: Index,
    queries: u64,
    report_to: Atom,
}

impl TypedGenServer for Bm25Scorer {
    type Calls = ScorerCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    // Trap exits, so the supervisor's `shutdown` runs `terminate` first, as
    // it does for a gen_server that calls `process_flag(trap_exit, true)`.
    fn trap_exit() -> bool {
        true
    }

    fn terminate(self, _reason: OwnedTerm, context: &mut ServiceContext<'_>) {
        let stats = ScorerStopped {
            documents: self.index.len() as u64,
            queries: self.queries,
        };
        // Nobody may be listening (for example when the whole VM stops), so
        // a failed send is not an error here.
        let _ = context.send(self.report_to, stats);
    }
}

impl HandleCall<ScorerCall> for Bm25Scorer {
    fn handle_call(
        &mut self,
        request: ScorerCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<ScorerReply, Self> {
        let reply = match request {
            ScorerCall::Index(doc) => {
                ScorerReply::Indexed(self.index.add(doc.id, &doc.text) as u64)
            }
            ScorerCall::Search(query) => {
                self.queries += 1;
                let ranked = self.index.rank(&query.text, query.limit as usize);
                ScorerReply::Ranked(
                    ranked
                        .into_iter()
                        .map(|(id, score)| ScoredDoc { id, score })
                        .collect(),
                )
            }
        };
        TypedCallReply::Reply(reply)
    }
}

/// Builds a fresh scorer each time the supervisor starts one.
fn bm25_scorer(options: &ScorerOptions) -> ServiceSpec {
    let report_to = options.report_to.clone();
    ServiceSpec::typed(move || Bm25Scorer {
        index: Index::default(),
        queries: 0,
        report_to: report_to.clone(),
    })
}

// `dreamvm_native:spawn_link(bm25_scorer, Options, Name)` starts this type.
dreamvm::register_service!("bm25_scorer", bm25_scorer);
