//! Integration tests verifying `DreamVM`, `DreamVM.Debug`, `DreamVM.Grain`,
//! `DreamVM.Native`, and `DreamVM.Sim` are compiled into `embedded_elixir.zip`,
//! load cleanly via `dreamvm-core-code`, and delegate faithfully on pinned Elixir.

#![cfg(feature = "embedded-elixir")]
#![allow(missing_docs)]

use std::fs;
use std::io::Read;
use std::process::Command;
use std::time::Duration;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_word::AtomTable;
use dreamvm_embedded_bundles::{embedded_elixir, embedded_elixir_zip};
use dreamvm_test_toolchain::{ElixirInstallation, ElixirToolchainError, output_bounded};

#[test]
fn embedded_elixir_archive_contains_valid_dreamvm_wrapper_beams_and_executes_on_elixir() {
    let archive = embedded_elixir().expect("embedded_elixir archive must be present");
    let raw_zip = embedded_elixir_zip().expect("embedded_elixir_zip bytes must be present");

    let expected_entries = [
        ("lib/elixir/ebin/Elixir.DreamVM.beam", "Elixir.DreamVM"),
        (
            "lib/elixir/ebin/Elixir.DreamVM.Debug.beam",
            "Elixir.DreamVM.Debug",
        ),
        (
            "lib/elixir/ebin/Elixir.DreamVM.Grain.beam",
            "Elixir.DreamVM.Grain",
        ),
        (
            "lib/elixir/ebin/Elixir.DreamVM.Native.beam",
            "Elixir.DreamVM.Native",
        ),
        (
            "lib/elixir/ebin/Elixir.DreamVM.Sim.beam",
            "Elixir.DreamVM.Sim",
        ),
    ];

    let atoms = AtomTable::new();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(raw_zip)).expect("open embedded zip");
    let tmp = tempfile::tempdir().expect("create temp ebin dir");

    for (entry_path, expected_mod) in expected_entries {
        let mut entry = zip
            .by_name(entry_path)
            .unwrap_or_else(|e| panic!("missing {entry_path} in embedded_elixir.zip: {e}"));
        assert_eq!(
            entry.compression(),
            zip::CompressionMethod::Stored,
            "{entry_path} should be Stored under default ElixirZipPolicy::EbinStored"
        );
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("read beam from zip");

        // Also confirm `EmbeddedArchive` index returns identical bytes.
        let virtual_path = std::path::PathBuf::from(archive.root()).join(entry_path);
        let archived = archive
            .read_file_cow(&virtual_path)
            .unwrap_or_else(|| panic!("EmbeddedArchive missing {}", virtual_path.display()));
        assert_eq!(archived.as_ref(), bytes.as_slice());

        // Load cleanly through DREAM's BEAM loader (`dreamvm-core-code`).
        let loaded = load_beam_module(&bytes, &atoms)
            .unwrap_or_else(|e| panic!("load_beam_module failed for {entry_path}: {e:?}"));
        assert_eq!(atoms.lookup(expected_mod), Some(loaded.name_atom));

        let file_name = entry_path.rsplit('/').next().expect("file name");
        fs::write(tmp.path().join(file_name), &bytes).expect("write extracted beam");
    }

    // Verify delegation against stub `:dreamvm`, `:dreamvm_native`, `:dreamvm_sim`,
    // `:dreamvm_debug`, and `:dreamvm_grain` on Elixir.
    let script = r#"
Code.prepend_path(System.fetch_env!("WRAPPER_EBIN"))

