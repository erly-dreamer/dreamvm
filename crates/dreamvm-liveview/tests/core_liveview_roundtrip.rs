//! End-to-end round-trip tests for `dreamvm-liveview`, invoking the registered
//! `dreamvm_liveview` CoreBIF entry points directly through `CoreBifEnv`. A callback that
//! can suspend starts on the forged heap and finishes on a real VM process. Covered here:
//! - Canonical runtime `AtomIndex` map key ordering (`#[derive(Assigns)]` with unsorted fields),
//! - `> 32`-key `HDR_HAMT_NODE` fallback for both atom-keyed assigns and binary-keyed client payloads,
//! - Full signed `i64` range (`i64::MIN..=i64::MAX`) asserting both the decoded value and its
//!   `TAG_SMALL` or boxed `HDR_BIG_INT` representation,
//! - The `:ready` 8-tuple (including reply, push, navigation, and flash shapes),
//!   `EventOutcome::NoReply` (`nil`), and `EventOutcome::Reply` pairs,
//! - HTML-escaped `render_dynamics` with `__changed__` map tracking and `[]` rejection
//!   (the tracked `nil`-atom input is covered separately by `scalar_roundtrip.rs`),
//! - Direct `TAG_OVERFLOW` spilled inputs across `mount/6`, `handle_event/4`, and `render_dynamics/3`.

#![forbid(unsafe_code)]

use dreamvm::__private::TurnByteScratch;
use dreamvm::__private::core_bif::{
    BifCtx, BifErr, BifVal, CoreBifEnv, CoreBifRegistration, PreparedReentrantBox,
    ReentrantBifEntry, ReentrantBifSchedule, ReentrantStartErr, RegionOwnerBifExt,
};
use dreamvm::__private::core_heap::RegionOwner;
use dreamvm::__private::core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm::__private::core_heap::ets::EtsRegistry;
use dreamvm::__private::core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm::__private::core_heap::hamt::{alloc_empty_hamt_raw, hamt_insert_raw};
use dreamvm::__private::core_heap::region::TurnRead;
use dreamvm::__private::core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, BrandWord, HDR_FLATMAP, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
    SMALL_MAX, SMALL_MIN, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm::codec::raw::TurnDecoder;
use dreamvm::codec::{Decode, Encode};
use dreamvm::imports::{ImportError, beam_module};
use dreamvm::prelude::{Atom, OwnedTerm, Vm, VmConfig};
use dreamvm_liveview::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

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
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let initial = params.get::<i64>("initial")?;
        let title = session.get_str("title")?;
        let flag = params.get::<bool>("flag")?;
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
        Ok(ViewStep::from(ready))
    }

    async fn handle_event(
        event: DashboardEvent,
        mut assigns: DashboardAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        match event {
            DashboardEvent::Noop => Ok(ViewReady::new(assigns)),
            DashboardEvent::ToggleFlag => {
                assigns.flag = !assigns.flag;
                Ok(ViewReady::new(assigns))
            }
            DashboardEvent::Bump { delta } => {
                assigns.zebra = assigns.zebra.wrapping_add(delta);
                let zebra = assigns.zebra;
                Ok(
                    ViewReady::new(assigns)
                        .push_event("bumped", [("zebra", Value::from(zebra))])?,
                )
            }
            DashboardEvent::RenameAndReply { label, code } => {
                assigns.alpha = label;
                Ok(ViewReady::new(assigns).reply([
                    ("status", Value::from("updated")),
                    ("code", Value::from(code)),
                ])?)
            }
            DashboardEvent::EmptyReply => {
                Ok(ViewReady::new(assigns).reply(std::iter::empty::<(&str, Value)>())?)
            }
        }
    }

    async fn handle_info(
        info: DashboardEvent,
        mut assigns: DashboardAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        if matches!(info, DashboardEvent::ToggleFlag) {
            assigns.flag = !assigns.flag;
            let flag = assigns.flag;
            return Ok(ViewReady::new(assigns)
                .push_event("info_toggled", [("flag", Value::from(flag))])?);
        }
        Ok(ViewReady::new(assigns))
    }
}

register_live_view!(DashboardView);

fn lookup_core_liveview_bif(function: &str, arity: u32) -> Option<&'static CoreBifRegistration> {
    inventory::iter::<CoreBifRegistration>
        .into_iter()
        .find(|reg| {
            reg.module == "dreamvm_liveview" && reg.function == function && reg.arity == arity
        })
}

/// Callbacks started on a forged heap, waiting for `liveview_probe:finish/1`.
static STARTED: Mutex<Option<HashMap<u64, PreparedReentrantBox>>> = Mutex::new(None);
static PROBE_VM: LazyLock<Vm> =
    LazyLock::new(|| Vm::start_blocking(VmConfig::new()).expect("probe VM"));

#[beam_module("liveview_probe")]
mod probe {
    #[import]
    pub(super) fn finish(id: u64) -> OwnedTerm;
}

