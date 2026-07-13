defmodule SupervisedCounterTest do
  use ExUnit.Case, async: false

  @tag timeout: 15_000
  test "the generated DREAM binary runs the supervised Rust lifecycle" do
    assembled = Path.expand("../build/bin/dreamvm", __DIR__)
    assert File.regular?(assembled), "run `dreamvm build` before `mix test`"

    clean =
      Path.join(
        System.tmp_dir!(),
        "dreamvm-supervised-counter-#{System.unique_integer([:positive])}"
      )

    File.mkdir_p!(clean)
    on_exit(fn -> File.rm_rf!(clean) end)
    binary = Path.join(clean, "dreamvm")
    File.cp!(assembled, binary)

    eval = """
    {:ok, _} = Application.ensure_all_started(:supervised_counter)

    case SupervisedCounter.Demo.run() do
      {:ok, first, second} when first != second -> IO.puts("SUPERVISED_COUNTER_OK")
      other -> raise "unexpected result: \#{inspect(other)}"
    end
    """

    {output, status} =
      System.cmd(
        binary,
        ["elixir", "-e", eval],
        cd: clean,
        stderr_to_stdout: true
      )

    assert status == 0, output
    assert output =~ "SUPERVISED_COUNTER_OK"
  end
end
