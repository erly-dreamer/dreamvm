{module, comparison_bif_sites}.

{exports, [{bif_lt,2},{gc_bif_lt,2},{call_ext_lt,2},{bif_gt,2},{gc_bif_gt,2},{call_ext_gt,2},{bif_le,2},{gc_bif_le,2},{call_ext_le,2},{bif_ge,2},{gc_bif_ge,2},{call_ext_ge,2},{lt_guard,2},{ge_guard,2},{literal_right_lt_guard,1},{literal_left_lt_guard,1},{gc_bif_ne,2},{call_ext_ne,2},{equivalent_guard,2},{equivalent_ne_guard,2},{literal_right_equivalent_guard,1},{literal_left_equivalent_guard,1},{literal_right_equivalent_ne_guard,1},{literal_left_equivalent_ne_guard,1},{bif_eq,2},{gc_bif_eq,2},{call_ext_eq,2},{bif_ne,2},{exact_guard,2},{bif_exact_eq,2},{gc_bif_exact_eq,2},{call_ext_exact_eq,2},{bif_exact_ne,2},{gc_bif_exact_ne,2},{call_ext_exact_ne,2},{exact_ne_guard,2},{literal_right_exact_guard,1},{literal_left_exact_guard,1}]}.

{attributes, []}.

{labels, 91}.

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

%% Equality and inequality complete through their immutable lexical reader.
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

%% Keep compound literals at real guard operand sites; source expressions
%% can otherwise fold the comparison or move the literal into a register.

