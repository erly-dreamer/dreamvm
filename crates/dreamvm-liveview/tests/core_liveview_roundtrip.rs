//! End-to-end Next-Gen (`CoreBifRegistration` + `CorePayload`) round-trip tests
//! for `dreamvm-liveview`:
//! - Compile-time lexical atom key sorting (`#[derive(Assigns)]` with unsorted fields),
//! - 1-slot `FlatMapFieldCache` (`HDR_KEY_TUPLE`) inline cache + `> 32`-key `HDR_HAMT_NODE`
//!   fallback for both atom-keyed assigns and binary-keyed client payloads,
//! - Full signed `i64` range (`i64::MIN..=i64::MAX`, covering `TAG_SMALL` and `HDR_BIGNUM`),
//! - Minimal diff emission on `handle_event` & `handle_info`,
//! - `EventOutcome::NoReply` (`nil`), `EventOutcome::Reply`, and `ctx.push_event(...)`,
//! - HTML-escaped `render_dynamics` with `__changed__` tracking (`nil`, map, invalid list).

#![forbid(unsafe_code)]

use dreamvm_liveview::lookup_core_liveview_bif;
use dreamvm_liveview::prelude::*;
use dreamvm_native::__private::core_bif::{
    BifCtx, BifErr, BifVal, CoreBifEnv, CoreBifFn, RegionOwnerBifExt,
};
use dreamvm_native::__private::core_heap::RegionOwner;
use dreamvm_native::__private::core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_native::__private::core_heap::ets::EtsRegistry;
use dreamvm_native::__private::core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_native::__private::core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
use dreamvm_native::__private::core_heap::region::TurnRead;
use dreamvm_native::__private::core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, BrandWord, HDR_FLATMAP, HDR_KEY_TUPLE, HDR_SUBTAG_MASK,
    RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_native::core_sdk::codec::{BeamDecode, TurnByteScratch, TurnDecoder};

// Deliberately declared out of lexical order (`zebra`, `alpha`, `flag`) to prove
// `#[derive(Assigns)]` pre-sorts keys to `["alpha", "flag", "zebra"]` at compile time!
#[derive(Assigns, Clone, Debug, PartialEq, Eq)]
struct DashboardAssigns {
    zebra: i64,
    alpha: String,
    flag: bool,
}

#[derive(LiveEvent)]
enum DashboardEvent {
    Noop,
    ToggleFlag,
    #[live_event(rename = "custom-bump")]
    Bump {
        delta: i64,
    },
    RenameAndReply {
        label: String,
        code: i64,
    },
    EmptyReply,
}

struct DashboardView;

impl LiveView for DashboardView {
    const NAME: &'static str = "core_dashboard_v2";
    type Assigns = DashboardAssigns;
    type Event = DashboardEvent;
    type Info = DashboardEvent;

    fn template() -> &'static Template<DashboardAssigns> {
        heex!(
            DashboardAssigns,
            "<section><p>{@flag}</p><h1>{@alpha}</h1><span>{@zebra}</span></section>"
        )
    }

    fn mount(
        params: Payload<'_>,
        session: Payload<'_>,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<DashboardAssigns, ViewError> {
        let initial = params.get::<i64>("initial")?;
        let title = session.get::<String>("title")?;
        let flag = params.get::<bool>("flag")?;
        if ctx.connected() {
            ctx.push_event(
                "mounted",
                [
                    ("initial", Value::from(initial)),
                    ("connected", Value::from(true)),
                ],
            );
        }
        Ok(DashboardAssigns {
            zebra: initial,
            alpha: title,
            flag,
        })
    }

    fn handle_event(
        event: DashboardEvent,
        assigns: &mut DashboardAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
        match event {
            DashboardEvent::Noop => Ok(EventOutcome::NoReply),
            DashboardEvent::ToggleFlag => {
                assigns.flag = !assigns.flag;
                Ok(EventOutcome::NoReply)
            }
            DashboardEvent::Bump { delta } => {
                assigns.zebra = assigns.zebra.wrapping_add(delta);
                ctx.push_event("bumped", [("zebra", Value::from(assigns.zebra))]);
                Ok(EventOutcome::NoReply)
            }
            DashboardEvent::RenameAndReply { label, code } => {
                assigns.alpha = label;
                Ok(EventOutcome::Reply(vec![
                    ("status".to_owned(), Value::from("updated")),
                    ("code".to_owned(), Value::from(code)),
                ]))
            }
            DashboardEvent::EmptyReply => Ok(EventOutcome::Reply(Vec::new())),
        }
    }

    fn handle_info(
        info: DashboardEvent,
        assigns: &mut DashboardAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<(), ViewError> {
        if matches!(info, DashboardEvent::ToggleFlag) {
            assigns.flag = !assigns.flag;
            ctx.push_event("info_toggled", [("flag", Value::from(assigns.flag))]);
        }
        Ok(())
    }
}

