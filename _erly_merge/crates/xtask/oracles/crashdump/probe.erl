#!/usr/bin/env escript
%% vim: ft=erlang
%%
%% crashdump oracle probe for erly-crashdump.
%%
%% Usage: escript probe.erl
%%   Reads one fixture path per line from stdin.
%%   Emits one tab-separated line per fixture to stdout:
%%
%%   fixture_basename \t slogan \t system_version \t atom_count \t
%%   process_count \t port_count \t ets_count \t no_distribution \t
%%   visible_count \t hidden_count \t not_connected_count \t
%%   total_memory \t procs_memory \t sys_memory \t atom_memory \t
%%   bin_memory \t code_memory \t ets_memory \t module_count \t truncated \t
%%   taints \t scheduler_count \t dirty_cpu_scheduler_count \t
%%   dirty_io_scheduler_count \t dirty_cpu_run_queue \t
%%   dirty_io_run_queue \t allocator_count \t timer_count \t
%%   proc_stack_count \t fun_count \t proc_heap_count \t
%%   proc_messages_count \t proc_dictionary_count \t
%%   persistent_terms_present \t literals_present \t binary_count
%%
%% Fields whose value is unavailable are emitted as -1.
%% taints is the empty string when absent (older OTP, or no native code
%% loaded), non-empty otherwise.
%%
%% The probe uses crashdump_viewer's internal parse functions directly,
%% bypassing the gen_server / wx GUI stack. It starts the crashdump_viewer
%% process (start_link/0), calls read_file/1, then queries the parse APIs.
%%
%% Requires OTP >= 26 (observer application must be on the code path).

-mode(compile).
%% `catch crashdump_viewer:stop()` below is a deliberate best-effort
%% cleanup of any prior instance; OTP 29 deprecates the bare `catch`
%% form and emits a deprecation warning that escript prints to stdout,
%% which would corrupt the oracle parser that reads this probe's stdout.
%% Silence the deprecation rather than reshape it into a try/catch that
%% reads less clearly for a fire-and-forget stop.
-compile(nowarn_deprecated_catch).

%% Records from crashdump_viewer.hrl. Must appear before any function
%% that uses them.
-include_lib("observer/src/crashdump_viewer.hrl").

main(_Args) ->
    %% Ensure observer is loaded (it may not be in a minimal install).
    code:ensure_loaded(crashdump_viewer),
    Lines = read_stdin_lines(),
    lists:foreach(fun process_fixture/1, Lines).

read_stdin_lines() ->
    read_stdin_lines([]).

read_stdin_lines(Acc) ->
    case io:get_line("") of
        eof ->
            lists:reverse(Acc);
        {error, _} ->
            lists:reverse(Acc);
        Line ->
            Trimmed = string:trim(Line, trailing, "\n\r"),
            case Trimmed of
                "" -> read_stdin_lines(Acc);
                _ -> read_stdin_lines([Trimmed | Acc])
            end
    end.