inventory::submit! {
    CoreBifRegistration {
        module: "liveview_probe",
        function: "finish",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: dreamvm::__private::reentrant::unreachable_reentrant_bif_stub,
        reentrant: Some(ReentrantBifEntry {
            schedule: ReentrantBifSchedule::Async,
            start: |_, args, _, _, _| {
                let id = args[0].raw().as_small().and_then(|id| u64::try_from(id).ok());
                id.and_then(|id| STARTED.lock().unwrap().as_mut()?.remove(&id))
                    .ok_or(ReentrantStartErr::Fast(BifErr::BadArg))
            },
            error_info_module: None,
            dev_entry_id: 0,
        }),
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

/// Runs a started callback to completion on a VM process.
fn finish_on_vm(started: PreparedReentrantBox) -> Result<OwnedTerm, BifErr> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    STARTED
        .lock()
        .unwrap()
        .get_or_insert_default()
        .insert(id, started);
    match probe::finish_blocking(PROBE_VM.node(), id, Duration::from_secs(5)) {
        Ok(action) => Ok(action),
        Err(ImportError::Raised(raised)) => {
            match raised.reason.as_atom().as_ref().map(Atom::as_str) {
                Some("badarg") => Err(BifErr::BadArg),
                Some("system_limit") => Err(BifErr::SystemLimit),
                _ => panic!("unexpected callback exception: {raised:?}"),
            }
        }
        Err(err) => panic!("callback did not finish: {err}"),
    }
}

fn invoke_core_bif<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    ets: &EtsRegistry,
    self_pid: RawWord,
    bif: &CoreBifRegistration,
    raw_args: &[RawWord],
) -> Result<RawWord, BifErr> {
    let mut env = CoreBifEnv::with_defaults(ctx, self_pid, atoms, ets);
    let vals: Vec<BifVal<'call>> = raw_args
        .iter()
        .copied()
        .map(BifVal::from_raw_unchecked_call)
        .collect();
    let Some(entry) = bif.reentrant else {
        return (bif.func)(&mut env, &vals).into_result().map(BifVal::raw);
    };
    let started = match (entry.start)(&mut env, &vals, self_pid, 0, entry.dev_entry_id) {
        Ok(started) => started,
        Err(ReentrantStartErr::Fast(err)) => return Err(err),
        Err(ReentrantStartErr::Panicked(msg)) => panic!("callback panicked: {msg}"),
    };
    let action = finish_on_vm(started)?;
    let mut sink = dreamvm::__private::BifCtxSink::new(ctx, atoms);
    Ok(action.encode_beam(&mut sink).expect("copy action back"))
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

/// Reply/push payload pairs: a proper list of `{Key::binary(), Value}` 2-tuples.
fn read_pair_list(owner: &RegionOwner, raw: RawWord) -> Vec<(String, RawWord)> {
    read_list_elems(owner, raw)
        .into_iter()
        .map(|pair| {
            let elems = read_tuple_elems(owner, pair);
            assert_eq!(elems.len(), 2, "payload pairs are 2-tuples");
            (decode_utf8_from_owner(owner, elems[0]), elems[1])
        })
        .collect()
}

/// One `{Name::binary(), Payload}` push entry.
fn read_push_entry(owner: &RegionOwner, raw: RawWord) -> (String, Vec<(String, RawWord)>) {
    let tup = read_tuple_elems(owner, raw);
    assert_eq!(tup.len(), 2, "push entries are name/payload 2-tuples");
    let name = decode_utf8_from_owner(owner, tup[0]);
    (name, read_pair_list(owner, tup[1]))
}

#[test]
fn core_liveview_template_mount_escape_and_scalar_extremes() {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 7);

    let tpl_bif = lookup_core_liveview_bif("template", 1).expect("template/1 registered");
    let mount_bif = lookup_core_liveview_bif("mount", 6).expect("mount/6 registered");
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
    let fingerprint = decode_i64_from_owner(&owner, &atoms, tpl_elems[1]);
    assert_eq!(
        fingerprint as u64,
        DashboardView::template().fingerprint(),
        "template/1 returns the compiled static-shape fingerprint"
    );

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
                    use dreamvm::__private::BifCtxSink;
                    use dreamvm::codec::Encode;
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
                let assigns_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).expect("assigns");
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
                        assigns_w,
                        RawWord::atom(ATOM_TRUE),
                    ],
                )
                .expect("mount ok")
            })
            .expect("bif ctx")
            .0;

        let ready_tup = read_tuple_elems(&turn, mounted_action);
        assert_eq!(ready_tup.len(), 8);
        assert_eq!(ready_tup[0], RawWord::atom(atoms.intern("ready")));
        assert_eq!(ready_tup[1], RawWord::atom(atoms.intern("nil")));
        let assigns_map = ready_tup[2];
        let pushes_list = read_list_elems(&turn, ready_tup[3]);
        assert_eq!(
            pushes_list.len(),
            1,
            "connected mount pushes `mounted` event"
        );
        let (push_name, push_pairs) = read_push_entry(&turn, pushes_list[0]);
        assert_eq!(push_name, "mounted");
        assert_eq!(push_pairs.len(), 2);
        assert_eq!(push_pairs[0].0, "initial");
        assert_eq!(
            decode_i64_from_owner(&turn, &atoms, push_pairs[0].1),
            extreme,
            "mounted push carries the initial value"
        );
        assert_eq!(
            push_pairs[1],
            ("connected".to_owned(), RawWord::atom(ATOM_TRUE))
        );
        assert_eq!(ready_tup[4], RawWord::atom(atoms.intern("nil")));
        assert_eq!(ready_tup[5], RawWord::small(0), "linked into the host");
        let flashes = read_list_elems(&turn, ready_tup[6]);
        assert!(flashes.is_empty(), "no flash ops from mount");
        assert!(ready_tup[7].is_nil(), "no stream ops from mount");

        // Atom keys sit in atom-index order, as in OTP; compare them as a set.
        let kv = read_flatmap_atom_keys_and_vals(&turn, &atoms, assigns_map);
        let mut key_names: Vec<&str> = kv.iter().map(|(k, _)| k.as_str()).collect();
        key_names.sort_unstable();
        assert_eq!(key_names, vec!["alpha", "flag", "zebra"]);
        assert_eq!(
            decode_i64_from_owner(&turn, &atoms, kv_value(&kv, "zebra")),
            extreme
        );
        // Both scalar representations named in the overview: in-range values
        // stay `TAG_SMALL` immediates, the rest spill to boxed `HDR_BIG_INT`.
        let zebra_raw = kv_value(&kv, "zebra");
        if (SMALL_MIN..=SMALL_MAX).contains(&extreme) {
            assert_eq!(
                zebra_raw.as_small(),
                Some(extreme),
                "in-range scalar must stay a TAG_SMALL immediate"
            );
        } else {
            assert_eq!(
                zebra_raw.tag(),
                TAG_BOXED,
                "out-of-range scalar must spill to a boxed bignum"
            );
        }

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

    // 3. `handle_event/4`: bump (no reply, one push) and `rename_and_reply` (reply
    //    pairs), plus `handle_info/3` known and unknown routes; the separate
    //    `EmptyReply` (`[]`) control lives in `scalar_roundtrip.rs`.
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
    assert_eq!(bump_tup.len(), 8);
    assert_eq!(bump_tup[0], RawWord::atom(atoms.intern("ready")));
    assert_eq!(bump_tup[1], RawWord::atom(atoms.intern("nil")));
    let fields_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, bump_tup[2]);
    assert_eq!(kv_value(&fields_kv, "zebra"), RawWord::small(125));
    let bump_pushes = read_list_elems(&owner, bump_tup[3]);
    assert_eq!(bump_pushes.len(), 1);
    let (bump_name, bump_pairs) = read_push_entry(&owner, bump_pushes[0]);
    assert_eq!(bump_name, "bumped");
    assert_eq!(bump_pairs, vec![("zebra".to_owned(), RawWord::small(125))]);
    let bump_flashes = read_list_elems(&owner, bump_tup[6]);
    assert!(bump_flashes.is_empty(), "no flash ops from bump event");
    assert!(bump_tup[7].is_nil(), "no stream ops from bump event");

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
    let reply_pairs = read_pair_list(&owner, reply_tup[1]);
    assert_eq!(reply_pairs.len(), 2);
    assert_eq!(reply_pairs[0].0, "status");
    assert_eq!(decode_utf8_from_owner(&owner, reply_pairs[0].1), "updated");
    assert_eq!(reply_pairs[1], ("code".to_owned(), RawWord::small(200)));
    let rename_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, reply_tup[2]);
    assert_eq!(
        decode_utf8_from_owner(&owner, kv_value(&rename_kv, "alpha")),
        "next & title"
    );

    // `handle_info`: known `toggle_flag` mutates `flag`; unknown atom returns `{:ready, nil, %{}, [], nil, nil, [], []}`.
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
    let info_pushes = read_list_elems(&owner, info_known_tup[3]);
    assert_eq!(info_pushes.len(), 1);
    let (info_name, info_pairs) = read_push_entry(&owner, info_pushes[0]);
    assert_eq!(info_name, "info_toggled");
    assert_eq!(
        info_pairs,
        vec![("flag".to_owned(), RawWord::atom(ATOM_TRUE))]
    );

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
    assert_eq!(info_unk_tup.len(), 8);
    assert_eq!(info_unk_tup[0], RawWord::atom(atoms.intern("ready")));
    assert_eq!(info_unk_tup[1], RawWord::atom(atoms.intern("nil")));
    assert!(read_flatmap_atom_keys_and_vals(&owner, &atoms, info_unk_tup[2]).is_empty());
    assert!(info_unk_tup[3].is_nil());
    assert_eq!(info_unk_tup[4], RawWord::atom(atoms.intern("nil")));
    assert_eq!(info_unk_tup[5], RawWord::atom(atoms.intern("nil")));
    let info_flashes = read_list_elems(&owner, info_unk_tup[6]);
    assert!(info_flashes.is_empty(), "no flash ops from unknown info");
    assert!(info_unk_tup[7].is_nil(), "no stream ops from unknown info");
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
    //    client event payload both decode cleanly; the bump event is the large-map
    //    lookup and mutation witness.
    let hamt_event_res = owner
        .with_bif_ctx(|ctx| {
            let mut socket_hamt = alloc_empty_hamt_raw(&mut ctx.heap);
            for i in 0..40 {
                let extra_k = RawWord::atom(atoms.intern(&format!("socket_extra_{i}")));
                socket_hamt =
                    hamt_insert_raw(&mut ctx.heap, None, socket_hamt, extra_k, RawWord::small(i))
                        .expect("hamt insert");
            }
            let v_alpha = alloc_binary_raw(&mut ctx.heap, b"hamt_view");
            socket_hamt = hamt_insert_raw(
                &mut ctx.heap,
                None,
                socket_hamt,
                RawWord::atom(atoms.intern("alpha")),
                v_alpha,
            )
            .expect("insert alpha");
            socket_hamt = hamt_insert_raw(
                &mut ctx.heap,
                None,
                socket_hamt,
                RawWord::atom(atoms.intern("flag")),
                RawWord::atom(ATOM_FALSE),
            )
            .expect("insert flag");
            socket_hamt = hamt_insert_raw(
                &mut ctx.heap,
                None,
                socket_hamt,
                RawWord::atom(atoms.intern("zebra")),
                RawWord::small(500),
            )
            .expect("insert zebra");

            let mut payload_hamt = alloc_empty_hamt_raw(&mut ctx.heap);
            for i in 0..40 {
                let bk = alloc_binary_raw(&mut ctx.heap, format!("noise_{i}").as_bytes());
                payload_hamt =
                    hamt_insert_raw(&mut ctx.heap, None, payload_hamt, bk, RawWord::small(i))
                        .expect("insert noise");
            }
            let delta_k = alloc_binary_raw(&mut ctx.heap, b"delta");
            payload_hamt = hamt_insert_raw(
                &mut ctx.heap,
                None,
                payload_hamt,
                delta_k,
                RawWord::small(55),
            )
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
    assert_eq!(hamt_tup.len(), 8);
    assert_eq!(hamt_tup[0], RawWord::atom(atoms.intern("ready")));
    assert_eq!(hamt_tup[1], RawWord::atom(atoms.intern("nil")));
    let hamt_kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, hamt_tup[2]);
    assert_eq!(kv_value(&hamt_kv, "zebra"), RawWord::small(555));
    let hamt_pushes = read_list_elems(&owner, hamt_tup[3]);
    assert_eq!(hamt_pushes.len(), 1);
    let (hamt_push_name, hamt_push_pairs) = read_push_entry(&owner, hamt_pushes[0]);
    assert_eq!(hamt_push_name, "bumped");
    assert_eq!(
        hamt_push_pairs,
        vec![("zebra".to_owned(), RawWord::small(555))]
    );
    let hamt_flashes = read_list_elems(&owner, hamt_tup[6]);
    assert!(hamt_flashes.is_empty(), "no flash ops from hamt event");
    assert!(hamt_tup[7].is_nil(), "no stream ops from hamt event");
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

    fn template() -> &'static Template<ZetaAlphaAssigns> {
        heex!(ZetaAlphaAssigns, "<div>{@alpha}:{@zeta}</div>")
    }

    fn mount(
        params: Payload<'_>,
        _session: Payload<'_>,
        _connect: Payload<'_>,
        _ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        Ok(ViewStep::ready(ZetaAlphaAssigns {
            alpha: params.get_str("alpha")?,
            zeta: params.get::<i64>("zeta")?,
        }))
    }

    async fn handle_event(
        event: ZetaAlphaEvent,
        mut assigns: ZetaAlphaAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        match event {
            ZetaAlphaEvent::AddZeta { delta } => {
                assigns.zeta += delta;
                assigns.alpha = format!("{}+{}", assigns.alpha, assigns.zeta);
                Ok(ViewReady::new(assigns))
            }
        }
    }
}

