use std::collections::HashMap;

use dreamvm_resources::cancel::CancelToken;

/// Visit each token without materializing an owned token list.
pub(crate) fn visit_tokens(
    doc: &[u8],
    token: &CancelToken,
    mut visit: impl FnMut(&[u8]),
) -> Option<()> {
    let mut token_start = None;
    let mut since_check = 0usize;

    for (index, &byte) in doc.iter().enumerate() {
        since_check += 1;
        if since_check >= super::CANCEL_CHECK_BYTES {
            if token.is_cancelled() {
                return None;
            }
            since_check = 0;
        }

        if byte.is_ascii_whitespace() {
            if let Some(start) = token_start.take() {
                visit(&doc[start..index]);
            }
        } else if let Some(start) = token_start {
            if camel_case_boundary(doc, index) {
                visit(&doc[start..index]);
                token_start = Some(index);
            }
        } else {
            token_start = Some(index);
        }
    }

    if let Some(start) = token_start {
        visit(&doc[start..]);
    }
    Some(())
}

/// Count normalized terms while allocating owned buffers only for map keys.
pub(crate) fn term_frequencies(doc: &[u8], token: &CancelToken) -> Option<HashMap<Vec<u8>, i64>> {
    let mut counts = HashMap::new();
    let mut folded = Vec::new();

    visit_tokens(doc, token, |word| {
        if word.iter().any(u8::is_ascii_uppercase) {
            folded.clear();
            folded.extend_from_slice(word);
            folded.make_ascii_lowercase();

            if let Some(count) = counts.get_mut(folded.as_slice()) {
                *count += 1;
            } else {
                counts.insert(std::mem::take(&mut folded), 1);
            }
        } else if let Some(count) = counts.get_mut(word) {
            *count += 1;
        } else {
            counts.insert(word.to_vec(), 1);
        }
    })?;

    Some(counts)
}

#[cfg(not(feature = "rule-v1-3"))]
#[inline]
fn camel_case_boundary(_doc: &[u8], _index: usize) -> bool {
    false
}

#[cfg(feature = "rule-v1-3")]
fn camel_case_boundary(doc: &[u8], index: usize) -> bool {
    let byte = doc[index];
    if !byte.is_ascii_uppercase() || index == 0 {
        return false;
    }
    let previous = doc[index - 1];
    previous.is_ascii_lowercase()
        || previous.is_ascii_digit()
        || (previous.is_ascii_uppercase()
            && doc
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_lowercase()))
}
