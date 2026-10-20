{module, comparison_bif_sites}.

{exports, [{bif_eq,2},{gc_bif_eq,2},{call_ext_eq,2},{bif_ne,2},{exact_guard,2},{bif_exact_eq,2},{gc_bif_exact_eq,2},{call_ext_exact_eq,2},{bif_exact_ne,2},{gc_bif_exact_ne,2},{call_ext_exact_ne,2},{exact_ne_guard,2}]}.

{attributes, []}.

{labels, 27}.

%% OTP normally lowers comparison expressions to the allocation-free `bif`
%% opcode. Assemble the other legal native-dispatch sites explicitly so the
%% selected comparison contract is exercised at every bytecode site.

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

%% OTP folds a boolean-returning source guard back into a BIF, so retain its
%% legal exact-equality guard site explicitly.
{function, exact_guard, 2, 10}.
  {label,9}.
    {func_info,{atom,comparison_bif_sites},{atom,exact_guard},2}.
  {label,10}.
    {test,is_eq_exact,{f,11},[{x,0},{x,1}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,11}.
    {move,{atom,false},{x,0}}.
    return.

{function, bif_exact_eq, 2, 13}.
  {label,12}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_exact_eq},2}.
  {label,13}.
    {bif,'=:=',{f,0},[{x,0},{x,1}],{x,0}}.
    return.

{function, gc_bif_exact_eq, 2, 15}.
  {label,14}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_exact_eq},2}.
  {label,15}.
    {gc_bif,'=:=',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_exact_eq, 2, 17}.
  {label,16}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_exact_eq},2}.
  {label,17}.
    {call_ext_only,2,{extfunc,erlang,'=:=',2}}.

{function, bif_exact_ne, 2, 19}.
  {label,18}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_exact_ne},2}.
  {label,19}.
    {bif,'=/=',{f,0},[{x,0},{x,1}],{x,0}}.
    return.

{function, gc_bif_exact_ne, 2, 21}.
  {label,20}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_exact_ne},2}.
  {label,21}.
    {gc_bif,'=/=',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_exact_ne, 2, 23}.
  {label,22}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_exact_ne},2}.
  {label,23}.
    {call_ext_only,2,{extfunc,erlang,'=/=',2}}.

{function, exact_ne_guard, 2, 25}.
  {label,24}.
    {func_info,{atom,comparison_bif_sites},{atom,exact_ne_guard},2}.
  {label,25}.
    {test,is_ne_exact,{f,26},[{x,0},{x,1}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,26}.
    {move,{atom,false},{x,0}}.
    return.