register_live_view!(ZetaAlphaView);

#[test]
fn core_liveview_guardrail15_runtime_atom_index_order_differs_from_utf8_order() {
    use dreamvm::__private::FlatMapFieldCache;
    use dreamvm::__private::core_heap::flatmap::flatmap_or_hamt_get_in_heap;
    use dreamvm::__private::core_heap::region::compute_flatmap_flags;
    use dreamvm::__private::core_heap::term_cmp::map_get_general;
    use dreamvm::__private::core_word::{FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON};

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
    let mount_bif = lookup_core_liveview_bif("mount", 6).expect("mount/6 registered");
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
            let assigns_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).expect("assigns");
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
                    assigns_w,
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
                flatmap_or_hamt_get_in_heap(&ctx.heap, None, assigns_map, RawWord::atom(zeta_id)),
                Ok(RawWord::small(55))
            );
            let alpha_found =
                flatmap_or_hamt_get_in_heap(&ctx.heap, None, assigns_map, RawWord::atom(alpha_id))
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
                None,
                assigns_map,
                RawWord::atom(zeta_id),
                Some(&mut ic_zeta)
            ),
            Ok(Some(RawWord::small(55)))
        );
        let alpha_w = map_get_general(
            &read,
            None,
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
    use dreamvm::__private::BifCtxSink;
    use dreamvm::codec::Encode;

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 12);
    let mount_bif = lookup_core_liveview_bif("mount", 6).expect("mount/6 registered");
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
            let assigns_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).expect("assigns");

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
                    assigns_w,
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

