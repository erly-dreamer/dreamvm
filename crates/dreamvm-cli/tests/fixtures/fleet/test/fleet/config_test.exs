defmodule Fleet.ConfigTest do
  use ExUnit.Case, async: false

  test "handle_continue seeds persistent_term and the ETS cache" do
    assert Fleet.Config.ready?()
    # persistent_term path (defaults) and ETS path agree.
    assert Fleet.Config.get(:max_workers) == 8
    assert Fleet.Config.get(:region) == "local"
    assert Fleet.Config.get(:missing, :fallback) == :fallback
  end

  test "ETS cache hit bumps the cache_hits counter" do
    before = Fleet.Metrics.value(:cache_hits)
    _ = Fleet.Config.get(:retry_limit)
    assert Fleet.Metrics.value(:cache_hits) == before + 1
  end
end
