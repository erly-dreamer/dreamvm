%% Test support: run a test body with the application started, and stop the
%% application afterwards even when an assertion in the body fails, so the
%% next test always starts with a fresh scorer and an empty index.
-module(doc_search_test_ffi).
-export([with_app/1]).

with_app(Body) ->
    doc_search_ffi:start_app(),
    try
        Body()
    after
        _ = application:stop(doc_search)
    end.
