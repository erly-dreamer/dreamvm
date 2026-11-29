defmodule OpsDemo.Walkthrough do
  @moduledoc """
  The program `dreamvm run` starts after the `ops_demo` application is up.
  Each step prints one line.
  """

  alias OpsDemo.SessionGrain

  @users ["ana", "bo", "cy"]

  # The live snapshot is written here, next to `dreamvm.toml`, so the
  # offline commands in the README can read it.
  @snapshot_path "live_sample.dump.cbor"

  def run do
    step_1_sessions_and_tokens()
    step_2_redacted_vault_state()
    step_3_unified_top()
    step_4_summary_snapshot()
  end

  # Step 1: Each user makes a request, which starts their session grain, and
  # the Rust vault issues each of them an API token.
  defp step_1_sessions_and_tokens do
    tokens = start_sessions()
    IO.puts("Step 1: #{length(tokens)} sessions started; first token #{hd(tokens)}")
  end

  @doc """
  Starts one session per demo user and returns their tokens. It prints
  nothing, so it can also be called on a running node over distribution.
  """
  def start_sessions do
    for user <- @users do
      {:ok, _requests} = DreamVM.Grain.call({SessionGrain, user}, {:request, "/dashboard"})
      {:token, token} = GenServer.call(:token_vault, {:issue, user})
      token
    end
  end

  # Step 2: Look at the vault's live state the way an operator would. The
  # counters are visible; the signing key is replaced by :"$redacted".
  defp step_2_redacted_vault_state do
    {:ok, state} = DreamVM.Native.inspect_state(Process.whereis(:token_vault))
    IO.puts("Step 2: vault state #{inspect(state)}")
  end

  # Step 3: One call reports BEAM memory, memory used by Rust code, the
  # native Rust processes, and the live grains.
  defp step_3_unified_top do
    top = OpsDemo.Health.sample()

    IO.puts(
      "Step 3: VM memory #{top.vm_bytes} B, Rust memory #{top.rust_bytes} B, " <>
        "native processes #{inspect(top.native)}, live sessions #{top.sessions}"
    )
  end

  # Step 4: Write a summary snapshot of the running VM to a CBOR file that
  # can be read later without the VM.
  defp step_4_summary_snapshot do
    :ok = DreamVM.snapshot(%{tier: :summary, path: @snapshot_path})
    %{size: size} = File.stat!(@snapshot_path)
    IO.puts("Step 4: wrote #{@snapshot_path} (#{size} bytes)")
  end
end
