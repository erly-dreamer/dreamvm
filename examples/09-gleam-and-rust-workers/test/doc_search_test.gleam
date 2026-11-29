import doc_search.{
  type Document, Document, InvalidLimit, ScoredDoc, ScorerStopped,
}
import gleam/list
import gleeunit

pub fn main() -> Nil {
  gleeunit.main()
}

// Runs a test body with the application started, and always stops it
// afterwards, so every test gets a fresh Rust scorer with an empty index.
@external(erlang, "doc_search_test_ffi", "with_app")
fn with_app(body: fn() -> Nil) -> Nil

fn runbooks() -> List(Document) {
  [
    Document("rb-101", "Restart a node after a quorum lease timeout"),
    Document("rb-202", "Rotate TLS certificates before they expire"),
    Document("rb-303", "Lease renewal fails when clocks drift"),
  ]
}

pub fn records_round_trip_through_rust_test() {
  use <- with_app
  assert list.map(runbooks(), doc_search.index_doc) == [1, 2, 3]

  // The reply decodes into Gleam `ScoredDoc` records with a String id and a
  // Float score.
  let assert Ok([ScoredDoc(id, score)]) = doc_search.search("certificates", 5)
  assert id == "rb-202"
  assert score >. 0.0
}

pub fn bm25_ranks_the_best_match_first_test() {
  use <- with_app
  list.each(runbooks(), doc_search.index_doc)

  let assert Ok(ranked) = doc_search.search("quorum lease timeout", 3)
  assert list.map(ranked, fn(doc) { doc.id }) == ["rb-101", "rb-303"]
  let assert [best, next] = ranked
  assert best.score >. next.score

  let assert Ok(top) = doc_search.search("lease", 1)
  assert list.length(top) == 1
  assert doc_search.search("unrelated words", 3) == Ok([])
}

pub fn an_invalid_limit_is_refused_and_the_index_survives_test() {
  use <- with_app
  list.each(runbooks(), doc_search.index_doc)

  assert doc_search.search("lease", -1) == Error(InvalidLimit(-1))
  let too_many = doc_search.max_limit + 1
  assert doc_search.search("lease", too_many) == Error(InvalidLimit(too_many))

  // The scorer is still the same process with the same three documents.
  let assert Ok(docs) = doc_search.search("lease", 3)
  assert list.length(docs) == 2
  assert doc_search.index_doc(Document("rb-404", "Drain a node")) == 4
}

pub fn stop_runs_terminate_and_restart_starts_fresh_test() {
  use <- with_app
  list.each(runbooks(), doc_search.index_doc)
  let _ = doc_search.search("lease", 3)
  assert doc_search.stop() == ScorerStopped(documents: 3, queries: 1)

  doc_search.start()
  assert doc_search.search("lease", 3) == Ok([])
  assert doc_search.stop() == ScorerStopped(documents: 0, queries: 1)
}
