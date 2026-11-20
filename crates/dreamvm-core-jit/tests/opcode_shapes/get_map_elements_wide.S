{
module, get_map_elements_wide
}.

{exports, [{wide_repeat,2},{single_repeat,2},{wide_values,1},{wide_alias,1},{wide_late_miss,2}]}.

{attributes, []}.

{labels, 24}.

%% OTP-29-valid hand-assembled GetMapElements fanout beyond the flat-map
%% projection limit. Keys 0..63 map to values 1..64. The measured loops retain
%% the same Map64 in Y0 and execute the real opcode once per round; the
%% singleton control uses the same Map64 and returns value 1.
%%
%% The fixture is deliberately assembled: OTP's source compiler currently
%% emits singleton GetMapElements instructions for ordinary map patterns.

{function, wide_values, 1, 2}.
  {label,1}.
    {func_info,{atom,get_map_elements_wide},{atom,wide_values},1}.
  {label,2}.
    {test,is_map,{f,3},[{x,0}]}.
    {get_map_elements,{f,3},{tr,{x,0},{t_map,any,any}},{list,[
      {integer,0},{x,1},{integer,1},{x,2},{integer,2},{x,3},{integer,3},{x,4},
      {integer,4},{x,5},{integer,5},{x,6},{integer,6},{x,7},{integer,7},{x,8},
      {integer,8},{x,9},{integer,9},{x,10},{integer,10},{x,11},{integer,11},{x,12},
      {integer,12},{x,13},{integer,13},{x,14},{integer,14},{x,15},{integer,15},{x,16},
      {integer,16},{x,17},{integer,17},{x,18},{integer,18},{x,19},{integer,19},{x,20},
      {integer,20},{x,21},{integer,21},{x,22},{integer,22},{x,23},{integer,23},{x,24},
      {integer,24},{x,25},{integer,25},{x,26},{integer,26},{x,27},{integer,27},{x,28},
      {integer,28},{x,29},{integer,29},{x,30},{integer,30},{x,31},{integer,31},{x,32},
      {integer,32},{x,33},{integer,33},{x,34},{integer,34},{x,35},{integer,35},{x,36},
      {integer,36},{x,37},{integer,37},{x,38},{integer,38},{x,39},{integer,39},{x,40},
      {integer,40},{x,41},{integer,41},{x,42},{integer,42},{x,43},{integer,43},{x,44},
      {integer,44},{x,45},{integer,45},{x,46},{integer,46},{x,47},{integer,47},{x,48},
      {integer,48},{x,49},{integer,49},{x,50},{integer,50},{x,51},{integer,51},{x,52},
      {integer,52},{x,53},{integer,53},{x,54},{integer,54},{x,55},{integer,55},{x,56},
      {integer,56},{x,57},{integer,57},{x,58},{integer,58},{x,59},{integer,59},{x,60},
      {integer,60},{x,61},{integer,61},{x,62},{integer,62},{x,63},{integer,63},{x,64}
    ]}}.
    {test_heap,65,65}.
    {put_tuple2,{x,0},{list,[
      {x,1},{x,2},{x,3},{x,4},{x,5},{x,6},{x,7},{x,8},
      {x,9},{x,10},{x,11},{x,12},{x,13},{x,14},{x,15},{x,16},
      {x,17},{x,18},{x,19},{x,20},{x,21},{x,22},{x,23},{x,24},
      {x,25},{x,26},{x,27},{x,28},{x,29},{x,30},{x,31},{x,32},
      {x,33},{x,34},{x,35},{x,36},{x,37},{x,38},{x,39},{x,40},
      {x,41},{x,42},{x,43},{x,44},{x,45},{x,46},{x,47},{x,48},
      {x,49},{x,50},{x,51},{x,52},{x,53},{x,54},{x,55},{x,56},
      {x,57},{x,58},{x,59},{x,60},{x,61},{x,62},{x,63},{x,64}
    ]}}.
    return.
  {label,3}.
    {badmatch,{x,0}}.

{function, single_scalar, 1, 5}.
  {label,4}.
    {func_info,{atom,get_map_elements_wide},{atom,single_scalar},1}.
  {label,5}.
    {test,is_map,{f,6},[{x,0}]}.
    {get_map_elements,{f,6},{tr,{x,0},{t_map,any,any}},{list,[
      {integer,0},{x,1}
    ]}}.
    {move,{x,1},{x,0}}.
    return.
  {label,6}.
    {badmatch,{x,0}}.

