//! End-to-end Wave-6 (`CoreBifRegistration` + `TurnRead` + `OverflowScratch`)
//! round-trip tests for `dreamvm-liveview`:
//! - Canonical runtime `AtomIndex` map key ordering (`#[derive(Assigns)]` with unsorted fields),
//! - `> 32`-key `HDR_HAMT_NODE` fallback for both atom-keyed assigns and binary-keyed client payloads,
//! - Full signed `i64` range (`i64::MIN..=i64::MAX`, covering `TAG_SMALL` and `HDR_BIG_INT`),
//! - `ViewAction::Ready` (`:ready` 5-tuple), `EventOutcome::NoReply` (`nil`), `EventOutcome::Reply`,
//!   and `ViewEffects::push_event(...)`,
//! - HTML-escaped `render_dynamics` with `__changed__` tracking (`nil`, map, invalid list),
//! - Direct `TAG_OVERFLOW` spilled inputs across `mount/5`, `handle_event/4`, and `render_dynamics/3`.

#![forbid(unsafe_code)]

use dreamvm_liveview::lookup_core_liveview_bif;
use dreamvm_liveview::prelude::*;
use dreamvm_native::__private::TurnByteScratch;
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
    ATOM_FALSE, ATOM_TRUE, AtomTable, BrandWord, HDR_FLATMAP, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
    TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_native::codec::{Decode, TurnDecoder};

