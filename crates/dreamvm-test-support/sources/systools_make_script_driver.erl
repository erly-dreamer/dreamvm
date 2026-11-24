%% systools:make_script BUILD-side driver: generates a boot script (.script +
%% .boot) from a `.rel` file via `systools:make_script/2` on DREAM's
%% interpreter, exactly as `rebar3 release` / `relx` / `reltool` do on C BEAM,
%% and returns the generated artefacts so the Rust harness can differential
%% them BYTE-for-BYTE against C BEAM running the identical call.
%%
%% Unlike the R-series (which tested the release_handler *runtime* -- install,
%% RELEASES writes), this is the BUILD side: `systools:make_script/1,2`
%% (lib/sasl/src/systools.erl:103 -> systools_make:make_script/2) reads the
%% `.rel`, resolves each application's `.app` from the code path, collects the
%% module load order, and emits:
%%   .script  -- the {script, {Name,Vsn}, [Instruction]} term (a textual
%%               file:consult-able boot script).
%%   .boot    -- term_to_binary(ScriptTerm) (the binary boot script `init`
%%               consumes). systools:script2boot/1 is literally
%%               term_to_binary over the consulted script (systools.erl).
%%
%% The byte-differential question: does systools_make running on DREAM's
%% interpreter produce a `.boot` (and `.script` term) byte-identical to C BEAM?
%% That exercises: file:consult of the `.rel`, the `.app` resolution walk over
%% the code path (erl_prim_loader / filename / file), the module-order
%% computation, io_lib term formatting for the `.script`, and term_to_binary
%% for the `.boot`. Any divergence in any of those surfaces here.
%%
%% run(RelStem, OutDir):
%%   RelStem -- the `.rel` file path WITHOUT the ".rel" extension (systools'
%%              convention; it appends ".rel"/".script"/".boot" itself).
%%   OutDir  -- where systools writes `.script`/`.boot` ({outdir, _}).
%% Returns {ok, ScriptBin, BootBin, Warnings} where ScriptBin =
%% term_to_binary(Script)
%% (the consulted .script term, canonicalised through term_to_binary so the
%% Rust side compares the structural term, not whitespace) and BootBin is the
%% raw `.boot` file bytes. The harness compares both against the C BEAM oracle.
%%
%% `local` bakes absolute ebin paths into the script; since DREAM and the OTP
%% oracle resolve against the same mise OTP root in the same run, those paths
%% match. `no_warn_sasl` suppresses the sasl-not-in-rel warning; `silent`
%% returns {ok, Module, Warnings} instead of printing.
-module(systools_make_script_driver).
-export([run/2, run/3]).

%% run/2: the kernel+stdlib base case (no extra code-path dirs needed).
run(RelStem, OutDir) ->
    run(RelStem, OutDir, []).

%% run/3: PathDirs (a list of ebin charlists) is threaded into make_script's
%% {path,_} so a custom app's `.app`/`.beam` resolves -- needed for the
%% start_phases / included_applications release shape.
run(RelStem, OutDir, PathDirs) ->
    %% systools:make_script/2 with silent returns {ok, Module, Warnings} on
    %% success; any error returns {error, Module, Error} and crashes the
    %% badmatch below (captured by the probe).
    {ok, systools_make, Warnings} =
        systools:make_script(RelStem,
                            [local, no_warn_sasl, silent,
                             {outdir, OutDir}, {path, PathDirs}]),

    Base = filename:basename(RelStem),
    ScriptPath = filename:join(OutDir, Base ++ ".script"),
    BootPath = filename:join(OutDir, Base ++ ".boot"),

    %% Read back the generated artefacts. file:consult exercises DREAM's file
    %% I/O + erl_scan/erl_parse; the .boot read is a raw byte read.
    {ok, [Script]} = file:consult(ScriptPath),
    {ok, BootBin} = file:read_file(BootPath),

    %% The .boot MUST equal term_to_binary(Script): systools:script2boot/1 is
    %% exactly that (lib/sasl/src/systools.erl). Assert the invariant locally so
    %% a divergence here crashes the driver rather than silently passing.
    BootBin = term_to_binary(Script),

    %% Canonicalise the script term through term_to_binary so the Rust harness
    %% compares the structural term (identical to the .boot bytes here).
    {ok, term_to_binary(Script), BootBin, Warnings}.