Code.compile_string("""
defmodule :dreamvm do
  def build_info(), do: %{runtime: :dreamvm}
  def code_info(), do: %{modules: 1}
  def code_info(m), do: %{module: m}
  def resource_info(), do: %{bytes: 42}
  def resource_info(t), do: %{target: t}
  def blocking_pool_info(), do: %{workers: 4}
  def compat_report(), do: %{status: :ok}
  def snapshot(t), do: {:snap, t}
  def incident_info(t), do: {:incident, t}
  def context(m), do: {:ctx, m}
  def context_info(t), do: {:ctx_info, t}
  def top(opts), do: %{top: opts}
end

defmodule :dreamvm_native do
  def spawn_link(m, a), do: {:ok, {:sl2, m, a}}
  def spawn_link(m, a, n), do: {:ok, {:sl3, m, a, n}}
  def get_state(p), do: {:gs1, p}
  def get_state(p, o), do: {:gs2, p, o}
  def info(), do: [%{info: :all}]
  def info(t), do: %{info: t}
  def resource_info(), do: %{nbytes: 1}
  def resource_info(t), do: %{ntarget: t}
end

defmodule :dreamvm_sim do
  def is_active(), do: true
  def node_names(), do: [:a@localhost, :b@localhost]
  def partition(a, b), do: {:part2, a, b}
  def partition(a, b, o), do: {:part3, a, b, o}
  def heal_network(), do: :ok
  def reset_link(a, b), do: {:reset, a, b}
  def set_link_delay(a, b, d), do: {:delay, a, b, d}
  def advance_time(ms), do: {:adv, ms}
  def clear_fs_faults(), do: :ok
end

defmodule :dreamvm_debug do
  def shadow_stack(t), do: {:ss1, t}
  def shadow_stack(t, o), do: {:ss2, t, o}
  def arm_break(t, e), do: {:ab, t, e}
  def breakpoint(m, l, e), do: {:bp, m, l, e}
  def breakpoints(m), do: {:bps, m}
  def freeze(t, s), do: {:fr2, t, s}
  def freeze(t, s, ms), do: {:fr3, t, s, ms}
  def thaw(id), do: {:thaw, id}
  def guardrails(), do: [:gr]
  def arm_lineage(t, e), do: {:al, t, e}
  def lineage(t), do: {:lin, t}
  def arm_context(m), do: {:ac1, m}
  def arm_context(t, m), do: {:ac2, t, m}
  def context_info(t), do: {:dci, t}
  def incident_info(i), do: {:dii, i}
end

defmodule :dreamvm_grain do
  def register_type(t), do: {:reg1, t}
  def register_type(t, o), do: {:reg2, t, o}
  def call(t, r), do: {:call2, t, r}
  def call(t, r, o), do: {:call3, t, r, o}
  def cast(t, m), do: {:cast2, t, m}
  def state(), do: %{cur: 1}
  def put_state(s), do: {:put, s}
  def persist(), do: :persisted0
  def persist(s), do: {:persisted1, s}
  def effect(lbl, f), do: {:eff, lbl, f.()}
  def schedule_reminder(n, sch, p), do: {:rem, n, sch, p}
  def cancel_reminder(id), do: {:cancel, id}
  def passivate(), do: :passivated
  def drain(n), do: {:drained, n}
  def rewrite(t), do: {:rewrote, t}
  def info(), do: %{grains: 0}
  def info(t), do: %{grain: t}
end

defmodule WrapperSampleGrain do
  use DreamVM.Grain,
    mode: :single,
    durability: :journal,
    reentrancy: :call_chain,
    schema: 2

  @impl true
  def activate(id, :fresh), do: {:ok, %{id: id}}

  @impl true
  def handle_call(:ping, _from, s), do: {:reply, :pong, s}
end
""")

%{runtime: :dreamvm} = DreamVM.build_info()
%{modules: 1} = DreamVM.code_info()
%{module: :lists} = DreamVM.code_info(:lists)
false = function_exported?(DreamVM, :resource_info, 0)
false = function_exported?(DreamVM, :resource_info, 1)
%{workers: 4} = DreamVM.blocking_pool_info()
%{status: :ok} = DreamVM.compat_report()
{:snap, %{}} = DreamVM.snapshot()
{:snap, :p} = DreamVM.snapshot(:p)
{:snap, %{include_heap: true}} = DreamVM.snapshot(include_heap: true)
{:incident, :i} = DreamVM.incident_info(:i)
{:ctx, "req-1"} = DreamVM.context("req-1")
{:ctx_info, :self} = DreamVM.context_info(:self)
%{top: %{}} = DreamVM.top()
%{top: %{limit: 5}} = DreamVM.top(%{limit: 5})
%{top: %{limit: 7}} = DreamVM.top(limit: 7)

{:ok, {:sl2, :m, :a}} = DreamVM.Native.spawn_link(:m, :a)
{:ok, {:sl3, :m, :a, :reg_name}} = DreamVM.Native.spawn_link(:m, :a, :reg_name)
{:ok, {:sl2, :counter, nil}} = DreamVM.Native.start_link(:counter)
{:ok, {:sl2, :counter, 5}} = DreamVM.Native.start_link(type: :counter, arg: 5)
{:ok, {:sl3, :counter, 5, :my_counter}} =
  DreamVM.Native.start_link(type: :counter, arg: 5, name: :my_counter)
