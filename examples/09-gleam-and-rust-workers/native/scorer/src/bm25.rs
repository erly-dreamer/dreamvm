//! A small in-memory BM25 index: the plain Rust part of the scorer.
//!
//! BM25 is the ranking formula most search engines start from. A document
//! scores higher when it contains a query word often, when that word is rare
//! across all documents, and when the document is short.

use std::collections::HashMap;

/// How quickly repeated words stop adding to a score.
const K1: f64 = 1.2;
/// How much long documents are penalized (0 = not at all, 1 = fully).
const B: f64 = 0.75;

struct IndexedDoc {
    id: String,
    word_counts: HashMap<String, u32>,
    length: usize,
}

/// Every indexed document, plus how many documents contain each word.
#[derive(Default)]
pub struct Index {
    docs: Vec<IndexedDoc>,
    docs_with_word: HashMap<String, u32>,
    total_words: usize,
}

impl Index {
    /// Adds one document and returns how many documents the index holds.
    pub fn add(&mut self, id: String, text: &str) -> usize {
        let mut word_counts = HashMap::new();
        let words = tokenize(text);
        for word in &words {
            *word_counts.entry(word.clone()).or_insert(0) += 1;
        }
        for word in word_counts.keys() {
            *self.docs_with_word.entry(word.clone()).or_insert(0) += 1;
        }
        self.total_words += words.len();
        self.docs.push(IndexedDoc {
            id,
            word_counts,
            length: words.len(),
        });
        self.docs.len()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    /// The best `limit` documents for `query`, highest score first. Scores
    /// are rounded to three decimals so they print cleanly.
    pub fn rank(&self, query: &str, limit: usize) -> Vec<(String, f64)> {
        let doc_count = self.docs.len() as f64;
        let average_length = self.total_words as f64 / doc_count.max(1.0);
        let query_words = tokenize(query);

        let mut ranked: Vec<(String, f64)> = self
            .docs
            .iter()
            .map(|doc| {
                let score: f64 = query_words
                    .iter()
                    .filter_map(|word| Some((word, *doc.word_counts.get(word)?)))
                    .map(|(word, count)| {
                        let with_word = f64::from(self.docs_with_word[word]);
                        let rarity = (1.0 + (doc_count - with_word + 0.5) / (with_word + 0.5)).ln();
                        let count = f64::from(count);
                        let length_ratio = doc.length as f64 / average_length;
                        rarity * count * (K1 + 1.0) / (count + K1 * (1.0 - B + B * length_ratio))
                    })
                    .sum();
                (doc.id.clone(), (score * 1000.0).round() / 1000.0)
            })
            .filter(|(_, score)| *score > 0.0)
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(limit);
        ranked
    }
}

/// Lowercase words made of letters and digits.
fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Index;

    #[test]
    fn rare_words_and_short_documents_rank_first() {
        let mut index = Index::default();
        index.add(
            "long".into(),
            "lease lease renewal notes for the storage team and more",
        );
        index.add("short".into(), "lease timeout");
        index.add("other".into(), "disk usage alert");

        let ranked = index.rank("Lease TIMEOUT", 10);
        let ids: Vec<&str> = ranked.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["short", "long"]);
        assert!(ranked[0].1 > ranked[1].1);
        assert!(index.rank("unknown words", 10).is_empty());
        assert_eq!(index.rank("lease", 1).len(), 1);
    }
}