#[derive(Assigns, Clone, Debug, PartialEq, Eq)]
struct EmptyAssigns {}

#[derive(LiveEvent)]
enum StaticEvent {
    Ping,
    LimitFail,
    AllocFail,
}

static BOUNDARY_MOUNTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct StaticAndBoundaryView;
impl LiveView for StaticAndBoundaryView {
    const NAME: &'static str = "core_static_and_boundary";
    type Assigns = EmptyAssigns;
    type Event = StaticEvent;
    type Info = StaticEvent;

    fn template() -> &'static Template<EmptyAssigns> {
        heex!(EmptyAssigns, "<p>static only</p>")
    }

    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        BOUNDARY_MOUNTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(ViewStep::ready(EmptyAssigns {}))
    }

    async fn handle_event(
        event: StaticEvent,
        assigns: EmptyAssigns,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        match event {
            StaticEvent::Ping => Ok(ViewReady::new(assigns)),
            StaticEvent::LimitFail => Err(ViewError::LimitExceeded.into()),
            StaticEvent::AllocFail => Err(ViewError::AllocationRefused.into()),
        }
    }
}
register_live_view!(StaticAndBoundaryView);

#[test]
fn linked_dispatch_validates_connected_flag_static_assigns_unit_payload_and_limit_errors() {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 21);

    let event_bif = lookup_core_liveview_bif("handle_event", 4).unwrap();
    let mount_bif = lookup_core_liveview_bif("mount", 6).unwrap();
    let render_bif = lookup_core_liveview_bif("render_dynamics", 3).unwrap();
    let tpl_bif = lookup_core_liveview_bif("template", 1).unwrap();

    let mut owner = RegionOwner::with_capacity(4096, 64);

    // 1. Linked mount validates the `connected` boolean BEFORE running the callback.
    let mut mount_with_connected = |connected: RawWord| {
        owner
            .with_bif_ctx(|ctx| {
                let key_w = alloc_binary_raw(&mut ctx.heap, b"core_static_and_boundary");
                let empty_map = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
                invoke_core_bif(
                    ctx,
                    &atoms,
                    &ets,
                    self_pid,
                    mount_bif,
                    &[key_w, empty_map, empty_map, empty_map, empty_map, connected],
                )
            })
            .unwrap()
            .0
    };
    assert_eq!(
        mount_with_connected(RawWord::small(99)),
        Err(BifErr::BadArg)
    );
    assert_eq!(
        BOUNDARY_MOUNTS.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "mount callback must not run when connected is not a boolean"
    );
    assert!(mount_with_connected(RawWord::atom(ATOM_TRUE)).is_ok());
    assert_eq!(BOUNDARY_MOUNTS.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 2. Static template render_dynamics still rejects non-map assigns.
    let static_render_bad = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_static_and_boundary");
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                render_bif,
                &[key_w, RawWord::small(7), RawWord::atom(ATOM_FALSE)],
            )
        })
        .unwrap()
        .0;
    assert_eq!(static_render_bad, Err(BifErr::BadArg));

    let static_render_ok = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_static_and_boundary");
            let empty_map = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                render_bif,
                &[key_w, empty_map, RawWord::atom(ATOM_FALSE)],
            )
        })
        .unwrap()
        .0;
    assert_eq!(static_render_ok, Ok(RawWord::nil()));

    // 3. Unit browser event rejects non-map payload, accepts empty map.
    let unit_bad_payload = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, b"core_static_and_boundary");
            let ev_w = alloc_binary_raw(&mut ctx.heap, b"ping");
            let empty_map = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
            invoke_core_bif(
                ctx,
                &atoms,
                &ets,
                self_pid,
                event_bif,
                &[key_w, ev_w, RawWord::small(42), empty_map],
            )
        })
        .unwrap()
        .0;
    assert_eq!(unit_bad_payload, Err(BifErr::BadArg));

    // 4. LimitExceeded and AllocationRefused map to BifErr::SystemLimit at linked entries.
    for ev_name in [b"limit_fail".as_slice(), b"alloc_fail".as_slice()] {
        let res = owner
            .with_bif_ctx(|ctx| {
                let key_w = alloc_binary_raw(&mut ctx.heap, b"core_static_and_boundary");
                let ev_w = alloc_binary_raw(&mut ctx.heap, ev_name);
                let empty_map = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
                invoke_core_bif(
                    ctx,
                    &atoms,
                    &ets,
                    self_pid,
                    event_bif,
                    &[key_w, ev_w, empty_map, empty_map],
                )
            })
            .unwrap()
            .0;
        assert_eq!(res, Err(BifErr::SystemLimit));
    }

    // Oversized view key (> 65_536 bytes) in template/1 also maps to SystemLimit.
    let huge_key = vec![b'k'; 65_537];
    let oversized_tpl = owner
        .with_bif_ctx(|ctx| {
            let key_w = alloc_binary_raw(&mut ctx.heap, &huge_key);
            invoke_core_bif(ctx, &atoms, &ets, self_pid, tpl_bif, &[key_w])
        })
        .unwrap()
        .0;
    assert_eq!(oversized_tpl, Err(BifErr::SystemLimit));
}

#[derive(Assigns, Debug)]
struct SingleStrAssign {
    text: String,
}

#[derive(LiveEvent)]
enum SubBinEvent {
    Check,
}

struct SubBinView;
impl LiveView for SubBinView {
    const NAME: &'static str = "core_sub_bin_view";
    type Assigns = SingleStrAssign;
    type Event = SubBinEvent;
    type Info = SubBinEvent;

    fn template() -> &'static Template<SingleStrAssign> {
        heex!(SingleStrAssign, "<p>{@text}</p>")
    }

    fn mount(
        params: Payload<'_>,
        session: Payload<'_>,
        _: Payload<'_>,
        _ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let mode = session.get_str("mode")?;
        if mode == "oob_key" {
            let err = params.get_str("needle").unwrap_err();
            return Ok(ViewStep::ready(SingleStrAssign {
                text: err.to_string(),
            }));
        }
        if mode == "rows_cap" {
            let wide = ProjectionBudget::new(Limits {
                rows: 2000,
                ..Limits::default()
            });
            let err = params
                .get_with_budget::<KeyedRows<SingleStrAssign>>("rows", &wide)
                .unwrap_err();
            return Ok(ViewStep::ready(SingleStrAssign {
                text: err.to_string(),
            }));
        }
        let val = params.get_str("shifted_key")?;
        Ok(ViewStep::ready(SingleStrAssign { text: val }))
    }

    async fn handle_event(
        _: SubBinEvent,
        a: SingleStrAssign,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(a))
    }
}
register_live_view!(SubBinView);

