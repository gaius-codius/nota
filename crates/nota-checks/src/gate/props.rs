//! Property tests for C2, the candidate gate.
//!
//! The contract, checked on every input, with its own reading of the rules
//! rather than the gate's helpers:
//! - every proposal gets one decision, in order, and no input panics;
//! - no applied fix holds a term that wasn't offered for its words: some
//!   offered term with letters is inside the replacement's letters, or its
//!   words are among the replacement's with the last in its plural, and
//!   that candidate's window shares a word with the replaced text;
//! - an applied fix replaces its own span, on word boundaries, at the
//!   proposal's place if it names one, and scores at least
//!   [`SIMILARITY_MIN`];
//! - the text given is never changed: the revised text is that text with
//!   the fixes' ranges, which don't overlap, replaced, and nothing else;
//! - with nothing offered, nothing is applied;
//! - no applied fix reads words twice in the revised text: its replacement
//!   doesn't start with the words just before it and go on past them, nor
//!   end with the words just after it with words of its own before them;
//! - no applied fix's replacement holds a run of words followed at once by
//!   the same run, unless its candidate's term holds that doubled run as
//!   a stretch of its words;
//! - no applied fix's words hold its candidate's term already, beside other
//!   words, in a hyphenated word or in its plural, unless its replacement
//!   is the same words;
//! - a proposal on words that are all known is refused for that exactly
//!   where it would otherwise be applied and change them, and the rest are
//!   decided as if it weren't there;
//! - with earlier fixes in place ([`gate_changed`]), no applied fix
//!   overlaps one, the revised text is the text given with the earlier
//!   and applied fixes' ranges replaced, no applied fix reads words twice
//!   in it, and no earlier fix reads words twice on a side there in a way
//!   it didn't with the earlier fixes alone;
//! - read between the chunks before and after it ([`Changed::between`]),
//!   each with fixes of its own, no applied fix reads words twice on the
//!   line of the three joined by spaces, and no fix there reads words
//!   twice on a side in a way it didn't with the earlier fixes alone;
//! - a [`Changed`] chunk takes exactly the earlier fixes whose ranges are
//!   on the text's characters, not empty, and clear of one another, and
//!   no input panics.

use std::collections::BTreeSet;

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;

/// Words the cases are built from: terms and the ways they're misheard,
/// words around them, punctuation, a digit run inside a longer one, an
/// apostrophe, a hyphen, and the Kelvin sign, which lowercases to `k`.
const VOCAB: &[&str] = &[
    "amylo",
    "diping",
    "amlodipine",
    "Amlo-Dipine",
    "edema",
    "oedema",
    "Inhale",
    "inhaler",
    "dose",
    "dose's",
    "follow-up",
    "up",
    "100",
    "1000",
    "NSAID",
    "NSAIDs",
    "hyperprofen",
    "ibuprofen",
    "\u{212A}elvin",
    "İnhale",
    "kelvin",
    "the",
    "and",
    "!!",
    "--",
];

/// What goes after a word in a chunk.
const SEPARATORS: &[&str] = &[" ", " ", " ", ", ", "-", "'", ". "];

/// A fix for each of some of [`VOCAB`]'s words, close enough in its
/// letters that a proposal made of them can pass C1.
const FIXES: &[(&str, &str)] = &[
    ("amylo", "amlo"),
    ("diping", "dipine"),
    ("edema", "oedema"),
    ("Inhale", "inhaler"),
    ("dose", "doze"),
    ("up", "cup"),
    ("hyperprofen", "ibuprofen"),
    ("NSAID", "NSAIDs"),
    ("kelvin", "Kelvin"),
];