register_live_view!(DashboardView);

fn invoke_core_bif<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    ets: &EtsRegistry,
    self_pid: RawWord,
    bif: CoreBifFn,
    raw_args: &[RawWord],
) -> Result<RawWord, BifErr> {
    let mut env = CoreBifEnv {
        ctx,
        self_pid,
        atoms,
        ets,
        bad_culprit: RawWord::nil(),
    };
    let vals: Vec<BifVal<'call>> = raw_args
        .iter()
        .copied()
        .map(BifVal::from_raw_unchecked_call)
        .collect();
    bif(&mut env, &vals).into_result().map(BifVal::raw)
}

fn decode_utf8_from_owner(owner: &RegionOwner, raw: RawWord) -> String {
    let read = TurnRead::new(
        [
            &owner.young[..owner.young_top],
            &owner.old[..owner.old_top],
            &owner.lit,
            &[],
        ],
        &owner.bins,
    );
    let view = read_binary(&read, BrandWord::from_raw_unchecked_brand(raw)).expect("binary");
    std::str::from_utf8(view.as_slice())
        .expect("utf8")
        .to_owned()
}

fn decode_i64_from_owner(owner: &RegionOwner, atoms: &AtomTable, raw: RawWord) -> i64 {
    let read = TurnRead::new(
        [
            &owner.young[..owner.young_top],
            &owner.old[..owner.old_top],
            &owner.lit,
            &[],
        ],
        &owner.bins,
    );
    let scratch = TurnByteScratch::new();
    let dec = TurnDecoder::new(&read, atoms, &scratch);
    i64::decode_beam(&dec, BrandWord::from_raw_unchecked_brand(raw)).expect("i64")
}

fn read_tuple_elems(owner: &RegionOwner, raw: RawWord) -> Vec<RawWord> {
    assert_eq!(raw.tag(), TAG_TUPLE);
    let read = TurnRead::new(
        [
            &owner.young[..owner.young_top],
            &owner.old[..owner.old_top],
            &owner.lit,
            &[],
        ],
        &owner.bins,
    );
    let s = read.space_slice(raw.0);
    let idx = raw.ptr_index();
    let arity = RawWord::header_payload(s[idx].0);
    s[idx + 1..idx + 1 + arity].to_vec()
}

fn read_list_elems(owner: &RegionOwner, mut cur: RawWord) -> Vec<RawWord> {
    let read = TurnRead::new(
        [
            &owner.young[..owner.young_top],
            &owner.old[..owner.old_top],
            &owner.lit,
            &[],
        ],
        &owner.bins,
    );
    let mut out = Vec::new();
    while !cur.is_nil() {
        assert_eq!(cur.tag(), TAG_CONS);
        let s = read.space_slice(cur.0);
        let idx = cur.ptr_index();
        out.push(s[idx]);
        cur = s[idx + 1];
    }
    out
}