fn shift_bytes_right(src: &[u8], shift: u8) -> Vec<u8> {
    assert!((1..=7).contains(&shift));
    let mut out = vec![0u8; src.len() + 1];
    let rshift = 8 - shift;
    for (i, &b) in src.iter().enumerate() {
        out[i] |= b >> shift;
        out[i + 1] |= b << rshift;
    }
    out
}

#[test]
fn sub_bin_shifted_projection_oob_key_refusal_and_scoped_row_cap() {
    use dreamvm::__private::core_heap::binary::alloc_sub_bin_raw;

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let self_pid = RawWord::local_pid(0, 1, 22);
    let mount_bif = lookup_core_liveview_bif("mount", 6).unwrap();

    // 1. Shifted HDR_SUB_BIN in both HeapBin (<=64B) and RefcBin (>64B),
    //    for both map key lookup and value extraction, plus TAG_OVERFLOW sub-bin.
    for (is_refc, spill_overflow) in [(false, false), (true, false), (false, true)] {
        let mut owner = RegionOwner::with_capacity(4096, 64);
        let expected_val = if is_refc {
            "shifted-refc-value-".repeat(5)
        } else {
            "shifted-heap-val".to_owned()
        };
        let shifted_key_backing = if is_refc {
            let mut pad = vec![0u8; 64];
            pad.extend_from_slice(&shift_bytes_right(b"shifted_key", 3));
            pad
        } else {
            shift_bytes_right(b"shifted_key", 3)
        };
        let key_byte_off = if is_refc { 64 } else { 0 };
        let shifted_val_backing = shift_bytes_right(expected_val.as_bytes(), 5);

        let mount_res = owner
            .with_bif_ctx(|ctx| {
                let key_w = alloc_binary_raw(&mut ctx.heap, b"core_sub_bin_view");
                let k_orig = alloc_binary_raw(&mut ctx.heap, &shifted_key_backing);
                let v_orig = alloc_binary_raw(&mut ctx.heap, &shifted_val_backing);
                let saved_top = ctx.heap.young_top;
                if spill_overflow {
                    ctx.heap.young_top = ctx.heap.young.len();
                }
                let k_sub = alloc_sub_bin_raw(&mut ctx.heap, 0, 3, k_orig, key_byte_off, 11)
                    .expect("shifted key sub_bin");
                let v_sub = alloc_sub_bin_raw(&mut ctx.heap, 0, 5, v_orig, 0, expected_val.len())
                    .expect("shifted val sub_bin");
                if spill_overflow {
                    ctx.heap.young_top = saved_top;
                    assert_eq!(k_sub.tag(), dreamvm::__private::core_word::TAG_OVERFLOW);
                    assert_eq!(v_sub.tag(), dreamvm::__private::core_word::TAG_OVERFLOW);
                }
                let params_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k_sub, v_sub)]).unwrap();
                let k_mode = alloc_binary_raw(&mut ctx.heap, b"mode");
                let v_mode = alloc_binary_raw(&mut ctx.heap, b"shifted");
                let session_w =
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k_mode, v_mode)]).unwrap();
                let connect_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
                let assigns_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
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
                        assigns_w,
                        RawWord::atom(ATOM_FALSE),
                    ],
                )
                .expect("shifted sub_bin mount ok")
            })
            .unwrap()
            .0;
        let tup = read_tuple_elems(&owner, mount_res);
        let kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, tup[2]);
        assert_eq!(
            decode_utf8_from_owner(&owner, kv_value(&kv, "text")),
            expected_val
        );
    }

    // 2. Out-of-bounds aligned HDR_SUB_BIN key must return ProjectionRefused for BOTH
    //    HDR_REFC_BIN and HDR_HEAP_BIN backings.
    for backing_len in [8usize, 80usize] {
        let mut owner = RegionOwner::with_capacity(4096, 64);
        let backing = vec![b'a'; backing_len];
        let mount_res = owner
            .with_bif_ctx(|ctx| {
                let key_w = alloc_binary_raw(&mut ctx.heap, b"core_sub_bin_view");
                let orig = alloc_binary_raw(&mut ctx.heap, &backing);
                // byte_off = backing_len, byte_len = 6 (matches "needle".len()) -> out of bounds!
                let bad_key = alloc_sub_bin_raw(&mut ctx.heap, 0, 0, orig, backing_len, 6).unwrap();
                let val_w = alloc_binary_raw(&mut ctx.heap, b"x");
                let params_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[(bad_key, val_w)]).unwrap();
                let k_mode = alloc_binary_raw(&mut ctx.heap, b"mode");
                let v_mode = alloc_binary_raw(&mut ctx.heap, b"oob_key");
                let session_w =
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[(k_mode, v_mode)]).unwrap();
                let connect_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
                let assigns_w = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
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
                        assigns_w,
                        RawWord::atom(ATOM_FALSE),
                    ],
                )
                .expect("mount returns error name")
            })
            .unwrap()
            .0;
        let tup = read_tuple_elems(&owner, mount_res);
        let kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, tup[2]);
        assert_eq!(
            decode_utf8_from_owner(&owner, kv_value(&kv, "text")),
            ViewError::ProjectionRefused.to_string(),
            "aligned OOB sub_bin key (backing_len={backing_len}) must report ProjectionRefused"
        );
    }

    // 3. KeyedRows::read with custom Limits { rows: 2000 } must stop at default cap (1024)
    //    before visiting a malformed 1026th entry.
    let mut owner = RegionOwner::with_capacity(32_768, 64);
    let mount_res = owner
        .with_bif_ctx(|ctx| {
            use dreamvm::__private::BifCtxSink;
            use dreamvm::codec::raw::TermSink;
            let mut sink = BifCtxSink::new(ctx, &atoms);
            // Build list: 1025 valid rows followed by a malformed integer at index 1025.
            let mut list = sink
                .write_cons(RawWord::small(999), RawWord::nil())
                .unwrap();
            let k_text = RawWord::atom(atoms.intern("text"));
            let v_text = sink.write_binary(b"ok").unwrap();
            let row_map = sink.write_map_pairs(&[(k_text, v_text)]).unwrap();
            for i in (0..1025i64).rev() {
                let row_tup = sink.write_tuple(&[RawWord::small(i), row_map]).unwrap();
                list = sink.write_cons(row_tup, list).unwrap();
            }
            let k_rows = sink.write_binary(b"rows").unwrap();
            let params_w = sink.write_map_pairs(&[(k_rows, list)]).unwrap();
            let k_mode = sink.write_binary(b"mode").unwrap();
            let v_mode = sink.write_binary(b"rows_cap").unwrap();
            let session_w = sink.write_map_pairs(&[(k_mode, v_mode)]).unwrap();
            let connect_w = sink.write_map_pairs(&[]).unwrap();
            let assigns_w = sink.write_map_pairs(&[]).unwrap();
            let key_w = sink.write_binary(b"core_sub_bin_view").unwrap();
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
                    assigns_w,
                    RawWord::atom(ATOM_FALSE),
                ],
            )
            .expect("mount returns error name")
        })
        .unwrap()
        .0;
    let tup = read_tuple_elems(&owner, mount_res);
    let kv = read_flatmap_atom_keys_and_vals(&owner, &atoms, tup[2]);
    assert_eq!(
        decode_utf8_from_owner(&owner, kv_value(&kv, "text")),
        ViewError::LimitExceeded.to_string(),
        "KeyedRows::read must stop at 1024 before decoding malformed row 1026"
    );
}

