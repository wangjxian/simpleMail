#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    Implicit,
    StartTls,
}

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
}

#[derive(Debug)]
pub struct Folder {
    pub id: String,
    pub name: String,
}

#[derive(Debug)]
pub struct Header {
    pub id: String,
    pub message_id: String,
    pub subject: String,
    pub from: String,
    pub date: String,
}

#[derive(Debug)]
pub struct SentReceipt {
    pub message_id: String,
    pub copies: u32,
}

pub const HEADER_LIMIT: u32 = 50;

pub mod cache;
pub mod compose;
pub mod drafts;
pub mod outbox;
pub mod provider;
pub mod push;
pub mod queue;
mod search;
pub mod snooze;
pub mod store;
pub mod sync;

#[cfg(test)]
mod m23_tests;