fn read_flatmap_atom_keys_and_vals(
    owner: &RegionOwner,
    atoms: &AtomTable,
    raw: RawWord,
) -> Vec<(String, RawWord)> {
    assert_eq!(raw.tag(), TAG_BOXED);
    let read = TurnRead::new(
        [
            &owner.young[..owner.young_top],
            &owner.old[..owner.old_top],
            &owner.lit,
            &[],
        ],
        &owner.bins,
    );
    let s = read.space_slice(raw.0);
    let idx = raw.ptr_index();
    assert_eq!(s[idx].0 & HDR_SUBTAG_MASK, HDR_FLATMAP);
    let arity = RawWord::header_payload(s[idx].0);
    if arity == 0 {
        return Vec::new();
    }
    let kt = s[idx + 1];
    let ks = read.space_slice(kt.0);
    let kt_idx = kt.ptr_index();
    assert_eq!(ks[kt_idx].0 & HDR_SUBTAG_MASK, HDR_KEY_TUPLE);
    let keys = &ks[kt_idx + 1..kt_idx + 1 + arity];
    let vals = &s[idx + 2..idx + 2 + arity];
    keys.iter()
        .zip(vals.iter())
        .map(|(&k, &v)| {
            let atom_id = k.as_atom().expect("atom map key");
            let name = atoms.resolve(atom_id).expect("resolved atom");
            (name, v)
        })
        .collect()
}