#[test]
fn native_codecs_enforce_row_and_route_limits_before_materialization() {
    use dreamvm::__private::BifCtxSink;
    use dreamvm::codec::DecodeError;
    use dreamvm::codec::raw::TermSink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DECODED_ROWS: AtomicUsize = AtomicUsize::new(0);
    #[derive(Debug)]
    struct CountedRow;
    impl<'a> Decode<'a> for CountedRow {
        fn decode_beam<'turn>(
            _: &TurnDecoder<'a, 'turn>,
            _: BrandWord<'turn>,
        ) -> Result<Self, DecodeError> {
            DECODED_ROWS.fetch_add(1, Ordering::SeqCst);
            Ok(Self)
        }
    }

    let atoms = AtomTable::with_bootstrap();
    let mut owner = RegionOwner::with_capacity(32_768, 64);

    // 1. KeyedRows::decode_beam must stop at 1024 rows instead of decoding all 1100.
    DECODED_ROWS.store(0, Ordering::SeqCst);
    let list_raw = owner
        .with_bif_ctx(|ctx| {
            let mut sink = BifCtxSink::new(ctx, &atoms);
            let mut tail = RawWord::nil();
            for i in (0..1100i64).rev() {
                let pair = sink
                    .write_tuple(&[RawWord::small(i), RawWord::small(0)])
                    .unwrap();
                tail = sink.write_cons(pair, tail).unwrap();
            }
            tail
        })
        .unwrap()
        .0;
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
    let dec = TurnDecoder::new(&read, &atoms, &scratch);
    let err = KeyedRows::<CountedRow>::decode_beam(&dec, read.brand(list_raw)).unwrap_err();
    assert!(matches!(err, DecodeError::WrongType { .. }));
    assert_eq!(
        DECODED_ROWS.load(Ordering::SeqCst),
        1024,
        "KeyedRows::decode_beam must not decode past the 1024-row bound"
    );

    // 2. InternalRoute::decode_beam must reject oversized (>65_536 B) binaries before UTF-8/String copy.
    let huge_non_utf8 = vec![0xFFu8; 70_000];
    let bin_raw = owner
        .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, &huge_non_utf8))
        .unwrap()
        .0;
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
    let dec = TurnDecoder::new(&read, &atoms, &scratch);
    let route_err = InternalRoute::decode_beam(&dec, read.brand(bin_raw)).unwrap_err();
    assert_eq!(
        route_err,
        DecodeError::WrongType {
            expected: "validated internal route",
            actual: "oversized binary",
        },
        "oversized route binary must fail size check before UTF-8 decode"
    );

    // 3. Each text wrapper reports its own validation diagnostic, not a shared one.
    let bogus_raw = owner
        .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, b"bogus"))
        .unwrap()
        .0;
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
    let dec = TurnDecoder::new(&read, &atoms, &scratch);
    let bogus_checks = [
        (
            "validated internal route",
            InternalRoute::decode_beam(&dec, read.brand(bogus_raw)).unwrap_err(),
        ),
        (
            "validated SVG number",
            SvgNumber::decode_beam(&dec, read.brand(bogus_raw)).unwrap_err(),
        ),
        (
            "validated SVG viewBox",
            dreamvm_liveview::ViewBox::decode_beam(&dec, read.brand(bogus_raw)).unwrap_err(),
        ),
        (
            "validated SVG translate",
            Translate::decode_beam(&dec, read.brand(bogus_raw)).unwrap_err(),
        ),
        (
            "validated SVG path",
            dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(bogus_raw)).unwrap_err(),
        ),
    ];
    for (expected, err) in bogus_checks {
        assert_eq!(
            err,
            DecodeError::WrongType {
                expected,
                actual: "invalid text",
            },
            "{expected} must name itself when text fails validation"
        );
    }

    // 4. RowKey keeps the integer decoder's precise diagnostics: a bignum past
    //    i64 reports `OutOfRange`, and non-UTF-8 key bytes report `InvalidUtf8`.
    let huge_raw = owner
        .with_bif_ctx(|ctx| {
            let mut sink = BifCtxSink::new(ctx, &atoms);
            sink.write_u64(u64::MAX).unwrap()
        })
        .unwrap()
        .0;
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
    let dec = TurnDecoder::new(&read, &atoms, &scratch);
    let row_int_err = RowKey::decode_beam(&dec, read.brand(huge_raw)).unwrap_err();
    assert_eq!(
        row_int_err,
        DecodeError::OutOfRange { target: "i64" },
        "u64::MAX must keep the integer decoder's range diagnostic"
    );
    let non_utf8_raw = owner
        .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, &[0xFF]))
        .unwrap()
        .0;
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
    let dec = TurnDecoder::new(&read, &atoms, &scratch);
    let row_bin_err = RowKey::decode_beam(&dec, read.brand(non_utf8_raw)).unwrap_err();
    assert_eq!(row_bin_err, DecodeError::InvalidUtf8);

    // 5. SVG ViewBox keeps its uncapped geometry contract even past 65,536 whitespace bytes.
    let padded_vbox = format!("0{}0 1 1", " ".repeat(65_537));
    let vbox_raw = owner
        .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, padded_vbox.as_bytes()))
        .unwrap()
        .0;
    let read_vb = TurnRead::new(
        [
            &owner.young[..owner.young_top],
            &owner.old[..owner.old_top],
            &owner.lit,
            &[],
        ],
        &owner.bins,
    );
    let dec_vb = TurnDecoder::new(&read_vb, &atoms, &scratch);
    let decoded_vb = dreamvm_liveview::ViewBox::decode_beam(&dec_vb, read_vb.brand(vbox_raw))
        .expect("padded ViewBox over 64 KiB must still decode");
    assert_eq!(decoded_vb.to_string(), "0 0 1 1");
}

