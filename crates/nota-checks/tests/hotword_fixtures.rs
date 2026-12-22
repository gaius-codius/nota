//! The hotword diff against the research bench: on every chunk of the three
//! hotword runs (`hw15`, `hw20`, `hw30`, boost 1.5, 2.0 and 3.0), the diff
//! keeps exactly the differences `propose.py` kept, but for
//! [`PLURALS_LOST`], and applying them gives its text.
//!
//! The fixture (`hotword_diff.json`) holds whole chunks of the bench's
//! transcripts, so it stays in the local bench and this test is ignored
//! here; `scripts/bench-fixtures.sh` runs it. The rule's own tests, on
//! invented chunks, are in `src/hotword_diff/`.

// Test code throughout: clippy allows unwraps and panics in it.
#![cfg(test)]

use std::path::PathBuf;

use nota_checks::{HotwordCandidate, HotwordList, hotword_candidates};
use serde_json::Value;

/// The local bench fixtures' folder: `NOTA_BENCH_FIXTURES`, which
/// `scripts/bench-fixtures.sh` sets.
fn bench_fixtures() -> PathBuf {
    std::env::var_os("NOTA_BENCH_FIXTURES")
        .map(PathBuf::from)
        .expect(
            "NOTA_BENCH_FIXTURES names the exported bench fixtures; run scripts/bench-fixtures.sh",
        )
}

/// The differences `propose.py` kept that nota drops, since the heard words
/// hold the term's plural already and the fix would lose it (rule 6 of
/// `src/hotword_diff.rs`): heard and proposed.
const PLURALS_LOST: &[(&str, &str)] = &[("differentials the positive", "differential")];

/// The text of `field` in `value`.
fn text<'v>(value: &'v Value, field: &str) -> &'v str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("no {field} in {value}"))
}

/// The greedy words with each candidate's heard words replaced by its
/// boosted ones, as `propose.py` applied them.
fn applied(heard: &[&str], candidates: &[HotwordCandidate]) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut at = 0;
    for c in candidates {
        out.extend(&heard[at..c.heard.start]);
        out.extend(c.replacement.split_whitespace());
        at = c.heard.end;
    }
    out.extend(&heard[at..]);
    out.join(" ")
}

/// What one run's chunks keep, as `heard -> proposed` lines, from the
/// fixture without [`PLURALS_LOST`] (`want`) and from the diff (`got`), and
/// the chunks whose applied text isn't `propose.py`'s, with the heard words
/// put back where a difference is left out.
fn compare(chunks: &[Value], list: &HotwordList) -> (Vec<String>, Vec<String>, Vec<String>) {
    let (mut want, mut got, mut texts) = (Vec::new(), Vec::new(), Vec::new());
    for chunk in chunks {
        let heard: Vec<&str> = text(chunk, "greedy").split_whitespace().collect();
        let boosted: Vec<&str> = text(chunk, "biased").split_whitespace().collect();
        let found = hotword_candidates(&heard, &boosted, list).unwrap();
        let mut result = text(chunk, "result").to_owned();
        for d in chunk["diffs"].as_array().unwrap() {
            if !d["kept"].as_bool().unwrap() {
                continue;
            }
            let (heard, proposed) = (text(d, "heard"), text(d, "proposed"));
            if PLURALS_LOST.contains(&(heard, proposed)) {
                // Said once, so there's one place to put the words back.
                assert_eq!(result.matches(proposed).count(), 1, "{proposed}"); // check-bound
                result = result.replacen(proposed, heard, 1);
            } else {
                want.push(format!("{heard} -> {proposed}"));
            }
        }
        got.extend(
            found
                .iter()
                .map(|c| format!("{} -> {}", c.heard_text, c.replacement)),
        );
        if applied(&heard, &found) != result {
            texts.push(format!("chunk {} of {}", chunk["chunk"], chunk["excerpt"]));
        }
    }
    (want, got, texts)
}

/// Every hotword run keeps the bench's differences and gives its text, but
/// for [`PLURALS_LOST`]. The diff's C1 keeps digits where `propose.py`'s
/// ratio dropped them; no bench decision changes for that.
#[test]
#[ignore = "needs the local bench fixtures"]
fn every_hotword_run_keeps_what_propose_kept() {
    let raw = std::fs::read_to_string(bench_fixtures().join("hotword_diff.json")).unwrap();
    let fixture: Value = serde_json::from_str(&raw).unwrap();
    // The fixture lists the glossary's listed words; as terms, each lists
    // itself, which is the rule `propose.py` ran.
    let words: Vec<&str> = fixture["glossary_words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap())
        .collect();
    let list = HotwordList::new(words.iter().copied());
    let mut kept = Vec::new();
    for run in ["hw15", "hw20", "hw30"] {
        let chunks = fixture["runs"][run].as_array().unwrap();
        // Three excerpts of twenty 30 s chunks each.
        assert_eq!(chunks.len(), 60, "{run}"); // check-bound
        let (want, got, texts) = compare(chunks, &list);
        assert_eq!(got, want, "{run}");
        assert_eq!(texts, Vec::<String>::new(), "{run}");
        kept.push(got.len());
    }
    // propose.py's counts: 13, 16 and 23 kept (hw30's 23 are the issue's
    // "14 of 21 terms", scored by score_a.py on the applied text), less the
    // plural hw20 lost.
    assert_eq!(kept, [13, 15, 23]); // check-bound
}
