//! What C4's lookup needs to know about a language: how common a word is,
//! how a phrase sounds, and which common word a misheard term may start
//! with; and what a fix needs to know, a term's plural. English is the one
//! language so far; its rules are the bench's.

use std::fmt;

use crate::phonetic::{Metaphone, Sounds};
use crate::plural;
use crate::words::{WordList, WordListError, Zipf};

/// A language's rules for the term lookup. `Send` and `Sync`, so one
/// language's rules, and a lookup built on them, can be shared with the
/// thread that runs the clean-up.
pub trait Language: fmt::Debug + Send + Sync {
    /// The language's code, as a pack names it (`en`). The lookup leaves
    /// out terms in any other language.
    fn code(&self) -> &'static str;

    /// How common `word` is. The lookup, and the test for heard words that
    /// are all known, ask only about one word as the lookup splits them:
    /// ASCII letters, digits, apostrophes and hyphens.
    fn zipf(&self, word: &str) -> Zipf;

    /// How `text` sounds, its words run together.
    fn sounds(&self, text: &str) -> Sounds;

    /// Whether a window may start on `word` although it's a function word:
    /// a misheard term often starts with one (English: "a", as in "a
    /// bloody pine").
    fn may_open_on(&self, word: &str) -> bool;

    /// `term` in its plural, if the words `heard` in its place end as one
    /// and the term has a regular plural that isn't in doubt: what a fix on
    /// those words writes. With `None` it writes the term as listed.
    fn plural_for(&self, heard: &str, term: &str) -> Option<String>;
}

/// English: wordfreq's English list and Double Metaphone.
#[derive(Debug)]
pub struct English {
    /// wordfreq's `large_en` list.
    words: WordList,
    /// Double Metaphone, uncapped.
    metaphone: Metaphone,
}

impl English {
    /// English's rules, with the word list unpacked from the copy built in
    /// (a few tenths of a second; build it once and share it).
    ///
    /// # Errors
    ///
    /// [`WordListError`] if the built-in word list is damaged.
    pub fn new() -> Result<Self, WordListError> {
        Ok(Self {
            words: WordList::english()?,
            metaphone: Metaphone::new(),
        })
    }
}

impl Language for English {
    fn code(&self) -> &'static str {
        "en"
    }

    fn zipf(&self, word: &str) -> Zipf {
        self.words.zipf(word)
    }

    fn sounds(&self, text: &str) -> Sounds {
        self.metaphone.sounds(text)
    }

    fn may_open_on(&self, word: &str) -> bool {
        word.eq_ignore_ascii_case("a")
    }

    fn plural_for(&self, heard: &str, term: &str) -> Option<String> {
        plural::for_heard(&self.words, heard, term)
    }
}

/// Whether `word` is the regular English plural of `singular`, both
/// lowercase: with "s"; with "es" after "s", "x", "z", "ch", "sh" or "o";
/// with "es" after a doubled last "s" or "z" ("quizzes"); or with "ies" for
/// a "y" after a consonant. After "ch" and "o" either
/// ending is regular ("epochs", "branches"; "ginkgos", "mosquitoes"), and so
/// is an "s" on such a "y", as a name takes it ("the Kennedys"). A plural of
/// any other kind ("phyla", "mice") isn't regular.
pub(crate) fn is_english_plural(word: &str, singular: &str) -> bool {
    let ends = |endings: &[&str]| endings.iter().any(|e| singular.ends_with(e));
    match word.strip_prefix(singular) {
        // "y" to "ies" is the one that changes the word itself.
        None => singular.strip_suffix('y').is_some_and(|stem| {
            stem.ends_with(|c: char| c.is_alphabetic() && !"aeiou".contains(c))
                && word.strip_prefix(stem) == Some("ies")
        }),
        Some("s") => !singular.is_empty() && !takes_only_es(singular),
        Some("es") => takes_only_es(singular) || ends(&["ch", "o"]),
        Some("ses") => ends(&["s"]),
        Some("zes") => ends(&["z"]),
        Some(_) => false,
    }
}

/// Whether the regular plural of `singular`, in lowercase, takes "es" and
/// never a bare "s": after "s", "x", "z" or "sh".
pub(crate) fn takes_only_es(singular: &str) -> bool {
    ["s", "x", "z", "sh"].iter().any(|e| singular.ends_with(e))
}

/// English's rules, built once for every test in the binary that needs
/// them: unpacking the word list takes a while.
#[cfg(test)]
pub(crate) fn english() -> &'static English {
    static ENGLISH: std::sync::LazyLock<English> =
        std::sync::LazyLock::new(|| English::new().expect("the built-in word list reads"));
    &ENGLISH
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In English a window may open on "a", in either case, and on no
    /// other function word.
    #[test]
    fn english_windows_may_open_on_a() {
        let english = english();
        assert!(english.may_open_on("a") && english.may_open_on("A"));
        assert!(!english.may_open_on("the") && !english.may_open_on("an"));
        assert_eq!(english.code(), "en");
    }

    /// The regular plurals, by ending.
    #[test]
    fn a_regular_plural_is_known_by_its_ending() {
        for (plural, singular) in [
            ("prokaryotes", "prokaryote"),
            ("nsaids", "nsaid"),
            ("quizzes", "quiz"),
            ("gasses", "gas"),
            ("epochs", "epoch"),
            ("ginkgos", "ginkgo"),
            ("assays", "assay"),
            ("kennedys", "kennedy"),
            ("viruses", "virus"),
            ("matrixes", "matrix"),
            ("waltzes", "waltz"),
            ("branches", "branch"),
            ("rashes", "rash"),
            ("mosquitoes", "mosquito"),
            ("phylogenies", "phylogeny"),
        ] {
            assert!(is_english_plural(plural, singular), "{plural}");
        }
    }

    /// Anything else isn't: the word itself, an irregular plural, another
    /// ending, and an ending the word doesn't take.
    #[test]
    fn other_forms_are_not_a_regular_plural() {
        for (word, singular) in [
            ("prokaryote", "prokaryote"),
            ("prokaryote", "prokaryotes"),
            ("prokaryotic", "prokaryote"),
            ("phyla", "phylum"),
            ("viruss", "virus"),
            ("matrixs", "matrix"),
            ("waltzs", "waltz"),
            ("rashs", "rash"),
            ("genees", "gene"),
            ("geneses", "gene"),
            ("genezes", "gene"),
            ("assaies", "assay"),
            ("glycoproteinies", "glycoprotein"),
            ("2ies", "2y"),
            ("ies", "y"),
            ("s", ""),
            ("es", ""),
        ] {
            assert!(!is_english_plural(word, singular), "{word}");
        }
    }
}
