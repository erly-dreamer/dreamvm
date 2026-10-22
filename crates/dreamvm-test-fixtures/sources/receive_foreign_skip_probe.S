{module, receive_foreign_skip_probe}.
{exports, [{run,1}]}.
{attributes, []}.
{labels, 6}.
{function, run, 1, 2}.
  {label,1}.
    {func_info,{atom,receive_foreign_skip_probe},{atom,run},1}.
  {label,2}.
    {allocate,4,1}.
    {init_yregs,{list,[{y,1},{y,2},{y,3}]}}.
    {move,{x,0},{y,0}}.
  {label,3}.
    {loop_rec,{f,5},{x,0}}.
    {test,is_eq_exact,{f,4},[{x,0},{atom,second}]}.
    {move,{y,0},{x,0}}.
    {move,{atom,messages},{x,1}}.
    {call_ext,2,{extfunc,erlang,process_info,2}}.
    {move,{x,0},{y,1}}.
    {bif,self,{f,0},[],{x,0}}.
    {move,{atom,messages},{x,1}}.
    {call_ext,2,{extfunc,erlang,process_info,2}}.
    {move,{x,0},{y,2}}.
    remove_message.
    {bif,self,{f,0},[],{x,0}}.
    {move,{atom,messages},{x,1}}.
    {call_ext,2,{extfunc,erlang,process_info,2}}.
    {move,{x,0},{y,3}}.
    {test_heap,5,0}.
    {put_tuple2,{x,0},{list,[{atom,matched},{y,1},{y,2},{y,3}]}}.
    {deallocate,4}.
    return.
  {label,4}.
    {loop_rec_end,{f,3}}.
  {label,5}.
    {wait,{f,3}}.
