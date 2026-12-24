//! The gate's rules one at a time, on invented text: each refusal, each
//! boundary of the span match, the threshold, and how fixes are placed.

use super::*;

/// An offered candidate: `term` for the chunk's `window`.
fn offer(window: &str, term: &str) -> Offered {
    Offered {
        window: window.to_owned(),
        term: term.to_owned(),
    }
}

/// A proposal to replace `heard` with `replacement`.
fn propose(heard: &str, replacement: &str) -> Proposal {
    Proposal {
        heard: heard.to_owned(),
        replacement: replacement.to_owned(),
        at: None,
        words: HeardWords::Suspect,
        yes: Yes::Sure,
    }
}

/// A proposal to replace `heard` with `replacement` at `at` only.
fn propose_at(heard: &str, replacement: &str, at: Range<usize>) -> Proposal {
    Proposal {
        at: Some(at),
        ..propose(heard, replacement)
    }
}

/// The C1 score of `heard` against `replacement`.
fn score(heard: &str, replacement: &str) -> Similarity {
    letter_similarity(heard, replacement).unwrap()
}

/// The one decision the gate makes on `proposal` alone.
fn one(chunk: &str, offered: &[Offered], proposal: Proposal) -> Decision {
    let gated = gate(chunk, offered, &[proposal]);
    let [decision] = gated.decisions() else {
        panic!("{gated:?}")
    };
    decision.clone()
}

/// The amlodipine candidate the tests offer.
fn amlodipine() -> Offered {
    offer("amylo diping", "amlodipine")
}

/// A proposal that passes every rule is applied where its span is, through
/// the candidate offered, and the revised text has the replacement.
#[test]
fn a_proposal_that_passes_every_rule_is_applied() {
    let chunk = "start amylo diping daily";
    let gated = gate(
        chunk,
        &[amlodipine()],
        &[propose("amylo diping", "amlodipine")],
    );
    let similarity = score("amylo diping", "amlodipine");
    let fix = AppliedFix::new(
        6..18,
        "amylo diping",
        "amlodipine",
        &amlodipine(),
        similarity,
    );
    assert_eq!(
        gated,
        Gated {
            decisions: vec![Decision {
                similarity: Some(similarity),
                verdict: Verdict::Applied(fix),
            }],
            text: "start amlodipine daily".to_owned(),
        }
    );
}

/// A span of punctuation is refused before C1, which would score it 1
/// against punctuation; even an offered candidate of punctuation doesn't
/// let it through.
#[test]
fn a_span_with_no_letters_is_refused_before_c1() {
    let decision = one("well !! then", &[offer("!!", "--")], propose("!!", "--"));
    assert_eq!(decision, Decision::rejected(Rejection::EmptySpan, None));
}

/// An offered term of punctuation is inside no replacement, though in
/// Python an empty string is inside every one.
#[test]
fn a_term_with_no_letters_counts_for_nothing() {
    let decision = one(
        "start amylo diping daily",
        &[offer("amylo diping", "!!")],
        propose("amylo diping", "amlodipine"),
    );
    let similarity = score("amylo diping", "amlodipine");
    assert_eq!(
        decision,
        Decision::rejected(Rejection::NotOffered, Some(similarity))
    );
}

/// A span that isn't in the chunk is refused, and no score is taken.
#[test]
fn a_span_not_in_the_chunk_is_refused() {
    let decision = one(
        "start the tablets daily",
        &[amlodipine()],
        propose("amylo diping", "amlodipine"),
    );
    assert_eq!(decision, Decision::rejected(Rejection::SpanNotFound, None));
}

/// Whether `heard` is found in `chunk`, for the boundary tests.
fn found(chunk: &str, heard: &str) -> bool {
    matches(chunk, heard).next().is_some()
}

/// A span inside a longer word isn't found: a letter, digit or apostrophe
/// next to it is part of the word.
#[test]
fn a_span_inside_a_word_is_not_found() {
    let inside = [
        ("the oedema", "edema"),
        ("the edemas", "edema"),
        ("over 1000", "100"),
        ("the dose's size", "dose"),
        ("the 'dose", "dose"),
        // Python's ignore-case word class holds these four too.
        ("\u{130}buprofen", "buprofen"),
        ("\u{131}buprofen", "buprofen"),
        ("\u{17F}buprofen", "buprofen"),
        ("x\u{212A}", "x"),
    ];
    let found: Vec<_> = inside.iter().filter(|(c, h)| found(c, h)).collect();
    assert_eq!(found, Vec::<&(&str, &str)>::new());
}

/// A span next to punctuation other than an apostrophe, or at either end of
/// the chunk, is found: "up" in "follow-up", as in the bench.
#[test]
fn a_span_next_to_other_punctuation_is_found() {
    let edges = [
        ("a follow-up", "up"),
        ("edema, then", "edema"),
        ("(edema)", "edema"),
        ("edema", "edema"),
        ("over 100.", "100"),
        ("\u{e9}dema", "dema"),
    ];
    let missed: Vec<_> = edges.iter().filter(|(c, h)| !found(c, h)).collect();
    assert_eq!(missed, Vec::<&(&str, &str)>::new());
}

/// The span is matched ignoring case, and the fix keeps the chunk's own
/// text as the part it replaced.
#[test]
fn the_span_is_matched_ignoring_case() {
    let gated = gate(
        "start Amylo Diping daily",
        &[amlodipine()],
        &[propose("AMYLO diping", "amlodipine")],
    );
    let fixes: Vec<_> = gated.applied().map(|f| (f.range(), f.heard())).collect();
    assert_eq!(fixes, [(6..18, "Amylo Diping")]);
}

/// Case is matched by simple lowercase, as Python's: the dotted capital I
/// matches "i", though its full lowercase is two characters.
#[test]
fn a_dotted_capital_i_matches_i() {
    assert_eq!(
        matches("x İbuprofen y", "ibuprofen").collect::<Vec<_>>(),
        vec![2..12]
    );
}

/// A side C1 won't compare is refused, with no score.
#[test]
fn a_replacement_too_long_to_compare_is_refused() {
    let long = "amlodipine ".repeat(20);
    let decision = one(
        "start amylo diping daily",
        &[amlodipine()],
        propose("amylo diping", &long),
    );
    assert_eq!(decision, Decision::rejected(Rejection::TooLong, None));
}

/// A score exactly on the threshold passes: "hyperprofen" against
/// "ibuprofen" is 0.6 to the last bit.
#[test]
fn a_score_on_the_threshold_passes() {
    let gated = gate(
        "take hyperprofen",
        &[offer("hyperprofen", "ibuprofen")],
        &[propose("hyperprofen", "ibuprofen")],
    );
    // Equal to the last bit, so the test is of the comparison, not of a
    // score near it.
    assert_eq!(
        score("hyperprofen", "ibuprofen").value().to_bits(),
        SIMILARITY_MIN.to_bits()
    );
    assert_eq!(gated.text(), "take ibuprofen");
}

