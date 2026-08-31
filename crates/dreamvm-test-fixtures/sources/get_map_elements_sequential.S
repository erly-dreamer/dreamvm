{module, get_map_elements_sequential}.

{exports, [{success,1},{partial_miss,2},{xy_alias,1}]}.

{attributes, []}.

{labels, 12}.

%% OTP's current compiler emits one get_map_elements instruction per key.
%% Assemble the legal multi-pair form directly to pin sequential publication,
%% partial writes, and source-register aliasing in validated BEAM bytecode.

{function, success, 1, 2}.
  {label,1}.
    {func_info,{atom,get_map_elements_sequential},{atom,success},1}.
  {label,2}.
    {test,is_map,{f,3},[{x,0}]}.
    {get_map_elements,{f,3},{tr,{x,0},{t_map,any,any}},{list,[{atom,a},{x,1},{atom,b},{x,2}]}}.
    {test_heap,3,3}.
    {put_tuple2,{x,0},{list,[{x,1},{x,2}]}}.
    return.
  {label,3}.
    {badmatch,{x,0}}.

{function, partial_miss, 2, 5}.
  {label,4}.
    {func_info,{atom,get_map_elements_sequential},{atom,partial_miss},2}.
  {label,5}.
    %% X1 is the live sentinel and also the first destination. OTP publishes
    %% the first match before the second miss, so the fallback returns 10.
    {test,is_map,{f,6},[{x,0}]}.
    {get_map_elements,{f,6},{tr,{x,0},{t_map,any,any}},{list,[{atom,a},{x,1},{atom,missing},{x,2}]}}.
    {move,{atom,unexpected_success},{x,0}}.
    return.
  {label,6}.
    {move,{x,1},{x,0}}.
    return.

{function, xy_alias, 1, 11}.
  {label,10}.
    {func_info,{atom,get_map_elements_sequential},{atom,xy_alias},1}.
  {label,11}.
    {allocate,1,1}.
    {move,{atom,sentinel},{y,0}}.
    %% The second output aliases source X0. The later lookup must still use the
    %% original map retained at opcode entry.
    {test,is_map,{f,12},[{x,0}]}.
    {get_map_elements,{f,12},{tr,{x,0},{t_map,any,any}},{list,[{atom,a},{y,0},{atom,b},{x,0}]}}.
    {test_heap,3,1}.
    {put_tuple2,{x,0},{list,[{y,0},{x,0}]}}.
    {deallocate,1}.
    return.
  {label,12}.
    {deallocate,1}.
    {badmatch,{x,0}}.
