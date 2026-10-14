{module, comparison_bif_sites}.

{exports, [{bif_eq,2},{gc_bif_eq,2},{call_ext_eq,2},{bif_ne,2}]}.

{attributes, []}.

{labels, 9}.

%% OTP normally lowers comparison expressions to the allocation-free `bif`
%% opcode. Assemble the other legal native-dispatch sites explicitly so the
%% selected yielding comparison contract is exercised at every bytecode site.

{function, bif_eq, 2, 2}.
  {label,1}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_eq},2}.
  {label,2}.
    {bif,'==',{f,0},[{x,0},{x,1}],{x,0}}.
    return.

{function, gc_bif_eq, 2, 4}.
  {label,3}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_eq},2}.
  {label,4}.
    {gc_bif,'==',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_eq, 2, 6}.
  {label,5}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_eq},2}.
  {label,6}.
    {call_ext_only,2,{extfunc,erlang,'==',2}}.

%% Inequality retains the yielding semantic continuation even when equality
%% can finish through its immutable lexical reader.
{function, bif_ne, 2, 8}.
  {label,7}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_ne},2}.
  {label,8}.
    {bif,'/=',{f,0},[{x,0},{x,1}],{x,0}}.
    return.
