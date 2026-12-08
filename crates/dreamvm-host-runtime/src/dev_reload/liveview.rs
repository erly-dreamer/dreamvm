#![forbid(unsafe_code)]

//! Routes `dreamvm_liveview` calls to the leaf crate that registered the view.
//!
//! Several leaf crates can each link `dreamvm-liveview`, so its BIFs cannot
//! belong to whichever crate loaded last. The host owns the BIF rows and picks
//! a leaf by view name on every call.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, PoisonError, RwLock, Weak};

use dreamvm_core_bif::dev_abi::{
    DevLiveViewCallback, DevLiveViewProvider, DevStartMode, HostStaticLiveViewName, LiveViewRouter,
    install_liveview_router,
};
use dreamvm_core_bif::registry::CoreBifRegistry;
use dreamvm_core_bif::{
    BIF_RAW, BifErr, BifRet, BifVal, CoreBifEnv, CoreBifFn, CoreBifRegistration, ReentrantBifEntry,
    ReentrantBifSchedule, ReentrantStartErr, ReentrantStartOutcome,
};
use dreamvm_core_heap::binary::binary_byte_size_raw;
use dreamvm_core_word::RawWord;

use crate::dev_reload::reentrant_bridge::{
    DevGenerationRecord, host_dev_reentrant_start, register_dev_reentrant_gen,
};
use crate::native_children::NativeChildHost;
use crate::reentrant_bif::unreachable_reentrant_bif_stub;

/// BEAM module the router serves.
pub(super) const MODULE: &str = "dreamvm_liveview";
/// Package the router's BIF rows are recorded under. Rows recorded under a
/// leaf crate would retire with that crate's next generation.
const ROUTER_PACKAGE: &str = "dreamvm-liveview";
/// Longest view name read off the caller's heap.
const MAX_VIEW_NAME_BYTES: i64 = 65_536;

/// Identity of one `DevReloadRegistry`, held by that registry. A view name
/// stays claimed while the registry that loaded it is alive.
#[derive(Default)]
pub(super) struct RegistryOwner(Arc<()>);

/// One loaded generation of one leaf crate's LiveView entry points.
struct LeafLiveViews {
    /// Package names repeat across projects. Within one registry `crate_name`
    /// identifies a leaf, because the registry refuses a second crate of that name.
    registry: Weak<()>,
    crate_name: Box<str>,
    render_gen: u64,
    template: CoreBifFn,
    render_dynamics: CoreBifFn,
    /// `dev_entry_id`s in [`DevLiveViewCallback::ALL`] order.
    lifecycle: [u64; 4],
}

impl LeafLiveViews {
    fn is_from(&self, owner: &RegistryOwner, crate_name: &str) -> bool {
        *self.crate_name == *crate_name
            && core::ptr::eq(self.registry.as_ptr(), Arc::as_ptr(&owner.0))
    }
}

type LiveViewSlot = Arc<LeafLiveViews>;

