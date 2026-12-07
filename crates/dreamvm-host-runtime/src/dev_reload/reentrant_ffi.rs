#![deny(unsafe_code)]
//! Narrow audited C-ABI seam (`< 200` LOC, non-release `dev-reload` only) backing
//! [`super::reentrant_bridge`] (`#![forbid(unsafe_code)]`). Only five `unsafe extern "C" fn`
//! entrypoints exist; all opaque handles use safe token tables (`HOST_CTX` / `HandleTable`).

use super::reentrant_bridge::{self as br, ffi_types::*};
use core::cell::{Cell, RefCell};
use core::{ffi::c_void, mem::size_of, ptr};
std::thread_local! {
    static ACTIVE_OPS: Cell<*const Ops> = const { Cell::new(ptr::null()) };
    static HOST_CTX: RefCell<Vec<(usize, *mut c_void)>> = const { RefCell::new(Vec::new()) };
}
type Parts<'a, const Z: bool> = (u64, u64, &'a [u64], &'a [TrustedBin<Z>], &'a [DevColdEntry]);
#[repr(transparent)]
pub(super) struct TrustedView<const ZC: bool>(View);
#[repr(transparent)]
pub(super) struct TrustedBin<const ZC: bool>(DevBinView);
pub(super) struct ActiveOps<'a>(&'a Ops);

// SAFETY: Private pointer primitives and the five audited `unsafe extern "C" fn` entrypoints
// enforce `dev_abi` preconditions under the verified `AbiStamp`.
#[allow(unsafe_code)]
mod raw {
    use super::*;
    pub(super) unsafe fn slice<'a, T>(p: *const T, n: usize) -> Option<&'a [T]> {
        if n == 0 {
            return Some(&[]);
        }
        let ok = !p.is_null() && p.is_aligned() && n.checked_mul(size_of::<T>())? <= MAX_SLICE;
        ok.then(|| unsafe { core::slice::from_raw_parts(p, n) })
    }
    pub(super) unsafe fn rref<'a, T>(p: *const c_void) -> Option<&'a T> {
        (!p.is_null() && p.cast::<T>().is_aligned()).then(|| unsafe { &*p.cast() })
    }
    pub(super) unsafe fn rpre<T: Copy>(p: *const T) -> Option<T> {
        (!p.is_null() && unsafe { ptr::read_unaligned(p.cast::<usize>()) } == size_of::<T>())
            .then(|| unsafe { ptr::read_unaligned(p) })
    }
    pub(super) unsafe fn rops<'a>(p: *const Ops) -> Option<&'a Ops> {
        let ok = !p.is_null() && p.is_aligned();
        let sz = ok.then(|| unsafe { ptr::read_unaligned(p.cast::<usize>()) })?;
        (sz == size_of::<Ops>())
            .then(|| unsafe { &*p })
            .filter(|o| o.schema_version == SCHEMA_V)
    }
    unsafe fn rstr(s: Str) -> Option<Option<&'static str>> {
        if s.ptr.is_null() {
            return (s.len == 0).then_some(None);
        }
        let b = unsafe { slice(s.ptr, s.len)? };
        core::str::from_utf8(b).ok().map(Some)
    }
    unsafe fn turn_parts(v: &Turn) -> Option<br::TurnParts<'_>> {
        let w = v.word_slices();
        let [y, o, l, ovf, args] = w.map(|(p, n)| unsafe { slice(p.cast(), n) });
        let bins = unsafe { rref(v.bins_ptr)? };
        Some(br::TurnParts([y?, o?, l?, &[]], ovf?, bins, args?))
    }
    fn set_ops(o: &Ops) -> impl Drop {
        let prev = ACTIVE_OPS.with(|c| c.replace(o));
        br::defer(move || ACTIVE_OPS.with(|c| c.set(prev)))
    }
    pub unsafe extern "C" fn leaf_start<E: br::SealedLeafStart>(p: *mut Env) -> Out {
        br::guard_start(|| unsafe {
            let e = rpre(p)?;
            let o = rops(e.host)?;
            let tv = slice(e.args_ptr.cast(), e.args_len)?;
            let turn = turn_parts(&e.turn);
            let _g = set_ops(o);
            Some(br::leaf_start_safe::<E>(o, tv, turn))
        })
    }
    pub unsafe extern "C" fn leaf_resume<const K: u8>(t: Ctx, i: ResIn, op: *const Ops) -> Step {
        br::guard_step(|| unsafe {
            let o = rops(op).filter(|_| i.struct_size == size_of::<ResIn>())?;
            let _g = set_ops(o);
            let vs = (&TrustedView(i.payload_a), &TrustedView(i.payload_b));
            Some(br::leaf_resume_safe(K, t.addr(), &i, vs))
        })
    }
    pub unsafe extern "C" fn submit_bif(c: Ctx, cn: Str, rp: *const Reg) {
        br::submit_guarded(c, || unsafe {
            let r = rpre(rp)?;
            let q = |d| rstr(d).map(Option::unwrap_or_default);
            let ss = [r.module, r.function, r.native_impl, r.origin].map(q);
            br::stage_reentrant_reg(q(cn)?, r, ss, rstr(r.error_info_module)?)
        });
    }
    pub unsafe extern "C" fn host_intern(c: Ctx, p: *const u8, l: usize) -> u32 {
        br::guard_atom(|| unsafe { slice(p, l) }.map(|b| br::host_intern_safe(c, b)))
    }
    pub unsafe extern "C" fn host_alloc(c: Ctx, v: View, o: *mut Owned) -> u32 {
        br::guard_status(|| {
            if o.is_null() {
                return DevStatus::AbiError as u32;
            }
            let (st, s) = br::host_alloc_safe(c, &TrustedView::<false>(v));
            unsafe { ptr::write_unaligned(o, s) };
            st
        })
    }
}
pub(super) use raw::{host_alloc, host_intern, leaf_resume, leaf_start, submit_bif};

