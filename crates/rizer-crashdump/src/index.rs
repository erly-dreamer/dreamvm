//! Section index: first-pass scan over crash dump bytes, building a
//! directory of every `=tag` or `=tag:id` section and its byte range.

/// Reference to a single `=tag` section in the crash dump source.
///
/// The tag name and id are slices borrowed from the source bytes.
/// `SectionRef` is `Copy`: it is two `&'a str` fields and two `usize`
/// fields with no heap allocation.
#[derive(Debug, Clone, Copy)]
pub struct SectionRef<'a> {
    /// The literal tag name, e.g. `"proc"`, `"ets"`, `"binary"`.
    pub tag: &'a str,
    /// The post-colon identifier for sections whose tag carries one
    /// (e.g. for `=proc:<0.42.0>` the id is `"<0.42.0>"`). `None`
    /// for tags without an id (e.g. `=memory`, `=atoms`).
    pub id: Option<&'a str>,
    /// Byte offset into the source where the section body starts
    /// (the line immediately after the `=tag` line).
    pub body_offset: usize,
    /// Byte length of the section body.
    pub body_len: usize,
}

/// Index of every `=tag` section found in the crash dump source, in
/// source order. The source bytes are retained as a slice borrow so
/// `body_at` can return body slices without copying.
#[derive(Debug)]
pub struct SectionIndex<'a> {
    /// All sections found in the crash dump, in source order.
    pub sections: Vec<SectionRef<'a>>,
    /// The original source bytes; used by `body_at` to return body slices.
    pub source: &'a [u8],
}

impl<'a> SectionIndex<'a> {
    /// Return the raw bytes of `section`'s body.
    pub fn body_at(&self, section: &SectionRef<'a>) -> &'a [u8] {
        &self.source[section.body_offset..section.body_offset + section.body_len]
    }

    /// Iterate over all sections with the given tag name, in source order.
    pub fn iter_sections(&self, tag: &str) -> impl Iterator<Item = &SectionRef<'a>> {
        self.sections.iter().filter(move |s| s.tag == tag)
    }
}

/// Build the section index from a validated UTF-8 string.
///
/// Returns the index and whether `=end` was found (the complement of
/// `is_truncated`).
pub fn build_index<'a>(source: &'a [u8], text: &'a str) -> (SectionIndex<'a>, bool) {
    let mut sections: Vec<SectionRef<'a>> = Vec::new();
    let mut found_end = false;

    // Walk lines. For each `=tag` or `=tag:id` line at column 0, record
    // the tag + id and compute the body range as everything up to (but not
    // including) the next `=tag` line or EOF.
    //
    // We track byte offsets by walking the source as bytes while using the
    // already-validated UTF-8 slice for line iteration.

    // Collect (byte_offset_of_line_start, line_content) for every line.
    let mut line_offsets: Vec<(usize, &'a str)> = Vec::new();
    let mut pos = 0usize;
    for line in text.lines() {
        line_offsets.push((pos, line));
        // Advance past the line content plus the newline. `lines()` strips
        // the trailing `\n` (and `\r\n`); we need to account for both.
        pos += line.len();
        if pos < source.len() {
            if source[pos] == b'\r' {
                pos += 1;
            }
            if pos < source.len() && source[pos] == b'\n' {
                pos += 1;
            }
        }
    }
    let total_len = source.len();

    // Find all `=tag` lines and their byte positions.
    let mut tag_starts: Vec<(usize, usize)> = Vec::new(); // (index_in_line_offsets, byte_offset)
    for (idx, (byte_off, line)) in line_offsets.iter().enumerate() {
        if line.starts_with('=') {
            tag_starts.push((idx, *byte_off));
        }
    }

    // For each tag line, compute body range = next line's byte offset to
    // (start of next tag line or total_len).
    for i in 0..tag_starts.len() {
        let (tag_line_idx, _tag_byte_off) = tag_starts[i];
        let tag_line = line_offsets[tag_line_idx].1;

        // Parse `=tag` or `=tag:id` from the line (strip leading `=`).
        // Slices borrow from `text`, which has lifetime `'a`.
        let rest = &tag_line[1..]; // after the '='
        let (tag, id) = if let Some(colon_pos) = rest.find(':') {
            let tag_part = &rest[..colon_pos];
            let id_part = &rest[colon_pos + 1..];
            (
                tag_part,
                if id_part.is_empty() {
                    None
                } else {
                    Some(id_part)
                },
            )
        } else {
            (rest, None)
        };

        if tag == "end" {
            // `=end` is the termination sentinel; it has no body and is not
            // part of the section list. `is_truncated()` is the consumer-facing
            // surface for whether `=end` was present.
            found_end = true;
            continue;
        }

        // Body starts at the first byte of the line after the tag line.
        let body_start = if tag_line_idx + 1 < line_offsets.len() {
            line_offsets[tag_line_idx + 1].0
        } else {
            total_len
        };

        // Body ends just before the next tag line (or at total_len).
        let body_end = if i + 1 < tag_starts.len() {
            let (_next_tag_line_idx, next_tag_byte_off) = tag_starts[i + 1];
            next_tag_byte_off
        } else {
            total_len
        };

        let body_len = body_end.saturating_sub(body_start);

        sections.push(SectionRef {
            tag,
            id,
            body_offset: body_start,
            body_len,
        });
    }

    (SectionIndex { sections, source }, found_end)
}