#[test]
fn core_liveview_template_mount_diff_escape_and_scalar_extremes() {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 7);

    let tpl_bif = lookup_core_liveview_bif("template", 1).expect("template/1 registered");
    let mount_bif = lookup_core_liveview_bif("mount", 4).expect("mount/4 registered");
    let event_bif = lookup_core_liveview_bif("handle_event", 4).expect("handle_event/4 registered");
    let info_bif = lookup_core_liveview_bif("handle_info", 3).expect("handle_info/3 registered");
    let render_bif =
        lookup_core_liveview_bif("render_dynamics", 3).expect("render_dynamics/3 registered");

    let mut owner = RegionOwner::with_capacity(4096, 64);

    // 1. template/1 returns `{Fingerprint, [Statics...]}`.
    let tpl_raw = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            invoke_core_bif(ctx, &atoms, &ets, self_pid, tpl_bif, &[key_w]).expect("template ok")
        })
        .expect("bif ctx")
        .0;
    let tpl_elems = read_tuple_elems(&owner, tpl_raw);
    assert_eq!(tpl_elems.len(), 3);
    let statics: Vec<String> = read_list_elems(&owner, tpl_elems[0])
        .into_iter()
        .map(|w| decode_utf8_from_owner(&owner, w))
        .collect();
    assert_eq!(
        statics,
        vec![
            "<section><p>",
            "</p><h1>",
            "</h1><span>",
            "</span></section>",
        ]
    );
    assert_eq!(tpl_elems[2], RawWord::atom(ATOM_FALSE));

    // 2. Full `i64` scalar extremes round-trip through `mount/4` and `render_dynamics/3`!
    let extremes = [
        i64::MIN,
        -(1_i64 << 60) - 7,
        -1,
        0,
        1,
        (1_i64 << 60) + 9,
        i64::MAX,
    ];
    for &extreme in &extremes {
        let mut turn = RegionOwner::with_capacity(2048, 32);
        let mounted_assigns = turn
            .with_bif_ctx(|ctx| {
                let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
                let k_init = alloc_binary_raw(&mut ctx.heap, b"initial");
                let k_flag = alloc_binary_raw(&mut ctx.heap, b"flag");
                let v_init = {
                    use dreamvm_native::core_sdk::codec::{BeamEncode, BifCtxSink};
                    let mut sink = BifCtxSink::new(ctx, &atoms);
                    extreme.encode_beam(&mut sink).expect("encode extreme")
                };
                let params_w = alloc_flatmap_pairs_raw(
                    &mut ctx.heap,
                    &[(k_flag, RawWord::atom(ATOM_TRUE)), (k_init, v_init)],
                )
                .expect("params flatmap");
                let k_title = alloc_binary_raw(&mut ctx.heap, b"title");
                let v_title = alloc_binary_raw(&mut ctx.heap, b"<script>&\"'");
                let session_w =
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k_title, v_title)]).expect("session");
                invoke_core_bif(
                    ctx,
                    &atoms,
                    &ets,
                    self_pid,
                    mount_bif,
                    &[key_w, params_w, session_w, RawWord::atom(ATOM_TRUE)],
                )
                .expect("mount ok")
            })
            .expect("bif ctx")
            .0;

        let pair = read_tuple_elems(&turn, mounted_assigns);
        assert_eq!(pair.len(), 2);
        let assigns_map = pair[0];
        let pushes_list = read_list_elems(&turn, pair[1]);
        assert_eq!(
            pushes_list.len(),
            1,
            "connected mount pushes `mounted` event"
        );

        // Verify compile-time lexical key order: `["alpha", "flag", "zebra"]`!
        let kv = read_flatmap_atom_keys_and_vals(&turn, &atoms, assigns_map);
        let key_names: Vec<&str> = kv.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(key_names, vec!["alpha", "flag", "zebra"]);
        assert_eq!(decode_i64_from_owner(&turn, &atoms, kv[2].1), extreme);

        // Render all dynamic slots (`track = false`) and verify HTML escaping + exact decimal!
        let dyn_raw = turn
            .with_bif_ctx(|ctx| {
                let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
                invoke_core_bif(
                    ctx,
                    &atoms,
                    &ets,
                    self_pid,
                    render_bif,
                    &[key_w, assigns_map, RawWord::atom(ATOM_FALSE)],
                )
                .expect("render ok")
            })
            .expect("bif ctx")
            .0;
        let rendered: Vec<String> = read_list_elems(&turn, dyn_raw)
            .into_iter()
            .map(|w| decode_utf8_from_owner(&turn, w))
            .collect();
        assert_eq!(
            rendered,
            vec![
                "true".to_owned(),
                "&lt;script&gt;&amp;&quot;&#39;".to_owned(),
                extreme.to_string(),
            ]
        );
    }

    // 3. `handle_event/4`: minimal diff emission, 1-slot IC hits across turns,
    // `NoReply` (`nil`), `Reply(map)`, `EmptyReply` (`%{}`), and `handle_info/3`!
    let base_assigns = owner
        .with_bif_ctx(|ctx| {
            let k_alpha = RawWord::atom(atoms.intern("alpha"));
            let k_flag = RawWord::atom(atoms.intern("flag"));
            let k_zebra = RawWord::atom(atoms.intern("zebra"));
            let v_alpha = alloc_binary_raw(&mut ctx.heap, b"initial");
            alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[
                    (k_alpha, v_alpha),
                    (k_flag, RawWord::atom(ATOM_FALSE)),
                    (k_zebra, RawWord::small(100)),
                ],
            )
            .expect("base assigns")
        })
        .expect("bif ctx")
        .0;

    // `custom-bump` mutates ONLY `zebra` -> diff map MUST have arity 1 (`zebra => 125`)!
    let bump_out = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let ev_w = alloc_binary_raw(&mut ctx.heap, b"custom-bump");
            let k_delta = alloc_binary_raw(&mut ctx.heap, b"delta");
            let payload_w =
                alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k_delta, RawWord::small(25))])
                    .expect("payload");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                event_bif,
                &[key_w, ev_w, payload_w, base_assigns],
            )
            .expect("bump event ok")
        })
        .expect("bif ctx")
        .0;
    let bump_tup = read_tuple_elems(&owner, bump_out);
    assert_eq!(bump_tup.len(), 3);
    assert_eq!(bump_tup[0], RawWord::atom(atoms.intern("nil")));
    let diff_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, bump_tup[1]);
    assert_eq!(diff_kv.len(), 1);
    assert_eq!(diff_kv[0].0, "zebra");
    assert_eq!(diff_kv[0].1, RawWord::small(125));
    assert_eq!(read_list_elems(&owner, bump_tup[2]).len(), 1);

    // `rename_and_reply` mutates ONLY `alpha` and returns non-empty reply map!
    let reply_out = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let ev_w = alloc_binary_raw(&mut ctx.heap, b"rename_and_reply");
            let k_code = alloc_binary_raw(&mut ctx.heap, b"code");
            let k_label = alloc_binary_raw(&mut ctx.heap, b"label");
            let v_label = alloc_binary_raw(&mut ctx.heap, b"next & title");
            let payload_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[(k_code, RawWord::small(200)), (k_label, v_label)],
            )
            .expect("payload");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                event_bif,
                &[key_w, ev_w, payload_w, base_assigns],
            )
            .expect("rename_and_reply ok")
        })
        .expect("bif ctx")
        .0;
    let reply_tup = read_tuple_elems(&owner, reply_out);
    assert_eq!(
        reply_tup[0].tag(),
        TAG_CONS,
        "Reply outcome encodes to a pair list"
    );
    assert_eq!(read_list_elems(&owner, reply_tup[0]).len(), 2);
    let rename_diff = read_flatmap_atom_keys_and_vals(&owner, &atoms, reply_tup[1]);
    assert_eq!(rename_diff.len(), 1);
    assert_eq!(rename_diff[0].0, "alpha");
    assert_eq!(
        decode_utf8_from_owner(&owner, rename_diff[0].1),
        "next & title"
    );

    // `handle_info`: known `toggle_flag` mutates `flag`; unknown atom returns `{%{}, []}`!
    let info_known = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let msg_w = RawWord::atom(atoms.intern("toggle_flag"));
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                info_bif,
                &[key_w, msg_w, base_assigns],
            )
            .expect("info toggle ok")
        })
        .expect("bif ctx")
        .0;
    let info_known_tup = read_tuple_elems(&owner, info_known);
    let info_diff = read_flatmap_atom_keys_and_vals(&owner, &atoms, info_known_tup[0]);
    assert_eq!(
        info_diff,
        vec![("flag".to_owned(), RawWord::atom(ATOM_TRUE))]
    );
    assert_eq!(read_list_elems(&owner, info_known_tup[1]).len(), 1);

    let info_unknown = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let msg_w = RawWord::atom(atoms.intern("unrecognized_server_ping"));
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                info_bif,
                &[key_w, msg_w, base_assigns],
            )
            .expect("unknown info ignored cleanly")
        })
        .expect("bif ctx")
        .0;
    let info_unk_tup = read_tuple_elems(&owner, info_unknown);
    assert!(read_flatmap_atom_keys_and_vals(&owner, &atoms, info_unk_tup[0]).is_empty());
    assert!(info_unk_tup[1].is_nil());
}

