//! `LOCAL_EXT` (`121`) wrappers anywhere in a term, against the pinned OTP, and what ties a
//! prepared term to the node and atom table it was checked for.

use std::process::{Command, Stdio};

use dreamvm_core_heap::etf_wire::{
    DecodeSlice, DetachedEtfSlab, EtfContext, EtfDecodeCursor, EtfDecodeErr, EtfDecodeOpts,
    VmIdentity, decode_etf_body_slice_to_detached, decode_etf_v131_to_detached,
};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_etf::core_wire::{
    CoreBinaryToTermOpts, CoreEtfErr, CoreTermToBinaryOpts, PreparedBinaryToTerm,
    decode_prepared_to_detached, decode_prepared_to_heap, local_hash_seed, prepare_binary_to_term,
    term_to_binary, term_to_binary_with_opts,
};
use dreamvm_test_toolchain::OtpInstallation;

struct Vm {
    atoms: AtomTable,
    nodes: NodeIdentityTable,
    local_id: VmIdentity,
    seed: u32,
}

impl Vm {
    fn new(creation: u32) -> Self {
        let atoms = AtomTable::with_bootstrap();
        let local_id = VmIdentity::new(&atoms, "dream_lext@localhost", creation);
        Self {
            atoms,
            nodes: NodeIdentityTable::new(),
            local_id,
            seed: local_hash_seed(creation),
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

    fn opts(&self) -> CoreBinaryToTermOpts {
        CoreBinaryToTermOpts {
            local_hash_seed: Some(self.seed),
            ..Default::default()
        }
    }

    /// `term_to_binary(Term, [local])` without its version byte: `121, Hash, Body`.
    fn local_ext(&self, term: RawWord) -> Vec<u8> {
        let opts = CoreTermToBinaryOpts {
            local: true,
            local_hash_seed: self.seed,
            ..Default::default()
        };
        let slab = DetachedEtfSlab::new();
        term_to_binary_with_opts(&slab.as_turn_read(), term, self.ctx(), opts)
            .expect("encode")
            .split_off(1)
    }
}

/// `body` decoded a unit at a time, as `yielding_b2t` drives a prepared term.
fn decode_sliced(
    vm: &Vm,
    body: &[u8],
    opts: EtfDecodeOpts,
) -> Result<DetachedEtfSlab, EtfDecodeErr> {
    let mut cursor = EtfDecodeCursor::default();
    let mut slab = DetachedEtfSlab::new();
    loop {
        let limit = cursor.units() + 1;
        let slice = decode_etf_body_slice_to_detached(
            body,
            &mut cursor,
            &mut slab,
            vm.ctx(),
            opts,
            None,
            None,
            limit,
        )?;
        if let DecodeSlice::Done { .. } = slice {
            return Ok(slab);
        }
    }
}

/// The decoded term as plain ETF, which every decode path must agree on.
fn decode_every_way(vm: &Vm, body: &[u8]) -> Option<Vec<u8>> {
    let bytes = [&[131], body].concat();
    let prepared = match prepare_binary_to_term(&bytes, &vm.atoms, vm.opts()) {
        Ok(prepared) => prepared,
        Err(err) => {
            assert_eq!(err, CoreEtfErr::BadArg);
            return None;
        }
    };
    let encode = |slab: &DetachedEtfSlab| {
        term_to_binary(&slab.as_turn_read(), slab.root, vm.ctx()).expect("encode")
    };
    let detached = decode_prepared_to_detached(&prepared, vm.ctx(), Some(vm.seed), false, None)
        .map(|(slab, used)| {
            assert_eq!(used, bytes.len());
            encode(&slab)
        });

    let mut owner = RegionOwner::with_capacity(4096, 64);
    let (on_heap, _) = owner
        .with_heap_mut(|heap| {
            let (decoded, _) = decode_prepared_to_heap(
                &prepared,
                heap,
                vm.ctx(),
                Some(vm.seed),
                false,
                None,
                None,
            )?;
            assert_eq!(decoded.bytes_consumed, bytes.len());
            Ok(term_to_binary(&*heap, decoded.root, vm.ctx()).expect("encode"))
        })
        .expect("heap");
    assert_eq!(on_heap, detached);

    let body = prepared
        .validated_body_for_decode(&vm.atoms, Some(vm.seed), false)
        .expect("same node");
    let sliced = decode_sliced(vm, body, prepared.opts())
        .map(|slab| encode(&slab))
        .map_err(CoreEtfErr::from);
    assert_eq!(sliced, detached);
    // The walk checks hashes and nodes; the decode, what else an identity holds.
    assert!(matches!(detached, Ok(_) | Err(CoreEtfErr::BadArg)));
    detached.ok()
}

/// Every case as an Erlang expression over `L` (a wrapped pid), `P` (that pid, its node
/// `NIL`), `I` (a wrapped 42) and `B` (a wrapper whose hash is wrong for what follows).
const OTP_CASES: &[(&str, &str)] = &[
    ("wrapped, then plain", "<<104,2,L/binary,97,99>>"),
    ("bad, then good", "<<104,2,B/binary,P/binary,L/binary>>"),
    ("good, then bad", "<<104,2,L/binary,B/binary,P/binary>>"),
    (
        "NIL node before the first wrapper",
        "<<104,2,P/binary,I/binary>>",
    ),
    (
        "NIL node after a finished wrapper",
        "<<104,2,I/binary,P/binary>>",
    ),
    ("wrapper around a wrapper", "<<B/binary,L/binary>>"),
    (
        "inner wrapper replaces the outer",
        "<<B/binary,104,2,I/binary,97,99>>",
    ),
    (
        "outer is gone after the inner ends",
        "<<B/binary,104,2,I/binary,P/binary>>",
    ),
    (
        "NIL node while the outer is pending",
        "<<B/binary,104,2,P/binary,I/binary>>",
    ),
    (
        "bad wrapper with no inner one",
        "<<B/binary,104,1,P/binary>>",
    ),
    ("wrapped list tail", "<<108,1:32,97,1,I/binary>>"),
    (
        "wrapped map key and value",
        "<<116,1:32,I/binary,L/binary>>",
    ),
    (
        "100 wrapped siblings",
        "<<104,100,(binary:copy(I,100))/binary>>",
    ),
    ("wrapper without a term", "<<104,1,B/binary>>"),
    (
        "any creation after a NIL node",
        "<<B/binary,104,2,(binary:part(P,0,byte_size(P)-4))/binary,7:32,I/binary>>",
    ),
    (
        "NIL node in REFERENCE_EXT",
        "<<B/binary,104,2,101,106,5:32,0,I/binary>>",
    ),
    (
        "PID_EXT with creation 3",
        "<<B/binary,104,2,103,106,5:32,0:32,3,I/binary>>",
    ),
    (
        "PID_EXT with creation 4",
        "<<B/binary,104,2,103,106,5:32,0:32,4,I/binary>>",
    ),
    (
        "PORT_EXT with creation 3",
        "<<B/binary,104,2,102,106,5:32,3,I/binary>>",
    ),
    (
        "PORT_EXT with creation 4",
        "<<B/binary,104,2,102,106,5:32,4,I/binary>>",
    ),
    (
        "REFERENCE_EXT with creation 4",
        "<<B/binary,104,2,101,106,5:32,4,I/binary>>",
    ),
    (
        "NEW_REFERENCE_EXT with creation 3",
        "<<B/binary,104,2,114,1:16,106,3,5:32,I/binary>>",
    ),
    (
        "NEW_REFERENCE_EXT with creation 4",
        "<<B/binary,104,2,114,1:16,106,4,5:32,I/binary>>",
    ),
    (
        "NEW_PORT_EXT with creation 4",
        "<<B/binary,104,2,89,106,5:32,4:32,I/binary>>",
    ),
    (
        "V4_PORT_EXT with creation 4",
        "<<B/binary,104,2,120,106,5:64,4:32,I/binary>>",
    ),
    (
        "NEWER_REFERENCE_EXT with creation 4",
        "<<B/binary,104,2,90,1:16,106,4:32,5:32,I/binary>>",
    ),
    (
        "PID_EXT of a named node with creation 4",
        "<<104,2,103,119,3,\"a@b\",5:32,0:32,4,I/binary>>",
    ),
];

fn dream_cases(vm: &Vm) -> Vec<Vec<u8>> {
    let l = vm.local_ext(RawWord::local_pid(0, 1, 5));
    let p = l[5..].to_vec();
    let i = vm.local_ext(RawWord::small(42));
    let b = vec![121, 1, 2, 3, 4];
    let cat = |parts: &[&[u8]]| parts.concat();
    vec![
        cat(&[&[104, 2], &l, &[97, 99]]),
        cat(&[&[104, 2], &b, &p, &l]),
        cat(&[&[104, 2], &l, &b, &p]),
        cat(&[&[104, 2], &p, &i]),
        cat(&[&[104, 2], &i, &p]),
        cat(&[&b, &l]),
        cat(&[&b, &[104, 2], &i, &[97, 99]]),
        cat(&[&b, &[104, 2], &i, &p]),
        cat(&[&b, &[104, 2], &p, &i]),
        cat(&[&b, &[104, 1], &p]),
        cat(&[&[108, 0, 0, 0, 1, 97, 1], &i]),
        cat(&[&[116, 0, 0, 0, 1], &i, &l]),
        cat(&[&[104, 100], &i.repeat(100)]),
        cat(&[&[104, 1], &b]),
        cat(&[&b, &[104, 2], &p[..p.len() - 4], &[0, 0, 0, 7], &i]),
        cat(&[&b, &[104, 2, 101, 106, 0, 0, 0, 5, 0], &i]),
        cat(&[&b, &[104, 2, 103, 106, 0, 0, 0, 5, 0, 0, 0, 0, 3], &i]),
        cat(&[&b, &[104, 2, 103, 106, 0, 0, 0, 5, 0, 0, 0, 0, 4], &i]),
        cat(&[&b, &[104, 2, 102, 106, 0, 0, 0, 5, 3], &i]),
        cat(&[&b, &[104, 2, 102, 106, 0, 0, 0, 5, 4], &i]),
        cat(&[&b, &[104, 2, 101, 106, 0, 0, 0, 5, 4], &i]),
        cat(&[&b, &[104, 2, 114, 0, 1, 106, 3, 0, 0, 0, 5], &i]),
        cat(&[&b, &[104, 2, 114, 0, 1, 106, 4, 0, 0, 0, 5], &i]),
        cat(&[&b, &[104, 2, 89, 106, 0, 0, 0, 5, 0, 0, 0, 4], &i]),
        cat(&[
            &b,
            &[104, 2, 120, 106, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 4],
            &i,
        ]),
        cat(&[&b, &[104, 2, 90, 0, 1, 106, 0, 0, 0, 4, 0, 0, 0, 5], &i]),
        cat(&[
            &[104, 2, 103, 119, 3],
            b"a@b",
            &[0, 0, 0, 5, 0, 0, 0, 0, 4],
            &i,
        ]),
    ]
}

/// Whether each case decodes, recorded from OTP 29.1.2 and checked against it below.
const DECODES: &[bool] = &[
    true, false, false, false, false, true, true, false, true, false, true, true, true, false,
    true, true, true, false, true, false, false, true, false, true, true, true, false,
];

#[test]
fn otp_differential_local_ext_anywhere_in_a_term() {
    let vm = Vm::new(3);
    let cases = dream_cases(&vm);
    assert_eq!(
        (cases.len(), DECODES.len()),
        (OTP_CASES.len(), OTP_CASES.len())
    );
    let mut decoded = Vec::new();
    for (((name, _), body), &decodes) in OTP_CASES.iter().zip(&cases).zip(DECODES) {
        let term = decode_every_way(&vm, body);
        assert_eq!(term.is_some(), decodes, "{name}");
        decoded.push(term);
    }
    // A `NIL` node is this node's, whatever wrapper or creation it came with.
    assert_eq!(decoded[8], decoded[14]);

    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(err) if err.is_absent() => return,
        Err(err) => panic!("invalid OTP installation: {err}"),
    };
    otp.require_canonical_beam().expect("canonical BEAM");
    let exprs: Vec<&str> = OTP_CASES.iter().map(|(_, expr)| *expr).collect();
    let script = format!(
        "<<131,L/binary>> = term_to_binary(self(), [local]), <<_:5/binary,P/binary>> = L, \
         <<131,I/binary>> = term_to_binary(42, [local]), B = <<121,1,2,3,4>>, \
         [io:put_chars(try binary_to_term(<<131,C/binary>>) of _ -> \"1\" \
          catch error:badarg -> \"0\" end) || C <- [{}]], halt().",
        exprs.join(",")
    );
    let out = Command::new(otp.executable("erl").expect("erl"))
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args(["-noshell", "-eval", &script])
        .output()
        .expect("run erl");
    let verdicts = String::from_utf8_lossy(&out.stdout);
    let want: String = DECODES
        .iter()
        .map(|&ok| if ok { '1' } else { '0' })
        .collect();
    assert_eq!(
        verdicts,
        want,
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_direct_decode_knows_nil_nodes_from_the_first_wrapper_on() {
    // `etf_wire` alone, as a decode pass after the wrappers were checked: OTP's `dec_term`
    // sets its flag at the first wrapper and never clears it.
    let vm = Vm::new(3);
    let l = vm.local_ext(RawWord::local_pid(0, 1, 5));
    let i = vm.local_ext(RawWord::small(42));
    let local = EtfDecodeOpts {
        local: true,
        ..Default::default()
    };
    let decode = |body: &[u8], opts| {
        let bytes = [&[131], body].concat();
        let whole =
            decode_etf_v131_to_detached(&bytes, &vm.atoms, &vm.nodes, &vm.local_id, None, opts);
        let sliced = decode_sliced(&vm, body, opts);
        match (whole, sliced) {
            (Ok((whole, _)), Ok(sliced)) => {
                assert_eq!(whole.words, sliced.words);
                Ok(())
            }
            (Err(whole), Err(sliced)) => {
                assert_eq!(whole, sliced);
                Err(whole)
            }
            _ => panic!("slicing changed the outcome"),
        }
    };
    let before = [&[104, 2], &l[5..], &i].concat();
    let after = [&[104, 2], &i[..], &l[5..]].concat();
    assert_eq!(decode(&before, local), Err(EtfDecodeErr::BadArg));
    assert_eq!(decode(&after, local), Ok(()));
    assert_eq!(
        decode(&after, EtfDecodeOpts::default()),
        Err(EtfDecodeErr::UnsupportedTag(121))
    );

    // The nesting cap counts open wrappers, not finished ones.
    let siblings = [&[104, 100], &i.repeat(100)[..]].concat();
    assert_eq!(decode(&siblings, local), Ok(()));
    let nested = |wrappers: usize| [&i[..5].repeat(wrappers)[..], &[97, 42]].concat();
    assert_eq!(decode(&nested(64), local), Ok(()));
    assert_eq!(decode(&nested(65), local), Err(EtfDecodeErr::BadArg));
}

#[test]
fn a_prepared_term_decodes_only_where_its_checks_hold() {
    let vm = Vm::new(3);
    let other = Vm::new(4);
    let refused = |prepared: &PreparedBinaryToTerm<'_>, vm: &Vm, seed: Option<u32>| {
        let body = prepared.validated_body_for_decode(&vm.atoms, seed, false);
        let detached = decode_prepared_to_detached(prepared, vm.ctx(), seed, false, None);
        let mut owner = RegionOwner::with_capacity(64, 64);
        let (heap, _) = owner
            .with_heap_mut(|heap| {
                let top = heap.young_top;
                let res =
                    decode_prepared_to_heap(prepared, heap, vm.ctx(), seed, false, None, None);
                assert!(res.is_ok() || heap.young_top == top);
                res.err()
            })
            .expect("heap");
        assert_eq!(body.err(), heap);
        assert_eq!(detached.err(), heap);
        assert!(matches!(heap, None | Some(CoreEtfErr::BadArg)));
        heap.is_some()
    };

    // `safe` looked the atoms up in one table.
    let plain = [131, 104, 2, 119, 2, b'o', b'k', 97, 1];
    let safe = CoreBinaryToTermOpts {
        safe: true,
        ..vm.opts()
    };
    let prepared = prepare_binary_to_term(&plain, &vm.atoms, safe)
        .expect("known atom")
        .into_owned();
    assert_eq!(prepared.safe_atom_table_id(), Some(vm.atoms.table_id()));
    assert_eq!(prepared.local_seed_bound(), None);
    assert!(!refused(&prepared, &vm, Some(vm.seed)));
    assert!(!refused(&prepared, &vm, None), "no wrapper, no seed needed");
    assert!(refused(&prepared, &other, Some(other.seed)));
    let trusted = prepare_binary_to_term(&plain, &vm.atoms, vm.opts()).expect("prepare");
    assert!(!refused(&trusted, &other, Some(other.seed)));

    // `LOCAL_EXT` hashes matched one incarnation's seed.
    let wrapped = [&[131], &vm.local_ext(RawWord::local_pid(0, 1, 5))[..]].concat();
    let prepared = prepare_binary_to_term(&wrapped, &vm.atoms, vm.opts())
        .expect("own wrapper")
        .into_owned();
    assert_eq!(prepared.local_seed_bound(), Some(vm.seed));
    assert!(!refused(&prepared, &vm, Some(vm.seed)));
    assert!(refused(&prepared, &vm, Some(other.seed)));
    assert!(refused(&prepared, &vm, None));
}

#[test]
fn preparing_refuses_an_empty_body_and_a_wrapper_without_a_seed() {
    let vm = Vm::new(3);
    let wrapped = [&[131], &vm.local_ext(RawWord::small(42))[..]].concat();
    let refused = |bytes: &[u8], opts| prepare_binary_to_term(bytes, &vm.atoms, opts).err();
    for opts in [CoreBinaryToTermOpts::default(), vm.opts()] {
        assert_eq!(refused(&[131], opts), Some(CoreEtfErr::BadArg));
    }
    assert_eq!(
        refused(&wrapped, CoreBinaryToTermOpts::default()),
        Some(CoreEtfErr::BadArg)
    );
    assert_eq!(refused(&wrapped, vm.opts()), None);
}

#[test]
fn used_counts_the_wrappers() {
    let vm = Vm::new(3);
    let wrapper = vm.local_ext(RawWord::small(42));
    let bytes = [&[131], &wrapper[..], &[9, 9, 9]].concat();
    let opts = CoreBinaryToTermOpts {
        used: true,
        ..vm.opts()
    };
    let prepared = prepare_binary_to_term(&bytes, &vm.atoms, opts).expect("prepare");
    let (slab, used) = decode_prepared_to_detached(&prepared, vm.ctx(), Some(vm.seed), true, None)
        .expect("decode");
    assert_eq!(used, 1 + wrapper.len());
    assert_eq!(
        slab.words[slab.root.ptr_index() + 1..][..2],
        [RawWord::small(42), RawWord::small(used as i64)]
    );
}
