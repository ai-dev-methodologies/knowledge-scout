//! Discovery: deciding which new articles are worth collecting, and where to look for them.
//!
//! One directory holds the whole state (interface contract v1, see `store`): the human-approved `topics.yaml` and
//! `discovery.yaml`, and append-only JSONL tables that ks writes (`channels`, `candidates`, `decisions`, `queue`) or
//! reads (`fetch-events`, written by the collector). Every poll cycle runs the same steps:
//!
//! 1. **plan** (`schedule`): give each channel a value `V_c` and choose channels until the day's discovery page
//!    budget is spent;
//! 2. **poll** (`provider`): read each chosen list down to the marker left by the previous poll;
//! 3. **select** (`filter`, `score`, `select`): hard filters, then `S = R·F·N·P`, then three bands: auto-accept,
//!    auto-reject, or human review;
//! 4. **queue**: accepted candidates wait for the collector, highest `π = w_t·S` first.
//!
//! People answer only the review band and a few audit samples, through a numbered digest (`digest`); their answers
//! calibrate `τ_hi` (`calibrate`). No step needs an LLM, and every number is computed from the files, so a cycle can be
//! replayed and checked.

pub mod apisearch;
pub mod calibrate;
pub mod canonical;
pub mod clock;
pub mod config;
pub mod cycle;
pub mod digest;
pub mod filter;
pub mod novelty;
pub mod provider;
pub mod schedule;
pub mod score;
pub mod select;
pub mod stats;
pub mod store;
