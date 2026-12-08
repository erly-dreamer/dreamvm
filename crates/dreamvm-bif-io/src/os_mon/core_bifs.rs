//! Native BIF registrations for `os_mon:init/1` and `os_mon:stop/1`.

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_word::{ATOM_OK, RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE};

fn alloc_tuple(env: &mut CoreBifEnv<'_, '_, '_>, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let need = 1 + elems.len();
    let top = env.ctx.heap.young_top;
    if let Some(dst) = env.ctx.heap.young.get_mut(top..top + need) {
        dst[0] = RawWord::tuple_header(elems.len());
        dst[1..].copy_from_slice(elems);
        env.ctx.heap.young_top = top + need;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_tuple(elems)
    }
}

fn alloc_cons(env: &mut CoreBifEnv<'_, '_, '_>, head: RawWord, tail: RawWord) -> RawWord {
    let top = env.ctx.heap.young_top;
    if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 2) {
        dst[0] = head;
        dst[1] = tail;
        env.ctx.heap.young_top = top + 2;
        RawWord::direct(TAG_CONS, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_cons(head, tail)
    }
}

fn alloc_list(env: &mut CoreBifEnv<'_, '_, '_>, items: &[RawWord]) -> RawWord {
    let mut acc = RawWord::nil();
    for &item in items.iter().rev() {
        acc = alloc_cons(env, item, acc);
    }
    acc
}

fn build_child_spec(
    env: &mut CoreBifEnv<'_, '_, '_>,
    service: &'static str,
    native_type: &'static str,
) -> RawWord {
    let service_atom = RawWord::atom(env.meta.atoms.intern(service));
    let native_atom = RawWord::atom(env.meta.atoms.intern(native_type));
    let dreamvm_native = RawWord::atom(env.meta.atoms.intern("dreamvm_native"));
    let spawn_link = RawWord::atom(env.meta.atoms.intern("spawn_link"));
    let permanent = RawWord::atom(env.meta.atoms.intern("permanent"));
    let worker = RawWord::atom(env.meta.atoms.intern("worker"));
    let start_args = alloc_list(env, &[native_atom, RawWord::nil(), service_atom]);
    let start = alloc_tuple(env, &[dreamvm_native, spawn_link, start_args]);
    let modules = alloc_list(env, &[service_atom]);
    alloc_tuple(
        env,
        &[
            service_atom,
            start,
            permanent,
            RawWord::small(2_000),
            worker,
            modules,
        ],
    )
}

fn cbif_os_mon_init_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [arg0] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    if !arg0.raw(BIF_RAW).is_nil() {
        let fc = RawWord::atom(env.meta.atoms.intern("function_clause"));
        return raise_cold_raw(ExcClass::Error, fc);
    }
    let enabled =
        dreamvm_resources::vm_settings::with_current_os_monitor(|state| state.start_workers());
    let one_for_one = RawWord::atom(env.meta.atoms.intern("one_for_one"));
    let flags = alloc_tuple(
        env,
        &[one_for_one, RawWord::small(4), RawWord::small(3_600)],
    );
    let mut children = RawWord::nil();
    for (is_enabled, service, native_type) in [
        (enabled.2, "cpu_sup", "dreamvm_os_mon_cpu_sup"),
        (enabled.1, "memsup", "dreamvm_os_mon_memsup"),
        (enabled.0, "disksup", "dreamvm_os_mon_disksup"),
    ] {
        if is_enabled {
            let child = build_child_spec(env, service, native_type);
            children = alloc_cons(env, child, children);
        }
    }
    let sup = alloc_tuple(env, &[flags, children]);
    let res = alloc_tuple(env, &[RawWord::atom(ATOM_OK), sup]);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, res))
}

fn cbif_os_mon_stop_1<'call>(
    _env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 1 {
        return BifRet::err(BifErr::BadArity);
    }
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| state.stop_config());
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::atom(ATOM_OK),
    ))
}

inventory::submit! {
    CoreBifRegistration {
        module: "os_mon",
        function: "init",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_os_mon_init_1,
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_os_mon_init_1"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "os_mon",
        function: "stop",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_os_mon_stop_1,
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_os_mon_stop_1"),
    }
}

/// Link anchor retaining `os_mon` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_os_mon_init_1 as *const (),
        cbif_os_mon_stop_1 as *const (),
    ];
    core::hint::black_box(fns).len()
}
