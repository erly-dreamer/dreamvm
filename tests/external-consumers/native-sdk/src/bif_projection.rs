use std::time::Duration;

use sdk::bif::{BifAsyncCtx, BifCallError, BifEnv, BifErr, BifFailure, BifVal, TermView, bif};
use sdk::prelude::*;
use sdk::process::raw::EtfTerm;

type Projection = (Bytes, Bytes);

#[bif(raw, elixir = "NativeSdkConsumer.Projection", arity = 2)]
fn project<'call>(
    env: &mut BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> Result<BifVal<'call>, BifFailure<'call>> {
    let cap: usize = env.decode(args[1])?;
    env.charge_items(2);
    let TermView::Map(map) = env.view(args[0]) else {
        return Err(BifFailure::BadMap(args[0]));
    };
    let label = map.get_atom("label").ok_or(BifErr::BadArg)?;
    let payload = map.get_binary(b"payload").ok_or(BifErr::BadArg)?;
    let (TermView::Bytes(label), TermView::Bytes(payload)) = (env.view(label), env.view(payload))
    else {
        return Err(BifErr::BadArg.into());
    };
    if cap
        .checked_sub(label.len())
        .is_none_or(|left| payload.len() > left)
    {
        return Err(BifErr::SystemLimit.into());
    }
    let bytes = label.len() + payload.len();
    let owned = (
        Bytes::from(label.as_slice()),
        Bytes::from(payload.as_slice()),
    );
    env.charge_items(bytes);
    Ok(env.encode(&owned)?)
}

#[bif(elixir = "NativeSdkConsumer.Projection")]
async fn finish(
    ctx: &mut BifAsyncCtx<'_>,
    owned: Projection,
) -> Result<(Pid, Pid, Projection), BifCallError> {
    let caller = ctx.pid();
    let nested = ctx.apply("erlang", "self", &[] as &[()]).await?;
    Ok((caller, nested, owned))
}

#[bif(elixir = "NativeSdkConsumer.Projection")]
async fn project_and_finish(
    ctx: &mut BifAsyncCtx<'_>,
    map: OwnedTerm,
    cap: usize,
) -> Result<(Pid, Pid, Pid, Projection), BifCallError> {
    let caller = ctx.pid();
    let owned: Projection = ctx
        .apply(PROJECT_MODULE, "project", &[map, OwnedTerm::encode(&cap)?])
        .await?;
    let (attached, nested, reply): (Pid, Pid, Projection) =
        ctx.apply(PROJECT_MODULE, "finish", &[owned]).await?;
    Ok((caller, attached, nested, reply))
}

#[test]
fn public_bif_projects_flatmaps_and_hamts_into_owned_async_inputs() {
    const MODULE: &str = "Elixir.NativeSdkConsumer.Projection";
    let vm = Vm::start_blocking(VmConfig::new()).expect("start VM");
    let node = vm.node();
    let timeout = Duration::from_secs(5);
    for extras in [0, 40] {
        let mut pairs = vec![
            (
                EtfTerm::Atom(atom("label")),
                EtfTerm::Binary(b"beam".to_vec()),
            ),
            (
                EtfTerm::Binary(b"payload".to_vec()),
                EtfTerm::Binary(b"rust".to_vec()),
            ),
        ];
        pairs.extend((0..extras).map(|key| (EtfTerm::SmallInteger(key), EtfTerm::Nil)));
        let map = EtfTerm::Map(pairs);
        let over_limit = [map.clone(), EtfTerm::SmallInteger(7)];
        assert!(
            node.eval_blocking::<_, Projection>(MODULE, "project", &over_limit, timeout)
                .is_err()
        );
        let args = [map, EtfTerm::SmallInteger(8)];
        let (caller, attached, nested, projected): (Pid, Pid, Pid, Projection) = node
            .eval_blocking(MODULE, "project_and_finish", &args, timeout)
            .expect("run same-PID projection and async callback");
        assert_eq!(caller, attached);
        assert_eq!(caller, nested);
        assert_eq!(
            projected,
            (
                Bytes::from(b"beam".as_slice()),
                Bytes::from(b"rust".as_slice())
            )
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
