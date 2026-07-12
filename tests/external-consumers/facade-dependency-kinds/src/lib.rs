use sdk::prelude::*;

#[derive(Debug, Decode, Encode)]
pub struct LibraryMessage {
    pub sequence: u64,
}
