%% Assemble with the pinned erlc. This is the compiler's tuple-pattern
%% lowering for {_, Last}, with a wider arity and element offset.
{module, wide_tuple_project}.
{exports, [{project,1}]}.
{attributes, []}.
{labels, 4}.

{function, project, 1, 2}.
  {label,1}.
    {func_info,{atom,wide_tuple_project},{atom,project},1}.
  {label,2}.
    {test,is_tuple,{f,3},[{x,0}]}.
    {test,test_arity,{f,3},[{x,0},65537]}.
    {get_tuple_element,{x,0},65536,{x,0}}.
    return.
  {label,3}.
    {move,{atom,wrong_size},{x,0}}.
    return.