/// A score just under the threshold is refused at full precision, with the
/// score kept for the log: 25 of 42 letters a side matched is 0.5952, which
/// the bench's rounded score (0.60) let through.
#[test]
fn a_score_under_the_threshold_is_refused_at_full_precision() {
    let heard = format!("{}{}", "a".repeat(25), "x".repeat(17));
    let replacement = format!("{}{}", "a".repeat(25), "y".repeat(17));
    let decision = one(
        &format!("say {heard} now"),
        &[offer(&heard, &replacement)],
        propose(&heard, &replacement),
    );
    let similarity = score(&heard, &replacement);
    assert!(
        (similarity.value() - 50.0 / 84.0).abs() < 1e-12,
        "{similarity:?}"
    );
    assert_eq!(
        decision,
        Decision::rejected(Rejection::Dissimilar, Some(similarity))
    );
}

/// A replacement holding no offered term is refused, however alike it is.
#[test]
fn a_replacement_with_no_offered_term_is_refused() {
    let decision = one(
        "start amylo diping daily",
        &[amlodipine()],
        propose("amylo diping", "amylodipine"),
    );
    let similarity = score("amylo diping", "amylodipine");
    assert_eq!(
        decision,
        Decision::rejected(Rejection::NotOffered, Some(similarity))
    );
}

/// An offered term inside the replacement doesn't count when its window
/// shares no word with the span: it was offered for other words.
#[test]
fn a_term_offered_for_other_words_is_refused() {
    let decision = one(
        "the amylo diping and amlo dipine",
        &[offer("amlo dipine", "amlodipine")],
        propose("amylo diping", "amlodipine"),
    );
    let similarity = score("amylo diping", "amlodipine");
    assert_eq!(
        decision,
        Decision::rejected(Rejection::WindowElsewhere, Some(similarity))
    );
}

/// A window sharing one word with the span is enough, and the term is
/// found in the replacement's letters whatever its case and spacing.
#[test]
fn one_shared_word_and_the_terms_letters_are_enough() {
    let gated = gate(
        "the amylo diping dose",
        &[offer("diping dose", "Amlo-Dipine")],
        &[propose("amylo diping", "amlo dipine")],
    );
    assert_eq!(gated.text(), "the amlo dipine dose");
}

/// The fix records the first candidate that passes both rules 3 and 4,
/// after one whose window is elsewhere.
#[test]
fn the_fix_names_the_candidate_that_let_it_through() {
    let elsewhere = offer("amlo dipine", "amlodipine");
    let here = offer("amylo", "amlodipine");
    let gated = gate(
        "the amylo diping and amlo dipine",
        &[elsewhere, here.clone()],
        &[propose("amylo diping", "amlodipine")],
    );
    let offered: Vec<_> = gated.applied().map(AppliedFix::offered).collect();
    assert_eq!(offered, [&here]);
}

/// The gate's decision on a yes to `term`, offered for all of `heard`.
fn yes(heard: &str, term: &str) -> Decision {
    one(heard, &[offer(heard, term)], propose(heard, term))
}

/// A term the span holds already is refused, with its score: beside
/// another word, in a hyphenated word, and in its plural. Each is a fix T2
/// applied that lost a word or a plural.
#[test]
fn a_term_the_span_already_holds_is_refused() {
    for (heard, term) in [
        ("a mass extinction", "mass extinction"),
        ("across Wallace's line", "Wallace's Line"),
        ("mid-Holocene", "Holocene"),
        ("prokaryotes", "prokaryote"),
        ("orogenies", "orogeny"),
        ("the mass extinctions", "mass extinction"),
    ] {
        assert_eq!(
            yes(heard, term),
            Decision::rejected(Rejection::TermHeard, Some(score(heard, term))),
            "{heard}"
        );
    }
}

/// A span that's exactly the term, but for case and punctuation, loses
/// nothing to it, so its fix is let through.
#[test]
fn a_span_that_is_the_term_is_let_through() {
    for (heard, term) in [("wallace's line", "Wallace's Line"), ("glp 1", "GLP-1")] {
        assert_eq!(yes(heard, term).rejection(), None, "{heard}");
    }
}

/// A replacement with the span's own words changes only their case or
/// punctuation, so nothing is lost and it's let through.
#[test]
fn a_replacement_with_the_same_words_is_let_through() {
    let gated = gate(
        "across wallace's line",
        &[offer("across wallace's line", "Wallace's Line")],
        &[propose("across wallace's line", "across Wallace's Line")],
    );
    assert_eq!(gated.text(), "across Wallace's Line");
}

/// Another candidate for the same words still lets the fix through, and is
/// the one it records: "failure" is there already, and "congestive heart
/// failure" isn't.
#[test]
fn a_candidate_not_yet_heard_lets_the_fix_through() {
    let heard = "congested heart failure";
    let longer = offer(heard, "congestive heart failure");
    let decision = one(
        heard,
        &[offer(heard, "heart failure"), longer.clone()],
        propose(heard, "congestive heart failure"),
    );
    assert_eq!(decision.applied().map(AppliedFix::offered), Some(&longer));
}

/// A term already heard is the reason given whichever order the candidates
/// come in: one offered for other words, before it or after it, doesn't
/// hide it.
#[test]
fn a_term_already_heard_is_named_over_one_offered_elsewhere() {
    let held = offer("prokaryotes", "prokaryote");
    let elsewhere = offer("other words", "prokaryote");
    for offered in [[held.clone(), elsewhere.clone()], [elsewhere, held]] {
        let decision = one(
            "prokaryotes",
            &offered,
            propose("prokaryotes", "prokaryote"),
        );
        assert_eq!(decision.rejection(), Some(Rejection::TermHeard));
    }
}

/// The rules are checked in the bench's order: a span that isn't found is
/// refused for that, though its score would also fail.
#[test]
fn a_missing_span_is_refused_before_its_score() {
    let decision = one(
        "start",
        &[amlodipine()],
        propose("bloody pine", "amlodipine"),
    );
    assert_eq!(decision, Decision::rejected(Rejection::SpanNotFound, None));
}

/// And a score under the threshold is refused for that, though no term was
/// offered either.
#[test]
fn a_low_score_is_refused_before_the_terms() {
    let decision = one("a bloody pine", &[], propose("bloody pine", "beta blocker"));
    let similarity = score("bloody pine", "beta blocker");
    assert_eq!(
        decision,
        Decision::rejected(Rejection::Dissimilar, Some(similarity))
    );
}

/// The same fix proposed twice, for a span the chunk has once, is applied
/// once: the second has nothing left to change.
#[test]
fn a_second_fix_of_the_same_words_is_already_changed() {
    let gated = gate(
        "Inhale twice",
        &[offer("Inhale", "inhaler")],
        &[propose("Inhale", "inhaler"), propose("Inhale", "inhaler")],
    );
    let rejections: Vec<_> = gated.decisions().iter().map(Decision::rejection).collect();
    assert_eq!(rejections, [None, Some(Rejection::AlreadyChanged)]);
    assert_eq!(gated.text(), "inhaler twice");
}