#[test]
fn url_types_decode_shifted_sub_bin_and_overflow() {
    use dreamvm::__private::core_heap::binary::alloc_sub_bin_raw;

    let atoms = AtomTable::with_bootstrap();

    for spill_overflow in [false, true] {
        let mut owner = RegionOwner::with_capacity(4096, 64);
        let route_text = b"/page?q=1";
        let url_text = b"https://example.com/p";
        let shifted_route_backing = shift_bytes_right(route_text, 3);
        let shifted_url_backing = shift_bytes_right(url_text, 3);

        let ((route_raw, url_raw), overflow) = owner
            .with_bif_ctx(|ctx| {
                let r_orig = alloc_binary_raw(&mut ctx.heap, &shifted_route_backing);
                let u_orig = alloc_binary_raw(&mut ctx.heap, &shifted_url_backing);
                let saved_top = ctx.heap.young_top;
                if spill_overflow {
                    ctx.heap.young_top = ctx.heap.young.len();
                }
                let r_sub = alloc_sub_bin_raw(&mut ctx.heap, 0, 3, r_orig, 0, route_text.len())
                    .expect("route sub_bin");
                let u_sub = alloc_sub_bin_raw(&mut ctx.heap, 0, 3, u_orig, 0, url_text.len())
                    .expect("url sub_bin");
                if spill_overflow {
                    ctx.heap.young_top = saved_top;
                }
                (r_sub, u_sub)
            })
            .unwrap();

        let read = TurnRead::new(
            [
                &owner.young[..owner.young_top],
                &owner.old[..owner.old_top],
                &owner.lit,
                &[],
            ],
            &owner.bins,
        )
        .with_overflow(overflow.as_ref().map(|o| o.words.as_slice()));
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(&read, &atoms, &scratch);

        let route = dreamvm_liveview::InternalRoute::decode_beam(&dec, read.brand(route_raw))
            .expect("InternalRoute from shifted sub_bin");
        assert_eq!(route.as_str(), "/page?q=1");

        let url = dreamvm_liveview::ExternalUrl::decode_beam(&dec, read.brand(url_raw))
            .expect("ExternalUrl from shifted sub_bin");
        assert_eq!(url.as_str(), "https://example.com/p");

        let href = dreamvm_liveview::Href::decode_beam(&dec, read.brand(route_raw))
            .expect("Href from shifted sub_bin (route)");
        assert_eq!(href.as_str(), "/page?q=1");

        let svg_text = b"M0 0L10 20";
        let shifted_svg_backing = shift_bytes_right(svg_text, 3);
        let (svg_raw, svg_overflow) = owner
            .with_bif_ctx(|ctx| {
                let orig = alloc_binary_raw(&mut ctx.heap, &shifted_svg_backing);
                let saved_top = ctx.heap.young_top;
                if spill_overflow {
                    ctx.heap.young_top = ctx.heap.young.len();
                }
                let sub = alloc_sub_bin_raw(&mut ctx.heap, 0, 3, orig, 0, svg_text.len())
                    .expect("svg sub_bin");
                if spill_overflow {
                    ctx.heap.young_top = saved_top;
                }
                sub
            })
            .unwrap();
        let read = TurnRead::new(
            [
                &owner.young[..owner.young_top],
                &owner.old[..owner.old_top],
                &owner.lit,
                &[],
            ],
            &owner.bins,
        )
        .with_overflow(svg_overflow.as_ref().map(|o| o.words.as_slice()));
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let svg = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(svg_raw))
            .expect("SvgPath from shifted sub_bin");
        assert_eq!(svg.as_str(), "M0 0L10 20");
    }

    // Non-whole-byte bitstring must be rejected.
    let mut owner = RegionOwner::with_capacity(4096, 64);
    let bitstring_raw = owner
        .with_bif_ctx(|ctx| {
            let orig = alloc_binary_raw(&mut ctx.heap, b"/page");
            alloc_sub_bin_raw(&mut ctx.heap, 3, 0, orig, 0, 4).expect("bitstring sub_bin")
        })
        .unwrap()
        .0;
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
    let dec = TurnDecoder::new(&read, &atoms, &scratch);

    let err = dreamvm_liveview::InternalRoute::decode_beam(&dec, read.brand(bitstring_raw));
    assert!(err.is_err(), "bitstring must be rejected");
    let err = dreamvm_liveview::ExternalUrl::decode_beam(&dec, read.brand(bitstring_raw));
    assert!(err.is_err(), "bitstring must be rejected");
    let err = dreamvm_liveview::Href::decode_beam(&dec, read.brand(bitstring_raw));
    assert!(err.is_err(), "bitstring must be rejected");
    let err = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(bitstring_raw));
    assert!(err.is_err(), "bitstring must be rejected for SvgPath");
}

#[test]
fn svg_path_accepts_empty_and_common_paths() {
    assert_eq!(dreamvm_liveview::SvgPath::parse("").unwrap().as_str(), "");
    assert_eq!(
        dreamvm_liveview::SvgPath::parse("M0 0L10 20")
            .unwrap()
            .as_str(),
        "M0 0L10 20",
    );
    assert_eq!(
        dreamvm_liveview::SvgPath::parse("M 10,20 L 30,40 Z")
            .unwrap()
            .as_str(),
        "M 10,20 L 30,40 Z",
    );
}

#[test]
fn svg_path_compact_arc_flags() {
    let path = dreamvm_liveview::SvgPath::parse("M0 0a25,25 0 0150,0").unwrap();
    assert_eq!(path.as_str(), "M0 0a25,25 0 0150,0");
}

#[test]
fn svg_path_rejects_negative_arc_radii() {
    let err = dreamvm_liveview::SvgPath::parse("M0 0a-25,25 0 01 50,0");
    assert!(err.is_err(), "negative rx must be rejected");
    let err = dreamvm_liveview::SvgPath::parse("M0 0a25,-25 0 01 50,0");
    assert!(err.is_err(), "negative ry must be rejected");
}

#[test]
fn svg_path_rejects_non_ascii() {
    let s = String::from_utf8(b"M0 0L\xC3\xA9".to_vec()).unwrap();
    let err = dreamvm_liveview::SvgPath::parse(&s);
    assert!(err.is_err(), "non-ASCII must be rejected");
}

#[test]
fn svg_path_max_bytes_boundary() {
    let big = format!("M0 0{}", "L1 2".repeat(16_383));
    assert!(big.len() <= dreamvm_liveview::html::MAX_SVG_PATH_BYTES);
    dreamvm_liveview::SvgPath::parse(&big).expect("at limit should succeed");

    let over = format!("M0 0{}", "L1 2".repeat(16_384));
    assert!(over.len() > dreamvm_liveview::html::MAX_SVG_PATH_BYTES);
    assert!(
        dreamvm_liveview::SvgPath::parse(&over).is_err(),
        "over limit must be rejected"
    );
}

#[test]
fn svg_path_strict_gives_byte_offset() {
    let err = dreamvm_liveview::SvgPath::parse_strict("M0 0X5").unwrap_err();
    assert_eq!(err.offset(), 4);
}

#[test]
fn svg_path_from_str_and_try_from() {
    use std::str::FromStr;
    let p = dreamvm_liveview::SvgPath::from_str("M0 0").unwrap();
    assert_eq!(p.as_str(), "M0 0");
    let p2 = dreamvm_liveview::SvgPath::try_from("M10 20".to_string()).unwrap();
    assert_eq!(p2.as_str(), "M10 20");
}