{function, literal_right_exact_guard, 1, 28}.
  {label,27}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_right_exact_guard},1}.
  {label,28}.
    {test,is_eq_exact,{f,29},[{x,0},{literal,{literal_marker,#{0=>#{inner=>0},1=>#{inner=>1},2=>#{inner=>2},3=>#{inner=>3},4=>#{inner=>4},5=>#{inner=>5},6=>#{inner=>6},7=>#{inner=>7},8=>#{inner=>8},9=>#{inner=>9},10=>#{inner=>10},11=>#{inner=>11},12=>#{inner=>12},13=>#{inner=>13},14=>#{inner=>14},15=>#{inner=>15},16=>#{inner=>16},17=>#{inner=>17},18=>#{inner=>18},19=>#{inner=>19},20=>#{inner=>20},21=>#{inner=>21},22=>#{inner=>22},23=>#{inner=>23},24=>#{inner=>24},25=>#{inner=>25},26=>#{inner=>26},27=>#{inner=>27},28=>#{inner=>28},29=>#{inner=>29},30=>#{inner=>30},31=>#{inner=>31},32=>#{inner=>32},33=>#{inner=>33},34=>#{inner=>34},35=>#{inner=>35},36=>#{inner=>36},37=>#{inner=>37},38=>#{inner=>38},39=>#{inner=>39}}}}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,29}.
    {move,{atom,false},{x,0}}.
    return.

{function, literal_left_exact_guard, 1, 31}.
  {label,30}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_left_exact_guard},1}.
  {label,31}.
    {test,is_eq_exact,{f,32},[{literal,{literal_marker,#{0=>#{inner=>0},1=>#{inner=>1},2=>#{inner=>2},3=>#{inner=>3},4=>#{inner=>4},5=>#{inner=>5},6=>#{inner=>6},7=>#{inner=>7},8=>#{inner=>8},9=>#{inner=>9},10=>#{inner=>10},11=>#{inner=>11},12=>#{inner=>12},13=>#{inner=>13},14=>#{inner=>14},15=>#{inner=>15},16=>#{inner=>16},17=>#{inner=>17},18=>#{inner=>18},19=>#{inner=>19},20=>#{inner=>20},21=>#{inner=>21},22=>#{inner=>22},23=>#{inner=>23},24=>#{inner=>24},25=>#{inner=>25},26=>#{inner=>26},27=>#{inner=>27},28=>#{inner=>28},29=>#{inner=>29},30=>#{inner=>30},31=>#{inner=>31},32=>#{inner=>32},33=>#{inner=>33},34=>#{inner=>34},35=>#{inner=>35},36=>#{inner=>36},37=>#{inner=>37},38=>#{inner=>38},39=>#{inner=>39}}}},{x,0}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,32}.
    {move,{atom,false},{x,0}}.
    return.

{function, gc_bif_ne, 2, 34}.
  {label,33}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_ne},2}.
  {label,34}.
    {gc_bif,'/=',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_ne, 2, 36}.
  {label,35}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_ne},2}.
  {label,36}.
    {call_ext_only,2,{extfunc,erlang,'/=',2}}.

{function, equivalent_guard, 2, 38}.
  {label,37}.
    {func_info,{atom,comparison_bif_sites},{atom,equivalent_guard},2}.
  {label,38}.
    {test,is_eq, {f,39},[{x,0},{x,1}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,39}.
    {move,{atom,false},{x,0}}.
    return.

{function, equivalent_ne_guard, 2, 41}.
  {label,40}.
    {func_info,{atom,comparison_bif_sites},{atom,equivalent_ne_guard},2}.
  {label,41}.
    {test,is_ne, {f,42},[{x,0},{x,1}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,42}.
    {move,{atom,false},{x,0}}.
    return.

{function, literal_right_equivalent_guard, 1, 44}.
  {label,43}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_right_equivalent_guard},1}.
  {label,44}.
    {test,is_eq, {f,45},[{x,0},{literal,{literal_marker,#{0=>#{inner=>0},1=>#{inner=>1},2=>#{inner=>2},3=>#{inner=>3},4=>#{inner=>4},5=>#{inner=>5},6=>#{inner=>6},7=>#{inner=>7},8=>#{inner=>8},9=>#{inner=>9},10=>#{inner=>10},11=>#{inner=>11},12=>#{inner=>12},13=>#{inner=>13},14=>#{inner=>14},15=>#{inner=>15},16=>#{inner=>16},17=>#{inner=>17},18=>#{inner=>18},19=>#{inner=>19},20=>#{inner=>20},21=>#{inner=>21},22=>#{inner=>22},23=>#{inner=>23},24=>#{inner=>24},25=>#{inner=>25},26=>#{inner=>26},27=>#{inner=>27},28=>#{inner=>28},29=>#{inner=>29},30=>#{inner=>30},31=>#{inner=>31},32=>#{inner=>32},33=>#{inner=>33},34=>#{inner=>34},35=>#{inner=>35},36=>#{inner=>36},37=>#{inner=>37},38=>#{inner=>38},39=>#{inner=>39}}}}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,45}.
    {move,{atom,false},{x,0}}.
    return.

{function, literal_left_equivalent_guard, 1, 47}.
  {label,46}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_left_equivalent_guard},1}.
  {label,47}.
    {test,is_eq, {f,48},[{literal,{literal_marker,#{0=>#{inner=>0},1=>#{inner=>1},2=>#{inner=>2},3=>#{inner=>3},4=>#{inner=>4},5=>#{inner=>5},6=>#{inner=>6},7=>#{inner=>7},8=>#{inner=>8},9=>#{inner=>9},10=>#{inner=>10},11=>#{inner=>11},12=>#{inner=>12},13=>#{inner=>13},14=>#{inner=>14},15=>#{inner=>15},16=>#{inner=>16},17=>#{inner=>17},18=>#{inner=>18},19=>#{inner=>19},20=>#{inner=>20},21=>#{inner=>21},22=>#{inner=>22},23=>#{inner=>23},24=>#{inner=>24},25=>#{inner=>25},26=>#{inner=>26},27=>#{inner=>27},28=>#{inner=>28},29=>#{inner=>29},30=>#{inner=>30},31=>#{inner=>31},32=>#{inner=>32},33=>#{inner=>33},34=>#{inner=>34},35=>#{inner=>35},36=>#{inner=>36},37=>#{inner=>37},38=>#{inner=>38},39=>#{inner=>39}}}},{x,0}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,48}.
    {move,{atom,false},{x,0}}.
    return.

{function, literal_right_equivalent_ne_guard, 1, 50}.
  {label,49}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_right_equivalent_ne_guard},1}.
  {label,50}.
    {test,is_ne, {f,51},[{x,0},{literal,{literal_marker,#{0=>#{inner=>0},1=>#{inner=>1},2=>#{inner=>2},3=>#{inner=>3},4=>#{inner=>4},5=>#{inner=>5},6=>#{inner=>6},7=>#{inner=>7},8=>#{inner=>8},9=>#{inner=>9},10=>#{inner=>10},11=>#{inner=>11},12=>#{inner=>12},13=>#{inner=>13},14=>#{inner=>14},15=>#{inner=>15},16=>#{inner=>16},17=>#{inner=>17},18=>#{inner=>18},19=>#{inner=>19},20=>#{inner=>20},21=>#{inner=>21},22=>#{inner=>22},23=>#{inner=>23},24=>#{inner=>24},25=>#{inner=>25},26=>#{inner=>26},27=>#{inner=>27},28=>#{inner=>28},29=>#{inner=>29},30=>#{inner=>30},31=>#{inner=>31},32=>#{inner=>32},33=>#{inner=>33},34=>#{inner=>34},35=>#{inner=>35},36=>#{inner=>36},37=>#{inner=>37},38=>#{inner=>38},39=>#{inner=>39}}}}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,51}.
    {move,{atom,false},{x,0}}.
    return.

{function, literal_left_equivalent_ne_guard, 1, 53}.
  {label,52}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_left_equivalent_ne_guard},1}.
  {label,53}.
    {test,is_ne, {f,54},[{literal,{literal_marker,#{0=>#{inner=>0},1=>#{inner=>1},2=>#{inner=>2},3=>#{inner=>3},4=>#{inner=>4},5=>#{inner=>5},6=>#{inner=>6},7=>#{inner=>7},8=>#{inner=>8},9=>#{inner=>9},10=>#{inner=>10},11=>#{inner=>11},12=>#{inner=>12},13=>#{inner=>13},14=>#{inner=>14},15=>#{inner=>15},16=>#{inner=>16},17=>#{inner=>17},18=>#{inner=>18},19=>#{inner=>19},20=>#{inner=>20},21=>#{inner=>21},22=>#{inner=>22},23=>#{inner=>23},24=>#{inner=>24},25=>#{inner=>25},26=>#{inner=>26},27=>#{inner=>27},28=>#{inner=>28},29=>#{inner=>29},30=>#{inner=>30},31=>#{inner=>31},32=>#{inner=>32},33=>#{inner=>33},34=>#{inner=>34},35=>#{inner=>35},36=>#{inner=>36},37=>#{inner=>37},38=>#{inner=>38},39=>#{inner=>39}}}},{x,0}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,54}.
    {move,{atom,false},{x,0}}.
    return.

%% Synchronous arithmetic order at each legal dispatch and guard site.

{function, bif_lt, 2, 56}.
  {label,55}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_lt},2}.
  {label,56}.
    {bif,'<',{f,0},[{x,0},{x,1}],{x,0}}.
    return.

{function, gc_bif_lt, 2, 58}.
  {label,57}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_lt},2}.
  {label,58}.
    {gc_bif,'<',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_lt, 2, 60}.
  {label,59}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_lt},2}.
  {label,60}.
    {call_ext_only,2,{extfunc,erlang,'<',2}}.

{function, bif_gt, 2, 62}.
  {label,61}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_gt},2}.
  {label,62}.
    {bif,'>',{f,0},[{x,0},{x,1}],{x,0}}.
    return.

{function, gc_bif_gt, 2, 64}.
  {label,63}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_gt},2}.
  {label,64}.
    {gc_bif,'>',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_gt, 2, 66}.
  {label,65}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_gt},2}.
  {label,66}.
    {call_ext_only,2,{extfunc,erlang,'>',2}}.

