//! `CoreTermEncoder` in small slices, with the heap collected between them.

use dreamvm_core_heap::binary::{alloc_binary_raw, alloc_sub_bin_raw};
use dreamvm_core_heap::etf_wire::{EtfContext, VmIdentity};
use dreamvm_core_heap::hamt::alloc_hamt_from_pairs;
use dreamvm_core_heap::literal_pool::{ActiveLiteralArea, LiteralPool, LiteralSnapshot};
use dreamvm_core_heap::literal_release::shift_literal_block;
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
use dreamvm_core_word::{
    AtomTable, NodeIdentityTable, RawWord, SPACE_LITERAL, SPACE_OLD, TAG_BOXED,
};
use dreamvm_etf::core_wire::{
    CoreBinaryToTermOpts, CoreEncodeStep, CoreEtfErr, CoreIovecEncoding, CoreTermEncoder,
    CoreTermToBinaryOpts, TAG_COMPRESSED, TAG_LOCAL_EXT, binary_to_term_to_detached_with_opts,
};

struct Vm {
    atoms: AtomTable,
    nodes: NodeIdentityTable,
    local_id: VmIdentity,
}

impl Vm {
    fn new() -> Self {
        let atoms = AtomTable::with_bootstrap();
        let local_id = VmIdentity::new(&atoms, "dream_slices@localhost", 1);
        Self {
            atoms,
            nodes: NodeIdentityTable::new(),
            local_id,
        }
    }

    fn ctx(&self) -> EtfContext<'_> {
        EtfContext {
            atoms: &self.atoms,
            nodes: &self.nodes,
            local_id: &self.local_id,
            cold_table: None,
        }
    }
}

