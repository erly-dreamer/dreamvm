defmodule OpsDemo.Health do
  @moduledoc """
  A small health sample built from `DreamVM.top/1`, the in-process version
  of `dreamvm top`.
  """

  @doc """
  Returns BEAM and Rust memory, the native Rust processes by type, and the
  number of live session grains.

  `native_only: true` limits the process rows to Rust processes;
  `grains: true` adds the grain section. The memory totals always cover the
  whole VM.
  """
  def sample do
    %{memory: memory, processes: rows, grains: grains} =
      DreamVM.top(%{grains: true, native_only: true})

    %{
      vm_bytes: memory.total_vm_bytes,
      rust_bytes: memory.native_rust_bytes,
      native: Enum.map(rows, & &1.native_type),
      sessions: Enum.count(grains.hot_grains, &(&1.grain_type == OpsDemo.SessionGrain))
    }
  end
end
