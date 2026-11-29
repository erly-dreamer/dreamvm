import doc_search.{type Document, Document, ScoredDoc, ScorerStopped}
import gleam/list
import gleeunit

pub fn main() -> Nil {
  gleeunit.main()
}

// Each test starts the application, so it gets a fresh Rust scorer, and stops
// it again before the next test.

fn runbooks() -> List(Document) {
  [
    Document("rb-101", "Restart a node after a quorum lease timeout"),
    Document("rb-202", "Rotate TLS certificates before they expire"),
    Document("rb-303", "Lease renewal fails when clocks drift"),
  ]
}

pub fn records_round_trip_through_rust_test() {
  doc_search.start()
  assert list.map(runbooks(), doc_search.index_doc) == [1, 2, 3]

  // The reply decodes into Gleam `ScoredDoc` records with a String id and a
  // Float score.
  let assert [ScoredDoc(id, score)] = doc_search.search("certificates", 5)
  assert id == "rb-202"
  assert score >. 0.0
  let _ = doc_search.stop()
}

pub fn bm25_ranks_the_best_match_first_test() {
  doc_search.start()
  list.each(runbooks(), doc_search.index_doc)

  let ranked = doc_search.search("quorum lease timeout", 3)
  assert list.map(ranked, fn(doc) { doc.id }) == ["rb-101", "rb-303"]
  let assert [best, next] = ranked
  assert best.score >. next.score

  assert list.length(doc_search.search("lease", 1)) == 1
  assert doc_search.search("unrelated words", 3) == []
  let _ = doc_search.stop()
}

pub fn stop_runs_terminate_and_restart_starts_fresh_test() {
  doc_search.start()
  list.each(runbooks(), doc_search.index_doc)
  let _ = doc_search.search("lease", 3)
  assert doc_search.stop() == ScorerStopped(documents: 3, queries: 1)

  doc_search.start()
  assert doc_search.search("lease", 3) == []
  assert doc_search.stop() == ScorerStopped(documents: 0, queries: 1)
}
