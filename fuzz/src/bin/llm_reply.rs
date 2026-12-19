//! Coverage-guided fuzz target for the decider's reply readers.
//!
//! Reads arbitrary bytes as llama-server's HTTP response, then its body as
//! the reply to a question about one to five candidates; the bytes alone as
//! such a reply; and the bytes as text, trimmed, as a CLI's bare answer
//! (what the CLI decider reads from `codex exec`). It asserts the readers'
//! contract on whatever they accept. A violated assertion panics, which AFL
//! records as a crash.

use nota_core::decide::{Answer, Decision};
use nota_llm::http::read_response;
use nota_llm::reply::{MAX_REPLY_LEN, parse, parse_answer};

/// Decisions read for `candidates` candidates: one per candidate, each a
/// yes or a no, each probability from 0 to 1.
fn check_decisions(decisions: &[Decision], candidates: usize) {
    assert_eq!(decisions.len(), candidates, "not one decision per candidate");
    for decision in decisions {
        assert!(matches!(decision.answer, Answer::Yes | Answer::No));
        if let Some(yes) = decision.yes {
            assert!((0.0..=1.0).contains(&yes.get()), "a probability of {}", yes.get());
        }
    }
}

/// The body read as a chat completion about `candidates` candidates.
fn check_reply(body: &[u8], candidates: usize) {
    if let Ok(decisions) = parse(body, candidates) {
        check_decisions(&decisions, candidates);
    }
}

/// The text read as a CLI's bare answer about `candidates` candidates. A
/// bare answer carries no token probabilities, so none is given.
fn check_answer(text: &str, candidates: usize) {
    if let Ok(decisions) = parse_answer(text, candidates) {
        check_decisions(&decisions, candidates);
        assert!(
            decisions.iter().all(|d| d.yes.is_none()),
            "a probability from a bare answer"
        );
    }
}

fn main() {
    afl::fuzz!(|data: &[u8]| {
        if let Ok(response) = read_response(&mut &data[..]) {
            assert!((100..=599).contains(&response.status), "status {}", response.status);
            assert!(response.body.len() <= MAX_REPLY_LEN, "a body over the limit");
            for candidates in 1..=5 {
                check_reply(&response.body, candidates);
            }
        }
        // The same bytes as a body alone, for inputs with no HTTP head.
        for candidates in 1..=5 {
            check_reply(data, candidates);
        }
        // And as a CLI's answer, trimmed as the CLI decider trims it.
        if let Ok(text) = std::str::from_utf8(data) {
            for candidates in 1..=5 {
                check_answer(text.trim(), candidates);
            }
        }
    });
}
