pub mod account;
pub mod gmail;

pub mod imap;
mod metadata;
pub mod profiles;

pub mod smtp;
pub mod transport;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;