%{
  id: :my_counter,
  start: {DreamVM.Native, :start_link, [[type: :counter, arg: 5, name: :my_counter]]},
  restart: :permanent,
  shutdown: 5_000,
  type: :worker
} = DreamVM.Native.child_spec(type: :counter, arg: 5, name: :my_counter)
%{
  id: :counter,
  start: {DreamVM.Native, :start_link, [[type: :counter]]},
  restart: :permanent,
  shutdown: 5_000,
  type: :worker
} = DreamVM.Native.child_spec(:counter)
{:gs1, :pid} = DreamVM.Native.get_state(:pid)
{:gs2, :pid, 100} = DreamVM.Native.get_state(:pid, 100)
[%{info: :all}] = DreamVM.Native.info()
%{info: :pid} = DreamVM.Native.info(:pid)
%{nbytes: 1} = DreamVM.Native.resource_info()
%{ntarget: :pid} = DreamVM.Native.resource_info(:pid)

true = DreamVM.Sim.active?()
false = function_exported?(DreamVM.Sim, :is_active, 0)
[:a@localhost, :b@localhost] = DreamVM.Sim.node_names()
{:part2, [:a], [:b]} = DreamVM.Sim.partition([:a], [:b])
{:part3, [:a], [:b], :asym} = DreamVM.Sim.partition([:a], [:b], :asym)
{:part3, [:a], [:b], %{asymmetric: true}} = DreamVM.Sim.partition([:a], [:b], one_way: true)
:ok = DreamVM.Sim.heal_network()
{:reset, :a, :b} = DreamVM.Sim.reset_link(:a, :b)
{:delay, :a, :b, 25} = DreamVM.Sim.set_link_delay(:a, :b, 25)
{:adv, 500} = DreamVM.Sim.advance_time(500)
:ok = DreamVM.Sim.clear_fs_faults()

{:ss1, :p} = DreamVM.Debug.shadow_stack(:p)
{:ss2, :p, true} = DreamVM.Debug.shadow_stack(:p, true)
{:ss2, :p, %{head: 16}} = DreamVM.Debug.shadow_stack(:p, head: 16)
{:ab, :p, true} = DreamVM.Debug.arm_break(:p, true)
{:bp, :lists, 10, true} = DreamVM.Debug.breakpoint(:lists, 10, true)
{:bps, :lists} = DreamVM.Debug.breakpoints(:lists)
{:fr2, :p, :process} = DreamVM.Debug.freeze(:p, :process)
{:fr3, :p, :tree, 5000} = DreamVM.Debug.freeze(:p, :tree, 5000)
{:thaw, 1} = DreamVM.Debug.thaw(1)
[:gr] = DreamVM.Debug.guardrails()
{:al, :p, true} = DreamVM.Debug.arm_lineage(:p, true)
{:lin, :p} = DreamVM.Debug.lineage(:p)
false = function_exported?(DreamVM.Debug, :arm_context, 1)
{:ac2, :p, "m"} = DreamVM.Debug.arm_context(:p, "m")
false = function_exported?(DreamVM.Debug, :context_info, 1)
false = function_exported?(DreamVM.Debug, :incident_info, 1)

%{mode: :single, durability: :journal, reentrancy: :call_chain, schema: 2} =
  WrapperSampleGrain.__grain_options__()
{:reg2, WrapperSampleGrain, %{module: WrapperSampleGrain, durability: :journal}} =
  WrapperSampleGrain.register_grain()
{:reg1, :cart} = DreamVM.Grain.register_type(:cart)
{:reg2, :cart, %{durability: :snapshot}} = DreamVM.Grain.register_type(:cart, durability: :snapshot)
{:call2, {:cart, "u1"}, :get} = DreamVM.Grain.call({:cart, "u1"}, :get)
{:call3, {:cart, "u1"}, :get, %{timeout: 500}} =
  DreamVM.Grain.call({:cart, "u1"}, :get, timeout: 500)
{:cast2, {:cart, "u1"}, :poke} = DreamVM.Grain.cast({:cart, "u1"}, :poke)
%{cur: 1} = DreamVM.Grain.state()
{:put, %{cur: 2}} = DreamVM.Grain.put_state(%{cur: 2})
:persisted0 = DreamVM.Grain.persist()
{:persisted1, %{cur: 3}} = DreamVM.Grain.persist(%{cur: 3})
{:eff, :io, 99} = DreamVM.Grain.effect(:io, fn -> 99 end)
{:rem, "tick", {:after_ms, 50}, :ok} =
  DreamVM.Grain.schedule_reminder("tick", {:after_ms, 50}, :ok)
{:cancel, 77} = DreamVM.Grain.cancel_reminder(77)
:passivated = DreamVM.Grain.passivate()
{:drained, :b@localhost} = DreamVM.Grain.drain(:b@localhost)
{:rewrote, :cart} = DreamVM.Grain.rewrite(:cart)
%{grains: 0} = DreamVM.Grain.info()
%{grain: :cart} = DreamVM.Grain.info(:cart)

