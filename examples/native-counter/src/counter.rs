//! Counter protocol and typed gen server implementation.

use dreamvm::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
pub struct Increment {
    pub by: u64,
}

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
pub struct Add {
    pub by: u64,
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(CurrentCount)]
pub struct Get;

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
pub struct CurrentCount {
    pub value: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
pub struct Count {
    pub value: u64,
}

pub struct Counter {
    pub value: u64,
}

impl TypedGenServer for Counter {
    type Calls = calls![Increment, Get];
    type Cast = Add;
    type Info = NoMessage;

    fn handle_cast(&mut self, message: Add, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        self.value += message.by;
        TypedAction::Continue
    }
}

impl HandleCall<Increment> for Counter {
    fn handle_call(
        &mut self,
        request: Increment,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Count, Self> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}

impl HandleCall<Get> for Counter {
    fn handle_call(
        &mut self,
        _request: Get,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CurrentCount, Self> {
        TypedCallReply::Reply(CurrentCount { value: self.value })
    }
}
