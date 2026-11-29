//// A typed Gleam search API over the supervised Rust BM25 scorer.
////
//// Each custom type below compiles to a tagged Erlang tuple, for example
//// `Document(id, text)` is `{document, Id, Text}`. The Rust crate in
//// `native/scorer` declares the same shapes with `#[term(tuple)]`.

import gleam/float
import gleam/int
import gleam/io
import gleam/list

pub type Document {
  Document(id: String, text: String)
}

pub type RankQuery {
  RankQuery(text: String, limit: Int)
}

pub type ScoredDoc {
  ScoredDoc(id: String, score: Float)
}

pub type ScorerStopped {
  ScorerStopped(documents: Int, queries: Int)
}

/// The most results one search may ask for.
pub const max_limit = 100

pub type SearchError {
  /// `limit` must be between 1 and `max_limit`.
  InvalidLimit(limit: Int)
}

/// The requests and replies that travel to and from the Rust scorer.
type ScorerCall {
  Index(Document)
  Search(RankQuery)
}

type ScorerReply {
  Indexed(count: Int)
  Ranked(List(ScoredDoc))
}

@external(erlang, "doc_search_ffi", "start_app")
pub fn start() -> Nil

@external(erlang, "doc_search_ffi", "stop_app")
pub fn stop() -> ScorerStopped

@external(erlang, "doc_search_ffi", "call")
fn call(request: ScorerCall) -> ScorerReply

/// Adds a document and returns how many the index now holds.
pub fn index_doc(doc: Document) -> Int {
  let assert Indexed(count) = call(Index(doc))
  count
}

/// The best `limit` documents for `text`, highest score first.
///
/// Gleam's `Int` has no upper or lower bound, but the Rust scorer reads
/// `limit` as an unsigned 32-bit number. A value it cannot decode would crash
/// the scorer and lose its index, so the limit is checked here first.
pub fn search(
  text: String,
  limit: Int,
) -> Result(List(ScoredDoc), SearchError) {
  case limit >= 1 && limit <= max_limit {
    False -> Error(InvalidLimit(limit))
    True -> {
      let assert Ranked(docs) = call(Search(RankQuery(text, limit)))
      Ok(docs)
    }
  }
}

pub fn main() -> Nil {
  // Step 1: Start the OTP application. Its supervisor starts the Rust scorer.
  start()
  io.println(
    "Step 1: started doc_search; the supervisor started the Rust scorer",
  )

  // Step 2: Index three runbook articles and run a typed BM25 query.
  let assert Ok(count) =
    [
      Document("rb-101", "Restart a node after a quorum lease timeout"),
      Document("rb-202", "Rotate TLS certificates before they expire"),
      Document("rb-303", "Lease renewal fails when clocks drift"),
    ]
    |> list.map(index_doc)
    |> list.last
  io.println("Step 2: indexed " <> int.to_string(count) <> " runbooks")

  let assert Ok(results) = search("quorum lease timeout", 3)
  results
  |> list.each(fn(doc) {
    io.println(
      "Step 2:   " <> doc.id <> " scored " <> float.to_string(doc.score),
    )
  })

  // Step 3: Stop the application. The scorer's `terminate` sends its final
  // stats before the process exits.
  let ScorerStopped(documents, queries) = stop()
  io.println(
    "Step 3: stopped doc_search; the scorer's terminate reported "
    <> int.to_string(documents)
    <> " documents and "
    <> int.to_string(queries)
    <> " query",
  )
}
