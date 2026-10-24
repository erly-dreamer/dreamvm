//! Reduction debit for the retired-literal area check.

/// Return the reductions charged by OTP's literal-area GC-need scan.
///
/// OTP rounds the number of semantic words actually visited up to 512-word
/// units and clips the result to the current context limit. A disabled-GC
/// check skips the scan and reports zero visited words; the source's unsigned
/// arithmetic then clamps that zero-word case to the full context limit.
#[doc(hidden)]
#[must_use]
pub const fn literal_area_gc_need_check_reductions(
    semantic_words_scanned: u64,
    context_reds: u32,
) -> u32 {
    let reds = if semantic_words_scanned == 0 {
        u64::MAX
    } else {
        (semantic_words_scanned - 1) / 512 + 1
    };
    if reds > context_reds as u64 {
        context_reds
    } else {
        reds as u32
    }
}

#[cfg(test)]
mod tests {
    use super::literal_area_gc_need_check_reductions;

    #[test]
    fn rounds_the_original_semantic_scan_prefix() {
        assert_eq!(literal_area_gc_need_check_reductions(0, 4_000), 4_000);
        assert_eq!(literal_area_gc_need_check_reductions(1, 4_000), 1);
        assert_eq!(literal_area_gc_need_check_reductions(512, 4_000), 1);
        assert_eq!(literal_area_gc_need_check_reductions(513, 4_000), 2);
        assert_eq!(
            literal_area_gc_need_check_reductions(u64::MAX, 4_000),
            4_000
        );
    }

    #[test]
    fn clips_to_the_current_context_limit() {
        assert_eq!(literal_area_gc_need_check_reductions(1_537, 2), 2);
        assert_eq!(literal_area_gc_need_check_reductions(1, 0), 0);
    }
}
