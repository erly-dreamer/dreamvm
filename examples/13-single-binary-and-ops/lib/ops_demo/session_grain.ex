defmodule OpsDemo.SessionGrain do
  @moduledoc """
  One signed-in user's session, addressed as `{OpsDemo.SessionGrain, user_id}`.

  DREAM starts a session on its first call and keeps it in memory while the
  user is active, so `DreamVM.top(%{grains: true})` and `dreamvm top --grains`
  can show how many sessions are live. Each committed call is written under
  `storage_dir`, so a session survives a restart.
  """

  use DreamVM.Grain, durability: :journal, idle_timeout: 600_000

  # A new session starts with no requests; a woken one resumes its state.
  @impl true
  def activate(user_id, :fresh), do: {:ok, %{user_id: user_id, requests: 0, last_path: nil}}
  def activate(_user_id, {:snapshot, state}), do: {:ok, state}

  # Record one request made in this session.
  @impl true
  def handle_call({:request, path}, _from, state) do
    state = %{state | requests: state.requests + 1, last_path: path}
    {:reply, {:ok, state.requests}, state}
  end

  def handle_call(:inspect, _from, state), do: {:reply, {:ok, state}, state}
end