/// `heard` with each word whose `swap` is set put through [`FIXES`].
fn fixed(heard: &str, swap: &[bool]) -> String {
    let words = heard.split(' ').enumerate().map(|(i, w)| {
        let fix = FIXES.iter().find(|(from, _)| *from == w).map(|(_, to)| *to);
        match fix {
            Some(to) if swap.get(i).copied().unwrap_or(true) => to,
            _ => w,
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

/// A term a candidate offers: a fix from [`FIXES`], or any phrase.
fn any_term() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(FIXES).prop_map(|(_, to)| to.to_owned()),
        1 => any_phrase(2),
    ]
}

/// One gate call's inputs.
#[derive(Debug, Clone)]
pub(crate) struct Case {
    /// The chunk's text.
    pub(crate) chunk: String,
    /// The candidates offered for it.
    pub(crate) offered: Vec<Offered>,
    /// What the model proposed.
    pub(crate) proposals: Vec<Proposal>,
}

/// One to `max` words from [`VOCAB`], joined by spaces.
fn any_phrase(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(VOCAB), 1..=max).prop_map(|w| w.join(" "))
}

/// The text of `parts`, each word followed by its separator, except that
/// the last one's is left off.
fn joined(parts: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (word, sep) in parts {
        out.push_str(word);
        out.push_str(sep);
    }
    if let Some((_, sep)) = parts.last() {
        out.truncate(out.len() - sep.len());
    }
    out
}

/// Where the words `i` to `end` (exclusive) of `parts` are in their
/// [`joined`] text, in bytes.
fn run_bytes(parts: &[(&str, &str)], i: usize, end: usize) -> Range<usize> {
    let start = parts[..i].iter().map(|(w, sep)| w.len() + sep.len()).sum();
    start..start + joined(&parts[i..end]).len()
}

/// A case built from [`VOCAB`]: a chunk of up to a dozen words,
/// candidates mostly for runs of its words, and proposals whose spans are
/// mostly runs of its words and whose replacements mostly fix them. No
/// proposal names a place, as on the bench.
pub(crate) fn any_case() -> impl Strategy<Value = Case> {
    cases(false)
}

/// Cases as [`any_case`]'s, but some proposals name a place: their own
/// run's, or any range, which may be off the span, off a character or past
/// the end.
fn any_placed_case() -> impl Strategy<Value = Case> {
    cases(true)
}

/// The cases of [`any_case`], with places named if `places`.
fn cases(places: bool) -> impl Strategy<Value = Case> {
    let parts = prop::collection::vec(
        (
            prop::sample::select(VOCAB),
            prop::sample::select(SEPARATORS),
        ),
        1..12,
    );
    parts.prop_flat_map(move |parts| {
        let n = parts.len();
        let chunk = joined(&parts);
        let len = chunk.len();
        let at_parts = parts.clone();
        // A run of the chunk's words, with where it is.
        let own_at = (0..n, 1..=3_usize).prop_map(move |(i, words)| {
            let end = (i + words).min(n);
            (
                joined(&at_parts[i..end]),
                Some(run_bytes(&at_parts, i, end)),
            )
        });
        // A run of the chunk's own words is usually found; a phrase from
        // the vocabulary may not be.
        let own = (0..n, 1..=3_usize).prop_map(move |(i, len)| joined(&parts[i..(i + len).min(n)]));
        let span = prop_oneof![3 => own, 1 => any_phrase(3)];
        let window = span.clone();
        let anywhere = (0..=len + 1, 0..=len + 1).prop_map(|(a, b)| Some(a.min(b)..a.max(b)));
        // Without places the proposals draw as they always have, so the
        // bench-like cases keep their seed's coverage.
        let proposed_at = if places {
            prop_oneof![
                3 => span.clone().prop_map(|heard| (heard, None)),
                2 => own_at,
                1 => (span.clone(), anywhere),
            ]
            .boxed()
        } else {
            span.clone().prop_map(|heard| (heard, None)).boxed()
        };
        let offered = prop::collection::vec(
            (window, any_term()).prop_map(|(window, term)| Offered { window, term }),
            0..4,
        );
        let proposal = (
            proposed_at,
            prop::collection::vec(any::<bool>(), 3),
            any_phrase(3),
            0..4_u8,
        )
            .prop_map(|((heard, at), swap, other, pick)| {
                // Mostly the span with its words fixed; sometimes a phrase.
                let replacement = if pick == 0 {
                    other
                } else {
                    fixed(&heard, &swap)
                };
                Proposal {
                    heard,
                    replacement,
                    at,
                    words: HeardWords::Suspect,
                    yes: Yes::Sure,
                }
            });
        (Just(chunk), offered, prop::collection::vec(proposal, 0..5)).prop_map(
            |(chunk, offered, proposals)| Case {
                chunk,
                offered,
                proposals,
            },
        )
    })
}

/// A case of any text, Unicode included: a chunk of ASCII words mixed
/// with any characters, spans cut from it or made up, candidates of any
/// text, and some proposals that echo their span with a candidate offered
/// for it, so fixes are applied in Unicode text too.
pub(crate) fn any_text_case() -> impl Strategy<Value = Case> {
    let chunk = "([a-zA-Z]{1,6}|.{1,3}|[ ,'-]){0,10}";
    (chunk, any_offered_text()).prop_flat_map(|(chunk, offered)| {
        let len = chunk.chars().count();
        let cut = chunk.clone();
        // A span of the chunk's own characters, so it's sometimes found.
        let own = (0..=len, 0..=len).prop_map(move |(a, b)| {
            let (a, b) = (a.min(b), a.max(b));
            cut.chars().skip(a).take(b - a).collect::<String>()
        });
        let heard = prop_oneof![own.clone(), ".{0,10}"];
        let made_up = (heard, ".{0,20}").prop_map(|(heard, replacement)| {
            (
                Proposal {
                    heard,
                    replacement,
                    at: None,
                    words: HeardWords::Suspect,
                    yes: Yes::Sure,
                },
                false,
            )
        });
        let echo = own.prop_map(|heard| {
            let replacement = heard.clone();
            (
                Proposal {
                    heard,
                    replacement,
                    at: None,
                    words: HeardWords::Suspect,
                    yes: Yes::Sure,
                },
                true,
            )
        });
        let proposal = prop_oneof![made_up, echo];
        (
            Just(chunk),
            Just(offered),
            prop::collection::vec(proposal, 0..4),
        )
            .prop_map(|(chunk, mut offered, proposals)| {
                // An echo's own span is offered as its window and term.
                for (p, _) in proposals.iter().filter(|(_, echo)| *echo) {
                    offered.push(Offered {
                        window: p.heard.clone(),
                        term: p.heard.clone(),
                    });
                }
                Case {
                    chunk,
                    offered,
                    proposals: proposals.into_iter().map(|(p, _)| p).collect(),
                }
            })
    })
}

/// Up to three candidates of any text.
fn any_offered_text() -> impl Strategy<Value = Vec<Offered>> {
    prop::collection::vec(
        (".{0,12}", ".{0,8}").prop_map(|(window, term)| Offered { window, term }),
        0..3,
    )
}

/// `s`'s ASCII letters and digits once lowercased, read the plain way.
fn plain_letters(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

/// `s`'s words once each character is lowercased to its first lowercase
/// character (so `İ` is `i`, as the gate's doc says): its runs of ASCII
/// letters and digits.
fn plain_words(s: &str) -> BTreeSet<String> {
    simple_lower(s)
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether some candidate in `offered` was offered for `fix`'s words and
/// has its term, or its plural, in the replacement.
fn offered_for_its_words(offered: &[Offered], fix: &AppliedFix) -> bool {
    let replacement = plain_letters(fix.replacement());
    let heard = plain_words(fix.heard());
    offered.iter().any(|o| {
        let term = plain_letters(&o.term);
        !term.is_empty()
            && (replacement.contains(&term) || plain_plural(fix.replacement(), &o.term))
            && !plain_words(&o.window).is_disjoint(&heard)
    })
}

/// Whether `c` is part of a word for the bench's boundary test.
fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '\''
}

/// Words of the repeat cases' chunks: the issue's examples, cut where a
/// fix's span starts or ends.
const REPEAT_PIECES: &[&str] = &[
    "She has",
    "tyype",
    "type",
    "two diabetes",
    "2 diabetes",
    "type to",
    "to diabetes",
    "2",
    "diabetes",
    "furosemide",
    "horosemi de",
    "and",
];

/// The fixes the repeat cases propose, each offered for its own words:
/// beside the right pieces, each reads a word twice, or says a term twice.
const REPEAT_FIXES: &[(&str, &str)] = &[
    ("tyype", "type"),
    ("two diabetes", "type 2 diabetes"),
    ("2 diabetes", "type 2 diabetes"),
    ("type to", "type 2"),
    ("to diabetes", "2 diabetes"),
    ("horosemi de", "furosemide"),
];

/// A case built to read words twice: a chunk of [`REPEAT_PIECES`], every
/// fix of [`REPEAT_FIXES`] offered, and up to six of them proposed, in any
/// order, some naming their place, so fixes land next to each other and
/// next to the words they repeat.
fn any_repeat_case() -> impl Strategy<Value = Case> {
    let chunk = prop::collection::vec(prop::sample::select(REPEAT_PIECES), 1..8)
        .prop_map(|pieces| pieces.join(" "));
    let proposals =
        prop::collection::vec((prop::sample::select(REPEAT_FIXES), any::<bool>()), 0..6);
    (chunk, proposals).prop_map(|(chunk, proposals)| {
        let offered = REPEAT_FIXES
            .iter()
            .map(|(window, term)| Offered {
                window: (*window).to_owned(),
                term: (*term).to_owned(),
            })
            .collect();
        let proposals = proposals
            .into_iter()
            .map(|((heard, replacement), placed)| Proposal {
                heard: heard.to_owned(),
                replacement: replacement.to_owned(),
                // Some name the first place the span's text is, as
                // clean-up names each yes's place; it may be inside a
                // longer word, and is then not found.
                at: placed
                    .then(|| chunk.find(heard).map(|i| i..i + heard.len()))
                    .flatten(),
                words: HeardWords::Suspect,
                yes: Yes::Sure,
            })
            .collect();
        Case {
            chunk,
            offered,
            proposals,
        }
    })
}

/// Doubled fixes for the doubled cases: each its heard words, its
/// replacement and the terms offered for its words, in order. "beri" comes
/// before "beri beri", so the term that holds the doubled word must be
/// chosen over the first one inside the replacement.
const DOUBLED_FIXES: &[(&str, &str, &[&str])] = &[
    (
        "tyipe to diabeetus",
        "type type 2 diabetes",
        &["type 2 diabetes"],
    ),
    (
        "tyipe to diabeetus",
        "type 2 diabetes",
        &["type 2 diabetes"],
    ),
    ("bery bery", "beri beri", &["beri", "beri beri"]),
    ("bery bery", "beri beri", &["beri"]),
    ("bery bery", "beri, beri beri", &["beri beri"]),
    ("mahy mahy", "mahi mahi", &["mahi mahi"]),
    ("mahy mahy", "Mahi-mahi", &["mahi"]),
];

/// A case of doubled words: a chunk of the doubled fixes' heard words and
/// a few others, one doubled fix's terms offered, and its proposal, with
/// up to two more, so a doubled term is applied and a doubled run outside
/// a term is refused.
fn any_doubled_case() -> impl Strategy<Value = Case> {
    let pieces = prop::sample::select(
        &[
            "She had",
            "tyipe to diabeetus",
            "bery bery",
            "mahy mahy",
            "and",
        ][..],
    );
    let chunk = prop::collection::vec(pieces, 1..6).prop_map(|p| p.join(" "));
    let fixes = prop::collection::vec(prop::sample::select(DOUBLED_FIXES), 1..4);
    (chunk, fixes).prop_map(|(chunk, fixes)| {
        let offered = fixes
            .iter()
            .flat_map(|(heard, _, terms)| {
                terms.iter().map(|term| Offered {
                    window: (*heard).to_owned(),
                    term: (*term).to_owned(),
                })
            })
            .collect();
        let proposals = fixes
            .iter()
            .map(|(heard, replacement, _)| Proposal {
                heard: (*heard).to_owned(),
                replacement: (*replacement).to_owned(),
                at: None,
                words: HeardWords::Suspect,
                yes: Yes::Sure,
            })
            .collect();
        Case {
            chunk,
            offered,
            proposals,
        }
    })
}

/// Terms for the held cases, and heard words for each: some that hold it
/// already, by a neighbour, a hyphen or a plural, and some misheard.
const HELD_WORDS: &[(&str, &[&str])] = &[
    (
        "mass extinction",
        &[
            "a mass extinction",
            "mass extinctions",
            "mass extinction",
            "mars extinction",
        ],
    ),
    ("Holocene", &["mid-Holocene", "Holocene's", "Holoseen"]),
    ("phylogeny", &["phylogenies", "the phylogeny", "philogeny"]),
    ("virus", &["viruses", "virus-like", "viris"]),
];

/// A case of held terms: a chunk of the words for some of [`HELD_WORDS`]'
/// terms, each term offered for its words, sometimes with a second
/// candidate of any term, and a yes to each.
fn any_held_case() -> impl Strategy<Value = Case> {
    let piece = prop::sample::select(HELD_WORDS).prop_flat_map(|(term, heard)| {
        let other = prop::option::of(prop::sample::select(HELD_WORDS).prop_map(|(t, _)| t));
        (Just(term), prop::sample::select(heard), other)
    });
    prop::collection::vec(piece, 1..4).prop_map(|pieces| {
        let chunk: Vec<&str> = pieces.iter().map(|&(_, heard, _)| heard).collect();
        let offer = |heard: &str, term: &str| Offered {
            window: heard.to_owned(),
            term: term.to_owned(),
        };
        Case {
            chunk: chunk.join(" and "),
            offered: pieces
                .iter()
                .flat_map(|&(term, heard, other)| {
                    other
                        .into_iter()
                        .chain([term])
                        .map(move |t| offer(heard, t))
                })
                .collect(),
            proposals: pieces
                .iter()
                .map(|&(term, heard, _)| Proposal {
                    heard: heard.to_owned(),
                    replacement: term.to_owned(),
                    at: None,
                    words: HeardWords::Suspect,
                    yes: Yes::Sure,
                })
                .collect(),
        }
    })
}

/// A case with earlier fixes: a chunk of [`REPEAT_PIECES`], some of
/// [`REPEAT_FIXES`] placed in it as an earlier call's fixes (at the first
/// place their words are, unchecked, so some read words twice already),
/// every fix offered, and up to six proposed, as in [`any_repeat_case`].
fn any_earlier_case() -> impl Strategy<Value = (Case, Vec<Earlier>)> {
    let earlier = prop::collection::vec(prop::sample::select(REPEAT_FIXES), 0..4);
    (any_repeat_case(), earlier).prop_map(|(case, fixes)| {
        let mut earlier: Vec<Earlier> = Vec::new();
        for (heard, replacement) in fixes {
            let Some(start) = case.chunk.find(heard) else {
                continue;
            };
            let range = start..start + heard.len();
            // Earlier fixes never overlap: a later run can't change words
            // an earlier one changed.
            if earlier.iter().any(|e| overlap(&e.range, &range)) {
                continue;
            }
            earlier.push(Earlier {
                range,
                replacement: replacement.to_owned(),
            });
        }
        (case, earlier)
    })
}

/// The counts k of `replacement`'s words for which, read the plain way,
/// its first k are the last k of `before` and its last k the first k of
/// `after`; a side holding the whole replacement next to it is a term said
/// twice and counts for nothing.
fn plain_sides(
    before: &[String],
    replacement: &[String],
    after: &[String],
) -> (Vec<usize>, Vec<usize>) {
    let n = replacement.len();
    let (said_before, said_after) = (
        before.ends_with(replacement),
        after.starts_with(replacement),
    );
    let starts = (1..n)
        .filter(|&k| !said_before && before.ends_with(&replacement[..k]))
        .collect();
    let ends = (1..n)
        .filter(|&k| !said_after && after.starts_with(&replacement[n - k..]))
        .collect();
    (starts, ends)
}

/// For each of `fixes` (ranges in `chunk` clear of one another, and the
/// text in each's place), how it reads words twice on each side with them
/// all in place, read the plain way ([`plain_sides`]).
fn plain_reading_twice(
    chunk: &str,
    fixes: &[(Range<usize>, &str)],
) -> Vec<(Vec<usize>, Vec<usize>)> {
    let mut order: Vec<usize> = (0..fixes.len()).collect();
    order.sort_by_key(|&i| fixes[i].0.start);
    let mut text = String::new();
    let mut places = vec![0..0; fixes.len()];
    let mut at = 0;
    for i in order {
        let (range, replacement) = &fixes[i];
        text.push_str(chunk.get(at..range.start).unwrap_or_default());
        places[i] = text.len()..text.len() + replacement.len();
        text.push_str(replacement);
        at = range.end;
    }
    text.push_str(chunk.get(at..).unwrap_or_default());
    places
        .iter()
        .map(|r| {
            plain_sides(
                &plain_repeat_words(&text[..r.start]),
                &plain_repeat_words(&text[r.clone()]),
                &plain_repeat_words(&text[r.end..]),
            )
        })
        .collect()
}

/// The problems with `gated` as the gate's answer to `case` with
/// `earlier` fixes in place, by the contract above; none for a good
/// answer.
fn earlier_problems(case: &Case, earlier: &[Earlier], gated: &Gated) -> Vec<String> {
    let mut bad = Vec::new();
    if gated.decisions().len() != case.proposals.len() {
        bad.push(format!("{} decisions", gated.decisions().len()));
    }
    let applied: Vec<&AppliedFix> = gated.applied().collect();
    for fix in &applied {
        if !offered_for_its_words(&case.offered, fix) {
            bad.push(format!("not offered: {fix:?}"));
        }
        if earlier.iter().any(|e| overlap(&e.range, &fix.range())) {
            bad.push(format!("over an earlier fix: {fix:?}"));
        }
    }
    let alone: Vec<(Range<usize>, &str)> = earlier
        .iter()
        .map(|e| (e.range.clone(), e.replacement.as_str()))
        .collect();
    let mut all = alone.clone();
    all.extend(applied.iter().map(|f| (f.range(), f.replacement())));
    for i in newly_reading_twice(&case.chunk, &alone, &all) {
        bad.push(format!("{:?} reads twice in {:?}", all[i], gated.text()));
    }
    let mut expected = String::new();
    let mut sorted = all.clone();
    sorted.sort_by_key(|(r, _)| r.start);
    let mut at = 0;
    for (range, replacement) in sorted {
        expected.push_str(case.chunk.get(at..range.start).unwrap_or("<overlap>"));
        expected.push_str(replacement);
        at = range.end;
    }
    expected.push_str(&case.chunk[at..]);
    if gated.text() != expected {
        bad.push(format!("text {:?}, expected {expected:?}", gated.text()));
    }
    bad
}

/// Which of `all` (fixes in `text`, `alone` first) read words twice on a
/// side, with them all in place, in a way they didn't with `alone`, read
/// the plain way: a side that reads twice must read as it did with
/// `alone`, and the fixes after them read none twice.
fn newly_reading_twice(
    text: &str,
    alone: &[(Range<usize>, &str)],
    all: &[(Range<usize>, &str)],
) -> Vec<usize> {
    let before = plain_reading_twice(text, alone);
    let now = plain_reading_twice(text, all);
    let none = (Vec::new(), Vec::new());
    let new_side = |now: &Vec<usize>, was: &Vec<usize>| !now.is_empty() && now != was;
    now.iter()
        .enumerate()
        .filter(|(i, (starts, ends))| {
            let (was_starts, was_ends) = before.get(*i).unwrap_or(&none);
            new_side(starts, was_starts) || new_side(ends, was_ends)
        })
        .map(|(i, _)| i)
        .collect()
}

/// A chunk beside the one gated: its text and the fixes in it.
type Beside = (String, Vec<Earlier>);

/// A case read between neighbours (#331): a chunk with earlier fixes, as
/// in [`any_earlier_case`], and two more such chunks' texts and fixes, one
/// before it and one after, either of which may be missing.
fn any_beside_case() -> impl Strategy<Value = (Case, Vec<Earlier>, Option<Beside>, Option<Beside>)>
{
    let side = || prop::option::weighted(0.9, any_earlier_case().prop_map(|(c, e)| (c.chunk, e)));
    (any_earlier_case(), side(), side())
        .prop_map(|((case, earlier), before, after)| (case, earlier, before, after))
}

/// The problems with `gated` as the gate's answer to `case`, with
/// `earlier` fixes in place, read between `before` and `after`: those of
/// [`earlier_problems`] but for reading twice, which is read on the line
/// of the three chunks joined by single spaces, each fix moved to its
/// place there.
fn beside_problems(
    case: &Case,
    earlier: &[Earlier],
    before: Option<&Beside>,
    after: Option<&Beside>,
    gated: &Gated,
) -> Vec<String> {
    let mut bad: Vec<String> = earlier_problems(case, earlier, gated)
        .into_iter()
        .filter(|p| !p.contains(" reads twice in "))
        .collect();
    // Each chunk's fixes, moved by where its text starts on the line.
    let mut line = String::new();
    let mut alone: Vec<(Range<usize>, &str)> = Vec::new();
    let mut offset = 0;
    let chunks = [before, Some(&(case.chunk.clone(), earlier.to_vec())), after];
    for (n, (text, fixes)) in chunks
        .iter()
        .enumerate()
        .filter_map(|(n, c)| Some((n, (*c)?)))
    {
        if !line.is_empty() {
            line.push(' ');
        }
        let at = line.len();
        if n == 1 {
            offset = at;
        }
        line.push_str(text);
        alone.extend(
            fixes
                .iter()
                .map(|e| (e.range.start + at..e.range.end + at, e.replacement.as_str())),
        );
    }
    let mut all = alone.clone();
    all.extend(gated.applied().map(|f| {
        let r = f.range();
        (r.start + offset..r.end + offset, f.replacement())
    }));
    for i in newly_reading_twice(&line, &alone, &all) {
        bad.push(format!("{:?} reads twice in {line:?}", all[i]));
    }
    bad
}

/// Whether `range` is one a [`Changed`] chunk of `text` should take beside
/// the ranges `taken` before it, read the plain way: not empty, inside the
/// text, on its characters, and clear of every one taken.
fn cuttable(text: &str, range: &Range<usize>, taken: &[Range<usize>]) -> bool {
    let on_a_char = |i: usize| i == text.len() || text.char_indices().any(|(at, _)| at == i);
    range.start < range.end
        && range.end <= text.len()
        && on_a_char(range.start)
        && on_a_char(range.end)
        && taken
            .iter()
            .all(|t| t.end <= range.start || range.end <= t.start)
}

/// `s`'s words for reading twice, read the plain way: runs of letters and
/// digits of any script, each lowercased to its first lowercase character,
/// with an apostrophe (`'` or `’`) between two of them kept inside.
fn plain_repeat_words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let in_word = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(|c| c.is_alphanumeric())
    };
    let mut out = Vec::new();
    let mut word = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_alphanumeric() {
            word.push(c.to_lowercase().next().unwrap_or(c));
        } else if matches!(c, '\'' | '\u{2019}')
            && in_word(i.checked_sub(1))
            && in_word(Some(i + 1))
        {
            word.push('\'');
        } else if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// Whether `replacement`'s words, between `before`'s and `after`'s, read
/// some twice: for a count k under its own, its first k are the last k
/// before it, or its last k the first k after it. A side that holds the
/// whole replacement next to it is a term said twice, and counts for
/// nothing.
fn repeats_beside(before: &[String], replacement: &[String], after: &[String]) -> bool {
    let n = replacement.len();
    let (said_before, said_after) = (
        before.ends_with(replacement),
        after.starts_with(replacement),
    );
    (1..n).any(|k| {
        (!said_before && before.ends_with(&replacement[..k]))
            || (!said_after && after.starts_with(&replacement[n - k..]))
    })
}

/// The applied fixes of `gated` that read words twice in its revised text,
/// each found where it is there: its place in the chunk, moved by the
/// fixes before it.
fn read_twice_problems(gated: &Gated, bad: &mut Vec<String>) {
    let text = gated.text();
    let mut fixes: Vec<_> = gated.applied().collect();
    fixes.sort_by_key(|f| f.range().start);
    // Where the revised text has reached, and the chunk with it.
    let (mut out, mut at) = (0, 0);
    for fix in fixes {
        let r = fix.range();
        let start = out + r.start.saturating_sub(at);
        let end = start + fix.replacement().len();
        (out, at) = (end, r.end);
        let (Some(before), Some(after)) = (text.get(..start), text.get(end..)) else {
            bad.push(format!("not in the revised text: {fix:?}"));
            continue;
        };
        let words = plain_repeat_words(fix.replacement());
        if repeats_beside(
            &plain_repeat_words(before),
            &words,
            &plain_repeat_words(after),
        ) {
            bad.push(format!("reads twice in {text:?}: {fix:?}"));
        }
    }
}

/// Whether `replacement`'s words hold a run followed at once by the same
/// run that `term`'s words don't hold as a stretch of them, read the plain
/// way: every place and length tried.
fn doubles_beyond(replacement: &[String], term: &[String]) -> bool {
    let n = replacement.len();
    (0..n).any(|i| {
        (1..=(n - i) / 2).any(|k| {
            let doubled = &replacement[i..i + 2 * k];
            doubled[..k] == doubled[k..] && !term.windows(2 * k).any(|w| w == doubled)
        })
    })
}

/// `s`'s words with a single space around each, apostrophes dropped.
fn plain_spaced(s: &str) -> String {
    let words = plain_repeat_words(s).join(" ").replace('\'', "");
    format!(" {words} ")
}

/// Whether `heard` holds `term` already, read the plain way: both as
/// [`plain_spaced`] gives them, `heard` has the term's words among others,
/// or has them with a plural's ending, or with "'s".
pub(crate) fn plain_holds(heard: &str, term: &str) -> bool {
    let spoken = format!(" {} ", plain_repeat_words(heard).join(" "));
    let plural = plain_plural(heard, term);
    let (heard, term) = (plain_spaced(heard), plain_spaced(term));
    let stem = term.trim_end();
    !stem.is_empty()
        && ((heard != term && heard.contains(&term))
            || plural
            || spoken.contains(&format!("{stem}'s ")))
}

/// Whether `text` has `term`'s words with a regular plural's ending on the
/// last, read the plain way, both as [`plain_spaced`] gives them.
fn plain_plural(text: &str, term: &str) -> bool {
    let (text, term) = (plain_spaced(text), plain_spaced(term));
    let stem = term.trim_end();
    if stem.is_empty() {
        return false;
    }
    let ends = |endings: &[&str]| endings.iter().any(|e| stem.ends_with(e));
    let mut plurals = Vec::new();
    for doubled in ["s", "z"] {
        if stem.ends_with(doubled) {
            plurals.push(format!("{stem}{doubled}es "));
        }
    }
    if !ends(&["s", "x", "z", "sh"]) {
        plurals.push(format!("{stem}s "));
    }
    if ends(&["s", "x", "z", "ch", "sh", "o"]) {
        plurals.push(format!("{stem}es "));
    }
    if let Some(y) = stem.strip_suffix('y')
        && y.ends_with(|c: char| c.is_alphabetic() && !"aeiou".contains(c))
    {
        plurals.push(format!("{y}ies "));
    }
    plurals.iter().any(|p| text.contains(p))
}

/// The problems with `gated` as the gate's answer to `case`, by the
/// contract above; none for a good answer.
fn problems(case: &Case, gated: &Gated) -> Vec<String> {
    let mut bad = Vec::new();
    if gated.decisions().len() != case.proposals.len() {
        bad.push(format!("{} decisions", gated.decisions().len()));
    }
    for fix in gated.applied() {
        if !offered_for_its_words(&case.offered, fix) {
            bad.push(format!("not offered: {fix:?}"));
        }
        if case.chunk.get(fix.range()) != Some(fix.heard()) {
            bad.push(format!("not the chunk's text: {fix:?}"));
        }
        if fix.similarity().value() < SIMILARITY_MIN {
            bad.push(format!("under the threshold: {fix:?}"));
        }
        let (replacement, term) = (
            plain_repeat_words(fix.replacement()),
            plain_repeat_words(&fix.offered().term),
        );
        if doubles_beyond(&replacement, &term) {
            bad.push(format!("doubles words outside its term: {fix:?}"));
        }
        let kept = plain_spaced(fix.heard()) == plain_spaced(fix.replacement());
        if !kept && plain_holds(fix.heard(), &fix.offered().term) {
            bad.push(format!("its words hold its term already: {fix:?}"));
        }
    }
    let expected = splice(&case.chunk, gated, &mut bad);
    if gated.text() != expected {
        bad.push(format!("text {:?}, expected {expected:?}", gated.text()));
    }
    read_twice_problems(gated, &mut bad);
    bad
}

/// `chunk` with `gated`'s fixes put in by hand, noting fixes that overlap
/// or aren't on character boundaries in `bad`.
fn splice(chunk: &str, gated: &Gated, bad: &mut Vec<String>) -> String {
    let mut fixes: Vec<_> = gated.applied().collect();
    fixes.sort_by_key(|f| f.range().start);
    let mut out = String::new();
    let mut at = 0;
    for fix in fixes {
        let r = fix.range();
        match chunk.get(at..r.start) {
            Some(kept) => out.push_str(kept),
            None => bad.push(format!("overlaps or splits a character: {fix:?}")),
        }
        out.push_str(fix.replacement());
        at = r.end;
    }
    out.push_str(chunk.get(at..).unwrap_or_default());
    out
}

/// `s` with each character lowercased to its first lowercase character,
/// the case rule the gate's doc gives (`İ` is `i`).
fn simple_lower(s: &str) -> String {
    s.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

/// The problems with each applied fix's place: its text must match the
/// proposal's span, case aside, with no word character either side, and
/// be at the proposal's place if it names one.
fn placement_problems(case: &Case, gated: &Gated) -> Vec<String> {
    let mut bad = Vec::new();
    for (proposal, decision) in case.proposals.iter().zip(gated.decisions()) {
        let Some(fix) = decision.applied() else {
            continue;
        };
        if simple_lower(fix.heard()) != simple_lower(&proposal.heard) {
            bad.push(format!("{proposal:?} placed at {fix:?}"));
        }
        let r = fix.range();
        if proposal.at.as_ref().is_some_and(|at| *at != r) {
            bad.push(format!("{proposal:?} placed elsewhere, at {fix:?}"));
        }
        let before = case.chunk[..r.start].chars().next_back();
        let after = case.chunk[r.end..].chars().next();
        if before.is_some_and(word_char) || after.is_some_and(word_char) {
            bad.push(format!("inside a word: {fix:?}"));
        }
        let want = letter_similarity(&proposal.heard, &proposal.replacement).ok();
        if want != Some(fix.similarity()) {
            bad.push(format!("score {want:?} for {fix:?}"));
        }
    }
    bad
}

proptest! {
    // Each case is small, and most proposals are refused, so more of them.
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// On cases from the vocabulary, every answer keeps the contract.
    #[test]
    fn the_gate_keeps_its_contract(case in any_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// On cases that name places, every answer keeps the contract.
    #[test]
    fn the_gate_keeps_its_contract_at_named_places(case in any_placed_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// Each fix whose proposal names a place is applied there, and only
    /// there.
    #[test]
    fn a_fix_goes_only_where_its_proposal_says(case in any_placed_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(placement_problems(&case, &gated), Vec::<String>::new());
    }

    /// On cases built to read words twice, several fixes to a chunk in any
    /// order, the contract holds: no applied fix reads words twice.
    #[test]
    fn the_gate_keeps_its_contract_where_fixes_read_twice(case in any_repeat_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// On cases built to double words inside a replacement, the contract
    /// holds: no applied fix doubles words outside its term.
    #[test]
    fn the_gate_keeps_its_contract_where_fixes_double_words(case in any_doubled_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// On cases built of words that hold a term already, the contract
    /// holds: no applied fix's words hold its term.
    #[test]
    fn the_gate_keeps_its_contract_where_words_hold_their_term(case in any_held_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// On cases of any text, no input panics and the contract holds.
    #[test]
    fn the_gate_keeps_its_contract_on_any_text(case in any_text_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// Each applied fix replaces its own span, on word boundaries, with the
    /// score C1 gives the proposal, and at its place if the proposal names
    /// one.
    #[test]
    fn an_applied_fix_replaces_its_own_span(case in any_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        prop_assert_eq!(placement_problems(&case, &gated), Vec::<String>::new());
    }

    /// With earlier fixes in place, some already reading words twice, the
    /// contract holds: no applied fix overlaps one, reads words twice, or
    /// makes one read words twice that didn't.
    #[test]
    fn the_gate_keeps_its_contract_with_earlier_fixes((case, earlier) in any_earlier_case()) {
        let changed = Changed::new(&case.chunk, earlier.clone()).unwrap();
        let gated = gate_changed(&changed, &case.offered, &case.proposals);
        prop_assert_eq!(earlier_problems(&case, &earlier, &gated), Vec::<String>::new());
    }

    /// Read between the chunks before and after it, each with fixes of its
    /// own, the contract holds across the edges: no applied fix reads
    /// words twice on the line of the three, or makes a fix there read
    /// words twice that didn't.
    #[test]
    fn the_gate_keeps_its_contract_between_neighbours(
        (case, earlier, before, after) in any_beside_case(),
    ) {
        let b = before.as_ref().map(|(text, fixes)| Changed::new(text, fixes.clone()).unwrap());
        let a = after.as_ref().map(|(text, fixes)| Changed::new(text, fixes.clone()).unwrap());
        let chunk = Changed::new(&case.chunk, earlier.clone())
            .unwrap()
            .between(b.as_ref(), a.as_ref());
        let gated = gate_changed(&chunk, &case.offered, &case.proposals);
        prop_assert_eq!(
            beside_problems(&case, &earlier, before.as_ref(), after.as_ref(), &gated),
            Vec::<String>::new()
        );
    }

    /// A changed chunk takes earlier fixes of any range exactly when they
    /// can be cut from its text, and gating it then never panics.
    #[test]
    fn a_changed_chunk_takes_only_ranges_it_can_cut(
        case in any_text_case(),
        ends in prop::collection::vec((0_usize..40, 0_usize..40), 0..4),
    ) {
        let ranges: Vec<Range<usize>> = ends.iter().map(|&(a, b)| a..b).collect();
        let mut sorted = ranges.clone();
        sorted.sort_by_key(|r| (r.start, r.end));
        let mut taken = Vec::new();
        let mut want = Ok(());
        for range in &sorted {
            if !cuttable(&case.chunk, range, &taken) {
                want = Err(NotInText { range: range.clone() });
                break;
            }
            taken.push(range.clone());
        }
        let earlier = ranges
            .iter()
            .map(|range| Earlier { range: range.clone(), replacement: "x".to_owned() })
            .collect();
        let changed = Changed::new(&case.chunk, earlier);
        prop_assert_eq!(changed.as_ref().map(|_| ()).map_err(Clone::clone), want);
        if let Ok(changed) = changed {
            let gated = gate_changed(&changed, &case.offered, &case.proposals);
            prop_assert_eq!(gated.decisions().len(), case.proposals.len());
        }
    }

    /// With no candidates offered, nothing is applied and the text stays.
    #[test]
    fn with_nothing_offered_nothing_is_applied(case in any_case()) {
        let gated = gate(&case.chunk, &[], &case.proposals);
        prop_assert_eq!(gated.applied().count(), 0);
        prop_assert_eq!(gated.text(), case.chunk.as_str());
    }
}

/// Where `rule` sits in [`reached`]'s list: an exhaustive match, so a new
/// rule must be placed (and reached) before this compiles.
fn rule_index(rule: Rejection) -> usize {
    match rule {
        Rejection::EmptySpan => 0,
        Rejection::SpanNotFound => 1,
        Rejection::TooLong => 2,
        Rejection::Dissimilar => 3,
        Rejection::NotOffered => 4,
        Rejection::WindowElsewhere => 5,
        Rejection::AlreadyChanged => 6,
        Rejection::ReadsTwice => 7,
        Rejection::TermHeard => 8,
        Rejection::KnownWords => 9,
        Rejection::UnsureYes => 10,
    }
}

/// What 1024 of `strategy`'s cases reached: how many proposals were applied,
/// how many of those in a chunk with a character of more than one byte
/// before the fix, and which rules refused one.
fn reached(strategy: &impl Strategy<Value = Case>) -> (usize, usize, [bool; 11]) {
    let mut runner = TestRunner::deterministic();
    let (mut applied, mut multibyte, mut seen) = (0, 0, [false; 11]);
    // 1024, not 512: rule 5's inner part (#321) refuses one more of the
    // vocabulary's proposals, which left 512 cases one applied fix short.
    for _ in 0..1024 {
        let case = strategy.new_tree(&mut runner).unwrap().current();
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        for decision in gated.decisions() {
            match (decision.applied(), decision.rejection()) {
                (Some(fix), _) => {
                    applied += 1;
                    let before = &case.chunk[..fix.range().start];
                    multibyte += usize::from(before.len() != before.chars().count());
                }
                (None, Some(rule)) => seen[rule_index(rule)] = true,
                (None, None) => {}
            }
        }
    }
    (applied, multibyte, seen)
}

/// The vocabulary's cases reach every verdict but the over-long one, so
/// the properties above aren't passing on cases that are all refused
/// early.
#[test]
fn the_cases_reach_every_verdict() {
    let (applied, _, seen) = reached(&any_case());
    // 46 of 1024 cases' proposals are applied with this seed.
    assert!(applied >= 30, "{applied} applied"); // check-bound
    // Every rule but three: TooLong, which the short vocabulary can't reach
    // and a unit test covers, and KnownWords and UnsureYes, which these
    // cases never ask for (`the_known_cases_stop_fixes_and_free_their_words`
    // and `the_unsure_cases_stop_fixes_and_free_their_words` reach them).
    // ReadsTwice is reached by a replacement that
    // doubles a word ("kelvin-kelvin"); the repeat cases reach it beside
    // other fixes (`the_repeat_cases_reach_fixes_side_by_side_and_read_twice`).
    let all_but_three = [
        true, true, false, true, true, true, true, true, true, false, false,
    ];
    assert_eq!(seen, all_but_three); // check-bound
}

/// The any-text cases apply fixes, some after a character of more than one
/// byte, so the contract is checked on Unicode text, not only on refusals.
#[test]
fn the_text_cases_apply_fixes_in_unicode_text() {
    let (applied, multibyte, _) = reached(&any_text_case());
    // 87 applied, 30 of them after a multibyte character, with this seed.
    assert!(applied >= 30, "{applied} applied"); // check-bound
    assert!(multibyte >= 10, "{multibyte} after a multibyte character"); // check-bound
}

/// The vocabulary's cases name places that are found and places that
/// aren't, so the place rule is tested both ways: of the proposals that
/// name one, some are applied and some refused as not found.
#[test]
fn the_cases_reach_named_places_both_ways() {
    let mut runner = TestRunner::deterministic();
    let (mut applied, mut not_found) = (0, 0);
    // 1024, not 512: rule 4 refuses a term the words hold already (#392),
    // which left 512 cases one applied fix short.
    for _ in 0..1024 {
        let case = any_placed_case().new_tree(&mut runner).unwrap().current();
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        for (proposal, decision) in case.proposals.iter().zip(gated.decisions()) {
            if proposal.at.is_none() {
                continue;
            }
            applied += usize::from(decision.applied().is_some());
            not_found += usize::from(decision.rejection() == Some(Rejection::SpanNotFound));
        }
    }
    assert!(applied >= 10, "{applied} applied at their place"); // check-bound
    assert!(not_found >= 10, "{not_found} not found at their place"); // check-bound
}

/// The repeat cases apply fixes next to each other and refuse some for
/// reading twice, so their property isn't passing on cases where nothing
/// is placed beside anything.
#[test]
fn the_repeat_cases_reach_fixes_side_by_side_and_read_twice() {
    let mut runner = TestRunner::deterministic();
    let (mut side_by_side, mut read_twice) = (0, 0);
    for _ in 0..512 {
        let case = any_repeat_case().new_tree(&mut runner).unwrap().current();
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        let mut ranges: Vec<_> = gated.applied().map(AppliedFix::range).collect();
        ranges.sort_by_key(|r| r.start);
        // Two fixes with only a space between them.
        side_by_side += ranges
            .windows(2)
            .filter(|w| w[0].end + 1 == w[1].start)
            .count();
        read_twice += gated
            .decisions()
            .iter()
            .filter(|d| d.rejection() == Some(Rejection::ReadsTwice))
            .count();
    }
    // 19 pairs side by side and 52 refusals with this seed.
    assert!(side_by_side >= 15, "{side_by_side} fixes side by side"); // check-bound
    assert!(read_twice >= 35, "{read_twice} read twice"); // check-bound
}

/// The doubled cases apply fixes whose term holds a doubled word and
/// refuse ones that double a word outside it, so their property isn't
/// passing on cases that are all refused, or that never double.
#[test]
fn the_doubled_cases_apply_doubled_terms_and_refuse_doubled_runs() {
    let mut runner = TestRunner::deterministic();
    let (mut held, mut refused) = (0, 0);
    for _ in 0..512 {
        let case = any_doubled_case().new_tree(&mut runner).unwrap().current();
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        for (proposal, decision) in case.proposals.iter().zip(gated.decisions()) {
            let words = plain_repeat_words(&proposal.replacement);
            if !doubles_beyond(&words, &[]) {
                continue;
            }
            held += usize::from(decision.applied().is_some());
            refused += usize::from(decision.rejection() == Some(Rejection::ReadsTwice));
        }
    }
    // 178 applied and 159 refused with this seed.
    assert!(held >= 100, "{held} doubled terms applied"); // check-bound
    assert!(refused >= 100, "{refused} doubled runs refused"); // check-bound
}

/// The held cases refuse proposals whose words hold their term and apply
/// ones whose words are misheard, so their property isn't passing on cases
/// that are all refused, or that never hold a term.
#[test]
fn the_held_cases_refuse_terms_already_there_and_fix_misheard_ones() {
    let mut runner = TestRunner::deterministic();
    let (mut applied, mut held) = (0, 0);
    for _ in 0..512 {
        let case = any_held_case().new_tree(&mut runner).unwrap().current();
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        applied += gated.applied().count();
        held += gated
            .decisions()
            .iter()
            .filter(|d| d.rejection() == Some(Rejection::TermHeard))
            .count();
    }
    // 406 applied and 603 refused with this seed.
    assert!(applied >= 300, "{applied} applied"); // check-bound
    assert!(held >= 450, "{held} refused for a term already there"); // check-bound
}

/// The earlier cases refuse proposals that read words twice only because
/// of an earlier fix, apply some beside one, and apply some where earlier
/// fixes already read words twice, so their property isn't passing on
/// cases where earlier fixes never matter.
#[test]
fn the_earlier_cases_reach_refusals_and_fixes_beside_earlier_ones() {
    let mut runner = TestRunner::deterministic();
    let (mut refused, mut beside, mut past_doubled) = (0, 0, 0);
    for _ in 0..512 {
        let (case, earlier) = any_earlier_case().new_tree(&mut runner).unwrap().current();
        let changed = Changed::new(&case.chunk, earlier.clone()).unwrap();
        let gated = gate_changed(&changed, &case.offered, &case.proposals);
        let plain = gate(&case.chunk, &case.offered, &case.proposals);
        // Refused for reading twice here, though applied without the
        // earlier fixes: an earlier fix is why.
        refused += gated
            .decisions()
            .iter()
            .zip(plain.decisions())
            .filter(|(d, p)| d.rejection() == Some(Rejection::ReadsTwice) && p.applied().is_some())
            .count();
        // Applied with only a space between it and an earlier fix.
        beside += gated
            .applied()
            .filter(|f| {
                let r = f.range();
                earlier
                    .iter()
                    .any(|e| e.range.end + 1 == r.start || r.end + 1 == e.range.start)
            })
            .count();
        let alone: Vec<(Range<usize>, &str)> = earlier
            .iter()
            .map(|e| (e.range.clone(), e.replacement.as_str()))
            .collect();
        let sides = plain_reading_twice(&case.chunk, &alone);
        if sides.iter().any(|(s, e)| !s.is_empty() || !e.is_empty()) {
            past_doubled += gated.applied().count();
        }
    }
    // 8 refused, 22 beside and 6 past doubled ones with this seed.
    assert!(refused >= 5, "{refused} refused for an earlier fix"); // check-bound
    assert!(beside >= 15, "{beside} applied beside an earlier fix"); // check-bound
    let past = past_doubled;
    assert!(past >= 4, "{past} applied past doubled ones"); // check-bound
}

/// The neighbour cases refuse proposals for reading twice across each
/// edge that would be applied without the neighbours, and apply fixes at
/// an edge beside other words, so their property isn't passing on cases
/// where a neighbour, before or after, never matters.
#[test]
fn the_neighbour_cases_reach_refusals_and_fixes_at_the_edges() {
    let mut runner = TestRunner::deterministic();
    let (mut before_refused, mut after_refused, mut at_edge) = (0, 0, 0);
    // Refused for reading twice with `with`, applied alone: a neighbour
    // is why.
    let refused_for = |with: &Gated, plain: &Gated| {
        with.decisions()
            .iter()
            .zip(plain.decisions())
            .filter(|(d, p)| d.rejection() == Some(Rejection::ReadsTwice) && p.applied().is_some())
            .count()
    };
    for _ in 0..512 {
        let (case, earlier, before, after) =
            any_beside_case().new_tree(&mut runner).unwrap().current();
        let b = before
            .as_ref()
            .map(|(text, fixes)| Changed::new(text, fixes.clone()).unwrap());
        let a = after
            .as_ref()
            .map(|(text, fixes)| Changed::new(text, fixes.clone()).unwrap());
        let alone = Changed::new(&case.chunk, earlier.clone()).unwrap();
        let gate_with = |b: Option<&Changed<'_>>, a: Option<&Changed<'_>>| {
            gate_changed(&alone.clone().between(b, a), &case.offered, &case.proposals)
        };
        let plain = gate_changed(&alone, &case.offered, &case.proposals);
        before_refused += refused_for(&gate_with(b.as_ref(), None), &plain);
        after_refused += refused_for(&gate_with(None, a.as_ref()), &plain);
        // Applied at the chunk's first or last byte, with a neighbour
        // across that edge.
        at_edge += gate_with(b.as_ref(), a.as_ref())
            .applied()
            .filter(|f| {
                let r = f.range();
                (r.start == 0 && b.is_some()) || (r.end == case.chunk.len() && a.is_some())
            })
            .count();
    }
    // 5 refused for the chunk before, 7 for the one after and 89 at an
    // edge with this seed.
    assert!(
        before_refused >= 3,
        "{before_refused} refused for the chunk before"
    ); // check-bound
    assert!(
        after_refused >= 4,
        "{after_refused} refused for the chunk after"
    ); // check-bound
    assert!(at_edge >= 60, "{at_edge} applied at an edge"); // check-bound
}

/// A term that ends in a consonant and "y", and a word like its plural.
fn any_near_plural() -> impl Strategy<Value = (&'static str, String)> {
    let stem = prop::sample::select(vec!["phylogeny", "orogeny", "molecular phylogeny"]);
    let ending = prop::sample::select(vec![
        "y", "ies", "ys", "ie", "iess", "iesy", "es", "ic", "yies", "",
    ]);
    (stem, ending).prop_map(|(term, ending)| {
        let stem = term.trim_end_matches('y');
        (term, format!("{stem}{ending}"))
    })
}

proptest! {
    /// Of the words like an offered term that changes in its plural, the
    /// gate takes the term, words that hold it, and the plural, and refuses
    /// any other as not offered.
    #[test]
    fn a_plural_is_let_in_only_as_its_terms((term, word) in any_near_plural()) {
        let proposal = Proposal {
            heard: word.replace("phyl", "fil"),
            replacement: word.clone(),
            at: None,
            words: HeardWords::Suspect,
            yes: Yes::Sure,
        };
        let offered = [Offered { window: proposal.heard.clone(), term: term.to_owned() }];
        let gated = gate(&proposal.heard, &offered, std::slice::from_ref(&proposal));
        let taken = word.contains(term) || plain_plural(&word, term);
        let refused = gated.decisions()[0].rejection() == Some(Rejection::NotOffered);
        prop_assert_eq!(refused, !taken, "{:?}", gated);
    }
}

/// `case` with every proposal put twice, those `known` says on words that
/// are all known, so a fix stopped for its known words is often in the way
/// of the same one on suspect words.
fn put_twice(mut case: Case, known: Vec<bool>) -> Case {
    case.proposals.extend(case.proposals.clone());
    for (proposal, _) in case.proposals.iter_mut().zip(known).filter(|(_, k)| *k) {
        proposal.words = HeardWords::AllKnown;
    }
    case
}

/// A case put twice ([`put_twice`]). The cases are those that apply the most
/// fixes, and any text.
fn any_known_case() -> impl Strategy<Value = Case> {
    let case = prop_oneof![any_held_case(), any_doubled_case(), any_text_case()];
    (case, prop::collection::vec(any::<bool>(), 8)).prop_map(|(case, known)| put_twice(case, known))
}

/// A case put twice ([`put_twice`]) that names places, with earlier fixes
/// in place, as clean-up asks.
fn any_known_earlier_case() -> impl Strategy<Value = (Case, Vec<Earlier>)> {
    (any_earlier_case(), prop::collection::vec(any::<bool>(), 12))
        .prop_map(|((case, earlier), known)| (put_twice(case, known), earlier))
}

/// `case` with the proposals `unsure` says a yes the model wasn't sure of.
fn some_unsure(mut case: Case, unsure: Vec<bool>) -> Case {
    for (proposal, _) in case.proposals.iter_mut().zip(unsure).filter(|(_, u)| *u) {
        proposal.yes = Yes::Unsure;
    }
    case
}

/// A known case ([`any_known_case`]) with some of its yeses unsure, on known
/// words and on suspect ones.
fn any_unsure_case() -> impl Strategy<Value = Case> {
    (any_known_case(), prop::collection::vec(any::<bool>(), 8))
        .prop_map(|(case, unsure)| some_unsure(case, unsure))
}

/// The same with places named and earlier fixes in place
/// ([`any_known_earlier_case`]).
fn any_unsure_earlier_case() -> impl Strategy<Value = (Case, Vec<Earlier>)> {
    let unsure = prop::collection::vec(any::<bool>(), 12);
    (any_known_earlier_case(), unsure)
        .prop_map(|((case, earlier), unsure)| (some_unsure(case, unsure), earlier))
}

/// What `gate` decides on each of `case`'s proposals by the contract, from
/// its answers where no words are known and every yes is sure: each proposal
/// is put to it with those before it that rules 6 and 7 didn't refuse. If
/// it's applied there and changes its words, it's refused as known where its
/// words are, or else as unsure where its yes is.
fn decided_with_checks(case: &Case, gate: impl Fn(&[Proposal]) -> Gated) -> Vec<Decision> {
    let mut kept: Vec<Proposal> = Vec::new();
    let mut want = Vec::new();
    for proposal in &case.proposals {
        let suspect = Proposal {
            words: HeardWords::Suspect,
            yes: Yes::Sure,
            ..proposal.clone()
        };
        let mut asked = kept.clone();
        asked.push(suspect.clone());
        let gated = gate(&asked);
        let decision = gated.decisions().last().unwrap().clone();
        let changes = decision
            .applied()
            .is_some_and(|f| f.heard() != f.replacement());
        let rule = match (proposal.words, proposal.yes) {
            _ if !changes => None,
            (HeardWords::AllKnown, _) => Some(Rejection::KnownWords),
            (HeardWords::Suspect, Yes::Unsure) => Some(Rejection::UnsureYes),
            (HeardWords::Suspect, Yes::Sure) => None,
        };
        if let Some(rule) = rule {
            want.push(Decision::rejected(rule, decision.similarity()));
        } else {
            kept.push(suspect);
            want.push(decision);
        }
    }
    want
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    /// Words that are all known stop exactly the fixes that would change
    /// them, and a fix stopped so leaves every other decision as it was.
    #[test]
    fn known_words_stop_only_their_own_fix(case in any_known_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        let want = decided_with_checks(&case, |asked| gate(&case.chunk, &case.offered, asked));
        prop_assert_eq!(gated.decisions(), want);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// So does an unsure yes, which is named as unsure only where its words
    /// aren't all known.
    #[test]
    fn an_unsure_yes_stops_only_its_own_fix(case in any_unsure_case()) {
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        let want = decided_with_checks(&case, |asked| gate(&case.chunk, &case.offered, asked));
        prop_assert_eq!(gated.decisions(), want);
        prop_assert_eq!(problems(&case, &gated), Vec::<String>::new());
    }

    /// The same holds of an unsure yes where the proposals name their places
    /// and earlier fixes are in place.
    #[test]
    fn an_unsure_yes_stops_only_its_own_fix_beside_earlier_ones(
        (case, earlier) in any_unsure_earlier_case()
    ) {
        let changed = Changed::new(&case.chunk, earlier.clone()).unwrap();
        let gated = gate_changed(&changed, &case.offered, &case.proposals);
        let want =
            decided_with_checks(&case, |asked| gate_changed(&changed, &case.offered, asked));
        prop_assert_eq!(gated.decisions(), want);
        prop_assert_eq!(earlier_problems(&case, &earlier, &gated), Vec::<String>::new());
    }

    /// The same holds where the proposals name their places and earlier
    /// fixes are in place.
    #[test]
    fn known_words_stop_only_their_own_fix_beside_earlier_ones(
        (case, earlier) in any_known_earlier_case()
    ) {
        let changed = Changed::new(&case.chunk, earlier.clone()).unwrap();
        let gated = gate_changed(&changed, &case.offered, &case.proposals);
        let want =
            decided_with_checks(&case, |asked| gate_changed(&changed, &case.offered, asked));
        prop_assert_eq!(gated.decisions(), want);
        prop_assert_eq!(earlier_problems(&case, &earlier, &gated), Vec::<String>::new());
    }
}

/// How many of `gated`'s proposals `rule` stopped, and how many applied
/// where `plain`, the same with nothing for that rule to stop, had them
/// already changed.
fn stopped_and_freed(rule: Rejection, gated: &Gated, plain: &Gated) -> (usize, usize) {
    let (mut stopped, mut freed) = (0, 0);
    for (decision, was) in gated.decisions().iter().zip(plain.decisions()) {
        stopped += usize::from(decision.rejection() == Some(rule));
        freed += usize::from(
            decision.applied().is_some() && was.rejection() == Some(Rejection::AlreadyChanged),
        );
    }
    (stopped, freed)
}

/// `case` with no words known.
fn all_suspect(case: &Case) -> Case {
    let mut suspect = case.clone();
    for proposal in &mut suspect.proposals {
        proposal.words = HeardWords::Suspect;
    }
    suspect
}

/// The known cases refuse proposals for their known words, some of them in
/// the way of another that is applied, so their property isn't passing on
/// cases where the rule never matters.
#[test]
fn the_known_cases_stop_fixes_and_free_their_words() {
    let mut runner = TestRunner::deterministic();
    let (mut stopped, mut freed) = (0, 0);
    for _ in 0..1024 {
        let case = any_known_case().new_tree(&mut runner).unwrap().current();
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        let plain = gate(&case.chunk, &case.offered, &all_suspect(&case).proposals);
        let (s, f) = stopped_and_freed(Rejection::KnownWords, &gated, &plain);
        stopped += s;
        freed += f;
    }
    // 304 stopped and 83 freed with this seed.
    assert!(stopped >= 200, "{stopped} stopped"); // check-bound
    assert!(freed >= 50, "{freed} freed"); // check-bound
}

/// So do the known cases with earlier fixes, among them ones with an earlier
/// fix in place.
#[test]
fn the_known_cases_beside_earlier_fixes_stop_and_free_too() {
    let mut runner = TestRunner::deterministic();
    let (mut stopped, mut freed) = (0, 0);
    for _ in 0..1024 {
        let (case, earlier) = any_known_earlier_case()
            .new_tree(&mut runner)
            .unwrap()
            .current();
        if earlier.is_empty() {
            continue;
        }
        let changed = Changed::new(&case.chunk, earlier).unwrap();
        let ask = |case: &Case| gate_changed(&changed, &case.offered, &case.proposals);
        let plain = ask(&all_suspect(&case));
        let (s, f) = stopped_and_freed(Rejection::KnownWords, &ask(&case), &plain);
        stopped += s;
        freed += f;
    }
    // 104 stopped and 35 freed with this seed.
    assert!(stopped >= 70, "{stopped} stopped"); // check-bound
    assert!(freed >= 20, "{freed} freed"); // check-bound
}

/// `case` with every yes sure.
fn all_sure(case: &Case) -> Case {
    let mut sure = case.clone();
    for proposal in &mut sure.proposals {
        proposal.yes = Yes::Sure;
    }
    sure
}

/// The unsure cases refuse proposals for their unsure yes, some of them in
/// the way of another that is applied, so their property isn't passing on
/// cases where the rule never matters.
#[test]
fn the_unsure_cases_stop_fixes_and_free_their_words() {
    let mut runner = TestRunner::deterministic();
    let (mut stopped, mut freed) = (0, 0);
    for _ in 0..1024 {
        let case = any_unsure_case().new_tree(&mut runner).unwrap().current();
        let gated = gate(&case.chunk, &case.offered, &case.proposals);
        let plain = gate(&case.chunk, &case.offered, &all_sure(&case).proposals);
        let (s, f) = stopped_and_freed(Rejection::UnsureYes, &gated, &plain);
        stopped += s;
        freed += f;
    }
    // 200 stopped and 37 freed with this seed.
    assert!(stopped >= 130, "{stopped} stopped"); // check-bound
    assert!(freed >= 25, "{freed} freed"); // check-bound
}

/// So do the unsure cases with earlier fixes, among them ones with an
/// earlier fix in place.
#[test]
fn the_unsure_cases_beside_earlier_fixes_stop_and_free_too() {
    let mut runner = TestRunner::deterministic();
    let (mut stopped, mut freed) = (0, 0);
    for _ in 0..1024 {
        let (case, earlier) = any_unsure_earlier_case()
            .new_tree(&mut runner)
            .unwrap()
            .current();
        if earlier.is_empty() {
            continue;
        }
        let changed = Changed::new(&case.chunk, earlier).unwrap();
        let ask = |case: &Case| gate_changed(&changed, &case.offered, &case.proposals);
        let (s, f) = stopped_and_freed(Rejection::UnsureYes, &ask(&case), &ask(&all_sure(&case)));
        stopped += s;
        freed += f;
    }
    // 54 stopped and 7 freed with this seed.
    assert!(stopped >= 35, "{stopped} stopped"); // check-bound
    assert!(freed >= 4, "{freed} freed"); // check-bound
}
