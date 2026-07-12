defmodule SupervisedCounterTest do
  use ExUnit.Case, async: false

  @tag timeout: 15_000
  test "the generated DREAM binary runs the supervised Rust lifecycle" do
    binary = Path.expand("../build/bin/dreamvm", __DIR__)
    assert File.regular?(binary), "run `dreamvm build` before `mix test`"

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
        ["elixir", "-pa", Path.expand(Mix.Project.compile_path()), "-e", eval],
        cd: Mix.Project.build_path(),
        stderr_to_stdout: true
      )

    assert status == 0, output
    assert output =~ "SUPERVISED_COUNTER_OK"
  end
end