{function, wide_scalar, 1, 8}.
  {label,7}.
    {func_info,{atom,get_map_elements_wide},{atom,wide_scalar},1}.
  {label,8}.
    {test,is_map,{f,9},[{x,0}]}.
    {get_map_elements,{f,9},{tr,{x,0},{t_map,any,any}},{list,[
      {integer,0},{x,1},{integer,1},{x,2},{integer,2},{x,3},{integer,3},{x,4},
      {integer,4},{x,5},{integer,5},{x,6},{integer,6},{x,7},{integer,7},{x,8},
      {integer,8},{x,9},{integer,9},{x,10},{integer,10},{x,11},{integer,11},{x,12},
      {integer,12},{x,13},{integer,13},{x,14},{integer,14},{x,15},{integer,15},{x,16},
      {integer,16},{x,17},{integer,17},{x,18},{integer,18},{x,19},{integer,19},{x,20},
      {integer,20},{x,21},{integer,21},{x,22},{integer,22},{x,23},{integer,23},{x,24},
      {integer,24},{x,25},{integer,25},{x,26},{integer,26},{x,27},{integer,27},{x,28},
      {integer,28},{x,29},{integer,29},{x,30},{integer,30},{x,31},{integer,31},{x,32},
      {integer,32},{x,33},{integer,33},{x,34},{integer,34},{x,35},{integer,35},{x,36},
      {integer,36},{x,37},{integer,37},{x,38},{integer,38},{x,39},{integer,39},{x,40},
      {integer,40},{x,41},{integer,41},{x,42},{integer,42},{x,43},{integer,43},{x,44},
      {integer,44},{x,45},{integer,45},{x,46},{integer,46},{x,47},{integer,47},{x,48},
      {integer,48},{x,49},{integer,49},{x,50},{integer,50},{x,51},{integer,51},{x,52},
      {integer,52},{x,53},{integer,53},{x,54},{integer,54},{x,55},{integer,55},{x,56},
      {integer,56},{x,57},{integer,57},{x,58},{integer,58},{x,59},{integer,59},{x,60},
      {integer,60},{x,61},{integer,61},{x,62},{integer,62},{x,63},{integer,63},{x,64}
    ]}}.
    {move,{x,64},{x,0}}.
    return.
  {label,9}.
    {badmatch,{x,0}}.

{function, wide_alias, 1, 11}.
  {label,10}.
    {func_info,{atom,get_map_elements_wide},{atom,wide_alias},1}.
  {label,11}.
    %% The first destination aliases Y0 and the last aliases the source map
    %% in X0. The opcode must read from its original source snapshot while
    %% retaining the early result across the later destination write.
    {test,is_map,{f,12},[{x,0}]}.
    {allocate,1,1}.
    {move,nil,{y,0}}.
    {move,nil,{x,1}}.
    {get_map_elements,{f,12},{tr,{x,0},{t_map,any,any}},{list,[
      {integer,0},{y,0},{integer,1},{x,2},{integer,2},{x,3},{integer,3},{x,4},
      {integer,4},{x,5},{integer,5},{x,6},{integer,6},{x,7},{integer,7},{x,8},
      {integer,8},{x,9},{integer,9},{x,10},{integer,10},{x,11},{integer,11},{x,12},
      {integer,12},{x,13},{integer,13},{x,14},{integer,14},{x,15},{integer,15},{x,16},
      {integer,16},{x,17},{integer,17},{x,18},{integer,18},{x,19},{integer,19},{x,20},
      {integer,20},{x,21},{integer,21},{x,22},{integer,22},{x,23},{integer,23},{x,24},
      {integer,24},{x,25},{integer,25},{x,26},{integer,26},{x,27},{integer,27},{x,28},
      {integer,28},{x,29},{integer,29},{x,30},{integer,30},{x,31},{integer,31},{x,32},
      {integer,32},{x,33},{integer,33},{x,34},{integer,34},{x,35},{integer,35},{x,36},
      {integer,36},{x,37},{integer,37},{x,38},{integer,38},{x,39},{integer,39},{x,40},
      {integer,40},{x,41},{integer,41},{x,42},{integer,42},{x,43},{integer,43},{x,44},
      {integer,44},{x,45},{integer,45},{x,46},{integer,46},{x,47},{integer,47},{x,48},
      {integer,48},{x,49},{integer,49},{x,50},{integer,50},{x,51},{integer,51},{x,52},
      {integer,52},{x,53},{integer,53},{x,54},{integer,54},{x,55},{integer,55},{x,56},
      {integer,56},{x,57},{integer,57},{x,58},{integer,58},{x,59},{integer,59},{x,60},
      {integer,60},{x,61},{integer,61},{x,62},{integer,62},{x,63},{integer,63},{x,0}
    ]}}.
    {test_heap,65,64}.
    {put_tuple2,{x,0},{list,[
      {y,0},{x,2},{x,3},{x,4},{x,5},{x,6},{x,7},{x,8},
      {x,9},{x,10},{x,11},{x,12},{x,13},{x,14},{x,15},{x,16},
      {x,17},{x,18},{x,19},{x,20},{x,21},{x,22},{x,23},{x,24},
      {x,25},{x,26},{x,27},{x,28},{x,29},{x,30},{x,31},{x,32},
      {x,33},{x,34},{x,35},{x,36},{x,37},{x,38},{x,39},{x,40},
      {x,41},{x,42},{x,43},{x,44},{x,45},{x,46},{x,47},{x,48},
      {x,49},{x,50},{x,51},{x,52},{x,53},{x,54},{x,55},{x,56},
      {x,57},{x,58},{x,59},{x,60},{x,61},{x,62},{x,63},{x,0}
    ]}}.
    {deallocate,1}.
    return.
  {label,12}.
    {badmatch,{x,0}}.

