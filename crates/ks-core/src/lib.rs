//! knowledge-scout core: normalization, vocabulary, cards, validation, candidate collection.

pub mod auth;
pub mod card;
pub mod collect;
pub mod discovery;
pub mod eval;
pub mod fetch;
pub mod fusion;
pub mod index;
pub mod normalize;
pub mod passages;
pub mod period;
pub mod pool;
pub mod queue;
pub mod testkit;
pub mod validate;
pub mod vocab;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Msg(String),
}

impl Error {
    pub fn msg(s: impl Into<String>) -> Self {
        Error::Msg(s.into())
    }
}
