//! Learned pairs: what the user chose on a heard span, kept for every later
//! session.
//!
//! When the user picks a term for a span the engine got wrong, or types one
//! (the correction card), the span and the term are an **accepted** pair:
//! next time that span is heard, the term is an exact match, checked before
//! any fuzzy lookup. Accepting a fix whose text isn't the term alone or its
//! plural makes no pair, since the term would write something else the next
//! time (Review decides this). When the user keeps what was heard instead,
//! the span and each term offered for it are a **rejected** pair: that term
//! is never offered for that span again.
//!
//! Pairs hold across the library, not one session: they're the user's own
//! vocabulary. A pair is never changed or deleted; a later choice on the
//! same span and term is a new row, and the newest decides. So a term the
//! user rejected and later typed in by hand is accepted from then on, and
//! one accepted and later rejected is offered no more.
//!
//! Spans and terms are matched by [`match_key`], which drops case,
//! punctuation and spacing and composes accents, so "Endside," and
//! "endside" are one span, and so are "naïve" with a combining diaeresis
//! and with the letter "ï". The lookup and the clean-up job ask
//! [`Learned::allows`] before offering a term for a span; nothing else
//! needs to know the rule.

use std::collections::BTreeMap;

use nota_core::{SessionId, WallTime};
use rusqlite::{Connection, TransactionBehavior, params};
use unicode_normalization::UnicodeNormalization as _;

use crate::{Store, StoreError, parse_session, session_key};

/// What the user chose for a heard span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    /// The term is what was meant.
    Accepted,
    /// The term isn't what was meant: never offer it for the span again.
    Rejected,
}

impl Verdict {
    /// The verdict as stored.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }

    /// The verdict stored as `text`.
    fn parse(text: &str) -> Result<Self, StoreError> {
        match text {
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            other => Err(StoreError::Corrupt(format!("unknown verdict {other:?}"))),
        }
    }
}

/// The form spans and terms are matched in: lower case, typographic
/// apostrophes made plain ones, and every run of characters other than
/// letters, digits and apostrophes made one space, with none at either
/// end. "GLP-1" and "glp 1" match; so do "Endside," and "endside", and
/// "Crohn’s" and "crohn's". Text with no letter or digit has an empty key.
/// Accents match however they were composed: the text is put in Unicode's
/// composed form (NFC) first, so "naïve" written with a combining
/// diaeresis and with the single letter "ï" have one key.
///
/// Keys are worked out again whenever pairs are read, so a change to them
/// applies to pairs already stored.
#[must_use]
pub fn match_key(text: &str) -> String {
    // Lower case first, then composed: some capitals lower to a letter and
    // a mark ("İ" to "i" and a combining dot), and splitting after both
    // keeps a key the same when it's keyed again.
    text.to_lowercase()
        .nfc()
        .collect::<String>()
        .replace(['\u{2018}', '\u{2019}', '\u{02BC}'], "'")
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        // A word of apostrophes alone isn't a word.
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One choice the user made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedPair {
    /// The span as it was heard.
    pub heard: String,
    /// The term chosen for it, or rejected.
    pub term: String,
    /// Which.
    pub verdict: Verdict,
    /// The session it was made in.
    pub session: SessionId,
    /// When.
    pub at: WallTime,
}

/// Every pair the user has made, and what holds for each span and term.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Learned {
    /// Every pair, oldest first.
    history: Vec<LearnedPair>,
    /// For each span and term (as [`match_key`]s), the newest verdict and
    /// the term as last written.
    newest: BTreeMap<(String, String), (Verdict, String)>,
}

impl Learned {
    /// The pairs in `history`, oldest first.
    fn new(history: Vec<LearnedPair>) -> Self {
        let mut newest = BTreeMap::new();
        for pair in &history {
            newest.insert(
                (match_key(&pair.heard), match_key(&pair.term)),
                (pair.verdict, pair.term.clone()),
            );
        }
        Self { history, newest }
    }

    /// Every pair the user has made, oldest first.
    #[must_use]
    pub fn history(&self) -> &[LearnedPair] {
        &self.history
    }