{function, wide_late_miss, 2, 14}.
  {label,13}.
    {func_info,{atom,get_map_elements_wide},{atom,wide_late_miss},2}.
  {label,14}.
    %% Keys 0..62 publish before the final missing key 63. X1 is both the
    %% sentinel destination and the last pair's destination.
    {test,is_map,{f,16},[{x,0}]}.
    %% The failure edge models partial writes only for initialized destinations.
    %% Seed each prefix result from the untouched X1 sentinel so the late-miss
    %% path can safely collect the values published before key 63 fails.
    {move,{x,1},{x,2}}.
    {move,{x,1},{x,3}}.
    {move,{x,1},{x,4}}.
    {move,{x,1},{x,5}}.
    {move,{x,1},{x,6}}.
    {move,{x,1},{x,7}}.
    {move,{x,1},{x,8}}.
    {move,{x,1},{x,9}}.
    {move,{x,1},{x,10}}.
    {move,{x,1},{x,11}}.
    {move,{x,1},{x,12}}.
    {move,{x,1},{x,13}}.
    {move,{x,1},{x,14}}.
    {move,{x,1},{x,15}}.
    {move,{x,1},{x,16}}.
    {move,{x,1},{x,17}}.
    {move,{x,1},{x,18}}.
    {move,{x,1},{x,19}}.
    {move,{x,1},{x,20}}.
    {move,{x,1},{x,21}}.
    {move,{x,1},{x,22}}.
    {move,{x,1},{x,23}}.
    {move,{x,1},{x,24}}.
    {move,{x,1},{x,25}}.
    {move,{x,1},{x,26}}.
    {move,{x,1},{x,27}}.
    {move,{x,1},{x,28}}.
    {move,{x,1},{x,29}}.
    {move,{x,1},{x,30}}.
    {move,{x,1},{x,31}}.
    {move,{x,1},{x,32}}.
    {move,{x,1},{x,33}}.
    {move,{x,1},{x,34}}.
    {move,{x,1},{x,35}}.
    {move,{x,1},{x,36}}.
    {move,{x,1},{x,37}}.
    {move,{x,1},{x,38}}.
    {move,{x,1},{x,39}}.
    {move,{x,1},{x,40}}.
    {move,{x,1},{x,41}}.
    {move,{x,1},{x,42}}.
    {move,{x,1},{x,43}}.
    {move,{x,1},{x,44}}.
    {move,{x,1},{x,45}}.
    {move,{x,1},{x,46}}.
    {move,{x,1},{x,47}}.
    {move,{x,1},{x,48}}.
    {move,{x,1},{x,49}}.
    {move,{x,1},{x,50}}.
    {move,{x,1},{x,51}}.
    {move,{x,1},{x,52}}.
    {move,{x,1},{x,53}}.
    {move,{x,1},{x,54}}.
    {move,{x,1},{x,55}}.
    {move,{x,1},{x,56}}.
    {move,{x,1},{x,57}}.
    {move,{x,1},{x,58}}.
    {move,{x,1},{x,59}}.
    {move,{x,1},{x,60}}.
    {move,{x,1},{x,61}}.
    {move,{x,1},{x,62}}.
    {move,{x,1},{x,63}}.
    {move,{x,1},{x,64}}.
    {get_map_elements,{f,15},{tr,{x,0},{t_map,any,any}},{list,[
      {integer,0},{x,2},{integer,1},{x,3},{integer,2},{x,4},{integer,3},{x,5},
      {integer,4},{x,6},{integer,5},{x,7},{integer,6},{x,8},{integer,7},{x,9},
      {integer,8},{x,10},{integer,9},{x,11},{integer,10},{x,12},{integer,11},{x,13},
      {integer,12},{x,14},{integer,13},{x,15},{integer,14},{x,16},{integer,15},{x,17},
      {integer,16},{x,18},{integer,17},{x,19},{integer,18},{x,20},{integer,19},{x,21},
      {integer,20},{x,22},{integer,21},{x,23},{integer,22},{x,24},{integer,23},{x,25},
      {integer,24},{x,26},{integer,25},{x,27},{integer,26},{x,28},{integer,27},{x,29},
      {integer,28},{x,30},{integer,29},{x,31},{integer,30},{x,32},{integer,31},{x,33},
      {integer,32},{x,34},{integer,33},{x,35},{integer,34},{x,36},{integer,35},{x,37},
      {integer,36},{x,38},{integer,37},{x,39},{integer,38},{x,40},{integer,39},{x,41},
      {integer,40},{x,42},{integer,41},{x,43},{integer,42},{x,44},{integer,43},{x,45},
      {integer,44},{x,46},{integer,45},{x,47},{integer,46},{x,48},{integer,47},{x,49},
      {integer,48},{x,50},{integer,49},{x,51},{integer,50},{x,52},{integer,51},{x,53},
      {integer,52},{x,54},{integer,53},{x,55},{integer,54},{x,56},{integer,55},{x,57},
      {integer,56},{x,58},{integer,57},{x,59},{integer,58},{x,60},{integer,59},{x,61},
      {integer,60},{x,62},{integer,61},{x,63},{integer,62},{x,64},{integer,63},{x,1}
    ]}}.
    {move,{atom,unexpected_success},{x,0}}.
    return.
  {label,15}.
    {test_heap,65,65}.
    {put_tuple2,{x,0},{list,[
      {x,2},{x,3},{x,4},{x,5},{x,6},{x,7},{x,8},{x,9},
      {x,10},{x,11},{x,12},{x,13},{x,14},{x,15},{x,16},{x,17},
      {x,18},{x,19},{x,20},{x,21},{x,22},{x,23},{x,24},{x,25},
      {x,26},{x,27},{x,28},{x,29},{x,30},{x,31},{x,32},{x,33},
      {x,34},{x,35},{x,36},{x,37},{x,38},{x,39},{x,40},{x,41},
      {x,42},{x,43},{x,44},{x,45},{x,46},{x,47},{x,48},{x,49},
      {x,50},{x,51},{x,52},{x,53},{x,54},{x,55},{x,56},{x,57},
      {x,58},{x,59},{x,60},{x,61},{x,62},{x,63},{x,64},{x,1}
    ]}}.
    return.
  {label,16}.
    {badmatch,{x,0}}.