{function, bif_le, 2, 68}.
  {label,67}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_le},2}.
  {label,68}.
    {bif,'=<',{f,0},[{x,0},{x,1}],{x,0}}.
    return.

{function, gc_bif_le, 2, 70}.
  {label,69}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_le},2}.
  {label,70}.
    {gc_bif,'=<',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_le, 2, 72}.
  {label,71}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_le},2}.
  {label,72}.
    {call_ext_only,2,{extfunc,erlang,'=<',2}}.

{function, bif_ge, 2, 74}.
  {label,73}.
    {func_info,{atom,comparison_bif_sites},{atom,bif_ge},2}.
  {label,74}.
    {bif,'>=',{f,0},[{x,0},{x,1}],{x,0}}.
    return.

{function, gc_bif_ge, 2, 76}.
  {label,75}.
    {func_info,{atom,comparison_bif_sites},{atom,gc_bif_ge},2}.
  {label,76}.
    {gc_bif,'>=',{f,0},2,[{x,0},{x,1}],{x,0}}.
    return.

{function, call_ext_ge, 2, 78}.
  {label,77}.
    {func_info,{atom,comparison_bif_sites},{atom,call_ext_ge},2}.
  {label,78}.
    {call_ext_only,2,{extfunc,erlang,'>=',2}}.

{function, lt_guard, 2, 80}.
  {label,79}.
    {func_info,{atom,comparison_bif_sites},{atom,lt_guard},2}.
  {label,80}.
    {test,is_lt,{f,81},[{x,0},{x,1}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,81}.
    {move,{atom,false},{x,0}}.
    return.

{function, ge_guard, 2, 83}.
  {label,82}.
    {func_info,{atom,comparison_bif_sites},{atom,ge_guard},2}.
  {label,83}.
    {test,is_ge,{f,84},[{x,0},{x,1}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,84}.
    {move,{atom,false},{x,0}}.
    return.

{function, literal_right_lt_guard, 1, 86}.
  {label,85}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_right_lt_guard},1}.
  {label,86}.
    {test,is_lt,{f,87},[{x,0},{literal,{1.0,[2.0]}}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,87}.
    {move,{atom,false},{x,0}}.
    return.

{function, literal_left_lt_guard, 1, 89}.
  {label,88}.
    {func_info,{atom,comparison_bif_sites},{atom,literal_left_lt_guard},1}.
  {label,89}.
    {test,is_lt,{f,90},[{literal,{1.0,[2.0]}},{x,0}]}.
    {move,{atom,true},{x,0}}.
    return.
  {label,90}.
    {move,{atom,false},{x,0}}.
    return.
