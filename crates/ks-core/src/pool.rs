//! The card pool `ks` serves: every `*.md` file under `<data>/cards`, checked with the `ks card validate` rules, one
//! card per id.
//!
//! `ks card validate`, `ks index rebuild`, the file backend and `ks_get` all read cards through this module, so they
//! agree on which files are served:
//!
//! * a file that cannot be read, cannot be parsed, or breaks an L1 rule or the location rule (`<topic>/<id>.md`) is
//!   excluded and reported with its path and the rules it breaks. One bad file never stops the others from loading;
//! * when two valid files carry the same card id (the same source filed under two topics), the first in sorted path
//!   order wins and the other is reported as a duplicate. `find_card` applies the same rule, so `ks_get` returns the
//!   card that search ranked.
use crate::card::Card;
use crate::collect::md_paths;
use crate::validate::validate_card;
use crate::Result;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Why a card file is not served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExcludedKind {
    /// The file could not be read (permissions, invalid UTF-8, removed while reading).
    Unreadable,
    /// The file is not a card (`Card::parse` refused it).
    Unparsable,
    /// The card breaks an L1 rule, its id is not sha256(card_key), or it is not at `<topic>/<id>.md`.
    Invalid,
    /// A valid card whose id an earlier file (in sorted path order) already holds.
    Duplicate,
}

/// One excluded card file, as reported by `ks card validate` and `ks index rebuild`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Excluded {
    pub path: PathBuf,
    pub kind: ExcludedKind,
    /// The rules the file breaks, one message each (the `ks card validate` wording).
    pub errors: Vec<String>,
}

/// The result of reading a card directory.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pool {
    /// The served cards, in sorted path order, at most one per id.
    pub cards: Vec<Card>,
    /// The file each card in `cards` was read from (same order).
    pub paths: Vec<PathBuf>,
    /// The files that are not served, in sorted path order.
    pub excluded: Vec<Excluded>,
}

impl Pool {
    /// Number of `*.md` files that were looked at.
    pub fn files(&self) -> usize {
        self.cards.len() + self.excluded.len()
    }
}

/// A card is at exactly `<cards>/<topic>/<id>.md`, where `ks card import` writes it. (`ks_get` finds a card by its file
/// name, so the file name must be the id.)
pub fn location_errors(cards: &Path, path: &Path, card: &Card) -> Vec<String> {
    let mut errs = vec![];
    let want = format!("{}.md", card.id);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if name != want {
        errs.push(format!("path: the file is named {name} but the card id is {} (expected {want})", card.id));
    }
    let rel: Vec<String> = path.strip_prefix(cards).unwrap_or(path).iter().map(|c| c.to_string_lossy().into_owned()).collect();
    let at = rel.join("/");
    match card.topic.as_deref() {
        Some(t) if rel.len() == 2 && rel[0] == t => {}
        Some(t) => errs.push(format!("path: the card is at {at} under the cards directory but its topic is {t} (expected {t}/{want})")),
        None => errs.push(format!("path: the card has no topic, so it belongs in no topic directory (it is at {at})")),
    }
    errs
}

/// Read and check one card file: the card and the file's text when it may be served, else why not.
/// Duplicates are a property of the whole directory and are decided by `load_pool` and `find_card`.
pub fn check_file(cards: &Path, path: &Path) -> std::result::Result<(Card, String), Excluded> {
    let excluded = |kind, errors| Excluded { path: path.to_path_buf(), kind, errors };
    let md = std::fs::read_to_string(path).map_err(|e| excluded(ExcludedKind::Unreadable, vec![e.to_string()]))?;
    let card = Card::parse(&md).map_err(|e| excluded(ExcludedKind::Unparsable, vec![e.to_string()]))?;
    let mut errs = validate_card(&card);
    errs.extend(location_errors(cards, path, &card));
    if errs.is_empty() {
        Ok((card, md))
    } else {
        Err(excluded(ExcludedKind::Invalid, errs))
    }
}

fn duplicate(path: &Path, id: &str, winner: &Path) -> Excluded {
    Excluded {
        path: path.to_path_buf(),
        kind: ExcludedKind::Duplicate,
        errors: vec![format!("id: {id} is also the id of {}, which comes first in path order and is the one served", winner.display())],
    }
}

/// Every card file under `cards`, checked (see the module docs). Fails only when the directory itself cannot be listed.
pub fn load_pool(cards: &Path) -> Result<Pool> {
    let mut pool = Pool::default();
    let mut winner: HashMap<String, usize> = HashMap::new();
    for path in md_paths(cards)? {
        match check_file(cards, &path) {
            Ok((card, _)) => match winner.get(&card.id) {
                Some(&i) => pool.excluded.push(duplicate(&path, &card.id, &pool.paths[i])),
                None => {
                    winner.insert(card.id.clone(), pool.cards.len());
                    pool.cards.push(card);
                    pool.paths.push(path);
                }
            },
            Err(e) => pool.excluded.push(e),
        }
    }
    Ok(pool)
}

/// The long summary of a card: `<data>/long/<first 2 characters of the id>/<id>.md`, front matter (`schema: long-v1`, `id`,
/// `source_sha256`) then Markdown. `None` when there is no file, or when it was written from another version of the
/// article than the card (`source_sha256` differs from the card's `sha256`).
pub fn long_summary(data: &Path, card: &Card) -> Option<String> {
    if card.id.len() != 16 || !card.id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None; // the id becomes a path
    }
    let text = std::fs::read_to_string(data.join("long").join(&card.id[..2]).join(format!("{}.md", card.id))).ok()?;
    let (head, body) = text.strip_prefix("---\n")?.split_once("\n---\n")?;
    let of = head.lines().find_map(|l| l.strip_prefix("source_sha256: "));
    if card.sha256.is_some() && card.sha256.as_deref() != of {
        return None;
    }
    let body = body.trim();
    (!body.is_empty()).then(|| body.to_string())
}

/// The served card with this id and its file (path and text), by the same rule as `load_pool`: the first valid
/// `<id>.md` in sorted path order. `None` when no valid file holds the id. A valid card is always named `<id>.md`
/// (`location_errors`), so only files with that name are read.
pub fn find_card(cards: &Path, id: &str) -> Result<Option<(PathBuf, String, Card)>> {
    for path in md_paths(cards)?.into_iter().filter(|p| p.file_stem().is_some_and(|s| *s == *id)) {
        if let Ok((card, md)) = check_file(cards, &path) {
            return Ok(Some((path, md, card)));
        }
    }
    Ok(None)
}
