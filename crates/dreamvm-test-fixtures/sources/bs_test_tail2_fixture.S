{module, bs_test_tail2_fixture}.

{exports, [{check_16bits_or_fail,1},{check_zero_bits,1},{check_24bits,1},{module_info,0},{module_info,1}]}.

{attributes, []}.

{labels, 14}.

{function, check_16bits_or_fail, 1, 2}.
  {label,1}.
    {func_info,{atom,bs_test_tail2_fixture},{atom,check_16bits_or_fail},1}.
  {label,2}.
    {test,bs_start_match3,{f,3},1,[{x,0}],{x,0}}.
    {test,bs_test_tail2,{f,3},[{x,0},16]}.
    {move,{atom,ok},{x,0}}.
    return.
  {label,3}.
    {move,{atom,fail},{x,0}}.
    return.

{function, check_zero_bits, 1, 5}.
  {label,4}.
    {func_info,{atom,bs_test_tail2_fixture},{atom,check_zero_bits},1}.
  {label,5}.
    {test,bs_start_match3,{f,6},1,[{x,0}],{x,0}}.
    {test,bs_test_tail2,{f,6},[{x,0},0]}.
    {move,{atom,ok},{x,0}}.
    return.
  {label,6}.
    {move,{atom,fail},{x,0}}.
    return.

{function, check_24bits, 1, 8}.
  {label,7}.
    {func_info,{atom,bs_test_tail2_fixture},{atom,check_24bits},1}.
  {label,8}.
    {test,bs_start_match3,{f,9},1,[{x,0}],{x,0}}.
    {test,bs_test_tail2,{f,9},[{x,0},24]}.
    {move,{atom,ok},{x,0}}.
    return.
  {label,9}.
    {move,{atom,fail},{x,0}}.
    return.

{function, module_info, 0, 11}.
  {label,10}.
    {func_info,{atom,bs_test_tail2_fixture},{atom,module_info},0}.
  {label,11}.
    {move,{atom,bs_test_tail2_fixture},{x,0}}.
    {call_ext_only,1,{extfunc,erlang,get_module_info,1}}.

{function, module_info, 1, 13}.
  {label,12}.
    {func_info,{atom,bs_test_tail2_fixture},{atom,module_info},1}.
  {label,13}.
    {move,{x,0},{x,1}}.
    {move,{atom,bs_test_tail2_fixture},{x,0}}.
    {call_ext_only,2,{extfunc,erlang,get_module_info,2}}.