/// The already-changed refusal keeps the score the proposal passed with.
#[test]
fn an_already_changed_refusal_keeps_its_score() {
    let gated = gate(
        "Inhale twice",
        &[offer("Inhale", "inhaler")],
        &[propose("Inhale", "inhaler"), propose("Inhale", "inhaler")],
    );
    assert_eq!(
        gated.decisions()[1],
        Decision::rejected(Rejection::AlreadyChanged, Some(score("Inhale", "inhaler")))
    );
}

/// With the span in the chunk twice, the second proposal fixes the second
/// place.
#[test]
fn a_second_fix_takes_the_next_place_the_span_is() {
    let gated = gate(
        "Inhale, then Inhale",
        &[offer("Inhale", "inhaler")],
        &[propose("Inhale", "inhaler"), propose("Inhale", "inhaler")],
    );
    let ranges: Vec<_> = gated.applied().map(AppliedFix::range).collect();
    assert_eq!(ranges, [0..6, 13..19]);
    assert_eq!(gated.text(), "inhaler, then inhaler");
}

/// A later span that would overlap an earlier fix takes its next place
/// clear of it.
#[test]
fn a_fix_never_overlaps_an_earlier_one() {
    let gated = gate(
        "amylo diping then diping",
        &[amlodipine(), offer("diping", "dipine")],
        &[
            propose("amylo diping", "amlodipine"),
            propose("diping", "dipine"),
        ],
    );
    let ranges: Vec<_> = gated.applied().map(AppliedFix::range).collect();
    assert_eq!(ranges, [0..12, 18..24]);
    assert_eq!(gated.text(), "amlodipine then dipine");
}

/// A proposal that names its place is fixed there, even with the span
/// earlier in the chunk too.
#[test]
fn a_fix_goes_where_its_proposal_says() {
    let gated = gate(
        "Inhale, then Inhale",
        &[offer("Inhale", "inhaler")],
        &[propose_at("Inhale", "inhaler", 13..19)],
    );
    let applied: Vec<_> = gated.applied().collect();
    let [fix] = applied[..] else {
        panic!("{gated:?}")
    };
    assert_eq!(fix.range(), 13..19);
    assert_eq!(gated.text(), "Inhale, then inhaler");
}

/// A proposal whose place an earlier fix holds is already changed, though
/// the span is free elsewhere: it never moves to another occurrence.
#[test]
fn a_fix_whose_place_is_taken_does_not_move() {
    let gated = gate(
        "Inhale, then Inhale",
        &[offer("Inhale", "inhaler")],
        &[
            propose_at("Inhale", "inhaler", 0..6),
            propose_at("Inhale", "inhaler", 0..6),
        ],
    );
    let rejections: Vec<_> = gated.decisions().iter().map(Decision::rejection).collect();
    assert_eq!(rejections, [None, Some(Rejection::AlreadyChanged)]);
    assert_eq!(gated.text(), "inhaler, then Inhale");
}

/// A place the span isn't at, on word boundaries, finds nothing: a range
/// over other words, part of the span, inside a longer word, off a
/// character boundary or past the end.
#[test]
fn a_span_not_at_its_place_is_refused() {
    let chunk = "Inhale, then Inhalers é";
    let offered = [offer("Inhale", "inhaler")];
    for at in [8..14, 0..5, 1..7, 13..19, 22..23, 22..30, 30..36] {
        let decision = one(chunk, &offered, propose_at("Inhale", "inhaler", at.clone()));
        assert_eq!(
            decision,
            Decision::rejected(Rejection::SpanNotFound, None),
            "{at:?}"
        );
    }
    // The span at its place, ignoring case, is found.
    let found = one(chunk, &offered, propose_at("inhale", "inhaler", 0..6));
    assert_eq!(found.applied().map(AppliedFix::range), Some(0..6));
}

/// A fix's replacement is never matched by a later span: each is placed in
/// the chunk as given. In the bench's running text the second "edema" would
/// have been the one inside the first fix.
#[test]
fn a_later_span_is_never_found_inside_an_earlier_fix() {
    let gated = gate(
        "amylo diping and edema",
        &[
            offer("amylo diping", "amlodipine"),
            offer("edema", "oedema"),
        ],
        &[
            propose("amylo diping", "amlodipine edema"),
            propose("edema", "oedema"),
        ],
    );
    assert_eq!(gated.text(), "amlodipine edema and oedema");
}

/// A refused proposal leaves the text as it was, and the revised text is a
/// new value beside it.
#[test]
fn a_refused_proposal_leaves_the_text_as_it_was() {
    let chunk = String::from("start amylo diping daily");
    let gated = gate(&chunk, &[], &[propose("amylo diping", "amlodipine")]);
    assert_eq!(gated.text(), "start amylo diping daily");
    assert_eq!(chunk, "start amylo diping daily");
}

/// Ranges that share a byte overlap; ranges that only touch don't.
#[test]
fn ranges_overlap_only_when_they_share_a_byte() {
    let cases = [
        (0..3, 2..5, true),
        (0..3, 3..5, false),
        (3..5, 0..3, false),
        (1..2, 0..5, true),
    ];
    let got: Vec<_> = cases.iter().map(|(a, b, _)| overlap(a, b)).collect();
    let want: Vec<_> = cases.iter().map(|(.., w)| *w).collect();
    assert_eq!(got, want);
}

/// The words of a text are its runs of letters and digits, lowercased.
#[test]
fn words_are_runs_of_letters_and_digits() {
    let got: Vec<_> = words("Type-2 DIABETES, 500mg!")
        .into_iter()
        .map(|w| String::from_utf8(w).unwrap())
        .collect();
    assert_eq!(got, ["2", "500mg", "diabetes", "type"]);
}

/// A decision reports its score and verdict to the log: the score and the
/// fix for an applied one, the score and the rule for a refused one.
#[test]
fn a_decision_reports_its_score_and_verdict() {
    let gated = gate(
        "start amylo diping daily",
        &[amlodipine()],
        &[
            propose("amylo diping", "amlodipine"),
            propose("amylo diping", "amylodipine"),
        ],
    );
    let reported: Vec<_> = gated
        .decisions()
        .iter()
        .map(|d| (d.similarity(), d.verdict().clone()))
        .collect();
    let fix = gated.applied().next().unwrap().clone();
    assert_eq!(
        reported,
        [
            (
                Some(score("amylo diping", "amlodipine")),
                Verdict::Applied(fix)
            ),
            (
                Some(score("amylo diping", "amylodipine")),
                Verdict::Rejected(Rejection::NotOffered)
            ),
        ]
    );
}