// Deliberately declared out of lexical order (`zebra`, `alpha`, `flag`).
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
    type Host = NoHost;

    fn template() -> &'static Template<DashboardAssigns> {
        heex!(
            DashboardAssigns,
            "<section><p>{@flag}</p><h1>{@alpha}</h1><span>{@zebra}</span></section>"
        )
    }

    fn mount(
        params: Payload<'_>,
        session: Payload<'_>,
        _connect: Payload<'_>,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let initial = params.get::<i64>("initial", ctx.budget())?;
        let title = session.get::<String>("title", ctx.budget())?;
        let flag = params.get::<bool>("flag", ctx.budget())?;
        let mut ready = ViewReady::new(DashboardAssigns {
            zebra: initial,
            alpha: title,
            flag,
        });
        if ctx.connected() {
            ready = ready.push_event(
                "mounted",
                [
                    ("initial", Value::from(initial)),
                    ("connected", Value::from(true)),
                ],
            )?;
        }
        Ok(ViewAction::Ready(ready))
    }

    fn handle_event(
        event: DashboardEvent,
        mut assigns: DashboardAssigns,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        match event {
            DashboardEvent::Noop => Ok(ViewAction::ready(assigns)),
            DashboardEvent::ToggleFlag => {
                assigns.flag = !assigns.flag;
                Ok(ViewAction::ready(assigns))
            }
            DashboardEvent::Bump { delta } => {
                assigns.zebra = assigns.zebra.wrapping_add(delta);
                let zebra = assigns.zebra;
                Ok(ViewAction::Ready(
                    ViewReady::new(assigns)
                        .push_event("bumped", [("zebra", Value::from(zebra))])?,
                ))
            }
            DashboardEvent::RenameAndReply { label, code } => {
                assigns.alpha = label;
                Ok(ViewAction::Ready(ViewReady::new(assigns).reply(vec![
                    ("status".to_owned(), Value::from("updated")),
                    ("code".to_owned(), Value::from(code)),
                ])))
            }
            DashboardEvent::EmptyReply => {
                Ok(ViewAction::Ready(ViewReady::new(assigns).reply(Vec::new())))
            }
        }
    }

    fn handle_info(
        info: DashboardEvent,
        mut assigns: DashboardAssigns,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        if matches!(info, DashboardEvent::ToggleFlag) {
            assigns.flag = !assigns.flag;
            let flag = assigns.flag;
            return Ok(ViewAction::Ready(
                ViewReady::new(assigns)
                    .push_event("info_toggled", [("flag", Value::from(flag))])?,
            ));
        }
        Ok(ViewAction::ready(assigns))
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
    let mut env = CoreBifEnv::with_defaults(ctx, self_pid, atoms, ets);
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

/// The value stored under atom key `key` in pairs from [`read_flatmap_atom_keys_and_vals`].
fn kv_value(kv: &[(String, RawWord)], key: &str) -> RawWord {
    kv.iter()
        .find(|(k, _)| k == key)
        .map(|&(_, v)| v)
        .unwrap_or_else(|| panic!("no `{key}` key in {kv:?}"))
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
    assert_eq!(kt.tag(), TAG_TUPLE);
    let ks = read.space_slice(kt.0);
    let kt_idx = kt.ptr_index();
    assert_eq!(ks[kt_idx].0 & HDR_SUBTAG_MASK, HDR_TUPLE);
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
fn core_liveview_template_mount_escape_and_scalar_extremes() {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 7);

    let tpl_bif = lookup_core_liveview_bif("template", 1).expect("template/1 registered");
    let mount_bif = lookup_core_liveview_bif("mount", 5).expect("mount/5 registered");
    let event_bif = lookup_core_liveview_bif("handle_event", 4).expect("handle_event/4 registered");
    let info_bif = lookup_core_liveview_bif("handle_info", 3).expect("handle_info/3 registered");
    let render_bif =
        lookup_core_liveview_bif("render_dynamics", 3).expect("render_dynamics/3 registered");

    let mut owner = RegionOwner::with_capacity(4096, 64);

    // 1. template/1 returns `{[Statics...], Fingerprint, RootBool}` (`root = false`).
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

    // 2. Full `i64` scalar extremes round-trip through `mount/5` and `render_dynamics/3`!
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
        let mounted_action = turn
            .with_bif_ctx(|ctx| {
                let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
                let k_init = alloc_binary_raw(&mut ctx.heap, b"initial");
                let k_flag = alloc_binary_raw(&mut ctx.heap, b"flag");
                let v_init = {
                    use dreamvm_native::__private::BifCtxSink;
                    use dreamvm_native::codec::Encode;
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
                let connect_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).expect("connect");
                invoke_core_bif(
                    ctx,
                    &atoms,
                    &ets,
                    self_pid,
                    mount_bif,
                    &[
                        key_w,
                        params_w,
                        session_w,
                        connect_w,
                        RawWord::atom(ATOM_TRUE),
                    ],
                )
                .expect("mount ok")
            })
            .expect("bif ctx")
            .0;

        let ready_tup = read_tuple_elems(&turn, mounted_action);
        assert_eq!(ready_tup.len(), 5);
        assert_eq!(ready_tup[0], RawWord::atom(atoms.intern("ready")));
        assert_eq!(ready_tup[1], RawWord::atom(atoms.intern("nil")));
        let assigns_map = ready_tup[2];
        let pushes_list = read_list_elems(&turn, ready_tup[3]);
        assert_eq!(
            pushes_list.len(),
            1,
            "connected mount pushes `mounted` event"
        );
        assert_eq!(ready_tup[4], RawWord::atom(atoms.intern("nil")));

        // Atom keys sit in atom-index order, as in OTP; compare them as a set.
        let kv = read_flatmap_atom_keys_and_vals(&turn, &atoms, assigns_map);
        let mut key_names: Vec<&str> = kv.iter().map(|(k, _)| k.as_str()).collect();
        key_names.sort_unstable();
        assert_eq!(key_names, vec!["alpha", "flag", "zebra"]);
        assert_eq!(
            decode_i64_from_owner(&turn, &atoms, kv_value(&kv, "zebra")),
            extreme
        );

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

    // 3. `handle_event/4`: `NoReply` (`nil`), `Reply(pairs)`, `EmptyReply` (`[]`), and `handle_info/3`!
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
    assert_eq!(bump_tup.len(), 5);
    assert_eq!(bump_tup[0], RawWord::atom(atoms.intern("ready")));
    assert_eq!(bump_tup[1], RawWord::atom(atoms.intern("nil")));
    let fields_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, bump_tup[2]);
    assert_eq!(kv_value(&fields_kv, "zebra"), RawWord::small(125));
    assert_eq!(read_list_elems(&owner, bump_tup[3]).len(), 1);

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
        reply_tup[1].tag(),
        TAG_CONS,
        "Reply outcome encodes to a pair list"
    );
    assert_eq!(read_list_elems(&owner, reply_tup[1]).len(), 2);
    let rename_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, reply_tup[2]);
    assert_eq!(
        decode_utf8_from_owner(&owner, kv_value(&rename_kv, "alpha")),
        "next & title"
    );

    // `handle_info`: known `toggle_flag` mutates `flag`; unknown atom returns `{:ready, nil, %{}, [], nil}`!
    let info_known = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let wrapped_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[(
                    RawWord::atom(atoms.intern("__dreamvm_value__")),
                    RawWord::atom(atoms.intern("toggle_flag")),
                )],
            )
            .expect("wrapped");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                info_bif,
                &[key_w, wrapped_w, base_assigns],
            )
            .expect("info toggle ok")
        })
        .expect("bif ctx")
        .0;
    let info_known_tup = read_tuple_elems(&owner, info_known);
    let info_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, info_known_tup[2]);
    assert_eq!(kv_value(&info_kv, "flag"), RawWord::atom(ATOM_TRUE));
    assert_eq!(read_list_elems(&owner, info_known_tup[3]).len(), 1);

    let info_unknown = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            let wrapped_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[(
                    RawWord::atom(atoms.intern("__dreamvm_value__")),
                    RawWord::atom(atoms.intern("unrecognized_server_ping")),
                )],
            )
            .expect("wrapped");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                info_bif,
                &[key_w, wrapped_w, base_assigns],
            )
            .expect("unknown info ignored cleanly")
        })
        .expect("bif ctx")
        .0;
    let info_unk_tup = read_tuple_elems(&owner, info_unknown);
    assert!(read_flatmap_atom_keys_and_vals(&owner, &atoms, info_unk_tup[2]).is_empty());
    assert!(info_unk_tup[3].is_nil());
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
    // client event payload both decode cleanly!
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
    let hamt_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, hamt_tup[2]);
    assert_eq!(kv_value(&hamt_kv, "zebra"), RawWord::small(555));
}

