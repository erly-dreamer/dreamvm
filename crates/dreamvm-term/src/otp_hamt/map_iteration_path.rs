/// Source-free packed-child selection over one qualified canonical hash order.
#[derive(Debug)]
pub struct SelectedMapIterationPath {
    path: [u64; 2],
    reverse: bool,
    depth: usize,
    begin: usize,
    end: usize,
    scan: usize,
    bitmap: u16,
    selected_nibble: Option<u32>,
    selected_begin: Option<usize>,
    selected_end: usize,
    ready: Option<usize>,
}

/// Progress from one source-free packed map path step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedMapIterationPathStep {
    /// One scalar schedule coordinate was examined.
    Pending,
    /// The exact association ordinal in forward hash order.
    Ready {
        /// Selected ordinal.
        ordinal: usize,
    },
    /// A packed child index lies outside the selected map node.
    Badarg,
}

impl SelectedMapIterationPath {
    /// Start decoding the low routing digits of one integer path.
    ///
    /// Hashes supplied to `step` retain the same canonical trie order and length.
    #[must_use]
    pub fn new(path: [u64; 2], reverse: bool, len: usize) -> Self {
        Self {
            path,
            reverse,
            depth: 0,
            begin: 0,
            end: len,
            scan: 0,
            bitmap: 0,
            selected_nibble: None,
            selected_begin: None,
            selected_end: 0,
            ready: None,
        }
    }

    fn path_nibble(&self, depth: usize) -> usize {
        ((self.path[depth / 16] >> ((depth % 16) * 4)) & 15) as usize
    }

    /// Read one scalar hash from the requalified schedule.
    ///
    /// The source length and hash order stay fixed for the complete decode.
    ///
    /// # Panics
    ///
    /// Panics if the supplied hash schedule violates the fixed source length
    /// or ordering contract, or an occupied nibble loses its selected entry.
    pub fn step(&mut self, hashes: &[u64]) -> SelectedMapIterationPathStep {
        if let Some(position) = self.ready {
            return SelectedMapIterationPathStep::Ready { ordinal: position };
        }
        if self.begin == self.end {
            self.ready = Some(0);
            return SelectedMapIterationPathStep::Ready { ordinal: 0 };
        }
        if self.selected_nibble.is_none() {
            if self.scan < self.end {
                let nibble = (hashes[self.scan] >> (self.depth * 4)) & 15;
                self.bitmap |= 1 << nibble;
                self.scan += 1;
                return SelectedMapIterationPathStep::Pending;
            }
            let count = self.bitmap.count_ones() as usize;
            let requested = self.path_nibble(self.depth);
            if requested >= count {
                return SelectedMapIterationPathStep::Badarg;
            }
            let mut rank = if self.reverse {
                count - 1 - requested
            } else {
                requested
            };
            let mut bitmap = self.bitmap;
            while rank != 0 {
                bitmap &= bitmap - 1;
                rank -= 1;
            }
            self.selected_nibble = Some(bitmap.trailing_zeros());
            self.scan = self.begin;
            return SelectedMapIterationPathStep::Pending;
        }
        if self.scan < self.end {
            let nibble = ((hashes[self.scan] >> (self.depth * 4)) & 15) as u32;
            if Some(nibble) == self.selected_nibble {
                self.selected_begin.get_or_insert(self.scan);
                self.selected_end = self.scan + 1;
            }
            self.scan += 1;
            return SelectedMapIterationPathStep::Pending;
        }
        let begin = self
            .selected_begin
            .expect("occupied hash nibble has an entry");
        let end = self.selected_end;
        if end == begin + 1 {
            self.ready = Some(begin);
            return SelectedMapIterationPathStep::Ready { ordinal: begin };
        }
        if hashes[begin] == hashes[end - 1] {
            // A full-hash collision is one child in the existing trie. The
            // following packed nibble selects within its exact key order.
            let requested = self.path_nibble(self.depth + 1);
            if requested >= end - begin {
                return SelectedMapIterationPathStep::Badarg;
            }
            let position = if self.reverse {
                end - 1 - requested
            } else {
                begin + requested
            };
            self.ready = Some(position);
            return SelectedMapIterationPathStep::Ready { ordinal: position };
        }
        self.depth += 1;
        assert!(
            self.depth < 16,
            "distinct map hashes differ in a routing nibble"
        );
        self.begin = begin;
        self.end = end;
        self.scan = begin;
        self.bitmap = 0;
        self.selected_nibble = None;
        self.selected_begin = None;
        self.selected_end = begin;
        SelectedMapIterationPathStep::Pending
    }
}
