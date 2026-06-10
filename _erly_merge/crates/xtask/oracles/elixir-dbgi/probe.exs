# probe.exs -- Elixir side of the erly-elixir-dbgi differential oracle.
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
#   types:[name/arity:vis,...]|callbacks:[name/arity[:macro],...]|
#   defines_behaviour:<bool>|anno:<shape>|file:<basename>|
#   relative_file:<basename>|deprecated:[name/arity,...]|impls:<count>|
#   after_verify:[mod:fun,...]|unreachable:[name/arity,...]
#
# "kind" is one of def/defp/defmacro/defmacrop.
# "vis" is one of type/typep/opaque.
# A callback carries the ":macro" suffix when its name has the MACRO- prefix
# (Elixir's macro-mangling for @macrocallback; emitted as a :callback absform).
#
# "anno" is `line:N` when the annotation reduces to a line integer (the
# common shape produced by `?ann(Meta)` = `erl_anno:new(Line)`), or
# `complex` otherwise.
# "file" / "relative_file" carry only the basename to keep the fingerprint
# stable across tempdir compilation locations.
# "impls" is rendered as a count since the per-entry shape is implementation-
# coupled (7-tuples whose internals we don't want to lock down here).
#
# Definitions are sorted by {name, arity}. Types/specs/callbacks/deprecated/
# after_verify/unreachable are sorted by their identity tuple.
# Struct fields are in declaration order.
#
# Error lines are: <path>\terror:<reason>
#
# The Rust oracle test decodes the same .beam via erly-beam-format,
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

    defines_behaviour = "defines_behaviour:#{Map.get(map, :defines_behaviour, false)}"

    anno_str = "anno:#{describe_anno(Map.get(map, :anno))}"

    file_str = "file:#{path_basename(Map.get(map, :file))}"
    relative_file_str = "relative_file:#{path_basename(Map.get(map, :relative_file))}"

    deprecated_str =
      Map.get(map, :deprecated, [])
      |> Enum.map(fn {{name, arity}, _reason} -> "#{name}/#{arity}" end)
      |> Enum.sort()
      |> Enum.join(",")

    impls_count = length(Map.get(map, :impls, []))

    after_verify_str =
      Map.get(map, :after_verify, [])
      |> Enum.map(fn {mod, fun} -> "#{mod}:#{fun}" end)
      |> Enum.sort()
      |> Enum.join(",")

    unreachable_str =
      Map.get(map, :unreachable, [])
      |> Enum.map(fn {name, arity} -> "#{name}/#{arity}" end)
      |> Enum.sort()
      |> Enum.join(",")

    "#{module}|defs:[#{defs}]|attrs:[#{attrs}]|struct:[#{struct_fields}]" <>
      "enforce:[#{enforce_keys}]|specs:[#{specs_str}]|types:[#{types_str}]|" <>
      "callbacks:[#{callbacks_str}]|#{defines_behaviour}|#{anno_str}|" <>
      "#{file_str}|#{relative_file_str}|deprecated:[#{deprecated_str}]|" <>
      "impls:#{impls_count}|after_verify:[#{after_verify_str}]|" <>
      "unreachable:[#{unreachable_str}]"
  end

  # Render an erl_anno annotation. The Elixir compiler emits
  # `?ann(Meta) = erl_anno:new(Line)` which is just the line integer for
  # the common case. For richer annotations (lists), surface "complex".
  defp describe_anno(nil), do: "none"
  defp describe_anno(anno) when is_integer(anno), do: "line:#{anno}"
  defp describe_anno(anno) do
    case :erl_anno.line(anno) do
      line when is_integer(line) -> "line:#{line}"
      _ -> "complex"
    end
  rescue
    _ -> "complex"
  end

  # Strip the directory prefix from a path so the fingerprint stays stable
  # across tempdir compilation. Accepts binaries, charlists, or nil.
  defp path_basename(nil), do: ""
  defp path_basename(path) when is_binary(path), do: Path.basename(path)
  defp path_basename(path) when is_list(path) do
    path |> List.to_string() |> Path.basename()
  end
  defp path_basename(_), do: ""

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
