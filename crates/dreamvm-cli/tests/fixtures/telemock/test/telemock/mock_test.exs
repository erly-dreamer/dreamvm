defmodule Telemock.MockTest do
  use ExUnit.Case, async: false

  alias Telemock.{Checkout, MockHelper, Pricing}

  @mock_source """
  defmodule Telemock.Pricing do
    def quote(qty), do: qty * 50
    def discount?(qty), do: qty >= 3
  end
  """

  test "baseline: the real module is in effect" do
    assert Pricing.quote(4) == 400
    refute Pricing.discount?(4)
    assert Checkout.run(4) == 400
  end

  test "hot-swapping Pricing changes Checkout's result, then restores" do
    MockHelper.with_mock(Telemock.Pricing, @mock_source, fn ->
      # quote/1 is now qty*50, and discount?/1 is true for qty>=3.
      assert Pricing.quote(4) == 200
      assert Pricing.discount?(4)
      # Checkout calls the swapped module: 200 base, 10% off => 180.
      assert Checkout.run(4) == 180
    end)

    # Original restored after the block.
    assert Pricing.quote(4) == 400
    refute Pricing.discount?(4)
    assert Checkout.run(4) == 400
  end

  test "restore happens even if the body raises" do
    assert_raise RuntimeError, "boom", fn ->
      MockHelper.with_mock(Telemock.Pricing, @mock_source, fn ->
        assert Pricing.quote(2) == 100
        raise "boom"
      end)
    end

    assert Pricing.quote(2) == 200
  end

  test "module version bumps across a swap (code-load is real)" do
    {:module, Telemock.Pricing} = Code.ensure_loaded(Telemock.Pricing)
    assert :erlang.module_loaded(Telemock.Pricing) == true

    md5_before = Telemock.Pricing.module_info(:md5)

    MockHelper.with_mock(Telemock.Pricing, @mock_source, fn ->
      md5_during = Telemock.Pricing.module_info(:md5)
      assert md5_during != md5_before
    end)

    md5_after = Telemock.Pricing.module_info(:md5)
    assert md5_after == md5_before
  end

  test "purge + load_binary directly round-trips a module" do
    {mod, bin, file} = :code.get_object_code(Telemock.Pricing)
    assert mod == Telemock.Pricing

    try do
      # Load a stand-in built from source, then restore the captured beam.
      [{Telemock.Pricing, _}] = Code.compile_string(@mock_source)
      assert Telemock.Pricing.quote(2) == 100

      # purge/1 returns whether it had to kill a process running old code;
      # here there is none, so it is false. The point is the load succeeds.
      assert :code.purge(Telemock.Pricing) == false
      {:module, Telemock.Pricing} = :code.load_binary(Telemock.Pricing, file, bin)
    after
      :code.purge(Telemock.Pricing)
      {:module, Telemock.Pricing} = :code.load_binary(Telemock.Pricing, file, bin)
    end

    assert Telemock.Pricing.quote(2) == 200
  end
end
