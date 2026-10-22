/// Source-free packed-child selection over one qualified canonical hash order.
#[derive(Debug)]
pub struct SelectedMapIterationPath {
    path: [u64; 2],
    reverse: bool,
    target: Option<usize>,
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
            target: None,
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

    /// Encode one association coordinate with the same bounded trie walk.
    ///
    /// The target must be the first member of a full-hash collision group in
    /// the selected direction, because iterator batches never split that node.
    /// Hashes retain the same canonical order and length across every step.
    ///
    /// # Panics
    /// Panics if `ordinal` is outside the supplied schedule length.
    #[must_use]
    pub fn for_ordinal(ordinal: usize, reverse: bool, len: usize) -> Self {
        assert!(ordinal < len, "an encoded map path selects an association");
        let mut path = Self::new([0; 2], reverse, len);
        path.target = Some(ordinal);
        path
    }

    /// Return the packed coordinate after an inverse walk becomes ready.
    #[must_use]
    pub fn encoded_path(&self) -> Option<[u64; 2]> {
        self.target.and(self.ready).map(|_| self.path)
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
    /// or ordering contract, an occupied nibble loses its selected entry, or
    /// an inverse target splits a full-hash collision node.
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
            let requested = if let Some(target) = self.target {
                let nibble = ((hashes[target] >> (self.depth * 4)) & 15) as u32;
                let rank = (self.bitmap & ((1_u16 << nibble) - 1)).count_ones() as usize;
                let rank = if self.reverse { count - 1 - rank } else { rank };
                self.path[self.depth / 16] |= (rank as u64) << ((self.depth % 16) * 4);
                rank
            } else {
                self.path_nibble(self.depth)
            };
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
        if self.depth + 1 == super::LEVELS && hashes[begin] == hashes[end - 1] {
            // The canonical owner retains every unary routing level before
            // the collision node. Only nibble LEVELS selects its member.
            let requested = if let Some(target) = self.target {
                assert_eq!(
                    target,
                    if self.reverse { end - 1 } else { begin },
                    "an encoded iterator path never splits a collision node"
                );
                0
            } else {
                self.path_nibble(self.depth + 1)
            };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn finish(path: &mut SelectedMapIterationPath, hashes: &[u64]) -> usize {
        for _ in 0..(hashes.len() + 1) * 64 {
            match path.step(hashes) {
                SelectedMapIterationPathStep::Pending => {}
                SelectedMapIterationPathStep::Ready { ordinal } => return ordinal,
                SelectedMapIterationPathStep::Badarg => panic!("a canonical encoded path is valid"),
            }
        }
        panic!("a bounded scalar path must finish");
    }

    #[test]
    fn selected_map_iteration_paths_round_trip_sparse_and_deep_coordinates() {
        for mut hashes in [vec![1, 4, 15, 0x14, 0x24, 0x114], vec![0, 1 << 60, 2 << 60]] {
            hashes.sort_by_key(|hash| crate::selected_map_iteration_route_order(*hash));
            for reverse in [false, true] {
                for ordinal in 0..hashes.len() {
                    let mut encoded =
                        SelectedMapIterationPath::for_ordinal(ordinal, reverse, hashes.len());
                    assert_eq!(finish(&mut encoded, &hashes), ordinal);
                    let digits = encoded.encoded_path().unwrap();
                    let mut decoded = SelectedMapIterationPath::new(digits, reverse, hashes.len());
                    assert_eq!(finish(&mut decoded, &hashes), ordinal);
                    // Digits beyond the selected leaf remain ignored.
                    let mut extended =
                        SelectedMapIterationPath::new([digits[0], u64::MAX], reverse, hashes.len());
                    assert_eq!(finish(&mut extended, &hashes), ordinal);
                }
            }
        }
    }

    #[test]
    fn selected_map_iteration_paths_keep_collision_node_boundaries() {
        // This is scalar geometry qualification, not a real-key hash collision
        // fixture or a claim about the public hash function's collision rate.
        let mut hashes = vec![0x41; 24];
        hashes.push(2);
        hashes.sort_by_key(|hash| crate::selected_map_iteration_route_order(*hash));
        for reverse in [false, true] {
            for ordinal in 0..hashes.len() {
                let boundary = if reverse {
                    ordinal + 1 == hashes.len() || hashes[ordinal] != hashes[ordinal + 1]
                } else {
                    ordinal == 0 || hashes[ordinal] != hashes[ordinal - 1]
                };
                if !boundary {
                    continue;
                }
                let mut encoded =
                    SelectedMapIterationPath::for_ordinal(ordinal, reverse, hashes.len());
                assert_eq!(finish(&mut encoded, &hashes), ordinal);
                let mut decoded = SelectedMapIterationPath::new(
                    encoded.encoded_path().unwrap(),
                    reverse,
                    hashes.len(),
                );
                assert_eq!(finish(&mut decoded, &hashes), ordinal);
            }
        }
    }
    #[test]
    fn selected_map_iteration_paths_read_collision_members_only_after_all_routing_levels() {
        let hashes = vec![0x41; 24];
        for reverse in [false, true] {
            for depth in 1..super::super::LEVELS {
                let mut malformed =
                    SelectedMapIterationPath::new([1_u64 << (depth * 4), 0], reverse, hashes.len());
                let mut rejected = false;
                for _ in 0..(hashes.len() + 1) * 64 {
                    match malformed.step(&hashes) {
                        SelectedMapIterationPathStep::Pending => {}
                        SelectedMapIterationPathStep::Badarg => {
                            rejected = true;
                            break;
                        }
                        SelectedMapIterationPathStep::Ready { .. } => {
                            panic!("an intermediate unary child index must be zero")
                        }
                    }
                }
                assert!(rejected, "invalid routing digit must finish with Badarg");
            }
            let mut member = SelectedMapIterationPath::new([0, 7], reverse, hashes.len());
            assert_eq!(finish(&mut member, &hashes), if reverse { 16 } else { 7 });
        }
    }
}