{function, wide_repeat, 2, 18}.
  {label,17}.
    {func_info,{atom,get_map_elements_wide},{atom,wide_repeat},2}.
  {label,18}.
    {allocate,2,2}.
    {move,{x,0},{y,0}}.
    {move,{x,1},{y,1}}.
  {label,19}.
    {move,{y,0},{x,0}}.
    {call,1,{f,8}}.
    {move,{y,1},{x,1}}.
    {gc_bif,'-',{f,0},2,[{x,1},{integer,1}],{x,1}}.
    {test,is_eq_exact,{f,20},[{x,1},{integer,0}]}.
    {deallocate,2}.
    return.
  {label,20}.
    {move,{x,1},{y,1}}.
    {jump,{f,19}}.

{function, single_repeat, 2, 22}.
  {label,21}.
    {func_info,{atom,get_map_elements_wide},{atom,single_repeat},2}.
  {label,22}.
    {allocate,2,2}.
    {move,{x,0},{y,0}}.
    {move,{x,1},{y,1}}.
  {label,23}.
    {move,{y,0},{x,0}}.
    {call,1,{f,5}}.
    {move,{y,1},{x,1}}.
    {gc_bif,'-',{f,0},2,[{x,1},{integer,1}],{x,1}}.
    {test,is_eq_exact,{f,24},[{x,1},{integer,0}]}.
    {deallocate,2}.
    return.
  {label,24}.
    {move,{x,1},{y,1}}.
    {jump,{f,23}}.
