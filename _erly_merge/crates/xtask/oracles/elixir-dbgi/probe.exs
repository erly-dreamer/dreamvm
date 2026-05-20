# probe.exs -- Elixir side of the rizer-elixir-dbgi differential oracle.
#
# Reads one line from stdin: the absolute path to a compiled .beam file.
# For each .beam path it prints exactly one tab-delimited output line:
#
#   <path>\t<fingerprint>
#
# where <fingerprint> is the structural summary:
#
#   module:<atom>|defs:[{name/arity:kind},...]|attrs:[name,...]|
#   struct:[field,...] enforce:[field,...]|specs:[name/arity,...]|
#   types:[name/arity:vis,...]|callbacks:[name/arity[:macro],...]
#
# "kind" is one of def/defp/defmacro/defmacrop.
# "vis" is one of type/typep/opaque.
# A callback carries the ":macro" suffix when its name has the MACRO- prefix
# (Elixir's macro-mangling for @macrocallback; emitted as a :callback absform).
#
# Definitions are sorted by {name, arity}. Types/specs/callbacks are sorted by
# {name, arity}. Struct fields are in declaration order.
#
# Error lines are: <path>\terror:<reason>
#
# The Rust oracle test decodes the same .beam via rizer-beam-format,
# runs parse_module, computes the same fingerprint, and asserts equality.

defmodule Probe do
  def run do
    IO.stream(:stdio, :line)
    |> Enum.each(&handle_line/1)
  end

  defp handle_line(line) do
    path = String.trim(line)
    if path == "", do: :ok, else: IO.puts("#{path}\t#{fingerprint(path)}")
  end

  defp fingerprint(path) do
    try do
      charpath = String.to_charlist(path)
      case :beam_lib.chunks(charpath, [:debug_info]) do
        {:ok, {_mod, [{:debug_info, {:debug_info_v1, :elixir_erl, {:elixir_v1, map, specs}}}]}} ->
          build_fingerprint(map, specs)
        {:ok, {_mod, [{:debug_info, {:debug_info_v1, :elixir_erl, :none}}]}} ->
          "error:no_debug_info"
        {:ok, {_mod, [{:debug_info, other}]}} ->
          "error:unexpected_dbgi_shape:#{inspect(other) |> String.slice(0, 60)}"
        {:error, :beam_lib, reason} ->
          "error:beam_lib:#{inspect(reason) |> String.slice(0, 60)}"
        other ->
          "error:unexpected:#{inspect(other) |> String.slice(0, 60)}"
      end
    rescue
      e -> "error:exception:#{Exception.message(e) |> String.slice(0, 60)}"
    end
  end

  defp build_fingerprint(map, specs) do
    module = "module:#{map.module}"

    defs =
      map.definitions
      |> Enum.map(fn {{name, arity}, kind, _meta, _clauses} ->
        "#{name}/#{arity}:#{kind}"
      end)
      |> Enum.sort()
      |> Enum.join(",")

    attrs =
      map.attributes
      |> Enum.map(fn {name, _val} -> Atom.to_string(name) end)
      |> Enum.sort()
      |> Enum.join(",")

    {struct_fields, enforce_keys} =
      case map.struct do
        nil ->
          {"", ""}
        fields ->
          sf =
            fields
            |> Enum.map(fn %{field: f} -> Atom.to_string(f) end)
            |> Enum.join(",")
          ek =
            fields
            |> Enum.filter(fn %{required: r} -> r end)
            |> Enum.map(fn %{field: f} -> Atom.to_string(f) end)
            |> Enum.join(",")
          {sf, ek}
      end

    {decoded_specs, decoded_types, decoded_callbacks} = decode_specs(specs)

    specs_str =
      decoded_specs
      |> Enum.map(fn {name, arity} -> "#{name}/#{arity}" end)
      |> Enum.sort()
      |> Enum.join(",")

    types_str =
      decoded_types
      |> Enum.map(fn {name, arity, vis} -> "#{name}/#{arity}:#{vis}" end)
      |> Enum.sort()
      |> Enum.join(",")

    callbacks_str =
      decoded_callbacks
      |> Enum.map(fn {name, arity, is_macro} ->
        # @macrocallback is folded into the :callback absform stream with a
        # MACRO- prefixed name; tag it so the differential stays honest.
        suffix = if is_macro, do: ":macro", else: ""
        "#{name}/#{arity}#{suffix}"
      end)
      |> Enum.sort()
      |> Enum.join(",")

    "#{module}|defs:[#{defs}]|attrs:[#{attrs}]|struct:[#{struct_fields}]" <>
      "enforce:[#{enforce_keys}]|specs:[#{specs_str}]|types:[#{types_str}]|callbacks:[#{callbacks_str}]"
  end

  # Decode {attribute, Line, Kind, Payload} forms from the specs list.
  # Returns {specs_list, types_list, callbacks_list}.
  defp decode_specs(forms) do
    # First pass: collect exported type names.
    exported =
      forms
      |> Enum.flat_map(fn
        {:attribute, _line, :export_type, kw_list} ->
          Enum.map(kw_list, fn {name, arity} -> {Atom.to_string(name), arity} end)
        _ ->
          []
      end)
      |> MapSet.new()

    # Second pass: decode.
    Enum.reduce(forms, {[], [], []}, fn form, {specs, types, cbs} ->
      case form do
        {:attribute, _line, :spec, {{name, arity}, _exprs}} ->
          {[{name, arity} | specs], types, cbs}

        {:attribute, _line, :type, {name, _expr, tvars}} ->
          n_str = Atom.to_string(name)
          arity = length(tvars)
          vis =
            if MapSet.member?(exported, {n_str, arity}), do: :type, else: :typep
          {specs, [{n_str, arity, vis} | types], cbs}

        {:attribute, _line, :opaque, {name, _expr, tvars}} ->
          n_str = Atom.to_string(name)
          arity = length(tvars)
          {specs, [{n_str, arity, :opaque} | types], cbs}

        {:attribute, _line, :callback, {{name, arity}, _exprs}} ->
          n_str = Atom.to_string(name)
          is_macro = String.starts_with?(n_str, "MACRO-")
          {specs, types, [{n_str, arity, is_macro} | cbs]}

        _ ->
          {specs, types, cbs}
      end
    end)
  end
end

Probe.run()