process_fixture(Path) ->
    %% Start (or restart) the crashdump_viewer backend.
    %% stop/0 is best-effort; ignore errors.
    catch crashdump_viewer:stop(),
    timer:sleep(50),
    case crashdump_viewer:start_link() of
        {ok, _Pid} -> ok;
        {error, {already_started, _}} -> ok;
        StartErr ->
            io:format(standard_error, "start_link failed for ~s: ~p~n",
                      [Path, StartErr]),
            emit_error_line(Path),
            return
    end,

    case crashdump_viewer:read_file(Path) of
        ok -> ok;
        ReadErr ->
            io:format(standard_error, "read_file failed for ~s: ~p~n",
                      [Path, ReadErr]),
            catch crashdump_viewer:stop(),
            emit_error_line(Path),
            return
    end,

    %% General info.
    {GIResult, _GenTW} = case crashdump_viewer:general_info() of
        {ok, GI, TW} -> {GI, TW};
        _ -> {#general_info{}, []}
    end,

    Slogan = to_str(GIResult#general_info.slogan),
    SysVsn = to_str(GIResult#general_info.system_vsn),
    NumAtoms = parse_int(to_str(GIResult#general_info.num_atoms), -1),
    %% Taints: empty string means absent (older OTP, or no NIFs / drivers
    %% with native code loaded). Non-empty means present.
    Taints = to_str(GIResult#general_info.taints),

    %% Derive truncation by scanning the raw dump bytes for the =end marker.
    %% crashdump_viewer stores truncation in the process dictionary via
    %% put(truncated, ...) -- not accessible from escript context.
    %% Checking the tail of the file for "\n=end\n" is simpler and matches
    %% our parser's own is_truncated logic.
    Truncated = case file:read_file(Path) of
        {ok, Bin} ->
            TailSize = min(100, byte_size(Bin)),
            Tail = binary:part(Bin, byte_size(Bin) - TailSize, TailSize),
            case binary:match(Tail, <<"\n=end\n">>) of
                nomatch -> "true";
                _ -> "false"
            end;
        _ -> "false"
    end,

    %% Processes.
    ProcCount = case crashdump_viewer:processes() of
        {ok, Procs, _} -> length(Procs);
        _ -> -1
    end,

    %% Ports.
    PortCount = case crashdump_viewer:ports() of
        {ok, Ports, _} -> length(Ports);
        _ -> -1
    end,

    %% ETS tables.
    EtsCount = case crashdump_viewer:ets_tables(all) of
        {ok, EtsTabs, _} -> length(EtsTabs);
        _ -> -1
    end,

    %% Distribution.
    %% When =no_distribution is present, nods() returns [] -- there are no nod
    %% records to inspect. Detect no_distribution by scanning the dump bytes
    %% directly rather than through the crashdump_viewer API.
    NoDist = case file:read_file(Path) of
        {ok, DumpBin} ->
            case binary:match(DumpBin, <<"\n=no_distribution\n">>) of
                nomatch -> false;
                _ -> true
            end;
        _ -> false
    end,
    {Visible, Hidden, NotConnected} =
        case crashdump_viewer:dist_info() of
            {ok, Nodes, _} ->
                Vis = length([N || N <- Nodes,
                                   N#nod.conn_type =:= visible]),
                Hid = length([N || N <- Nodes,
                                   N#nod.conn_type =:= hidden]),
                NC  = length([N || N <- Nodes,
                                   N#nod.conn_type =:= not_connected]),
                {Vis, Hid, NC};
            _ ->
                {0, 0, 0}
        end,

    %% Memory.
    {TotalMem, ProcsMem, SysMem, AtomMem, BinMem, CodeMem, EtsMem} =
        case crashdump_viewer:memory() of
            {ok, Mem, _} ->
                Get = fun(Key) ->
                    case lists:keyfind(Key, 1, Mem) of
                        {_, V} when is_integer(V) -> V;
                        {_, V} when is_list(V) ->
                            case string:to_integer(V) of
                                {I, _} when is_integer(I) -> I;
                                _ -> -1
                            end;
                        _ -> -1
                    end
                end,
                {Get(total), Get(processes), Get(system),
                 Get(atom), Get(binary), Get(code), Get(ets)};
            _ ->
                {-1, -1, -1, -1, -1, -1, -1}
        end,

    %% Loaded modules.
    %% crashdump_viewer:loaded_modules/0 returns {ok, Mods, TW} where Mods is
    %% a list of #loaded_mod{} records.
    ModCount = case crashdump_viewer:loaded_modules() of
        {ok, Mods, _} when is_list(Mods) -> length(Mods);
        _ -> -1
    end,

    %% Schedulers. crashdump_viewer:schedulers/0 returns regular schedulers
    %% only; dirty schedulers and run-queue sections are counted by scanning
    %% the dump bytes for the section tag, since the typed API does not
    %% expose them as a list.
    SchedCount = case crashdump_viewer:schedulers() of
        {ok, Scheds, _} when is_list(Scheds) -> length(Scheds);
        _ -> -1
    end,

    DumpBytes = case file:read_file(Path) of
        {ok, B} -> B;
        _ -> <<>>
    end,
    DirtyCpuSchedCount = count_section_tag(DumpBytes, <<"\n=dirty_cpu_scheduler:">>),
    DirtyIoSchedCount = count_section_tag(DumpBytes, <<"\n=dirty_io_scheduler:">>),
    DirtyCpuRq = has_section(DumpBytes, <<"\n=dirty_cpu_run_queue\n">>),
    DirtyIoRq = has_section(DumpBytes, <<"\n=dirty_io_run_queue\n">>),
    AllocCount = count_section_tag(DumpBytes, <<"\n=allocator:">>),
    TimerCount = count_section_tag(DumpBytes, <<"\n=timer:">>),
    ProcStackCount = count_section_tag(DumpBytes, <<"\n=proc_stack:">>),
    ProcHeapCount = count_section_tag(DumpBytes, <<"\n=proc_heap:">>),
    ProcMessagesCount = count_section_tag(DumpBytes, <<"\n=proc_messages:">>),
    ProcDictionaryCount = count_section_tag(DumpBytes, <<"\n=proc_dictionary:">>),
    PersistentTermsPresent = has_section(DumpBytes, <<"\n=persistent_terms\n">>),
    LiteralsPresent = has_section(DumpBytes, <<"\n=literals\n">>),
    BinaryCount = count_section_tag(DumpBytes, <<"\n=binary:">>),

    %% Funs via crashdump_viewer:funs/0 (returns #fu{} records list).
    FunCount = case crashdump_viewer:funs() of
        {ok, Funs, _} when is_list(Funs) -> length(Funs);
        _ -> -1
    end,

    NoDist2 = case NoDist of true -> "true"; _ -> "false" end,

    Line = string:join([
        Path,
        Slogan,
        SysVsn,
        integer_to_list(NumAtoms),
        integer_to_list(ProcCount),
        integer_to_list(PortCount),
        integer_to_list(EtsCount),
        NoDist2,
        integer_to_list(Visible),
        integer_to_list(Hidden),
        integer_to_list(NotConnected),
        integer_to_list(TotalMem),
        integer_to_list(ProcsMem),
        integer_to_list(SysMem),
        integer_to_list(AtomMem),
        integer_to_list(BinMem),
        integer_to_list(CodeMem),
        integer_to_list(EtsMem),
        integer_to_list(ModCount),
        Truncated,
        Taints,
        integer_to_list(SchedCount),
        integer_to_list(DirtyCpuSchedCount),
        integer_to_list(DirtyIoSchedCount),
        bool_to_str(DirtyCpuRq),
        bool_to_str(DirtyIoRq),
        integer_to_list(AllocCount),
        integer_to_list(TimerCount),
        integer_to_list(ProcStackCount),
        integer_to_list(FunCount),
        integer_to_list(ProcHeapCount),
        integer_to_list(ProcMessagesCount),
        integer_to_list(ProcDictionaryCount),
        bool_to_str(PersistentTermsPresent),
        bool_to_str(LiteralsPresent),
        integer_to_list(BinaryCount)
    ], "\t"),
    io:format("~s~n", [Line]),
    catch crashdump_viewer:stop(),
    timer:sleep(100).

emit_error_line(Path) ->
    %% Emit a sentinel line so the oracle generator gets the right number
    %% of lines even if this fixture fails to parse.
    io:format("~s\terror\terror\t-1\t-1\t-1\t-1\tfalse\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tfalse\t\t-1\t-1\t-1\tfalse\tfalse\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tfalse\tfalse\t-1~n",
              [Path]).

to_str(undefined) -> "";
to_str(S) when is_list(S) -> S;
to_str(S) when is_binary(S) -> binary_to_list(S);
to_str(S) when is_atom(S) -> atom_to_list(S);
to_str(_) -> "".

parse_int(S, Default) ->
    case string:to_integer(S) of
        {I, _} when is_integer(I) -> I;
        _ -> Default
    end.

bool_to_str(true) -> "true";
bool_to_str(_) -> "false".

%% Count occurrences of a section tag prefix in the dump bytes.
%% Tag must be the literal `\n=tagname:` or `\n=tagname\n` form.
count_section_tag(Bytes, Tag) ->
    count_section_tag(Bytes, Tag, 0).

count_section_tag(Bytes, Tag, Acc) ->
    case binary:match(Bytes, Tag) of
        nomatch -> Acc;
        {Pos, Len} ->
            Rest = binary:part(Bytes, Pos + Len, byte_size(Bytes) - Pos - Len),
            count_section_tag(Rest, Tag, Acc + 1)
    end.

has_section(Bytes, Tag) ->
    case binary:match(Bytes, Tag) of
        nomatch -> false;
        _ -> true
    end.