// SAFETY: `TrustedView`/`TrustedBin` are minted solely inside `raw` or `ActiveOps::thread`;
// `ZC` is `true` strictly host->leaf where `tracked_bin_opaque` points to `&Arc<TrackedBinBox>`.
#[allow(unsafe_code)]
impl<const ZC: bool> TrustedView<ZC> {
    pub(super) fn parts(&self) -> Option<Parts<'_, ZC>> {
        let v = &self.0;
        let w = unsafe { raw::slice(v.words_ptr, v.words_len)? };
        let b = unsafe { raw::slice(v.bins_ptr.cast(), v.bins_len)? };
        let c = unsafe { raw::slice(v.cold_ptr, v.cold_len)? };
        Some((v.vm_table_id, v.root_raw, w, b, c))
    }
    pub(super) fn read_bin(tb: &TrustedBin<ZC>) -> Option<br::RawBinView<'_>> {
        let b = &tb.0;
        let bytes = unsafe { raw::slice(b.ptr, b.len)? };
        Some(br::RawBinView::new(bytes, b, None))
    }
}
// SAFETY: `ActiveOps` borrows a live call-scoped `DevHostOps` whose table layouts passed `AbiStamp`.
#[allow(unsafe_code)]
impl<'a> ActiveOps<'a> {
    pub(super) const fn raw(&self) -> &'a Ops {
        self.0
    }
    pub(super) fn tables(&self) -> Option<Tabs<'a>> {
        let (o, c) = (self.0, self.0.host_ctx);
        let r: &ColdTab = unsafe { raw::rref((o.host_resources_ptr)(c))? };
        let a = (r.table_id() as u64 == o.vm_table_id)
            .then(|| unsafe { raw::rref((o.host_atoms_ptr)(c)) })??;
        Some((a, unsafe { raw::rref((o.host_nodes_ptr)(c)) }, r))
    }
    pub(super) fn owner(&self) -> Option<CoreResourceOwner> {
        let p = (self.0.clone_owner)(self.0.host_ctx);
        let out = unsafe { raw::rref::<CoreResourceOwner>(p) }.cloned();
        if !p.is_null() {
            br::c_guard(|| (self.0.drop_owner)(p), |_| {});
        }
        out
    }
    pub(super) fn intern(&self, s: &str) -> u32 {
        unsafe { (self.0.intern_atom)(self.0.host_ctx, s.as_ptr(), s.len()) }
    }
    pub(super) fn alloc(&self, p: &PSlab) -> (u32, Owned) {
        let mut s = Owned::empty();
        let st = unsafe { (self.0.alloc_slab)(self.0.host_ctx, p.view(), &mut s) };
        (st, s)
    }
    pub(super) fn thread<R>(&self, op: br::LeafThreadOp, k: impl br::ThreadDec<R>) -> R {
        let s = br::StepSlabGuard(op.dispatch(self.0));
        k.decode(
            &s.0,
            &TrustedView(s.0.slab_a.view),
            &TrustedView(s.0.slab_b.view),
        )
    }
}
pub(super) struct SendSlab(pub(super) PSlab);
// SAFETY: `PinnedDevSlab`'s `DevBinView` pointers reference immutable `Arc<TrackedBinBox>`s owned by `self.det`.
#[allow(unsafe_code)]
unsafe impl Send for SendSlab {}

pub(super) fn with_active_ops<R>(f: impl FnOnce(ActiveOps<'_>) -> R) -> Option<R> {
    // SAFETY: `ACTIVE_OPS` is written exclusively inside `raw::leaf_{start,resume}`.
    #[allow(unsafe_code)]
    let o = unsafe { raw::rops(ACTIVE_OPS.with(Cell::get))? };
    Some(f(ActiveOps(o)))
}
pub(super) fn with_host_ctx<R>(tok: Ctx, f: impl FnOnce(&mut HCtx<'_>) -> R) -> Option<R> {
    let e = HOST_CTX.with(|s| br::pop_ctx(&mut s.borrow_mut(), tok.addr()))?;
    let _g = br::defer(move || HOST_CTX.with(|s| s.borrow_mut().push(e)));
    // SAFETY: Uniquely checked out from current thread's live `invoke_host` call.
    #[allow(unsafe_code)]
    Some(f(unsafe { &mut *e.1.cast::<HCtx<'_>>() }))
}
// SAFETY: Pinned views and `ops` stay live across `f`; `f` passed `AbiStamp` verification.
#[allow(unsafe_code)]
pub(super) fn invoke_host(c: &mut HCtx<'_>, call: br::HostInvoke<'_>) -> br::HostInvokeOut {
    let (vm, tok, dg, pid) = (c.vm_id(), br::next_host_token(), c.dylib_gen, c.caller_pid);
    HOST_CTX.with(|s| s.borrow_mut().push((tok, ptr::from_mut(c).cast())));
    let _g = br::defer(move || HOST_CTX.with(|s| s.borrow_mut().retain(|(t, _)| *t != tok)));
    let o = br::make_host_ops(ptr::without_provenance_mut(tok), dg, pid, vm);
    match call {
        br::HostInvoke::Start(f, a) => {
            let vs = br::collect_views(a);
            let r = br::host_start_guard(vm, || unsafe { f(&mut br::start_env(a, &vs, &o)) });
            br::HostInvokeOut::Start(r)
        }
        br::HostInvoke::Resume(f, r) => {
            let p = ptr::without_provenance_mut(r.state_tok);
            let s = br::host_step_guard(vm, || unsafe { f(p, r.into_raw(), &o) });
            br::HostInvokeOut::Resume(s)
        }
    }
}