#[derive(Default)]
struct DevLiveViewTable {
    /// Newest generation of every registered view.
    current: HashMap<&'static str, LiveViewSlot>,
    /// Every generation that ever served a view, keyed by `render_gen`.
    /// Phoenix can hold a render closure across any number of reloads, and
    /// `RTLD_NODELETE` keeps its code mapped, so entries are never removed.
    /// The template fingerprint cannot be the key: `{@count}` and
    /// `{@total}` in the same markup share one.
    paired: HashMap<(&'static str, u64), LiveViewSlot>,
}

static DEV_LIVEVIEW_TABLE: LazyLock<RwLock<DevLiveViewTable>> = LazyLock::new(RwLock::default);
/// Process-wide rather than per crate, so a view that moves between crates
/// never reuses a number. `0` means linked into the host.
static NEXT_RENDER_GEN: AtomicU64 = AtomicU64::new(1);

static ROUTER: LiveViewRouter = LiveViewRouter {
    enabled,
    template,
    template_paired,
    render_dynamics,
    render_dynamics_paired,
    start,
};

/// The calling VM's own opt-in. The table is process-wide, so a host that links
/// `dreamvm-liveview` would otherwise serve leaf views on every VM it runs.
fn enabled(env: &CoreBifEnv<'_, '_, '_>) -> bool {
    NativeChildHost::for_vm(env.meta.atoms)
        .and_then(|host| host.node.core().current_code_server())
        .is_some_and(|code| code.is_dev_reload_enabled())
}

/// Makes `views` the complete set that `owner`'s `crate_name` serves, or changes
/// nothing and returns why. On success returns the BIF rows this process routes.
pub(super) fn publish(
    owner: &RegistryOwner,
    crate_name: &str,
    dylib_gen: u32,
    views: &[(&'static str, u64)],
    providers: &[&'static DevLiveViewProvider],
) -> Result<Vec<(String, String, u32)>, String> {
    let mut table = DEV_LIVEVIEW_TABLE
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    let provider = match (providers, views) {
        (_, []) => None,
        ([provider], _) => Some(*provider),
        ([], _) => return Err("it registers views without `dreamvm-liveview`".to_owned()),
        _ => return Err("it links more than one `dreamvm-liveview`".to_owned()),
    };
    let mut names = HashSet::new();
    for &(name, _) in views {
        if !names.insert(name) {
            return Err(format!("view `{name}` is registered twice"));
        }
        if inventory::iter::<HostStaticLiveViewName>
            .into_iter()
            .any(|linked| linked.name == name)
        {
            return Err(format!(
                "view `{name}` is compiled into the host executable"
            ));
        }
        if let Some(slot) = table.current.get(name)
            && !slot.is_from(owner, crate_name)
            && slot.registry.strong_count() > 0
        {
            let whose = if *slot.crate_name == *crate_name {
                "a different crate named "
            } else {
                ""
            };
            return Err(format!(
                "view `{name}` is already registered by {whose}`{}`; rename it, or remove it \
                 there and reload that crate first",
                slot.crate_name
            ));
        }
    }

    let slot = provider
        .map(|provider| leaf_live_views(owner, crate_name, dylib_gen, provider))
        .transpose()?;
    let retired = table.current.len();
    table
        .current
        .retain(|name, slot| !slot.is_from(owner, crate_name) || names.contains(name));
    let retired = retired != table.current.len();
    if let Some(slot) = slot {
        for &name in &names {
            table.current.insert(name, Arc::clone(&slot));
            table
                .paired
                .insert((name, slot.render_gen), Arc::clone(&slot));
        }
        install_liveview_router(&ROUTER);
    } else if !retired {
        return Ok(Vec::new());
    }
    drop(table);

    Ok(router_rows()
        .iter()
        .filter(|row| CoreBifRegistry::upsert_dev_bif(row, ROUTER_PACKAGE, dylib_gen).is_some())
        .map(|row| (row.module.to_owned(), row.function.to_owned(), row.arity))
        .collect())
}

fn leaf_live_views(
    owner: &RegistryOwner,
    crate_name: &str,
    dylib_gen: u32,
    provider: &DevLiveViewProvider,
) -> Result<LiveViewSlot, String> {
    let mut lifecycle = [0; 4];
    for (entry_id, reg) in lifecycle.iter_mut().zip(&provider.lifecycle) {
        let (Some(schedule), Some(start_mode)) = (
            ReentrantBifSchedule::from_u8(reg.schedule),
            DevStartMode::from_u8(reg.start_mode),
        ) else {
            return Err("its callback descriptors are invalid".to_owned());
        };
        *entry_id = register_dev_reentrant_gen(DevGenerationRecord {
            crate_name: ROUTER_PACKAGE,
            dylib_gen,
            schedule,
            error_info_module: None,
            start_mode,
            start_fn: reg.start_fn,
            resume_fn: reg.resume_fn,
            drop_fn: reg.drop_fn,
        });
    }
    Ok(Arc::new(LeafLiveViews {
        registry: Arc::downgrade(&owner.0),
        crate_name: crate_name.into(),
        render_gen: NEXT_RENDER_GEN.fetch_add(1, Ordering::Relaxed),
        template: provider.template,
        render_dynamics: provider.render_dynamics,
        lifecycle,
    }))
}

fn router_rows() -> [CoreBifRegistration; 8] {
    let row = |function, arity, func, start: Option<_>| CoreBifRegistration {
        module: MODULE,
        function,
        arity,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: start.is_some(),
        func,
        reentrant: start.map(|start| ReentrantBifEntry {
            schedule: ReentrantBifSchedule::Async,
            start,
            error_info_module: None,
            dev_entry_id: 0,
        }),
        native_impl: ROUTER_PACKAGE,
        origin: module_path!(),
    };
    let callback = |callback: DevLiveViewCallback, start| {
        let (function, arity) = callback.name_arity();
        row(function, arity, unreachable_reentrant_bif_stub, Some(start))
    };
    [
        row("template", 1, template, None),
        row("template_paired", 2, template_paired, None),
        row("render_dynamics", 3, render_dynamics, None),
        row("render_dynamics_paired", 4, render_dynamics_paired, None),
        callback(DevLiveViewCallback::Mount, start_row::<0>),
        callback(DevLiveViewCallback::HandleEvent, start_row::<1>),
        callback(DevLiveViewCallback::HandleInfo, start_row::<2>),
        callback(DevLiveViewCallback::HandleParams, start_row::<3>),
    ]
}

fn view_name(env: &CoreBifEnv<'_, '_, '_>, args: &[BifVal<'_>]) -> Result<String, BifErr> {
    let raw = args.first().ok_or(BifErr::BadArity)?.raw(BIF_RAW);
    let size = binary_byte_size_raw(&env.ctx.heap, raw).map_err(|_| BifErr::BadArg)?;
    if size.as_small().is_none_or(|n| n > MAX_VIEW_NAME_BYTES) {
        return Err(BifErr::SystemLimit);
    }
    // Accepts a whole-byte binary that starts at any bit offset.
    env.copy_aligned_bitstring_bytes(raw)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or(BifErr::BadArg)
}

fn current(env: &CoreBifEnv<'_, '_, '_>, args: &[BifVal<'_>]) -> Result<LiveViewSlot, BifErr> {
    let name = view_name(env, args)?;
    DEV_LIVEVIEW_TABLE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .current
        .get(name.as_str())
        .cloned()
        .ok_or(BifErr::BadArg)
}

/// The generation that served view `args[0]` under the `RenderGen` word.
fn paired(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    render_gen: BifVal<'_>,
) -> Result<LiveViewSlot, BifErr> {
    let name = view_name(env, args)?;
    let render_gen = render_gen
        .raw(BIF_RAW)
        .as_small()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or(BifErr::BadArg)?;
    DEV_LIVEVIEW_TABLE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .paired
        .get(&(name.as_str(), render_gen))
        .cloned()
        .ok_or(BifErr::BadArg)
}

fn template<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match current(env, args) {
        Ok(slot) => env.enter_dev_leaf(|env| (slot.template)(env, args)),
        Err(err) => BifRet::err(err),
    }
}

fn template_paired<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [template_args @ .., render_gen] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match paired(env, template_args, *render_gen) {
        Ok(slot) => env.enter_dev_leaf(|env| (slot.template)(env, template_args)),
        Err(err) => BifRet::err(err),
    }
}

