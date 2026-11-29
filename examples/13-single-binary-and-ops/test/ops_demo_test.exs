defmodule OpsDemoTest do
  # The tests share the application's vault and grain registration.
  use ExUnit.Case, async: false

  alias OpsDemo.{Health, SessionGrain}

  # Every test saves sessions in its own empty directory.
  @moduletag :tmp_dir
  setup %{tmp_dir: tmp_dir} do
    :ok = SessionGrain.register_grain(storage_dir: Path.join(tmp_dir, "sessions"))
    :ok
  end

  test "the vault's signing key is redacted from live inspection" do
    {:token, token} = GenServer.call(:token_vault, {:issue, "acme"})
    assert token =~ ~r/^acme\.[0-9a-f]{16}$/

    assert {:ok, state} = DreamVM.Native.inspect_state(Process.whereis(:token_vault))
    assert state.signing_key == :"$redacted"
    assert state.last_tenant == "acme"
    assert state.tokens_issued >= 1
    refute inspect(state) =~ "dev-signing-key"
  end

  test "the vault's child spec does not carry the signing key" do
    assert {:ok, spec} = :supervisor.get_childspec(OpsDemo.Supervisor, :token_vault)
    assert spec.start == {OpsDemo.Application, :start_vault, []}
    refute inspect(spec) =~ "dev-signing-key"
  end

  test "a health sample shows the Rust vault and the live sessions" do
    before = Health.sample()

    for name <- ["dee", "eli"] do
      assert {:ok, 1} = DreamVM.Grain.call({SessionGrain, name}, {:request, "/"})
    end

    sample = Health.sample()
    assert sample.native == [:token_vault]
    assert sample.sessions == before.sessions + 2
    assert sample.vm_bytes > 0
  end

  test "a summary snapshot is written as a DREAM CBOR file", %{tmp_dir: tmp_dir} do
    path = Path.join(tmp_dir, "sample.dump.cbor")
    assert :ok = DreamVM.snapshot(%{tier: :summary, path: path})

    # A CBOR map whose first key is "magic" with the value "DREAMVM_CRASHDUMP".
    assert <<_map_header, 0x65, "magic", 0x71, "DREAMVM_CRASHDUMP", _rest::binary>> =
             File.read!(path)
  end
end