/// A dotted capital I that matches "i" gives the same words as "i", so a
/// fix through a window of "inhale" replaces text that shares its word,
/// though Python's lowercase splits "İnhale" in two.
#[test]
fn a_dotted_capital_i_is_part_of_its_word() {
    let gated = gate(
        "İnhale then rest",
        &[offer("inhale", "inhaler")],
        &[propose("inhale", "inhaler")],
    );
    let fixes: Vec<_> = gated.applied().map(AppliedFix::heard).collect();
    assert_eq!(fixes, ["İnhale"]);
    assert_eq!(words("İnhale"), words("inhale"));
}

/// The candidates for "She has tyype two diabetes": a fix to "type", and
/// "type 2 diabetes" for "two diabetes".
fn diabetes() -> [Offered; 2] {
    [
        offer("tyype", "type"),
        offer("two diabetes", "type 2 diabetes"),
    ]
}

/// What the gate decided on each of `gated`'s proposals: `None` for
/// applied.
fn rejections(gated: &Gated) -> Vec<Option<Rejection>> {
    gated.decisions().iter().map(Decision::rejection).collect()
}

/// A fix whose replacement starts with the word an earlier fix put just
/// before it reads that word twice ("type type 2 diabetes"), so rule 5
/// refuses it, with the score it passed with.
#[test]
fn a_fix_that_repeats_an_earlier_fix_before_it_reads_twice() {
    let gated = gate(
        "She has tyype two diabetes",
        &diabetes(),
        &[
            propose("tyype", "type"),
            propose("two diabetes", "type 2 diabetes"),
        ],
    );
    let similarity = score("two diabetes", "type 2 diabetes");
    assert_eq!(
        gated.decisions()[1],
        Decision::rejected(Rejection::ReadsTwice, Some(similarity))
    );
    assert_eq!(gated.text(), "She has type two diabetes");
}

/// In the other order the later proposal is the one before: its
/// replacement is wholly the word after it, which alone is a term said
/// twice, but it makes the earlier fix start with the word before it, so
/// it's the one refused.
#[test]
fn a_fix_that_makes_an_earlier_fix_after_it_repeat_reads_twice() {
    let gated = gate(
        "She has tyype two diabetes",
        &diabetes(),
        &[
            propose("two diabetes", "type 2 diabetes"),
            propose("tyype", "type"),
        ],
    );
    assert_eq!(rejections(&gated), [None, Some(Rejection::ReadsTwice)]);
    assert_eq!(gated.text(), "She has tyype type 2 diabetes");
}

/// With a word between them, the same two fixes don't read a word twice,
/// and both are applied.
#[test]
fn fixes_apart_from_each_other_are_both_applied() {
    let gated = gate(
        "She has tyype and two diabetes",
        &diabetes(),
        &[
            propose("tyype", "type"),
            propose("two diabetes", "type 2 diabetes"),
        ],
    );
    assert_eq!(rejections(&gated), [None, None]);
    assert_eq!(gated.text(), "She has type and type 2 diabetes");
}

/// The T3 bench's fix: "type 2 diabetes" for "2 diabetes" just after
/// "type" in the chunk as given reads "type" twice.
#[test]
fn a_fix_that_repeats_the_word_before_it_reads_twice() {
    let offered = [offer("2 diabetes", "type 2 diabetes")];
    let proposal = propose("2 diabetes", "type 2 diabetes");
    let decision = one("She has type 2 diabetes", &offered, proposal.clone());
    assert_eq!(decision.rejection(), Some(Rejection::ReadsTwice));
    // With no "type" before it, the same fix is applied.
    let gated = gate("She has 2 diabetes", &offered, &[proposal]);
    assert_eq!(gated.text(), "She has type 2 diabetes");
}

/// Two words before, "type 2", are the replacement's first two: it reads
/// them twice. "type 1" before it isn't a repeat, so that's applied.
#[test]
fn a_fix_that_repeats_the_two_words_before_it_reads_twice() {
    let offered = [offer("two diabetes", "type 2 diabetes")];
    let proposal = propose("two diabetes", "type 2 diabetes");
    let decision = one("She has type 2 two diabetes", &offered, proposal.clone());
    assert_eq!(decision.rejection(), Some(Rejection::ReadsTwice));
    let gated = gate("She has type 1 two diabetes", &offered, &[proposal]);
    assert_eq!(gated.text(), "She has type 1 type 2 diabetes");
}

/// A replacement that ends with the word just after it, with a word of its
/// own before it, reads that word twice ("type 2 2 diabetes"); before
/// another word it's applied.
#[test]
fn a_fix_that_repeats_the_word_after_it_reads_twice() {
    let offered = [offer("type to", "type 2")];
    let proposal = propose("type to", "type 2");
    let decision = one("type to 2 diabetes", &offered, proposal.clone());
    assert_eq!(decision.rejection(), Some(Rejection::ReadsTwice));
    let gated = gate("type to 3 diabetes", &offered, &[proposal]);
    assert_eq!(gated.text(), "type 2 3 diabetes");
}

/// A replacement that is wholly the words beside it is a term said twice,
/// after them or before them, and is applied (#312).
#[test]
fn a_term_said_twice_is_applied() {
    let offered = [offer("horosemi de", "furosemide")];
    let proposal = propose("horosemi de", "furosemide");
    let after = gate(
        "Then furosemide horosemi de",
        &offered,
        std::slice::from_ref(&proposal),
    );
    assert_eq!(after.text(), "Then furosemide furosemide");
    let before = gate("Then horosemi de furosemide", &offered, &[proposal]);
    assert_eq!(before.text(), "Then furosemide furosemide");
}

/// A proposal refused for reading twice leaves its place free: a later
/// proposal for the same words is applied there.
#[test]
fn a_fix_refused_for_reading_twice_leaves_its_place() {
    let mut offered = diabetes().to_vec();
    offered.push(offer("two diabetes", "2 diabetes"));
    let gated = gate(
        "She has tyype two diabetes",
        &offered,
        &[
            propose("tyype", "type"),
            propose("two diabetes", "type 2 diabetes"),
            propose("two diabetes", "2 diabetes"),
        ],
    );
    assert_eq!(
        rejections(&gated),
        [None, Some(Rejection::ReadsTwice), None]
    );
    assert_eq!(gated.text(), "She has type 2 diabetes");
}

/// A proposal that names no place skips a match where it would read
/// twice and goes at the next one, as it skips one an earlier fix holds.
#[test]
fn a_fix_with_no_place_skips_a_match_where_it_reads_twice() {
    let gated = gate(
        "type 2 diabetes, then 2 diabetes",
        &[offer("2 diabetes", "type 2 diabetes")],
        &[propose("2 diabetes", "type 2 diabetes")],
    );
    assert_eq!(gated.text(), "type 2 diabetes, then type 2 diabetes");
}

/// A term said twice is applied even when its first word is also its last,
/// so it ends on the word the term before it starts with.
#[test]
fn a_term_said_twice_that_ends_as_it_starts_is_applied() {
    let offered = [offer("alpha beta alpa", "alpha beta alpha")];
    let gated = gate(
        "alpha beta alpha alpha beta alpa",
        &offered,
        &[propose_at("alpha beta alpa", "alpha beta alpha", 17..32)],
    );
    assert_eq!(gated.text(), "alpha beta alpha alpha beta alpha");
}