#[derive(Assigns, Clone, Debug, PartialEq, Eq)]
struct ZetaAlphaAssigns {
    alpha: String,
    zeta: i64,
}

#[derive(LiveEvent)]
enum ZetaAlphaEvent {
    AddZeta { delta: i64 },
}

struct ZetaAlphaView;

impl LiveView for ZetaAlphaView {
    const NAME: &'static str = "core_zeta_alpha_order_v2";
    type Assigns = ZetaAlphaAssigns;
    type Event = ZetaAlphaEvent;
    type Info = ZetaAlphaEvent;
    type Host = NoHost;

    fn template() -> &'static Template<ZetaAlphaAssigns> {
        heex!(ZetaAlphaAssigns, "<div>{@alpha}:{@zeta}</div>")
    }

    fn mount(
        params: Payload<'_>,
        _session: Payload<'_>,
        _connect: Payload<'_>,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        Ok(ViewAction::ready(ZetaAlphaAssigns {
            alpha: params.get::<String>("alpha", ctx.budget())?,
            zeta: params.get::<i64>("zeta", ctx.budget())?,
        }))
    }

    fn handle_event(
        event: ZetaAlphaEvent,
        mut assigns: ZetaAlphaAssigns,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        match event {
            ZetaAlphaEvent::AddZeta { delta } => {
                assigns.zeta += delta;
                assigns.alpha = format!("{}+{}", assigns.alpha, assigns.zeta);
                Ok(ViewAction::ready(assigns))
            }
        }
    }
}

register_live_view!(ZetaAlphaView);