#[test]
fn svg_path_decode_beam_boundary() {
    use dreamvm::__private::core_heap::binary::alloc_sub_bin_raw;
    use dreamvm::codec::DecodeError;

    let atoms = AtomTable::with_bootstrap();

    // Build a valid SVG path that is exactly MAX_SVG_PATH_BYTES (65_536) bytes.
    let prefix = "M0 0";
    let segment = "L1 2";
    let repeats = (dreamvm_liveview::html::MAX_SVG_PATH_BYTES - prefix.len()) / segment.len();
    let at_cap = format!("{prefix}{}", segment.repeat(repeats));
    assert_eq!(at_cap.len(), dreamvm_liveview::html::MAX_SVG_PATH_BYTES);

    // 1. Normal heap binary at exactly the cap: must succeed.
    {
        let mut owner = RegionOwner::with_capacity(70_000, 64);
        let raw = owner
            .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, at_cap.as_bytes()))
            .unwrap()
            .0;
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
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let svg = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(raw))
            .expect("at-cap path must decode");
        assert_eq!(svg.as_str(), at_cap);
    }

    // 2. Normal heap binary one byte over the cap: must fail with "oversized binary".
    let over_cap = format!("{at_cap}0");
    assert_eq!(
        over_cap.len(),
        dreamvm_liveview::html::MAX_SVG_PATH_BYTES + 1
    );
    {
        let mut owner = RegionOwner::with_capacity(70_000, 64);
        let raw = owner
            .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, over_cap.as_bytes()))
            .unwrap()
            .0;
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
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let err = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(raw)).unwrap_err();
        assert_eq!(
            err,
            DecodeError::WrongType {
                expected: "validated SVG path",
                actual: "oversized binary",
            },
        );
    }

    // 3. Shifted sub-binary at exactly the cap: must succeed.
    for spill_overflow in [false, true] {
        let shifted_backing = shift_bytes_right(at_cap.as_bytes(), 3);
        let mut owner = RegionOwner::with_capacity(70_000, 64);
        let (raw, overflow) = owner
            .with_bif_ctx(|ctx| {
                let orig = alloc_binary_raw(&mut ctx.heap, &shifted_backing);
                let saved_top = ctx.heap.young_top;
                if spill_overflow {
                    ctx.heap.young_top = ctx.heap.young.len();
                }
                let sub = alloc_sub_bin_raw(&mut ctx.heap, 0, 3, orig, 0, at_cap.len())
                    .expect("shifted sub_bin at cap");
                if spill_overflow {
                    ctx.heap.young_top = saved_top;
                }
                sub
            })
            .unwrap();
        let read = TurnRead::new(
            [
                &owner.young[..owner.young_top],
                &owner.old[..owner.old_top],
                &owner.lit,
                &[],
            ],
            &owner.bins,
        )
        .with_overflow(overflow.as_ref().map(|o| o.words.as_slice()));
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let svg = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(raw))
            .expect("shifted at-cap path must decode");
        assert_eq!(svg.as_str(), at_cap);
    }

    // 4. Shifted sub-binary one byte over the cap: must fail.
    for spill_overflow in [false, true] {
        let shifted_backing = shift_bytes_right(over_cap.as_bytes(), 3);
        let mut owner = RegionOwner::with_capacity(70_000, 64);
        let (raw, overflow) = owner
            .with_bif_ctx(|ctx| {
                let orig = alloc_binary_raw(&mut ctx.heap, &shifted_backing);
                let saved_top = ctx.heap.young_top;
                if spill_overflow {
                    ctx.heap.young_top = ctx.heap.young.len();
                }
                let sub = alloc_sub_bin_raw(&mut ctx.heap, 0, 3, orig, 0, over_cap.len())
                    .expect("shifted sub_bin over cap");
                if spill_overflow {
                    ctx.heap.young_top = saved_top;
                }
                sub
            })
            .unwrap();
        let read = TurnRead::new(
            [
                &owner.young[..owner.young_top],
                &owner.old[..owner.old_top],
                &owner.lit,
                &[],
            ],
            &owner.bins,
        )
        .with_overflow(overflow.as_ref().map(|o| o.words.as_slice()));
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let err = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(raw)).unwrap_err();
        assert_eq!(
            err,
            DecodeError::WrongType {
                expected: "validated SVG path",
                actual: "oversized binary",
            },
        );
    }

    // 5. Non-UTF-8 binary (at cap): must fail with InvalidUtf8.
    {
        let mut non_utf8 = vec![0xFFu8; dreamvm_liveview::html::MAX_SVG_PATH_BYTES];
        non_utf8[0] = b'M';
        let mut owner = RegionOwner::with_capacity(70_000, 64);
        let raw = owner
            .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, &non_utf8))
            .unwrap()
            .0;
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
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let err = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(raw)).unwrap_err();
        assert_eq!(err, DecodeError::InvalidUtf8);
    }

    // 6. Invalid UTF-8 at cap via shifted sub-binary.
    {
        let non_utf8 = vec![0xFFu8; dreamvm_liveview::html::MAX_SVG_PATH_BYTES];
        let shifted = shift_bytes_right(&non_utf8, 3);
        let mut owner = RegionOwner::with_capacity(70_000, 64);
        let (raw, overflow) = owner
            .with_bif_ctx(|ctx| {
                let orig = alloc_binary_raw(&mut ctx.heap, &shifted);
                alloc_sub_bin_raw(&mut ctx.heap, 0, 3, orig, 0, non_utf8.len())
                    .expect("shifted non-UTF-8")
            })
            .unwrap();
        let read = TurnRead::new(
            [
                &owner.young[..owner.young_top],
                &owner.old[..owner.old_top],
                &owner.lit,
                &[],
            ],
            &owner.bins,
        )
        .with_overflow(overflow.as_ref().map(|o| o.words.as_slice()));
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let err = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(raw)).unwrap_err();
        assert_eq!(err, DecodeError::InvalidUtf8);
    }

    // 7. Partial-bit (non-byte-aligned bitstring) must be rejected.
    {
        let mut owner = RegionOwner::with_capacity(4096, 64);
        let raw = owner
            .with_bif_ctx(|ctx| {
                let orig = alloc_binary_raw(&mut ctx.heap, b"M0 0L1 2");
                alloc_sub_bin_raw(&mut ctx.heap, 3, 0, orig, 0, 7).expect("bitstring sub_bin")
            })
            .unwrap()
            .0;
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
        let dec = TurnDecoder::new(&read, &atoms, &scratch);
        let err = dreamvm_liveview::SvgPath::decode_beam(&dec, read.brand(raw)).unwrap_err();
        assert_eq!(
            err,
            DecodeError::WrongType {
                expected: "UTF-8 binary",
                actual: "bitstring",
            },
        );
    }
}
