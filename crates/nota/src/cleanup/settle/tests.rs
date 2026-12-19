use nota_core::{SampleIndex, TrackId};

use super::*;

/// The one chunk these tests read.
fn key() -> ChunkKey {
    ChunkKey {
        track: TrackId::new(0),
        start: SampleIndex::new(0),
    }
}

/// A chunk of `words`, with no log-probabilities.
fn chunk(words: &[&str]) -> Chunk {
    Chunk::new(key(), words.iter().map(|w| (*w, None))).unwrap()
}

/// The change of `first` to `last` of the chunk's words to `text`.
fn change(first: u32, last: u32, text: &str) -> Change {
    Change {
        chunk: key(),
        words: WordSpan::new(first, last).unwrap(),
        text: text.to_owned(),
    }
}

/// `change` narrowed in `chunk`, as the text it replaces and the text
/// replacing it.
fn read<'c>(chunk: &'c Chunk, change: &'c Change) -> (&'c str, &'c str) {
    let (range, replacement) = narrowed(chunk, change);
    (chunk.text().get(range).unwrap(), replacement)
}

/// A change widened over a word with a slash in it is read at the part
/// the gate checked: "fallow" for "follow", not "and/fallow", so the kept
/// "and" can't seem to read twice after the "and" before it.
#[test]
fn a_change_is_read_without_the_text_it_keeps_at_its_start() {
    let chunk = chunk(&["and", "and/fallow"]);
    let fix = change(1, 1, "and/follow");
    assert_eq!(read(&chunk, &fix), ("fallow", "follow"));
}

/// The kept text at the end goes too, back to the punctuation: a word's
/// trailing comma isn't part of what the gate checked.
#[test]
fn a_change_is_read_without_the_text_it_keeps_at_its_end() {
    let comma = chunk(&["take", "statins,", "daily"]);
    let fix = change(1, 1, "statin,");
    assert_eq!(read(&comma, &fix), ("statins", "statin"));
    let wide = chunk(&["beta/alfa", "beta", "gammaa"]);
    let fix = change(0, 2, "beta/alpha beta gamma");
    assert_eq!(read(&wide, &fix), ("alfa beta gammaa", "alpha beta gamma"));
}

/// Letters shared at either end are kept in what's read: they're inside a
/// word, which the gate never splits.
#[test]
fn a_change_is_never_cut_inside_a_word() {
    let chunk = chunk(&["take", "amylo", "diping"]);
    let fix = change(1, 2, "amlodipine");
    assert_eq!(read(&chunk, &fix), ("amylo diping", "amlodipine"));
}

/// A change that would be narrowed to nothing on one side (text only
/// taken out, or only put in) is read whole.
#[test]
fn a_change_narrowed_to_nothing_is_read_whole() {
    let chunk = chunk(&["the", "the-rapy"]);
    let fix = change(1, 1, "the-");
    assert_eq!(read(&chunk, &fix), ("the-rapy", "the-"));
}