#[test]
fn core_liveview_guardrail15_runtime_atom_index_order_differs_from_utf8_order() {
    use dreamvm_native::__private::FlatMapFieldCache;
    use dreamvm_native::__private::core_heap::flatmap::flatmap_or_hamt_get_in_heap;
    use dreamvm_native::__private::core_heap::region::compute_flatmap_flags;
    use dreamvm_native::__private::core_heap::term_cmp::map_get_general;
    use dreamvm_native::__private::core_word::{FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON};

    // Intern `"zeta"` BEFORE `"alpha"` so `AtomIndex("zeta") < AtomIndex("alpha")`,
    // directly opposite to compile-time UTF-8 order (`"alpha" < "zeta"`).
    let atoms = AtomTable::with_bootstrap();
    let zeta_id = atoms.intern("zeta");
    let alpha_id = atoms.intern("alpha");
    assert!(
        zeta_id < alpha_id,
        "test precondition: runtime AtomIndex(zeta) < AtomIndex(alpha)"
    );

    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 11);
    let mount_bif = lookup_core_liveview_bif("mount", 5).expect("mount/5 registered");
    let event_bif = lookup_core_liveview_bif("handle_event", 4).expect("handle_event/4 registered");

    let mut owner = RegionOwner::with_capacity(2048, 64);
    let mounted = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_zeta_alpha_order_v2");
            let k_alpha = alloc_binary_raw(&mut ctx.heap, b"alpha");
            let v_alpha = alloc_binary_raw(&mut ctx.heap, b"hello");
            let k_zeta = alloc_binary_raw(&mut ctx.heap, b"zeta");
            let params_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[(k_alpha, v_alpha), (k_zeta, RawWord::small(55))],
            )
            .expect("params");
            let session_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).expect("session");
            let connect_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).expect("connect");
            let res = invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                mount_bif,
                &[
                    key_w,
                    params_w,
                    session_w,
                    connect_w,
                    RawWord::atom(ATOM_FALSE),
                ],
            )
            .expect("mount ok");

            // Verify `flatmap_or_hamt_get_in_heap` (`erlang:map_get/2`) directly inside `HeapMut`!
            let tup_tail = ctx
                .heap
                .object_tail(res, TAG_TUPLE)
                .expect("mount tuple tail");
            let assigns_map = tup_tail[3];
            assert_eq!(
                flatmap_or_hamt_get_in_heap(&ctx.heap, assigns_map, RawWord::atom(zeta_id)),
                Ok(RawWord::small(55))
            );
            let alpha_found =
                flatmap_or_hamt_get_in_heap(&ctx.heap, assigns_map, RawWord::atom(alpha_id))
                    .expect("alpha found in flatmap");
            assert_ne!(alpha_found, RawWord::small(55));
            res
        })
        .expect("bif ctx")
        .0;

    let mount_elems = read_tuple_elems(&owner, mounted);
    let assigns_map = mount_elems[2];

    // Inspect the raw keys tuple, the flatmap header flags, and verify `map_get_general` +
    // `FlatMapFieldCache`!
    {
        let read = TurnRead::new(
            [
                &owner.young[..owner.young_top],
                &owner.old[..owner.old_top],
                &owner.lit,
                &[],
            ],
            &owner.bins,
        );
        let s = read.space_slice(assigns_map.0);
        let idx = assigns_map.ptr_index();
        let arity = RawWord::header_payload(s[idx].0);
        assert_eq!(arity, 2);
        let map_flags = ((s[idx].0 >> 7) & 0xFF) as u8;
        let kt = s[idx + 1];
        assert_eq!(kt.tag(), TAG_TUPLE);
        let ks = read.space_slice(kt.0);
        let kt_idx = kt.ptr_index();
        let kt_hdr = ks[kt_idx].0;
        assert_eq!(kt_hdr, RawWord::tuple_header(arity).0);
        let keys = &ks[kt_idx + 1..kt_idx + 1 + arity];
        assert_eq!(
            map_flags,
            FLATMAP_FLAG_ALL_ATOMS | FLATMAP_FLAG_SORTED_CANON
        );
        assert_eq!(compute_flatmap_flags(keys), map_flags);
        assert_eq!(keys, &[RawWord::atom(zeta_id), RawWord::atom(alpha_id)]);

        let mut ic_zeta = 0u32;
        let mut ic_alpha = 0u32;
        assert_eq!(
            map_get_general(
                &read,
                assigns_map,
                RawWord::atom(zeta_id),
                Some(&mut ic_zeta)
            ),
            Ok(Some(RawWord::small(55)))
        );
        let alpha_w = map_get_general(
            &read,
            assigns_map,
            RawWord::atom(alpha_id),
            Some(&mut ic_alpha),
        )
        .expect("map_get_general ok")
        .expect("alpha present");
        let view = read_binary(&read, BrandWord::from_raw_unchecked_brand(alpha_w)).expect("bin");
        assert_eq!(view.as_slice(), b"hello");

        let cache_z = FlatMapFieldCache::new();
        let cache_a = FlatMapFieldCache::new();
        let bw_map = BrandWord::from_raw_unchecked_brand(assigns_map);
        assert_eq!(
            cache_z
                .get_atom_field(&read, bw_map, zeta_id)
                .expect("ic ok")
                .map(BrandWord::raw),
            Some(RawWord::small(55))
        );
        assert_eq!(
            cache_a
                .get_atom_field(&read, bw_map, alpha_id)
                .expect("ic ok")
                .map(BrandWord::raw),
            Some(alpha_w)
        );
    }

    // Also run `handle_event` updating both `"zeta"` and `"alpha"` and verify its output map is canonical!
    let ev_res = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_zeta_alpha_order_v2");
            let ev_w = alloc_binary_raw(&mut ctx.heap, b"add_zeta");
            let k_delta = alloc_binary_raw(&mut ctx.heap, b"delta");
            let payload_w =
                alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k_delta, RawWord::small(5))]).unwrap();
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                event_bif,
                &[key_w, ev_w, payload_w, assigns_map],
            )
            .expect("handle_event ok")
        })
        .expect("bif ctx")
        .0;
    let ev_elems = read_tuple_elems(&owner, ev_res);
    let diff_pairs = read_flatmap_atom_keys_and_vals(&owner, &atoms, ev_elems[2]);
    assert_eq!(diff_pairs.len(), 2);
    assert_eq!(diff_pairs[0], ("zeta".to_owned(), RawWord::small(60)));
    assert_eq!(diff_pairs[1].0, "alpha");
    assert_eq!(decode_utf8_from_owner(&owner, diff_pairs[1].1), "hello+60");
}

