//! Run the packaged Elixir wrappers against the DREAM runtime.

#![cfg(feature = "embedded-elixir")]

use std::fs;
use std::process::Command;
use std::time::Duration;

use dreamvm_core_word::ATOM_OK;
use dreamvm_embedded_bundles::embedded_elixir;
use dreamvm_host_runtime::{
    DREAMVM_SIM_MODULE_BEAM, MultiNodeSimCluster, ShutdownOutcome, Vm, VmConfig, atom,
};
use dreamvm_test_toolchain::{ElixirInstallation, output_bounded};

#[test]
fn elixir_wrappers_validate_arguments_on_dreamvm() {
    let archive = embedded_elixir().expect("embedded Elixir");
    let beam = |module: &str| {
        let path =
            std::path::Path::new(archive.root()).join(format!("lib/elixir/ebin/{module}.beam"));
        archive
            .read_file_cow(&path)
            .expect("archived module")
            .into_owned()
    };
    let tmp = tempfile::tempdir().expect("test ebin");
    for module in [
        "Elixir.DreamVM",
        "Elixir.DreamVM.Debug",
        "Elixir.DreamVM.Native",
        "Elixir.DreamVM.Sim",
    ] {
        fs::write(tmp.path().join(format!("{module}.beam")), beam(module))
            .expect("extract wrapper");
    }
    let source = tmp.path().join("wrapper_probe.ex");
    fs::write(
        &source,
        r#"
defmodule WrapperProbe do
  def sim_entry do
    true = DreamVM.Sim.active?()
    :ok = DreamVM.Sim.partition([:a@sim], [:b@sim], asymmetric: true)
    :ok = DreamVM.Sim.partition([:a@sim], [:b@sim], one_way: false)
    :badarg = badarg(fn -> DreamVM.Sim.partition([:a@sim], [:b@sim], %{asymmetric: true, typo: true}) end)
    :badarg = badarg(fn -> DreamVM.Sim.partition([:a@sim], [:b@sim], asymmetric: true, typo: true) end)
    :badarg = badarg(fn -> DreamVM.Sim.partition([:a@sim], [:b@sim], asymmetric: true, one_way: false) end)
    :badarg = badarg(fn -> DreamVM.Sim.partition([:a@sim], [:b@sim], one_way: nil) end)

    :ok = DreamVM.Sim.check_fs_fault("/sim/store/data.bin")
    :ok = DreamVM.Sim.inject_fs_fault(:a@sim, "/sim/store/", :enospc)
    {:error, :enospc} = DreamVM.Sim.check_fs_fault("/sim/store/data.bin")
    :ok = DreamVM.Sim.check_fs_fault("/sim/other/data.bin")
    :ok = DreamVM.Sim.clear_fs_faults()
    :ok = DreamVM.Sim.check_fs_fault("/sim/store/data.bin")
  end

  def vm_entry do
    {:ok, _} = DreamVM.context(~c"request")
    {:ok, _} = DreamVM.context(route: "request")
    {:ok, _} = DreamVM.Debug.arm_context(self(), ~c"request")
    {:ok, _} = DreamVM.Debug.arm_context(self(), route: "request")
    :ok = DreamVM.Debug.arm_context(self(), false)
    :ok = DreamVM.Debug.arm_context({__MODULE__, :sim_entry, 0}, ~c"ingress")
    :ok = DreamVM.Debug.arm_context({__MODULE__, :sim_entry, 0}, route: "ingress")
    :ok = DreamVM.Debug.shadow_stack(self(), head: 16)
    :badarg = badarg(fn -> DreamVM.Debug.shadow_stack(self(), head: 16, typo: true) end)
    :badarg = badarg(fn -> DreamVM.Debug.shadow_stack(self(), %{head: 16, typo: true}) end)

    {pid, ref} = :erlang.spawn_monitor(fn -> :ok end)
    receive do
      {:DOWN, ^ref, :process, ^pid, :normal} -> :ok
    after
      1_000 -> :erlang.error(:missing_down)
    end
    :noproc = DreamVM.Native.inspect_state(pid)
    :noproc = DreamVM.Native.inspect_state(pid, 100)
    :ok
  end

  defp badarg(fun) do
    try do
      fun.()
      :accepted
    catch
      :error, :badarg -> :badarg
    end
  end
end
"#,
    )
    .expect("write Elixir probe");
    let install = ElixirInstallation::discover().expect("pinned Elixir");
    let elixirc = if cfg!(windows) {
        "elixirc.bat"
    } else {
        "elixirc"
    };
    let mut compile = Command::new(install.executable(elixirc).expect("elixirc"));
    compile
        .arg("-pa")
        .arg(tmp.path())
        .arg("-o")
        .arg(tmp.path())
        .arg(&source);
    let output = output_bounded(&mut compile, Duration::from_secs(15));
    assert!(
        output.status.success(),
        "compile wrapper probe: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let probe = fs::read(tmp.path().join("Elixir.WrapperProbe.beam")).expect("read compiled probe");

    let mut sim = MultiNodeSimCluster::new(&["a@sim", "b@sim"], 1, 1);
    for bytes in [
        DREAMVM_SIM_MODULE_BEAM,
        &beam("Elixir.DreamVM.Sim"),
        &beam("Elixir.Map"),
        &probe,
    ] {
        sim.load_beam_on_all_nodes(bytes)
            .expect("load simulation probe module");
    }
    let pid = sim.nodes[0].spawn_beam_mfa("Elixir.WrapperProbe", "sim_entry", &[]);
    sim.run_until_quiescent(1_000, 1_000);
    let outcome = sim.nodes[0]
        .completed_record(pid)
        .expect("simulation probe completed");
    assert_eq!(
        outcome
            .normal_return
            .as_ref()
            .and_then(|term| term.as_atom()),
        Some(ATOM_OK),
        "simulation probe exit: {:?}",
        outcome.exit_reason
    );

    let mut config = VmConfig::new().with_beam_bytes(probe);
    for module in [
        "Elixir.DreamVM",
        "Elixir.DreamVM.Debug",
        "Elixir.DreamVM.Native",
        "Elixir.Map",
    ] {
        config = config.with_beam_bytes(beam(module));
    }
    let vm = Vm::start_blocking(config).expect("DREAM starts");
    let result = vm.node().eval_blocking::<erly_symbols::Atom>(
        "Elixir.WrapperProbe",
        "vm_entry",
        (),
        Duration::from_secs(5),
    );
    assert_eq!(result.expect("wrapper VM probe"), atom("ok"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