IO.puts("ELIXIR_WRAPPERS_OK")
"#;

    let install = match ElixirInstallation::discover() {
        Ok(install) => install,
        Err(ElixirToolchainError::Discovery { .. })
            if std::env::var_os("DREAMVM_EMBED_ELIXIR_ARCHIVE").is_some() =>
        {
            eprintln!(
                "skipping live elixir wrapper execution: DREAMVM_EMBED_ELIXIR_ARCHIVE is set and no Elixir installation is present"
            );
            return;
        }
        Err(err) => panic!("resolve pinned Elixir installation: {err}"),
    };
    let elixir_name = if cfg!(windows) {
        "elixir.bat"
    } else {
        "elixir"
    };
    let elixir = install
        .executable(elixir_name)
        .expect("resolve elixir executable");
    let mut cmd = Command::new(&elixir);
    cmd.arg("-e").arg(script).env("WRAPPER_EBIN", tmp.path());
    let out = output_bounded(&mut cmd, Duration::from_secs(15));
    assert!(
        out.status.success(),
        "elixir failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ELIXIR_WRAPPERS_OK"));
}

#[test]
fn elixir_wrappers_validate_arguments_on_dreamvm() {
    use dreamvm_core_word::{ATOM_OK, RawWord};
    use dreamvm_host_runtime::{
        DREAMVM_SIM_MODULE_BEAM, MultiNodeSimCluster, ShutdownOutcome, Vm, VmConfig, atom,
    };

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
    let result = vm.node().eval_blocking::<RawWord, erly_beam::Atom>(
        "Elixir.WrapperProbe",
        "vm_entry",
        &[],
        Duration::from_secs(5),
    );
    assert_eq!(result.expect("wrapper VM probe"), atom("ok"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn embedded_elixir_dreamvm_beams_contain_no_checkout_or_absolute_source_paths() {
    let archive = embedded_elixir().expect("embedded_elixir archive must be present");
    let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .to_string_lossy()
        .into_owned();
    let root_bytes = workspace_root.as_bytes();

    for beam_name in [
        "Elixir.DreamVM.beam",
        "Elixir.DreamVM.Debug.beam",
        "Elixir.DreamVM.Grain.beam",
        "Elixir.DreamVM.Native.beam",
        "Elixir.DreamVM.Sim.beam",
    ] {
        let virtual_path =
            std::path::PathBuf::from(archive.root()).join(format!("lib/elixir/ebin/{beam_name}"));
        let bytes = archive
            .read_file_cow(&virtual_path)
            .unwrap_or_else(|| panic!("missing {beam_name} in embedded archive"));

        assert!(
            !bytes.windows(root_bytes.len()).any(|w| w == root_bytes),
            "raw {beam_name} leaked workspace root {workspace_root:?}"
        );

        let parsed = erly_beam::ParsedBeam::parse(&bytes)
            .unwrap_or_else(|e| panic!("parse {beam_name}: {e}"));
        if let Some(Ok(lines)) = parsed.lines() {
            for fname in &lines.files {
                assert!(
                    !fname.starts_with('/') && !fname.contains(&workspace_root),
                    "{beam_name} Line chunk leaked host path: {fname:?}"
                );
            }
        }
        for chunk_id in [*b"Dbgi", *b"Docs", *b"CInf", *b"Attr"] {
            if let Some(chunk) = parsed.chunk(&chunk_id) {
                let decoded = erly_etf::decode_with_prefix(chunk.data)
                    .unwrap_or_else(|e| panic!("decode chunk in {beam_name}: {e}"));
                let plain = erly_etf::encode_with_prefix(&decoded);
                assert!(
                    !plain.windows(root_bytes.len()).any(|w| w == root_bytes),
                    "{beam_name} chunk {:?} leaked workspace root {workspace_root:?}",
                    std::str::from_utf8(&chunk_id).unwrap_or("????")
                );
                assert!(
                    !plain.windows(b"/crates/".len()).any(|w| w == b"/crates/"),
                    "{beam_name} chunk {:?} still carries an absolute `/crates/` source path",
                    std::str::from_utf8(&chunk_id).unwrap_or("????")
                );
            }
        }
    }
}
