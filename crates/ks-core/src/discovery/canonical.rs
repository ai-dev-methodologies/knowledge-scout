//! The identity of a candidate: its canonical URL and the id derived from it.
//!
//! The canonical URL is exactly the card_key a card of the same URL gets (`card::card_key_of`), so a candidate's id
//! is the id of the card it becomes: deduplication against existing cards is a set lookup.
use crate::card::card_id;
use crate::normalize::normalize_url;

/// Contract v1: lowercase host, no query, no fragment, no trailing slash; a custom domain (a Medium publication on
/// its own host, say) stays as it is. `None` for anything that is not an http(s) URL.
pub fn canonical_url(raw: &str) -> Option<String> {
    normalize_url(raw)
}

/// `sha256(canonical_url)[:16]`.
pub fn candidate_id(canonical: &str) -> String {
    card_id(canonical)
}