fn render_dynamics<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match current(env, args) {
        Ok(slot) => env.enter_dev_leaf(|env| (slot.render_dynamics)(env, args)),
        Err(err) => BifRet::err(err),
    }
}

fn render_dynamics_paired<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dynamics_args @ .., render_gen] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match paired(env, dynamics_args, *render_gen) {
        Ok(slot) => env.enter_dev_leaf(|env| (slot.render_dynamics)(env, dynamics_args)),
        Err(err) => BifRet::err(err),
    }
}

fn start<'ctx, 'call, 'vm>(
    callback: DevLiveViewCallback,
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    caller_pid: RawWord,
) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
    let slot = current(env, args).map_err(ReentrantStartErr::Fast)?;
    let render_gen = RawWord::small(slot.render_gen as i64);
    let mut leaf_args = args.to_vec();
    leaf_args.push(env.ctx.brand_raw(render_gen));
    let entry_id = slot.lifecycle[callback as usize];
    host_dev_reentrant_start(env, &leaf_args, caller_pid, 0, entry_id)
}

/// `ReentrantStartFn` for `DevLiveViewCallback::ALL[CALLBACK]`.
fn start_row<'ctx, 'call, 'vm, const CALLBACK: usize>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    caller_pid: RawWord,
    _dylib_gen: u32,
    _dev_entry_id: u64,
) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
    start(DevLiveViewCallback::ALL[CALLBACK], env, args, caller_pid)
}
