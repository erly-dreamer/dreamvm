//! Integration tests verifying `DreamVm`, `DreamVm.Native`, and `DreamVm.Sim`
//! are compiled into `embedded_elixir.zip`, load cleanly via `dreamvm-core-code`,
//! and delegate faithfully on pinned Elixir.

#![cfg(feature = "embedded-elixir")]
#![allow(missing_docs)]

use std::fs;
use std::io::Read;
use std::process::Command;
use std::time::Duration;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_word::AtomTable;
use dreamvm_embedded_bundles::{embedded_elixir, embedded_elixir_zip};
use dreamvm_test::toolchain::{ElixirInstallation, ElixirToolchainError, output_bounded};

#[test]
fn embedded_elixir_archive_contains_valid_dreamvm_wrapper_beams_and_executes_on_elixir() {
    let archive = embedded_elixir().expect("embedded_elixir archive must be present");
    let raw_zip = embedded_elixir_zip().expect("embedded_elixir_zip bytes must be present");

    let expected_entries = [
        ("lib/elixir/ebin/Elixir.DreamVm.beam", "Elixir.DreamVm"),
        (
            "lib/elixir/ebin/Elixir.DreamVm.Grain.beam",
            "Elixir.DreamVm.Grain",
        ),
        (
            "lib/elixir/ebin/Elixir.DreamVm.Native.beam",
            "Elixir.DreamVm.Native",
        ),
        (
            "lib/elixir/ebin/Elixir.DreamVm.Sim.beam",
            "Elixir.DreamVm.Sim",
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

    // Verify delegation against stub `:dreamvm`, `:dreamvm_native`, and `:dreamvm_sim` on Elixir.
    let script = r#"
Code.prepend_path(System.fetch_env!("WRAPPER_EBIN"))

Code.compile_string("""
defmodule :dreamvm do
  def spawn_native(m, a), do: {:sn2, m, a}
  def spawn_native(m, a, o), do: {:sn3, m, a, o}
  def build_info(), do: %{runtime: :dreamvm}
  def code_info(), do: %{modules: 1}
  def code_info(m), do: %{module: m}
  def resource_info(), do: %{bytes: 42}
  def resource_info(t), do: %{target: t}
  def blocking_pool_info(), do: %{workers: 4}
  def compat_report(), do: %{status: :ok}
  def native_info(), do: %{count: 0}
  def native_info(t), do: %{native: t}
  def snapshot(t), do: {:snap, t}
  def incident_info(t), do: {:incident, t}
  def top(opts), do: %{top: opts}
end

defmodule :dreamvm_native do
  def spawn_link(m, a), do: {:sl2, m, a}
  def spawn_link(m, a, o), do: {:sl3, m, a, o}
  def build_info(), do: %{native_build: true}
  def get_state(p), do: {:gs1, p}
  def get_state(p, o), do: {:gs2, p, o}
  def inspect_state(p), do: {:is1, p}
  def inspect_state(p, o), do: {:is2, p, o}
  def info(), do: %{info: :all}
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
  def inject_fs_fault(t, o, a), do: {:fs, t, o, a}
  def check_fs_fault(t), do: {:chk, t}
  def clear_fs_faults(), do: :ok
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
  use DreamVm.Grain,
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

{:sn2, :m, :arg} = DreamVm.spawn_native(:m, :arg)
{:sn3, :m, :arg, [link: true]} = DreamVm.spawn_native(:m, :arg, [link: true])
%{runtime: :dreamvm} = DreamVm.build_info()
%{modules: 1} = DreamVm.code_info()
%{module: :lists} = DreamVm.code_info(:lists)
%{bytes: 42} = DreamVm.resource_info()
%{target: :self} = DreamVm.resource_info(:self)
%{workers: 4} = DreamVm.blocking_pool_info()
%{status: :ok} = DreamVm.compat_report()
%{count: 0} = DreamVm.native_info()
%{native: :x} = DreamVm.native_info(:x)
{:snap, :p} = DreamVm.snapshot(:p)
{:incident, :i} = DreamVm.incident_info(:i)
%{top: %{}} = DreamVm.top()
%{top: %{limit: 5}} = DreamVm.top(%{limit: 5})

{:sl2, :m, :a} = DreamVm.Native.spawn_link(:m, :a)
{:sl3, :m, :a, []} = DreamVm.Native.spawn_link(:m, :a, [])
%{native_build: true} = DreamVm.Native.build_info()
{:gs1, :pid} = DreamVm.Native.get_state(:pid)
{:gs2, :pid, 100} = DreamVm.Native.get_state(:pid, 100)
{:is1, :pid} = DreamVm.Native.inspect_state(:pid)
{:is2, :pid, :raw} = DreamVm.Native.inspect_state(:pid, :raw)
%{info: :all} = DreamVm.Native.info()
%{info: :pid} = DreamVm.Native.info(:pid)
%{nbytes: 1} = DreamVm.Native.resource_info()
%{ntarget: :pid} = DreamVm.Native.resource_info(:pid)

true = DreamVm.Sim.active?()
true = DreamVm.Sim.is_active()
[:a@localhost, :b@localhost] = DreamVm.Sim.node_names()
{:part2, [:a], [:b]} = DreamVm.Sim.partition([:a], [:b])
{:part3, [:a], [:b], :asym} = DreamVm.Sim.partition([:a], [:b], :asym)
:ok = DreamVm.Sim.heal_network()
{:reset, :a, :b} = DreamVm.Sim.reset_link(:a, :b)
{:delay, :a, :b, 25} = DreamVm.Sim.set_link_delay(:a, :b, 25)
{:adv, 500} = DreamVm.Sim.advance_time(500)
{:fs, :shard, :write, :io} = DreamVm.Sim.inject_fs_fault(:shard, :write, :io)
{:chk, :shard} = DreamVm.Sim.check_fs_fault(:shard)
:ok = DreamVm.Sim.clear_fs_faults()

%{mode: :single, durability: :journal, reentrancy: :call_chain, schema: 2} =
  WrapperSampleGrain.__grain_options__()
{:reg2, WrapperSampleGrain, %{module: WrapperSampleGrain, durability: :journal}} =
  WrapperSampleGrain.register_grain()
{:reg1, :cart} = DreamVm.Grain.register_type(:cart)
{:reg2, :cart, %{durability: :snapshot}} = DreamVm.Grain.register_type(:cart, durability: :snapshot)
{:call2, {:cart, "u1"}, :get} = DreamVm.Grain.call({:cart, "u1"}, :get)
{:call3, {:cart, "u1"}, :get, %{timeout: 500}} =
  DreamVm.Grain.call({:cart, "u1"}, :get, timeout: 500)
{:cast2, {:cart, "u1"}, :poke} = DreamVm.Grain.cast({:cart, "u1"}, :poke)
%{cur: 1} = DreamVm.Grain.state()
{:put, %{cur: 2}} = DreamVm.Grain.put_state(%{cur: 2})
:persisted0 = DreamVm.Grain.persist()
{:persisted1, %{cur: 3}} = DreamVm.Grain.persist(%{cur: 3})
{:eff, :io, 99} = DreamVm.Grain.effect(:io, fn -> 99 end)
{:rem, "tick", {:after_ms, 50}, :ok} =
  DreamVm.Grain.schedule_reminder("tick", {:after_ms, 50}, :ok)
{:cancel, 77} = DreamVm.Grain.cancel_reminder(77)
:passivated = DreamVm.Grain.passivate()
{:drained, :b@localhost} = DreamVm.Grain.drain(:b@localhost)
{:rewrote, :cart} = DreamVm.Grain.rewrite(:cart)
%{grains: 0} = DreamVm.Grain.info()
%{grain: :cart} = DreamVm.Grain.info(:cart)

IO.puts("ELIXIR_WRAPPERS_OK")
"#;

    let install = match ElixirInstallation::discover() {
        Ok(install) => install,
        Err(ElixirToolchainError::Discovery { .. })
            if std::env::var_os("DREAM_EMBED_ELIXIR_ARCHIVE").is_some() =>
        {
            eprintln!(
                "skipping live elixir wrapper execution: DREAM_EMBED_ELIXIR_ARCHIVE is set and no Elixir installation is present"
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
