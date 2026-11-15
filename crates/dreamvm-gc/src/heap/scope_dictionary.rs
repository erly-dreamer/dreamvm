//! Checked resident process-dictionary reads under the original heap scope.

use super::*;

impl ProcessTermScope<'_> {
    /// Visit live dictionary pairs while their private bucket roots remain
    /// owned by this exact process heap.
    #[doc(hidden)]
    pub fn visit_process_dictionary_pairs<E>(
        &mut self,
        dictionary: &dreamvm_term::ResidentProcessDictionary,
        visit: impl FnMut(usize, ExecutionWord, ExecutionWord) -> Result<(), E>,
    ) -> Result<(), dreamvm_term::ResidentProcessDictionaryReadError<E>> {
        dictionary.try_visit_pairs(self.region.owner(), visit)
    }

    /// Visit checked bucket, tuple and collision coordinates for one prepared
    /// dictionary operation. Callers pin needed words before a moving build.
    #[doc(hidden)]
    pub fn visit_process_dictionary_entries<E>(
        &mut self,
        dictionary: &dreamvm_term::ResidentProcessDictionary,
        visit: impl FnMut(dreamvm_term::ResidentProcessDictionaryEntry) -> Result<(), E>,
    ) -> Result<(), dreamvm_term::ResidentProcessDictionaryReadError<E>> {
        dictionary.try_visit_entries(self.region.owner(), visit)
    }

    /// Visit only the selected hash bucket for a point BIF.
    #[doc(hidden)]
    pub fn visit_process_dictionary_bucket_entries<E>(
        &mut self,
        dictionary: &dreamvm_term::ResidentProcessDictionary,
        bucket: usize,
        visit: impl FnMut(dreamvm_term::ResidentProcessDictionaryEntry) -> Result<(), E>,
    ) -> Result<(), dreamvm_term::ResidentProcessDictionaryReadError<E>> {
        dictionary.try_visit_bucket_entries(self.region.owner(), bucket, visit)
    }

    /// Look up one qualified immediate key (`Small`, `Atom`, `Nil`, or `LocalPid`)
    /// directly without heap allocations.
    #[doc(hidden)]
    #[inline]
    pub fn lookup_process_dictionary_immediate(
        &self,
        dictionary: &dreamvm_term::ResidentProcessDictionary,
        key: ExecutionWord,
        undefined_word: ExecutionWord,
    ) -> Result<
        ExecutionWord,
        dreamvm_term::ResidentProcessDictionaryReadError<core::convert::Infallible>,
    > {
        dictionary.lookup_immediate_in_segment(&self.region, key, undefined_word)
    }

    /// Compute the dictionary's equality-compatible internal bucket route.
    #[doc(hidden)]
    pub fn process_dictionary_key_hash(
        &mut self,
        key: ExecutionWord,
    ) -> Result<u64, dreamvm_term::ResidentProcessDictionaryReadError<core::convert::Infallible>>
    {
        self.region.owner().process_dictionary_key_hash(key)
    }

    /// Complete a dictionary-owned immediate tuple replacement after its
    /// public old-value result has been built under the same root inventory.
    #[doc(hidden)]
    pub fn replace_process_dictionary_immediate(
        &mut self,
        dictionary: &mut dreamvm_term::ResidentProcessDictionary,
        bucket: usize,
        position: usize,
        value: ExecutionWord,
    ) -> Result<(), dreamvm_term::ResidentProcessDictionaryReadError<core::convert::Infallible>>
    {
        self.region
            .owner_mut()
            .replace_process_dictionary_immediate(dictionary, bucket, position, value)
    }

    /// Unlink one validated interior collision cell owned by this dictionary.
    #[doc(hidden)]
    pub fn unlink_process_dictionary_cell(
        &mut self,
        dictionary: &mut dreamvm_term::ResidentProcessDictionary,
        bucket: usize,
        position: usize,
    ) -> Result<(), dreamvm_term::ResidentProcessDictionaryReadError<core::convert::Infallible>>
    {
        self.region
            .owner_mut()
            .unlink_process_dictionary_cell(dictionary, bucket, position)
    }
}