/// The beam's "type type 2 diabetes" for "tyipe to diabeetus", offered as
/// "type 2 diabetes", doubles "type" where its term doesn't: it reads
/// twice, with another word before it as well as at the chunk's start,
/// and keeps C1's score. Without the doubled word it's applied.
#[test]
fn a_fix_that_doubles_a_word_its_term_does_not_reads_twice() {
    let offered = [offer("tyipe to diabeetus", "type 2 diabetes")];
    let proposal = propose("tyipe to diabeetus", "type type 2 diabetes");
    for chunk in ["She has tyipe to diabeetus", "tyipe to diabeetus"] {
        let decision = one(chunk, &offered, proposal.clone());
        let similarity = score("tyipe to diabeetus", "type type 2 diabetes");
        assert_eq!(
            decision,
            Decision::rejected(Rejection::ReadsTwice, Some(similarity)),
            "{chunk}"
        );
    }
    let gated = gate(
        "She has tyipe to diabeetus",
        &offered,
        &[propose("tyipe to diabeetus", "type 2 diabetes")],
    );
    assert_eq!(gated.text(), "She has type 2 diabetes");
}

/// A doubled run of two words, across a comma, reads twice too.
#[test]
fn a_fix_that_doubles_two_words_reads_twice() {
    let offered = [offer("tyipe to diabeetus", "diabetes")];
    let proposal = propose("tyipe to diabeetus", "type 2, type 2 diabetes");
    let decision = one("She has tyipe to diabeetus", &offered, proposal);
    assert_eq!(decision.rejection(), Some(Rejection::ReadsTwice));
}

/// A term that doubles its own word, "beri beri", is applied on a yes, as
/// is a replacement that holds it with words of its own.
#[test]
fn a_term_that_doubles_its_own_word_is_applied() {
    let offered = [offer("bery bery", "beri beri")];
    let gated = gate(
        "She had bery bery",
        &offered,
        &[propose("bery bery", "beri beri")],
    );
    assert_eq!(gated.text(), "She had beri beri");
    let gated = gate(
        "She had bery bery",
        &offered,
        &[propose("bery bery", "beri beri, wet")],
    );
    assert_eq!(gated.text(), "She had beri beri, wet");
}

/// Offered both "beri" and "beri beri" for the same words, a yes on "beri
/// beri" goes through the term that holds its doubled word, though the
/// shorter one is offered first; with only the shorter one, it reads twice.
#[test]
fn a_term_that_holds_the_doubled_word_lets_it_through() {
    let offered = [offer("bery bery", "beri"), offer("bery bery", "beri beri")];
    let decision = one("bery bery", &offered, propose("bery bery", "beri beri"));
    assert_eq!(
        decision.applied().map(AppliedFix::offered),
        Some(&offered[1])
    );
    let decision = one(
        "bery bery",
        &offered[..1],
        propose("bery bery", "beri beri"),
    );
    assert_eq!(decision.rejection(), Some(Rejection::ReadsTwice));
}

/// A proposal whose every place an earlier fix holds is already changed,
/// even when it also doubles a word: rule 5 comes after.
#[test]
fn a_doubled_fix_on_changed_words_is_already_changed() {
    let offered = [offer("tyipe to diabeetus", "type 2 diabetes")];
    let gated = gate(
        "tyipe to diabeetus",
        &offered,
        &[
            propose("tyipe to diabeetus", "type 2 diabetes"),
            propose("tyipe to diabeetus", "type type 2 diabetes"),
        ],
    );
    assert_eq!(rejections(&gated), [None, Some(Rejection::AlreadyChanged)]);
}

/// Two doubled terms in one replacement need one candidate whose term
/// holds both: "beri beri" and "mahi mahi" offered apart don't let "beri
/// beri mahi mahi" through.
#[test]
fn a_fix_with_two_doubled_terms_needs_one_term_that_holds_both() {
    let heard = "bery bery mahy mahy";
    let replacement = "beri beri mahi mahi";
    let apart = [offer(heard, "beri beri"), offer(heard, "mahi mahi")];
    let decision = one(heard, &apart, propose(heard, replacement));
    assert_eq!(decision.rejection(), Some(Rejection::ReadsTwice));
    let together = [offer(heard, "beri beri mahi mahi")];
    let gated = gate(heard, &together, &[propose(heard, replacement)]);
    assert_eq!(gated.text(), replacement);
}

/// An earlier gate call's fix of `heard` in `chunk` (at its first place)
/// to `replacement`.
fn earlier(chunk: &str, heard: &str, replacement: &str) -> Earlier {
    let start = chunk.find(heard).unwrap();
    Earlier {
        range: start..start + heard.len(),
        replacement: replacement.to_owned(),
    }
}

/// `chunk` with the earlier fixes `fixes`, each `(heard, replacement)`.
fn changed<'c>(chunk: &'c str, fixes: &[(&str, &str)]) -> Changed<'c> {
    let earlier = fixes
        .iter()
        .map(|(heard, replacement)| earlier(chunk, heard, replacement))
        .collect();
    Changed::new(chunk, earlier).unwrap()
}

/// A proposal whose replacement starts with the word an earlier call's fix
/// put just before it reads that word twice, so rule 5 refuses it, with
/// the score it passed with, though that fix isn't one of this call's.
#[test]
fn a_fix_that_repeats_an_earlier_calls_fix_before_it_reads_twice() {
    let chunk = "She has tyype two diabetes";
    let gated = gate_changed(
        &changed(chunk, &[("tyype", "type")]),
        &diabetes(),
        &[propose("two diabetes", "type 2 diabetes")],
    );
    let similarity = score("two diabetes", "type 2 diabetes");
    assert_eq!(
        gated.decisions(),
        [Decision::rejected(Rejection::ReadsTwice, Some(similarity))]
    );
    assert_eq!(gated.text(), "She has type two diabetes");
}

/// A proposal that alone is a term said twice, but makes an earlier call's
/// fix after it start with the word before it, is refused: the earlier fix
/// is read again with it in place.
#[test]
fn a_fix_that_makes_an_earlier_calls_fix_repeat_reads_twice() {
    let chunk = "She has tyype two diabetes";
    let gated = gate_changed(
        &changed(chunk, &[("two diabetes", "type 2 diabetes")]),
        &diabetes(),
        &[propose("tyype", "type")],
    );
    assert_eq!(rejections(&gated), [Some(Rejection::ReadsTwice)]);
    assert_eq!(gated.text(), "She has tyype type 2 diabetes");
}

/// With a word between it and the earlier call's fix, the same proposal
/// is applied, and the revised text has both fixes.
#[test]
fn a_fix_apart_from_an_earlier_calls_fix_is_applied() {
    let chunk = "a tyype of two diabetes";
    let gated = gate_changed(
        &changed(chunk, &[("tyype", "type")]),
        &diabetes(),
        &[propose("two diabetes", "type 2 diabetes")],
    );
    assert_eq!(rejections(&gated), [None]);
    assert_eq!(gated.text(), "a type of type 2 diabetes");
}