    /// Whether `term` may be offered for the span `heard`: false if the
    /// newest choice on them rejected it.
    #[must_use]
    pub fn allows(&self, heard: &str, term: &str) -> bool {
        !matches!(
            self.newest.get(&(match_key(heard), match_key(term))),
            Some((Verdict::Rejected, _))
        )
    }

    /// The terms accepted for the span `heard`, as last written, in order
    /// of their keys: the exact matches the lookup checks first.
    #[must_use]
    pub fn accepted_for(&self, heard: &str) -> Vec<&str> {
        let heard = match_key(heard);
        self.newest
            .range((heard.clone(), String::new())..)
            .take_while(|((h, _), _)| *h == heard)
            .filter(|(_, (verdict, _))| *verdict == Verdict::Accepted)
            .map(|(_, (_, term))| term.as_str())
            .collect()
    }

    /// Every span and the term accepted for it, as [`match_key`] of the
    /// span and the term as last written, in order: what the lookup turns
    /// into exact matches.
    #[must_use]
    pub fn accepted(&self) -> Vec<(&str, &str)> {
        self.newest
            .iter()
            .filter(|(_, (verdict, _))| *verdict == Verdict::Accepted)
            .map(|((heard, _), (_, term))| (heard.as_str(), term.as_str()))
            .collect()
    }
}

/// Stores the pair `heard` and `term`, with `verdict`, made in session
/// `key` at `at`, inside the caller's transaction. The caller checks that
/// the session exists first, to report a missing one as
/// [`StoreError::NoSession`].
///
/// # Errors
///
/// [`StoreError::NoText`] if the span or the term has no letters or
/// digits, and [`StoreError::Sqlite`] for any SQLite failure, including a
/// session that isn't in the library.
pub(crate) fn insert_pair(
    conn: &Connection,
    key: i64,
    heard: &str,
    term: &str,
    verdict: Verdict,
    at: WallTime,
) -> Result<(), StoreError> {
    let (heard_key, term_key) = (match_key(heard), match_key(term));
    if heard_key.is_empty() || term_key.is_empty() {
        return Err(StoreError::NoText);
    }
    conn.execute(
        "INSERT INTO learned_pair (session_id, heard, heard_key, term, term_key, verdict, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            key,
            heard,
            heard_key,
            term,
            term_key,
            verdict.as_str(),
            at.unix_seconds()
        ],
    )?;
    Ok(())
}

impl Store {
    /// Records that in `session`, at `at`, the user gave `verdict` on
    /// `term` for the span `heard`. Committed before it returns.
    ///
    /// # Errors
    ///
    /// [`StoreError::NoText`] if the span or the term has no letters or
    /// digits, [`StoreError::NoSession`] if the session isn't in the
    /// library, [`StoreError::OutOfRange`] if its number doesn't fit
    /// SQLite's integer, and [`StoreError::Sqlite`] for any SQLite failure.
    pub fn learn(
        &mut self,
        session: SessionId,
        heard: &str,
        term: &str,
        verdict: Verdict,
        at: WallTime,
    ) -> Result<(), StoreError> {
        let key = session_key(session)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !crate::segments::session_exists(&tx, key)? {
            return Err(StoreError::NoSession(session));
        }
        insert_pair(&tx, key, heard, term, verdict, at)?;
        tx.commit()?;
        Ok(())
    }

    /// Every learned pair in the library, and what holds for each span and
    /// term.
    ///
    /// # Errors
    ///
    /// [`StoreError::Corrupt`] if a row doesn't parse, and
    /// [`StoreError::Sqlite`] for any SQLite failure.
    pub fn learned(&self) -> Result<Learned, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT heard, term, verdict, session_id, at FROM learned_pair ORDER BY id")?;
        let raws = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let history = raws
            .into_iter()
            .map(|(heard, term, verdict, session, at)| {
                Ok(LearnedPair {
                    heard,
                    term,
                    verdict: Verdict::parse(&verdict)?,
                    session: parse_session(session)?,
                    at: WallTime::from_unix_seconds(at)
                        .ok_or_else(|| StoreError::Corrupt(format!("learned at {at}")))?,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        Ok(Learned::new(history))
    }
}

#[cfg(test)]
mod tests;