#[test]
fn core_liveview_changed_tracking_and_large_hamt_socket_maps() {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 9);
    let render_bif =
        lookup_core_liveview_bif("render_dynamics", 3).expect("render_dynamics/3 registered");
    let event_bif = lookup_core_liveview_bif("handle_event", 4).expect("handle_event/4 registered");

    let mut owner = RegionOwner::with_capacity(8192, 64);
    let nil_atom = atoms.intern("nil");

    // 1. Tracked `__changed__ = #{zebra => true}` renders `[nil, nil, <<"77">>]`!
    let tracked_partial = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let chg_map = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[(
                    RawWord::atom(atoms.intern("zebra")),
                    RawWord::atom(ATOM_TRUE),
                )],
            )
            .expect("chg");
            let cached_w = alloc_binary_raw(&mut ctx.heap, b"cached");
            let assigns_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[
                    (RawWord::atom(atoms.intern("__changed__")), chg_map),
                    (RawWord::atom(atoms.intern("alpha")), cached_w),
                    (
                        RawWord::atom(atoms.intern("flag")),
                        RawWord::atom(ATOM_TRUE),
                    ),
                    (RawWord::atom(atoms.intern("zebra")), RawWord::small(77)),
                ],
            )
            .expect("assigns");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                render_bif,
                &[key_w, assigns_w, RawWord::atom(ATOM_TRUE)],
            )
            .expect("tracked render")
        })
        .expect("bif ctx")
        .0;
    let slots = read_list_elems(&owner, tracked_partial);
    assert_eq!(slots.len(), 3);
    assert_eq!(slots[0], RawWord::atom(nil_atom));
    assert_eq!(slots[1], RawWord::atom(nil_atom));
    assert_eq!(decode_utf8_from_owner(&owner, slots[2]), "77");

    // 2. Invalid `__changed__ = []` must fail with `BifErr::BadArg`!
    let bad_changed = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let cached_w = alloc_binary_raw(&mut ctx.heap, b"cached");
            let assigns_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[
                    (RawWord::atom(atoms.intern("__changed__")), RawWord::nil()),
                    (RawWord::atom(atoms.intern("alpha")), cached_w),
                    (
                        RawWord::atom(atoms.intern("flag")),
                        RawWord::atom(ATOM_TRUE),
                    ),
                    (RawWord::atom(atoms.intern("zebra")), RawWord::small(77)),
                ],
            )
            .expect("assigns");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                render_bif,
                &[key_w, assigns_w, RawWord::atom(ATOM_TRUE)],
            )
        })
        .expect("bif ctx")
        .0;
    assert_eq!(bad_changed.unwrap_err(), BifErr::BadArg);

    // 3. `> 32`-key `HDR_HAMT_NODE` socket assigns AND `> 32`-key `HDR_HAMT_NODE` binary
    // client event payload both decode with zero allocation and emit exact diff!
    let hamt_event_res = owner
        .with_bif_ctx(|ctx| {
            let mut socket_hamt = alloc_empty_hamt_raw(&mut ctx.heap);
            for i in 0..40 {
                let extra_k = RawWord::atom(atoms.intern(&format!("socket_extra_{i}")));
                socket_hamt =
                    hamt_insert_raw(&mut ctx.heap, socket_hamt, extra_k, RawWord::small(i))
                        .expect("hamt insert");
            }
            let v_alpha = alloc_binary_raw(&mut ctx.heap, b"hamt_view");
            socket_hamt = hamt_insert_raw(
                &mut ctx.heap,
                socket_hamt,
                RawWord::atom(atoms.intern("alpha")),
                v_alpha,
            )
            .expect("insert alpha");
            socket_hamt = hamt_insert_raw(
                &mut ctx.heap,
                socket_hamt,
                RawWord::atom(atoms.intern("flag")),
                RawWord::atom(ATOM_FALSE),
            )
            .expect("insert flag");
            socket_hamt = hamt_insert_raw(
                &mut ctx.heap,
                socket_hamt,
                RawWord::atom(atoms.intern("zebra")),
                RawWord::small(500),
            )
            .expect("insert zebra");

            let mut payload_hamt = alloc_empty_hamt_raw(&mut ctx.heap);
            for i in 0..40 {
                let bk = alloc_binary_raw(&mut ctx.heap, format!("noise_{i}").as_bytes());
                payload_hamt = hamt_insert_raw(&mut ctx.heap, payload_hamt, bk, RawWord::small(i))
                    .expect("insert noise");
            }
            let delta_k = alloc_binary_raw(&mut ctx.heap, b"delta");
            payload_hamt =
                hamt_insert_raw(&mut ctx.heap, payload_hamt, delta_k, RawWord::small(55))
                    .expect("insert delta");

            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let ev_w = alloc_binary_raw(&mut ctx.heap, b"custom-bump");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                event_bif,
                &[key_w, ev_w, payload_hamt, socket_hamt],
            )
            .expect("hamt event ok")
        })
        .expect("bif ctx")
        .0;
    let hamt_tup = read_tuple_elems(&owner, hamt_event_res);
    let hamt_diff = read_flatmap_atom_keys_and_vals(&owner, &atoms, hamt_tup[1]);
    assert_eq!(hamt_diff, vec![("zebra".to_owned(), RawWord::small(555))]);
}