/// Earlier fixes that already read a word twice among themselves (a chunk
/// changed before rule 5) refuse no proposal that leaves them as they
/// are, and still refuse one that reads twice beside them.
#[test]
fn earlier_fixes_that_already_read_twice_refuse_only_what_reads_twice_beside_them() {
    let chunk = "She has tyype two diabetes diabeetus tyype and amylo diping daily";
    let changed = changed(
        chunk,
        &[("tyype", "type"), ("two diabetes", "type 2 diabetes")],
    );
    let offered = [amlodipine(), offer("diabeetus tyype", "diabetes type")];
    let gated = gate_changed(
        &changed,
        &offered,
        &[
            propose("amylo diping", "amlodipine"),
            // It starts with "diabetes", the word just before it.
            propose("diabeetus tyype", "diabetes type"),
        ],
    );
    assert_eq!(rejections(&gated), [None, Some(Rejection::ReadsTwice)]);
    assert_eq!(
        gated.text(),
        "She has type type 2 diabetes diabeetus tyype and amlodipine daily"
    );
}

/// A proposal whose span overlaps an earlier call's fix has nothing left
/// to change there.
#[test]
fn a_fix_over_an_earlier_calls_fix_is_already_changed() {
    let chunk = "She has tyype two diabetes";
    let gated = gate_changed(
        &changed(chunk, &[("two diabetes", "type 2 diabetes")]),
        &[offer("tyype two", "type 2")],
        &[propose("tyype two", "type 2")],
    );
    assert_eq!(rejections(&gated), [Some(Rejection::AlreadyChanged)]);
    assert_eq!(gated.text(), "She has tyype type 2 diabetes");
}

/// With no earlier fix, the gate on a changed chunk decides as the plain
/// gate does.
#[test]
fn an_unchanged_chunk_is_gated_as_plain_text() {
    let chunk = "She has tyype two diabetes";
    let proposals = [
        propose("two diabetes", "type 2 diabetes"),
        propose("tyype", "type"),
    ];
    assert_eq!(
        gate_changed(&Changed::unchanged(chunk), &diabetes(), &proposals),
        gate(chunk, &diabetes(), &proposals)
    );
}

/// Earlier fixes given out of order are taken by where they start.
#[test]
fn earlier_fixes_may_come_in_any_order() {
    let chunk = "She has tyype two diabetes";
    let given = vec![
        earlier(chunk, "two diabetes", "type 2 diabetes"),
        earlier(chunk, "tyype", "type"),
    ];
    let changed = Changed::new(chunk, given).unwrap();
    assert_eq!(
        gate_changed(&changed, &[], &[]).text(),
        "She has type type 2 diabetes"
    );
}

/// An earlier fix the gate couldn't cut the text at is refused, named by
/// its range: empty, backwards, past the end, inside a character, or over
/// another earlier fix.
#[test]
fn an_earlier_fix_that_isnt_in_the_text_is_refused() {
    let chunk = "naïve dose";
    let fix = |range: Range<usize>| Earlier {
        range,
        replacement: "x".to_owned(),
    };
    // Empty, backwards, past the end, and inside "ï".
    let backwards = Range { start: 5, end: 2 };
    for bad in [3..3, backwards, 6..12, 2..3] {
        assert_eq!(
            Changed::new(chunk, vec![fix(bad.clone())]),
            Err(NotInText { range: bad })
        );
    }
    assert_eq!(
        Changed::new(chunk, vec![fix(7..11), fix(0..8)]),
        Err(NotInText { range: 7..11 })
    );
    assert_eq!(
        NotInText { range: 7..11 }.to_string(),
        "an earlier fix at bytes 7..11 can't be cut from the chunk's text: \
         it's empty, backwards, past the end, inside a character or over another"
    );
}

/// Earlier fixes that touch end to end are clear of each other.
#[test]
fn earlier_fixes_end_to_end_are_in_the_text() {
    let chunk = "abcd";
    let fix = |range: Range<usize>| Earlier {
        range,
        replacement: "x".to_owned(),
    };
    let changed = Changed::new(chunk, vec![fix(2..4), fix(0..2)]).unwrap();
    assert_eq!(gate_changed(&changed, &[], &[]).text(), "xx");
}

/// An earlier fix that already reads a word twice on one side still has
/// the other side checked: a proposal that makes it read twice there is
/// refused, though the proposal alone is a term said twice.
#[test]
fn a_doubling_on_one_side_of_an_earlier_fix_hides_none_on_the_other() {
    let offered = [offer("alfa betta", "alpha beta"), offer("bata", "beta")];
    let proposal = [propose("bata", "beta")];
    let doubled = "x alpha alfa betta bata";
    let gated = gate_changed(
        &changed(doubled, &[("alfa betta", "alpha beta")]),
        &offered,
        &proposal,
    );
    assert_eq!(rejections(&gated), [Some(Rejection::ReadsTwice)]);
    assert_eq!(gated.text(), "x alpha alpha beta bata");
}

/// A proposal that changes how an earlier fix reads twice on a side that
/// already did is refused: here the chunk's "type" before the earlier
/// "type 2 diabetes" reads one word twice, and making it "type 2" would
/// read two, though the proposal alone is a term said twice.
#[test]
fn a_longer_doubling_on_the_same_side_of_an_earlier_fix_is_refused() {
    let chunk = "the type two diabetes";
    let gated = gate_changed(
        &changed(chunk, &[("two diabetes", "type 2 diabetes")]),
        &[offer("type", "type 2")],
        &[propose("type", "type 2")],
    );
    assert_eq!(rejections(&gated), [Some(Rejection::ReadsTwice)]);
    assert_eq!(gated.text(), "the type type 2 diabetes");
}

/// A proposal that leaves an earlier fix's doubling as it reads (the same
/// words repeated, in another case) is applied.
#[test]
fn a_proposal_that_keeps_an_earlier_doubling_as_it_reads_is_applied() {
    let chunk = "the type two diabetes";
    let gated = gate_changed(
        &changed(chunk, &[("two diabetes", "type 2 diabetes")]),
        &[offer("type", "Type")],
        &[propose("type", "Type")],
    );
    assert_eq!(rejections(&gated), [None]);
    assert_eq!(gated.text(), "the Type type 2 diabetes");
}

/// `chunk`, with no fix in it, read after the chunk `before` and with
/// nothing after it.
fn after_chunk<'c>(chunk: &'c str, before: &'c Changed<'c>) -> Changed<'c> {
    Changed::unchanged(chunk).between(Some(before), None)
}

