{module, bs_match_field_size}.

{exports, [{get_binary,2},{get_float,2},{get_integer,2},{skip,2}]}.

{attributes, []}.

{labels, 13}.

%% The OTP 29 compiler normally folds dynamic bit-syntax matches into
%% `bs_match`, so this fixture is assembled explicitly to retain the four
%% standalone instructions whose runtime size operands share
%% `BS_GET_FIELD_SIZE`. Each operation uses unit 64: size 1 consumes the
%% eight-byte subject, while the adjacent word-boundary sizes exercise
%% `BS_SAFE_MUL` without requiring an enormous binary.

{function, get_binary, 2, 2}.
  {label,1}.
    {func_info,{atom,bs_match_field_size},{atom,get_binary},2}.
  {label,2}.
    {test,bs_start_match3,{f,3},2,[{x,1}],{x,1}}.
    {test,bs_get_binary2,
          {f,3},
          2,
          [{x,1},{x,0},64,{field_flags,[unsigned,big]}],
          {x,2}}.
    {move,{atom,matched},{x,0}}.
    return.
  {label,3}.
    {move,{atom,failed},{x,0}}.
    return.

{function, get_integer, 2, 5}.
  {label,4}.
    {func_info,{atom,bs_match_field_size},{atom,get_integer},2}.
  {label,5}.
    {test,bs_start_match3,{f,6},2,[{x,1}],{x,1}}.
    {test,bs_get_integer2,
          {f,6},
          2,
          [{x,1},{x,0},64,{field_flags,[unsigned,big]}],
          {x,2}}.
    {move,{atom,matched},{x,0}}.
    return.
  {label,6}.
    {move,{atom,failed},{x,0}}.
    return.

{function, get_float, 2, 8}.
  {label,7}.
    {func_info,{atom,bs_match_field_size},{atom,get_float},2}.
  {label,8}.
    {test,bs_start_match3,{f,9},2,[{x,1}],{x,1}}.
    {test,bs_get_float2,
          {f,9},
          2,
          [{x,1},{x,0},64,{field_flags,[unsigned,big]}],
          {x,2}}.
    {move,{atom,matched},{x,0}}.
    return.
  {label,9}.
    {move,{atom,failed},{x,0}}.
    return.

{function, skip, 2, 11}.
  {label,10}.
    {func_info,{atom,bs_match_field_size},{atom,skip},2}.
  {label,11}.
    {test,bs_start_match3,{f,12},2,[{x,1}],{x,1}}.
    {test,bs_skip_bits2,
          {f,12},
          [{x,1},{x,0},64,{field_flags,[unsigned,big]}]}.
    {move,{atom,matched},{x,0}}.
    return.
  {label,12}.
    {move,{atom,failed},{x,0}}.
    return.