#[test]
fn core_liveview_guardrail2_tag_overflow_spilled_inputs_roundtrip() {
    use dreamvm_native::__private::BifCtxSink;
    use dreamvm_native::codec::Encode;

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 12);
    let mount_bif = lookup_core_liveview_bif("mount", 5).expect("mount/5 registered");
    let event_bif = lookup_core_liveview_bif("handle_event", 4).expect("handle_event/4 registered");
    let render_bif =
        lookup_core_liveview_bif("render_dynamics", 3).expect("render_dynamics/3 registered");

    // Start with a tiny young slab and saturate `young_top = young.len()` inside `with_bif_ctx`
    // so EVERY input binary, bignum, key-tuple, flatmap, and HAMT spills to `TAG_OVERFLOW`!
    let mut owner = RegionOwner::with_capacity(2, 2048);
    let long_title = "overflow-refc-title-".repeat(5); // 100 bytes -> off-heap RefcBin header in overflow!
    let big_init = i64::MIN; // 1-limb negative HDR_BIG_INT in overflow!

    let (mut roots, ov) = owner
        .with_bif_ctx(|ctx| {
            ctx.heap.young_top = ctx.heap.young.len();

            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_dashboard_v2");
            assert!(key_w.as_overflow_ref().is_some(), "view key in overflow");

            let k_init = alloc_binary_raw(&mut ctx.heap, b"initial");
            let k_flag = alloc_binary_raw(&mut ctx.heap, b"flag");
            let v_init = {
                let mut sink = BifCtxSink::new(ctx, &atoms);
                big_init.encode_beam(&mut sink).expect("encode i64::MIN")
            };
            assert!(v_init.as_overflow_ref().is_some(), "bignum in overflow");
            let params_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[(k_flag, RawWord::atom(ATOM_TRUE)), (k_init, v_init)],
            )
            .expect("overflow params");
            assert!(params_w.as_overflow_ref().is_some(), "params in overflow");

            let k_title = alloc_binary_raw(&mut ctx.heap, b"title");
            let v_title = alloc_binary_raw(&mut ctx.heap, long_title.as_bytes());
            assert!(v_title.as_overflow_ref().is_some(), "refc bin in overflow");
            let session_w =
                alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k_title, v_title)]).expect("session");
            assert!(session_w.as_overflow_ref().is_some(), "session in overflow");
            let connect_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).expect("connect");

            let mount_res = invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                mount_bif,
                &[
                    key_w,
                    params_w,
                    session_w,
                    connect_w,
                    RawWord::atom(ATOM_FALSE),
                ],
            )
            .expect("mount from TAG_OVERFLOW inputs");

            let mount_tail = ctx
                .heap
                .object_tail(mount_res, TAG_TUPLE)
                .expect("mount tuple in overflow");
            let ov_assigns = mount_tail[3];
            assert!(
                ov_assigns.as_overflow_ref().is_some(),
                "mounted assigns also spilled into TAG_OVERFLOW"
            );

            // Feed the `TAG_OVERFLOW` assigns map + `TAG_OVERFLOW` event payload into `handle_event`!
            let ev_w = alloc_binary_raw(&mut ctx.heap, b"rename_and_reply");
            let k_label = alloc_binary_raw(&mut ctx.heap, b"label");
            let v_label = alloc_binary_raw(&mut ctx.heap, b"updated <overflow>");
            let k_code = alloc_binary_raw(&mut ctx.heap, b"code");
            let payload_w = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[(k_code, RawWord::small(202)), (k_label, v_label)],
            )
            .expect("overflow event payload");
            assert!(payload_w.as_overflow_ref().is_some());

            let ev_res = invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                event_bif,
                &[key_w, ev_w, payload_w, ov_assigns],
            )
            .expect("handle_event from TAG_OVERFLOW inputs");

            // Also render dynamics directly from the `TAG_OVERFLOW` assigns map!
            let render_res = invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                render_bif,
                &[key_w, ov_assigns, RawWord::atom(ATOM_FALSE)],
            )
            .expect("render_dynamics from TAG_OVERFLOW assigns");

            [mount_res, ev_res, render_res]
        })
        .expect("bif ctx");

    // Promote `OverflowScratch` into `owner` via Minor GC so standard `TurnRead` helpers inspect results!
    owner.young.resize(4096, RawWord::nil());
    let _ = owner.collect_minor(&mut roots, ov.as_ref());

    let mount_elems = read_tuple_elems(&owner, roots[0]);
    let mounted_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, mount_elems[2]);
    assert_eq!(mounted_kv.len(), 3);
    assert_eq!(
        decode_utf8_from_owner(&owner, kv_value(&mounted_kv, "alpha")),
        long_title
    );
    assert_eq!(kv_value(&mounted_kv, "flag"), RawWord::atom(ATOM_TRUE));
    assert_eq!(
        decode_i64_from_owner(&owner, &atoms, kv_value(&mounted_kv, "zebra")),
        big_init
    );

    let ev_elems = read_tuple_elems(&owner, roots[1]);
    let diff_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, ev_elems[2]);
    assert_eq!(
        decode_utf8_from_owner(&owner, kv_value(&diff_kv, "alpha")),
        "updated <overflow>"
    );

    let rendered: Vec<String> = read_list_elems(&owner, roots[2])
        .into_iter()
        .map(|w| decode_utf8_from_owner(&owner, w))
        .collect();
    assert_eq!(
        rendered,
        vec!["true".to_owned(), long_title, big_init.to_string()]
    );
}