/// A heap big enough that building a test term never overflows it.
fn heap_with(build: impl FnOnce(&mut HeapMut<'_>) -> RawWord) -> (RegionOwner, RawWord) {
    let mut owner = RegionOwner::with_capacity(4 << 20, 64);
    let (root, overflow) = owner.with_heap_mut(build).expect("heap");
    assert!(overflow.is_none(), "the test term must fit the young space");
    (owner, root)
}

fn whole(
    vm: &Vm,
    owner: &RegionOwner,
    root: RawWord,
    opts: CoreTermToBinaryOpts,
    iovec: bool,
) -> CoreIovecEncoding {
    let mut enc = CoreTermEncoder::new(root, opts, iovec).expect("options");
    let (step, ..) = owner
        .with_turn_read(root, |read, _| {
            enc.step_chunk(read, vm.ctx(), None, usize::MAX, usize::MAX)
        })
        .expect("turn read")
        .expect("encode");
    assert_eq!(step, CoreEncodeStep::Done);
    enc.finish().expect("finish")
}

struct Sliced {
    encoding: CoreIovecEncoding,
    slices: usize,
    max_bytes_spent: usize,
    max_nodes_spent: usize,
    bytes_spent: usize,
    /// Collections that moved a word the encoder holds.
    moving_gcs: usize,
}

/// Collects the heap with nothing but the encoder's words alive. Returns how many of them
/// moved.
fn collect(owner: &mut RegionOwner, enc: &mut CoreTermEncoder, full: bool) -> usize {
    let mut moved = 0;
    let visit = |relocate: &mut dyn FnMut(&mut RawWord)| {
        enc.visit_roots(&mut |word| {
            let before = *word;
            relocate(word);
            moved += usize::from(*word != before);
        });
    };
    // No room beyond what survives.
    if full {
        owner.collect_full_visit(None, 0, false, visit);
    } else {
        owner.collect_minor_visit(None, 0, visit);
    }
    moved
}

/// Encodes in slices of `max_bytes` and `max_nodes`. The first `gcs` pauses each collect
/// the heap: two minor collections move everything, into the old space in the end, and
/// full ones from then on move whatever comes after words that died or were reordered.
fn sliced(
    vm: &Vm,
    owner: &mut RegionOwner,
    root: RawWord,
    opts: CoreTermToBinaryOpts,
    iovec: bool,
    (max_bytes, max_nodes, gcs): (usize, usize, usize),
) -> Sliced {
    let mut enc = CoreTermEncoder::new(root, opts, iovec).expect("options");
    let mut out = Sliced {
        encoding: CoreIovecEncoding {
            bytes: Vec::new(),
            referenced: Vec::new(),
            prefix_len: 0,
        },
        slices: 0,
        max_bytes_spent: 0,
        max_nodes_spent: 0,
        bytes_spent: 0,
        moving_gcs: 0,
    };
    loop {
        let (step, bytes, nodes) = owner
            .with_turn_read(RawWord::nil(), |read, _| {
                enc.step_chunk(read, vm.ctx(), None, max_bytes, max_nodes)
            })
            .expect("turn read")
            .expect("encode");
        out.slices += 1;
        out.max_bytes_spent = out.max_bytes_spent.max(bytes);
        out.max_nodes_spent = out.max_nodes_spent.max(nodes);
        out.bytes_spent += bytes;
        if step == CoreEncodeStep::Done {
            out.encoding = enc.finish().expect("finish");
            return out;
        }
        assert!(bytes + nodes > 0, "a slice must make progress");
        assert_eq!(enc.finish().err(), Some(CoreEtfErr::BadArg), "not done yet");
        if out.slices <= gcs {
            let moved = collect(owner, &mut enc, out.slices > 2);
            out.moving_gcs += usize::from(moved > 0);
        }
    }
}

fn list(
    heap: &mut HeapMut<'_>,
    items: impl DoubleEndedIterator<Item = i64>,
    tail: RawWord,
) -> RawWord {
    items.rev().fold(tail, |tail, item| {
        heap.alloc_cons(RawWord::small(item), tail)
    })
}

const SMALL_SLICE: (usize, usize, usize) = (32, 4, 48);

#[test]
fn lists_encode_the_same_in_small_slices_across_collections() {
    let vm = Vm::new();
    let opts = CoreTermToBinaryOpts::default();
    type Build = fn(&mut HeapMut<'_>) -> RawWord;
    let cases: [(&str, u8, Build); 6] = [
        // One more byte than a `STRING_EXT` holds, and one that fits.
        ("70 KB byte list", 108, |h| {
            list(h, (0..70_000).map(|i| i % 256), RawWord::nil())
        }),
        ("65,535 byte string", 107, |h| {
            list(h, (0..65_535).map(|i| i % 256), RawWord::nil())
        }),
        ("65,536 byte list", 108, |h| {
            list(h, (0..65_536).map(|i| i % 256), RawWord::nil())
        }),
        ("string until the last element", 108, |h| {
            list(
                h,
                (0..=2_000).map(|i| if i == 2_000 { 256 } else { 7 }),
                RawWord::nil(),
            )
        }),
        ("improper byte list", 108, |h| {
            list(h, (0..5_000).map(|i| i % 256), RawWord::small(9))
        }),
        ("improper list", 108, |h| {
            list(h, (0..5_000).map(|i| i * 1_000), RawWord::small(9))
        }),
    ];
    for (name, tag, build) in cases {
        let (mut owner, root) = heap_with(build);
        let want = whole(&vm, &owner, root, opts, false).bytes;
        assert_eq!(want[1], tag, "{name}");
        let got = sliced(&vm, &mut owner, root, opts, false, SMALL_SLICE);
        assert!(got.encoding.bytes == want, "{name}");
        assert!(got.slices > 50, "{name}: {} slices", got.slices);
        assert!(got.max_bytes_spent <= 64, "{name}: {}", got.max_bytes_spent);
        assert!(got.max_nodes_spent <= 8, "{name}: {}", got.max_nodes_spent);
    }
}

#[test]
fn large_binaries_copy_in_slices_and_keep_their_iovec_marks() {
    let vm = Vm::new();
    let payload: Vec<u8> = (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect();
    // `{bit length remainder, bit offset remainder}` of a sub binary, or a whole binary.
    for sub in [None, Some((0, 0)), Some((3, 0)), Some((0, 5)), Some((6, 3))] {
        for local in [false, true] {
            let opts = CoreTermToBinaryOpts {
                local,
                local_hash_seed: 77,
                ..Default::default()
            };
            let (mut owner, root) = heap_with(|heap| {
                let bin = alloc_binary_raw(heap, &payload);
                let bin = match sub {
                    None => bin,
                    Some((len_rem, off_rem)) => {
                        alloc_sub_bin_raw(heap, len_rem, off_rem, bin, 11, 9_000).expect("sub")
                    }
                };
                heap.alloc_tuple2(bin, RawWord::small(1))
            });
            let want = whole(&vm, &owner, root, opts, true);
            let referenced = matches!(sub, None | Some((0, 0)));
            assert_eq!(want.referenced.len(), usize::from(referenced), "{sub:?}");
            assert_eq!(want.prefix_len, if local { 6 } else { 0 });
            let got = sliced(&vm, &mut owner, root, opts, true, SMALL_SLICE);
            assert!(got.encoding.bytes == want.bytes, "{sub:?} local={local}");
            assert!(
                got.max_bytes_spent <= 64,
                "{sub:?}: {}",
                got.max_bytes_spent
            );
            for (mark, want) in got.encoding.referenced.iter().zip(&want.referenced) {
                assert_eq!((mark.start, mark.len), (want.start, want.len));
                // The relocated source still names the payload.
                let bytes = whole(&vm, &owner, mark.source, Default::default(), false).bytes;
                assert!(bytes[6..] == got.encoding.bytes[mark.start..][..mark.len]);
            }

            // The payload is the one the sub binary names, bit for bit.
            if let Some((len_rem, off_rem)) = sub
                && !local
            {
                let bits = 9_000 * 8 + usize::from(len_rem);
                let data = if len_rem == 0 { 8 } else { 9 };
                let at = |bytes: &[u8], bit: usize| (bytes[bit / 8] >> (7 - bit % 8)) & 1;
                let start = 11 * 8 + usize::from(off_rem);
                assert!((0..bits).all(|i| at(&want.bytes[data..], i) == at(&payload, start + i)));
            }
        }
    }
}

/// A sub binary: `(length remainder, offset remainder, byte offset, byte length)`.
type Window = (u8, u8, usize, usize);

/// `payload`, or `window` of it, as the loader lays out a literal, in an area about to
/// be released.
fn literal_binary(payload: &[u8], window: Option<Window>) -> (ActiveLiteralArea, RawWord) {
    let mut words = vec![RawWord::heap_bin_header(payload.len())];
    words.extend(payload.chunks(8).map(|chunk| {
        let mut word = [0; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        RawWord(u64::from_le_bytes(word))
    }));
    let mut root = 0;
    if let Some((len_rem, off_rem, offset, len)) = window {
        root = words.len();
        words.extend([
            RawWord::sub_bin_header(len_rem, off_rem),
            RawWord::direct(TAG_BOXED, SPACE_LITERAL, 0),
            RawWord(offset as u64),
            RawWord(len as u64),
        ]);
    }
    let pool = LiteralPool::new();
    let block = pool.insert(words.len(), [].into(), |base, dst| {
        dst.copy_from_slice(&words);
        shift_literal_block(dst, base);
    });
    pool.retire(block.base);
    assert!(pool.switch_area());
    let area = pool.active_area().expect("area");
    let root = RawWord::direct(TAG_BOXED, SPACE_LITERAL, area.start + root);
    (area, root)
}

#[test]
fn large_literal_binaries_copy_within_the_byte_budget_and_survive_their_release() {
    const MAX_BYTES: usize = 256;
    let vm = Vm::new();
    let payload = noise(100_003);
    let windows = [
        None,
        Some((0, 0, 11, 90_000)),
        // A bitstring literal.
        Some((3, 0, 0, 100_002)),
        Some((0, 5, 11, 90_000)),
        // Up to the payload's last bit.
        Some((6, 2, 13, 99_989)),
    ];
    for window in windows {
        let (owner, root) = heap_with(|heap| {
            let bin = alloc_binary_raw(heap, &payload);
            window.map_or(bin, |(len_rem, off_rem, offset, len)| {
                alloc_sub_bin_raw(heap, len_rem, off_rem, bin, offset, len).expect("sub")
            })
        });
        let want = whole(&vm, &owner, root, Default::default(), true);

        // Released before the given slice; 0 is never.
        for release_at in [0, 1, 7] {
            let (area, root) = literal_binary(&payload, window);
            let mut owner = RegionOwner::with_literals(64, 0, area.snapshot.clone());
            let mut enc = CoreTermEncoder::new(root, Default::default(), true).expect("options");
            let mut slices = 0;
            loop {
                if slices > 0 && slices == release_at {
                    let mut roots = Vec::new();
                    enc.visit_roots(&mut |word| roots.push(*word));
                    assert!(roots.contains(&root), "the copy is parked on the literal");
                    owner.copy_literal_area(&mut roots, &area, area.len());
                    owner.set_literals(LiteralSnapshot::default());
                    assert!(roots.iter().all(|word| word.ptr_space() == SPACE_OLD));
                    let mut moved = roots.into_iter();
                    enc.visit_roots(&mut |word| *word = moved.next().expect("root"));
                }
                let (step, bytes, _) = owner
                    .with_turn_read(RawWord::nil(), |read, _| {
                        enc.step_chunk(read, vm.ctx(), None, MAX_BYTES, usize::MAX)
                    })
                    .expect("turn read")
                    .expect("encode");
                assert!(bytes <= MAX_BYTES, "{window:?}: {bytes}");
                slices += 1;
                if step == CoreEncodeStep::Done {
                    break;
                }
            }
            assert!(slices >= want.bytes.len() / MAX_BYTES, "{slices}");
            let got = enc.finish().expect("finish");
            assert!(got.bytes == want.bytes, "{window:?}, {release_at}");
            let marks = |encoding: &CoreIovecEncoding| -> Vec<_> {
                let marks = encoding.referenced.iter();
                marks.map(|mark| (mark.start, mark.len)).collect()
            };
            assert_eq!(marks(&got), marks(&want), "{window:?}");
        }
    }
}

/// `#{[0, 0, ..., I] => I}`: keys that differ only in their last element.
fn common_prefix_map(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    keys: i64,
    prefix: usize,
) -> RawWord {
    let pairs: Vec<_> = (0..keys)
        .map(|i| {
            // Insertion order is not key order.
            let i = (i * 7_919) % keys;
            let last = heap.alloc_cons(RawWord::small(i), RawWord::nil());
            let key = (0..prefix).fold(last, |tail, _| heap.alloc_cons(RawWord::small(0), tail));
            (key, RawWord::small(i))
        })
        .collect();
    alloc_hamt_from_pairs(heap, Some(atoms), &pairs)
}

#[test]
fn a_large_map_collects_and_sorts_in_slices() {
    let vm = Vm::new();
    for deterministic in [false, true] {
        let opts = CoreTermToBinaryOpts {
            deterministic,
            ..Default::default()
        };
        let (mut owner, root) = heap_with(|heap| common_prefix_map(heap, &vm.atoms, 10_000, 100));
        let want = whole(&vm, &owner, root, opts, false).bytes;
        if deterministic {
            let mut by_key = vec![131, 116];
            by_key.extend(10_000u32.to_be_bytes());
            for i in 0..10_000u32 {
                let int = match u8::try_from(i) {
                    Ok(byte) => {
                        by_key.extend([107, 0, 101]);
                        by_key.extend([0; 100]);
                        by_key.push(byte);
                        vec![97, byte]
                    }
                    Err(_) => {
                        let int = [&[98], &i.to_be_bytes()[..]].concat();
                        by_key.extend([108, 0, 0, 0, 101]);
                        by_key.extend([97, 0].repeat(100));
                        by_key.extend(&int);
                        by_key.push(106);
                        int
                    }
                };
                by_key.extend(int);
            }
            assert!(want == by_key);
        }
        let got = sliced(&vm, &mut owner, root, opts, false, (32, 4, 0));
        assert!(got.encoding.bytes == want);
        assert!(got.max_nodes_spent <= 8, "{}", got.max_nodes_spent);
        // Collecting a heap this size takes a while, so these slices are bigger. The
        // collections still fall inside the sort.
        let got = sliced(&vm, &mut owner, root, opts, false, (1 << 20, 50_000, 12));
        assert!(got.encoding.bytes == want);
        if deterministic {
            assert!(
                got.slices > 100,
                "comparing 100-cell prefixes must use up slices: {}",
                got.slices
            );
        }
    }
}

#[test]
fn a_sort_survives_a_collection_at_every_pause() {
    let vm = Vm::new();
    let opts = CoreTermToBinaryOpts {
        deterministic: true,
        ..Default::default()
    };
    // Maps as keys: the comparison sorts those maps itself.
    let build = |heap: &mut HeapMut<'_>| {
        let pairs: Vec<_> = (0..40i64)
            .map(|i| {
                let inner = common_prefix_map(heap, &vm.atoms, 36, 2 + (i as usize % 3));
                let key = heap.alloc_tuple2(inner, RawWord::small((i * 11) % 40));
                (key, RawWord::small(i))
            })
            .collect();
        alloc_hamt_from_pairs(heap, Some(&vm.atoms), &pairs)
    };
    let (mut owner, root) = heap_with(build);
    let want = whole(&vm, &owner, root, opts, false).bytes;
    let got = sliced(&vm, &mut owner, root, opts, false, (4096, 97, usize::MAX));
    assert!(got.slices > 100, "{}", got.slices);
    assert!(got.moving_gcs > 100, "{}", got.moving_gcs);
    assert!(got.encoding.bytes == want);
}

#[test]
fn long_binary_keys_compare_within_the_byte_budget() {
    let vm = Vm::new();
    let opts = CoreTermToBinaryOpts {
        deterministic: true,
        ..Default::default()
    };
    // One byte, and one bit, past a shared 100,000-byte prefix.
    for shift in [0, 3] {
        let (mut owner, root) = heap_with(|heap| {
            let pairs: Vec<_> = (0..4u8)
                .map(|i| {
                    let mut key = vec![7; 100_000];
                    key.extend([3 - i, 0]);
                    let bin = alloc_binary_raw(heap, &key);
                    let key = alloc_sub_bin_raw(heap, 0, shift, bin, 0, 100_001).expect("sub");
                    (key, RawWord::small(i64::from(i)))
                })
                .collect();
            alloc_hamt_from_pairs(heap, Some(&vm.atoms), &pairs)
        });
        let want = whole(&vm, &owner, root, opts, false).bytes;
        assert_eq!(want[want.len() - 2..], [97, 0], "the greatest key is last");
        // What one reduction buys.
        let got = sliced(&vm, &mut owner, root, opts, false, (256, 64, 48));
        assert!(got.encoding.bytes == want);
        assert!(got.max_bytes_spent <= 256 + 64, "{}", got.max_bytes_spent);
        // Sorting four keys takes at least four comparisons; then the keys are written.
        assert!(got.bytes_spent >= 8 * 100_000, "{}", got.bytes_spent);
        assert!(got.slices >= 8 * 100_000 / 256, "{}", got.slices);
    }
}

/// Bytes zlib cannot shrink.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect()
}

#[test]
fn hashing_and_compression_are_billed_by_input_and_finish_before_done() {
    let vm = Vm::new();
    for level in [1, 6, 9] {
        for local in [false, true] {
            let opts = CoreTermToBinaryOpts {
                compressed: Some(level),
                local,
                local_hash_seed: 77,
                ..Default::default()
            };
            let body = 200_000usize;

            // Shrinks to almost nothing: zlib takes whole chunks without output.
            let (mut owner, root) = heap_with(|heap| alloc_binary_raw(heap, &vec![0; body]));
            let want = whole(&vm, &owner, root, opts, true);
            assert_eq!(want.bytes[1], TAG_COMPRESSED);
            assert_eq!((want.referenced.len(), want.prefix_len), (0, 0));
            let got = sliced(&vm, &mut owner, root, opts, true, SMALL_SLICE);
            assert!(
                got.encoding.bytes == want.bytes,
                "level {level}: slicing must not show in the bytes"
            );
            let passes = if local { 3 } else { 2 };
            assert!(
                got.bytes_spent >= passes * body,
                "copying, hashing and compressing each cost their input: {}",
                got.bytes_spent
            );
            assert!(got.max_bytes_spent <= 4096 + 64, "{}", got.max_bytes_spent);
            let (slab, used) = binary_to_term_to_detached_with_opts(
                &whole(&vm, &owner, RawWord::small(5), opts, false).bytes,
                vm.ctx(),
                CoreBinaryToTermOpts {
                    local_hash_seed: Some(77),
                    ..Default::default()
                },
            )
            .expect("a term too short to compress decodes");
            assert_eq!(slab.root, RawWord::small(5));
            assert!(used > 0);

            // Does not shrink: the plain encoding stays, with its marks and prefix.
            let (mut owner, root) = heap_with(|heap| alloc_binary_raw(heap, &noise(body)));
            let plain = CoreTermToBinaryOpts {
                compressed: None,
                ..opts
            };
            let want = whole(&vm, &owner, root, plain, true);
            let got = sliced(&vm, &mut owner, root, opts, true, SMALL_SLICE);
            assert!(got.encoding.bytes == want.bytes, "level {level}");
            assert_eq!(got.encoding.bytes[1] == TAG_LOCAL_EXT, local);
            assert_eq!(got.encoding.prefix_len, if local { 6 } else { 0 });
            assert_eq!(got.encoding.referenced.len(), 1);
            let mark = got.encoding.referenced[0];
            let source = whole(&vm, &owner, mark.source, Default::default(), false).bytes;
            assert!(
                source[6..] == noise(body),
                "the mark's source was relocated"
            );
        }
    }
}

#[test]
fn an_error_is_final_and_releases_every_root() {
    let vm = Vm::new();
    let unknown = RawWord::atom(u32::MAX >> 4);
    let (owner, root) = heap_with(|heap| {
        let bin = alloc_binary_raw(heap, &[1; 500]);
        let tail = heap.alloc_cons(unknown, RawWord::nil());
        let tail = heap.alloc_cons(bin, tail);
        list(heap, 0..20, tail)
    });
    let mut enc = CoreTermEncoder::new(root, CoreTermToBinaryOpts::default(), true).expect("opts");
    let mut step = |max_nodes| {
        owner
            .with_turn_read(root, |read, _| {
                enc.step_chunk(read, vm.ctx(), None, usize::MAX, max_nodes)
            })
            .expect("turn read")
    };
    assert!(matches!(step(10), Ok((CoreEncodeStep::Paused, ..))));
    let err = step(usize::MAX).expect_err("unknown atom");
    assert!(matches!(err, CoreEtfErr::UnknownAtom(_)), "{err:?}");
    assert_eq!(step(usize::MAX), Err(err));
    assert_eq!(enc.finish().err(), Some(err));
    enc.visit_roots(&mut |word| panic!("a failed encoder holds {word:?}"));
}

#[test]
fn finish_hands_out_one_encoding() {
    let vm = Vm::new();
    let (owner, root) = heap_with(|heap| list(heap, 0..20, RawWord::small(1)));
    let mut enc = CoreTermEncoder::new(root, CoreTermToBinaryOpts::default(), false).expect("opts");
    assert_eq!(enc.finish().err(), Some(CoreEtfErr::BadArg));
    let step = |enc: &mut CoreTermEncoder| {
        owner
            .with_turn_read(root, |read, _| {
                enc.step_chunk(read, vm.ctx(), None, usize::MAX, usize::MAX)
            })
            .expect("turn read")
    };
    assert!(matches!(step(&mut enc), Ok((CoreEncodeStep::Done, ..))));
    assert_eq!(step(&mut enc), Ok((CoreEncodeStep::Done, 0, 0)));
    assert!(enc.finish().is_ok());
    assert_eq!(enc.finish().err(), Some(CoreEtfErr::BadArg));
    assert_eq!(step(&mut enc), Err(CoreEtfErr::BadArg));
}