/// A proposal at the start of a chunk whose replacement starts with the
/// last word of the chunk before it reads that word twice across the
/// edge ("type type 2 diabetes"), so rule 5 refuses it, with its score.
#[test]
fn a_fix_that_repeats_the_last_word_of_the_chunk_before_reads_twice() {
    let before = Changed::unchanged("She has type");
    let gated = gate_changed(
        &after_chunk("two diabetes daily", &before),
        &diabetes(),
        &[propose("two diabetes", "type 2 diabetes")],
    );
    let similarity = score("two diabetes", "type 2 diabetes");
    assert_eq!(
        gated.decisions(),
        [Decision::rejected(Rejection::ReadsTwice, Some(similarity))]
    );
    // The revised text is the chunk's own: the neighbour isn't in it.
    assert_eq!(gated.text(), "two diabetes daily");
}

/// The chunk before is read with its fixes in place: a fix to "type" at
/// its end refuses a proposal that would repeat it.
#[test]
fn a_fix_that_repeats_a_fix_at_the_end_of_the_chunk_before_reads_twice() {
    let before = changed("She has tyype", &[("tyype", "type")]);
    let gated = gate_changed(
        &after_chunk("two diabetes daily", &before),
        &diabetes(),
        &[propose("two diabetes", "type 2 diabetes")],
    );
    assert_eq!(rejections(&gated), [Some(Rejection::ReadsTwice)]);
}

/// The same proposal after other words in the chunk before is applied.
#[test]
fn a_fix_after_other_words_in_the_chunk_before_is_applied() {
    let before = Changed::unchanged("She has a");
    let gated = gate_changed(
        &after_chunk("two diabetes daily", &before),
        &diabetes(),
        &[propose("two diabetes", "type 2 diabetes")],
    );
    assert_eq!(rejections(&gated), [None]);
    assert_eq!(gated.text(), "type 2 diabetes daily");
}

/// A proposal at the end of a chunk whose replacement ends with the first
/// word of the chunk after it, with words of its own before it, reads
/// that word twice across the edge.
#[test]
fn a_fix_that_repeats_the_first_word_of_the_chunk_after_reads_twice() {
    let after = Changed::unchanged("diabetes daily");
    let chunk = Changed::unchanged("She has two diabetes").between(None, Some(&after));
    let gated = gate_changed(
        &chunk,
        &diabetes(),
        &[propose("two diabetes", "type 2 diabetes")],
    );
    assert_eq!(rejections(&gated), [Some(Rejection::ReadsTwice)]);
}

/// A proposal that alone is a term said twice, but would make a fix at
/// the start of the chunk after it start with the word before it, is
/// refused: the neighbour's fix is read again with it in place.
#[test]
fn a_fix_that_makes_a_fix_in_the_chunk_after_repeat_reads_twice() {
    let after = changed("two diabetes daily", &[("two diabetes", "type 2 diabetes")]);
    let chunk = Changed::unchanged("She has tyype").between(None, Some(&after));
    let gated = gate_changed(&chunk, &diabetes(), &[propose("tyype", "type")]);
    assert_eq!(rejections(&gated), [Some(Rejection::ReadsTwice)]);
    assert_eq!(gated.text(), "She has tyype");
}

/// With a word between it and the neighbour's fix, the same proposal is
/// applied.
#[test]
fn a_fix_apart_from_a_fix_in_the_chunk_after_is_applied() {
    let after = changed("of two diabetes", &[("two diabetes", "type 2 diabetes")]);
    let chunk = Changed::unchanged("She has a tyype").between(None, Some(&after));
    let gated = gate_changed(&chunk, &diabetes(), &[propose("tyype", "type")]);
    assert_eq!(rejections(&gated), [None]);
    assert_eq!(gated.text(), "She has a type");
}

/// The neighbours are read only by rule 5: a span that is only in the
/// chunk before isn't found, and one in both is placed in the chunk's own
/// text, at its own bytes.
#[test]
fn a_neighbours_words_are_not_searched_for_the_span() {
    let before = Changed::unchanged("amylo diping");
    let missing = gate_changed(
        &after_chunk("then rest", &before),
        &[amlodipine()],
        &[propose("amylo diping", "amlodipine")],
    );
    assert_eq!(rejections(&missing), [Some(Rejection::SpanNotFound)]);
    let found = gate_changed(
        &after_chunk("start amylo diping daily", &before),
        &[amlodipine()],
        &[propose("amylo diping", "amlodipine")],
    );
    let ranges: Vec<_> = found
        .applied()
        .map(|f| (f.range().start, f.range().end))
        .collect();
    assert_eq!(ranges, [(6, 18)]);
    assert_eq!(found.text(), "start amlodipine daily");
}

/// Fixes that already read a word twice across the edge (a library from
/// before neighbours were read) refuse no proposal that leaves them as
/// they read.
#[test]
fn fixes_that_already_read_twice_across_the_edge_refuse_only_what_reads_twice() {
    let before = changed("She has tyype", &[("tyype", "type")]);
    let chunk = changed(
        "two diabetes and amylo diping daily",
        &[("two diabetes", "type 2 diabetes")],
    )
    .between(Some(&before), None);
    let gated = gate_changed(
        &chunk,
        &[amlodipine()],
        &[propose("amylo diping", "amlodipine")],
    );
    assert_eq!(rejections(&gated), [None]);
    assert_eq!(gated.text(), "type 2 diabetes and amlodipine daily");
}

/// A card's reading is put to the gate's test: it reads twice where it
/// would make a neighbour's fix read twice, not where other words are
/// beside it, and a range over an earlier fix is named back as not in the
/// text.
#[test]
fn a_reading_is_checked_against_the_fixes_beside_it() {
    let after = changed("two diabetes daily", &[("two diabetes", "type 2 diabetes")]);
    let chunk = changed("She has tyype", &[("She", "Sue")]).between(None, Some(&after));
    assert_eq!(would_read_twice(&chunk, 8..13, "type"), Ok(true));
    assert_eq!(would_read_twice(&chunk, 8..13, "tape"), Ok(false));
    assert_eq!(
        would_read_twice(&chunk, 0..7, "She has"),
        Err(NotInText { range: 0..7 })
    );
}

/// A replacement with an offered term's plural is let through, even one
/// that changes the term's last letter; a word that is only like the plural
/// is refused as not offered.
#[test]
fn an_offered_terms_plural_is_let_through() {
    let offered = [offer("filogenees", "phylogeny")];
    let chunk = "two filogenees here";
    let gated = gate(chunk, &offered, &[propose("filogenees", "phylogenies")]);
    assert_eq!(gated.text(), "two phylogenies here");
    let near = one(chunk, &offered, propose("filogenees", "phylogenie"));
    assert_eq!(near.rejection(), Some(Rejection::NotOffered));
}

/// A term with no ASCII letters counts for nothing in the plural too.
#[test]
fn the_plural_of_a_term_with_no_letters_counts_for_nothing() {
    let decision = one(
        "the bets",
        &[offer("the bets", "\u{3b2}")],
        propose("the bets", "the \u{3b2}s"),
    );
    assert_eq!(decision.rejection(), Some(Rejection::NotOffered));
}

