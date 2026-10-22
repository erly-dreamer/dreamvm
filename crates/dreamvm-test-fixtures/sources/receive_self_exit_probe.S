{module, receive_self_exit_probe}.
{exports, [{run,0}]}.
{attributes, []}.
{labels, 6}.
{function, run, 0, 2}.
  {label,1}.
    {func_info,{atom,receive_self_exit_probe},{atom,run},0}.
  {label,2}.
    {allocate,2,0}.
    {init_yregs,{list,[{y,0},{y,1}]}}.
    {move,{atom,trap_exit},{x,0}}.
    {move,{atom,true},{x,1}}.
    {call_ext,2,{extfunc,erlang,process_flag,2}}.
  {label,3}.
    {loop_rec,{f,5},{x,0}}.
    {test,is_eq_exact,{f,4},[{x,0},{atom,first}]}.
    {bif,self,{f,0},[],{x,0}}.
    {move,{atom,self_signal_reason},{x,1}}.
    {call_ext,2,{extfunc,erlang,exit,2}}.
    {bif,self,{f,0},[],{x,0}}.
    {move,{atom,messages},{x,1}}.
    {call_ext,2,{extfunc,erlang,process_info,2}}.
    {move,{x,0},{y,0}}.
    remove_message.
    {bif,self,{f,0},[],{x,0}}.
    {move,{atom,messages},{x,1}}.
    {call_ext,2,{extfunc,erlang,process_info,2}}.
    {test_heap,4,1}.
    {put_tuple2,{x,0},{list,[{atom,matched},{y,0},{x,0}]}}.
    {deallocate,2}.
    return.
  {label,4}.
    {loop_rec_end,{f,3}}.
  {label,5}.
    {wait,{f,3}}.