/// A yes to replace `heard` with `replacement`, on words that are all
/// known.
fn on_known(heard: &str, replacement: &str) -> Proposal {
    Proposal {
        words: HeardWords::AllKnown,
        ..propose(heard, replacement)
    }
}

/// A yes on words that are all known is refused, with its score, and the
/// text stays; the same yes on suspect words is applied.
#[test]
fn a_yes_on_known_words_is_refused() {
    let offered = [offer("nailer", "inhaler")];
    let gated = gate("use the nailer", &offered, &[on_known("nailer", "inhaler")]);
    let score = Some(score("nailer", "inhaler"));
    assert_eq!(
        gated.decisions(),
        [Decision::rejected(Rejection::KnownWords, score)]
    );
    assert_eq!(gated.text(), "use the nailer");
    let gated = gate("use the nailer", &offered, &[propose("nailer", "inhaler")]);
    assert_eq!(gated.text(), "use the inhaler");
}

/// A yes stopped for its known words takes no place: another yes on words
/// that overlap them is applied, whichever comes first.
#[test]
fn a_yes_on_known_words_leaves_its_words_free() {
    let offered = [
        offer("bloody pine", "amlodipine"),
        offer("a bloody pine", "amlodipine"),
    ];
    let known = on_known("bloody pine", "amlodipine");
    let suspect = propose("a bloody pine", "amlodipine");
    for proposals in [[known.clone(), suspect.clone()], [suspect, known]] {
        let gated = gate("take a bloody pine", &offered, &proposals);
        assert_eq!(gated.text(), "take amlodipine", "{gated:?}");
    }
}

/// Every other rule comes first, so a yes one of them refuses keeps that
/// rule's name though its words are all known: some of those make no card.
#[test]
fn another_rule_is_named_before_known_words() {
    for (chunk, heard, term, rule) in [
        ("the table", "table", "amlodipine", Rejection::Dissimilar),
        (
            "a mass extinction",
            "a mass extinction",
            "mass extinction",
            Rejection::TermHeard,
        ),
        (
            "type to diabetes",
            "to diabetes",
            "type 2 diabetes",
            Rejection::ReadsTwice,
        ),
    ] {
        let decision = one(chunk, &[offer(heard, term)], on_known(heard, term));
        assert_eq!(decision.rejection(), Some(rule), "{heard}");
    }
    let gated = gate(
        "the nailer",
        &[offer("nailer", "inhaler")],
        &[propose("nailer", "inhaler"), on_known("nailer", "inhaler")],
    );
    assert_eq!(
        gated.decisions()[1].rejection(),
        Some(Rejection::AlreadyChanged)
    );
}

/// A yes that would leave known words exactly as they are changes nothing,
/// so there's nothing to check; one that changes only their case does.
#[test]
fn a_yes_that_changes_nothing_is_let_through_on_known_words() {
    let offered = [offer("inhaler", "inhaler")];
    let same = one("the inhaler", &offered, on_known("inhaler", "inhaler"));
    assert!(same.applied().is_some(), "{same:?}");
    let capital = one("the inhaler", &offered, on_known("inhaler", "Inhaler"));
    assert_eq!(capital.rejection(), Some(Rejection::KnownWords));
}

/// A yes the model wasn't sure of, to replace `heard` with `replacement`.
fn unsure(heard: &str, replacement: &str) -> Proposal {
    Proposal {
        yes: Yes::Unsure,
        ..propose(heard, replacement)
    }
}

/// The bar is the least probability that's enough: just below it a yes is
/// unsure, and a yes with no probability has nothing to judge it by.
#[test]
fn a_yes_is_sure_from_the_bar_up() {
    let given = [
        None,
        Some(1.0),
        Some(0.85),
        Some(0.85_f64.next_down()),
        Some(0.0),
    ]
    .map(Yes::given);
    let want = [Yes::Sure, Yes::Sure, Yes::Sure, Yes::Unsure, Yes::Unsure];
    assert_eq!(given, want);
}

/// An unsure yes is refused, with its score, and the text stays; the same
/// yes is applied when the model is sure.
#[test]
fn an_unsure_yes_is_refused() {
    let offered = [offer("amylo diping", "amlodipine")];
    let text = "take amylo diping";
    let gated = gate(text, &offered, &[unsure("amylo diping", "amlodipine")]);
    let score = Some(score("amylo diping", "amlodipine"));
    assert_eq!(
        gated.decisions(),
        [Decision::rejected(Rejection::UnsureYes, score)]
    );
    assert_eq!(gated.text(), text);
    let gated = gate(text, &offered, &[propose("amylo diping", "amlodipine")]);
    assert_eq!(gated.text(), "take amlodipine");
}

/// An unsure yes takes no place: another yes on words that overlap its own
/// is applied, whichever comes first.
#[test]
fn an_unsure_yes_leaves_its_words_free() {
    let offered = [
        offer("bloody pine", "amlodipine"),
        offer("a bloody pine", "amlodipine"),
    ];
    let stopped = unsure("bloody pine", "amlodipine");
    let sure = propose("a bloody pine", "amlodipine");
    for proposals in [[stopped.clone(), sure.clone()], [sure, stopped]] {
        let gated = gate("take a bloody pine", &offered, &proposals);
        assert_eq!(gated.text(), "take amlodipine", "{gated:?}");
    }
}

/// Every other rule comes first, known words too, so a yes one of them
/// refuses keeps that rule's name though the model wasn't sure of it.
#[test]
fn another_rule_is_named_before_an_unsure_yes() {
    let known = Proposal {
        yes: Yes::Unsure,
        ..on_known("nailer", "inhaler")
    };
    for (chunk, proposal, rule) in [
        (
            "the table",
            unsure("table", "amlodipine"),
            Rejection::Dissimilar,
        ),
        (
            "a mass extinction",
            unsure("a mass extinction", "mass extinction"),
            Rejection::TermHeard,
        ),
        (
            "type to diabetes",
            unsure("to diabetes", "type 2 diabetes"),
            Rejection::ReadsTwice,
        ),
        ("the nailer", known, Rejection::KnownWords),
    ] {
        let offered = [offer(&proposal.heard, &proposal.replacement)];
        let decision = one(chunk, &offered, proposal);
        assert_eq!(decision.rejection(), Some(rule), "{chunk}");
    }
}

/// An unsure yes that would leave the words exactly as they are changes
/// nothing, so there's nothing to check; one that changes only their case
/// does.
#[test]
fn an_unsure_yes_that_changes_nothing_is_let_through() {
    let offered = [offer("inhaler", "inhaler")];
    let same = one("the inhaler", &offered, unsure("inhaler", "inhaler"));
    assert!(same.applied().is_some(), "{same:?}");
    let capital = one("the inhaler", &offered, unsure("inhaler", "Inhaler"));
    assert_eq!(capital.rejection(), Some(Rejection::UnsureYes));
}
