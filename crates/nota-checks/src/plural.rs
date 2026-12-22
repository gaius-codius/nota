//! Writing a term in the plural when the words it replaces were plural
//! ("priapulids" for "priopulids"), and finding it again in the text that
//! was written.
//!
//! The heard words are misheard, so no dictionary says what they're the
//! plural of: only their ending does. Where the ending or the term leaves a
//! doubt, the term is written as it's listed, since a plural nobody said is
//! worse than one that's lost.
//!
//! **The heard words are plural** if the last of them ends in "s", and:
//! - it doesn't end in "ss", nor have an apostrophe: a possessive isn't a
//!   plural;
//! - it isn't a word that only looks like one: an everyday word, or one in
//!   "us" or "is", whose singular is far rarer or missing in the word list
//!   ("always", "diabetes", "basis"), or one with a plural of its own there
//!   ("gas", "lens").
//!
//! **The term's plural is written** unless:
//! - its last word doesn't end in a letter ("GLP-1");
//! - it ends in the sound of an "s" itself ("lactose", "thorax") and the
//!   heard word doesn't end in that sound and "es": the "s" of "lack toes"
//!   is the term's own;
//! - its plural is irregular: the word list has the irregular one ("phyla",
//!   "leaves", "nuclei") as the commoner;
//! - it's plural already ("data", "larvae");
//! - it's in doubt, and the regular plural is missing from the word list or
//!   nearly unknown there ([`RARE_ZIPF`]). The doubt is an ending that's
//!   often irregular or already plural ("Opabinia", "stasis", "Siberian
//!   Traps", "casei"), or a last word with a capital, as a name has: an "s"
//!   heard at the end of a name is seldom a plural (the bench's "Narancos"
//!   was "Naranjo"). The list has "cameras", "lenses" and "Germans".
//!   Initials ("NSAIDs") aren't in doubt, but one capital alone is
//!   ("hepatitis B").

use std::ops::Range;

use crate::language::is_english_plural;
use crate::lookup::{EVERYDAY_ZIPF, RARE_ZIPF};
use crate::repeat;
use crate::words::WordList;

/// How much commoner (Zipf) an everyday word may be than its singular and
/// still be read as a plural: about 30 times. "Always" is over
/// 1,000 times commoner than itself without the "s"; a real plural is
/// seldom far from its singular.
const SINGULAR_GAP: f64 = 1.5;

/// How a plural heard ends, which says how the term's may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// In an "s" alone ("sperms").
    Bare,
    /// In "es" after the sound of an "s", as the plural of a word that
    /// ends in that sound does ("viruses", "branches").
    Sibilant,
}

/// `term` in its regular English plural, if the last of the words `heard`
/// ends as one and the term has one (the module's docs).
pub(crate) fn for_heard(list: &WordList, heard: &str, term: &str) -> Option<String> {
    let ending = heard_ending(list, repeat::words(heard).last()?)?;
    plural(list, term, ending)
}

/// How `word`, in lowercase, ends if it reads as a plural.
fn heard_ending(list: &WordList, word: &str) -> Option<Ending> {
    let singular = word.strip_suffix('s')?;
    // An apostrophe isn't a letter, so a possessive stops here.
    let letters = word.bytes().all(|b| b.is_ascii_lowercase());
    if !letters || singular.len() < 2 || singular.ends_with('s') || is_singular(list, word) {
        return None;
    }
    Some(if adds_syllable(word) {
        Ending::Sibilant
    } else {
        Ending::Bare
    })
}

/// Whether `word`, which ends in one "s", is a word that isn't a plural.
/// Few plurals end in "us" or "is", so a word that does is taken as one
/// only if its singular is known; any other word the list hardly knows is a
/// misheard one, with only its ending to go by.
fn is_singular(list: &WordList, word: &str) -> bool {
    let known = common(list, word);
    let singular = singular_zipf(list, word);
    let far_rarer = known - singular > SINGULAR_GAP;
    let own_plural = common(list, &format!("{word}es")) >= RARE_ZIPF;
    own_plural
        || (known >= EVERYDAY_ZIPF && far_rarer)
        || (ends(word, &["us", "is"]) && (singular < RARE_ZIPF || far_rarer))
}

/// Whether `plural` adds a syllable to a word that ends in the sound of an
/// "s" ("viruses", "branches").
fn adds_syllable(plural: &str) -> bool {
    ends(plural, &["ses", "xes", "zes", "ces", "shes", "ches"])
}

/// How common the commonest word is that `word` could be the plural of.
fn singular_zipf(list: &WordList, word: &str) -> f64 {
    let stripped = ["s", "es"].iter().filter_map(|e| word.strip_suffix(e));
    let to_y = word.strip_suffix("ies").map(|stem| format!("{stem}y"));
    stripped
        .map(str::to_owned)
        .chain(to_y)
        .map(|singular| list.zipf(&singular).value())
        .fold(0.0, f64::max)
}

/// `term` with its last word in its regular plural, if that word has one
/// that the heard `ending` can be.
fn plural(list: &WordList, term: &str, ending: Ending) -> Option<String> {
    let (span, singular) = repeat::spans(term).pop()?;
    if span.end != term.len() || !singular.chars().all(char::is_alphabetic) {
        return None;
    }
    let written = &term[span];
    if written.ends_with(char::is_uppercase) {
        return takes_an_s(written).then(|| format!("{term}s"));
    }
    let regular = regular_plural(list, &singular, ending)?;
    let doubtful = written.starts_with(char::is_uppercase) || is_doubtful(&singular);
    if (doubtful && common(list, &regular) < RARE_ZIPF)
        || is_plural_already(list, &singular)
        || is_irregular(list, &singular, &regular)
    {
        return None;
    }
    // Only a last "y" is replaced; every other ending goes on the end.
    Some(match regular.strip_prefix(&singular) {
        Some(added) => format!("{term}{added}"),
        None => format!("{}ies", term.strip_suffix('y')?),
    })
}

/// Whether `word`, which ends in a capital, is initials that take an "s"
/// ("NSAIDs", "miRNAs"). One capital alone is a name ("hepatitis B"), and a
/// last "S", "X" or "Z" may be the "s" that was heard.
fn takes_an_s(word: &str) -> bool {
    word.chars().filter(|c| c.is_uppercase()).count() > 1 && !word.ends_with(['S', 'X', 'Z'])
}

/// The regular plural of `singular`, in lowercase, that the heard `ending`
/// can be: where two are regular ("volcanos", "volcanoes"), the commoner,
/// or the first here if neither is listed.
fn regular_plural(list: &WordList, singular: &str, ending: Ending) -> Option<String> {
    let endings: &[&str] = if ends(singular, &["ch"]) {
        match ending {
            Ending::Bare => &["s", "es"],
            Ending::Sibilant => &["es", "s"],
        }
    } else if ends(singular, &["z"]) {
        &["es", "zes"]
    } else if ends(singular, &["s", "x", "sh"]) {
        &["es"]
    } else if ends(singular, &["o"]) {
        &["s", "es"]
    } else {
        &["s"]
    };
    let to_ies = singular
        .strip_suffix('y')
        .map(|stem| format!("{stem}ies"))
        .filter(|plural| is_english_plural(plural, singular));
    let best = to_ies.unwrap_or_else(|| {
        let mut forms = endings.iter().map(|e| format!("{singular}{e}"));
        let first = forms.next().unwrap_or_default();
        forms.fold(first, |best, form| {
            if common(list, &form) > common(list, &best) {
                form
            } else {
                best
            }
        })
    });
    // A plural that adds a syllable to the sound of an "s" is heard with it.
    (!adds_syllable(&best) || ending == Ending::Sibilant).then_some(best)
}

/// Whether `word` ends as many words do that have an irregular plural, or
/// that are plural already.
fn is_doubtful(word: &str) -> bool {
    ends(word, &["um", "a", "ae", "i"]) || (ends(word, &["s"]) && !ends(word, &["ss", "us"]))
}

/// Whether `word` is a plural that doesn't end in "s", or a word with no
/// plural of its own. One in "a" is, if the word list has it in "um"
/// ("data", "bacteria").
fn is_plural_already(list: &WordList, word: &str) -> bool {
    /// Those no ending tells.
    const PLURALS: &[&str] = &[
        "children",
        "criteria",
        "deer",
        "feet",
        "geese",
        "lice",
        "men",
        "mice",
        "people",
        "phenomena",
        "sheep",
        "teeth",
        "women",
    ];
    PLURALS.contains(&word)
        || word
            .strip_suffix('a')
            .is_some_and(|stem| common(list, &format!("{stem}um")) >= RARE_ZIPF)
}

/// Whether the plural of `singular` isn't its `regular` one: it's a word
/// whose plural never is, or the word list has an irregular one as the
/// commoner.
fn is_irregular(list: &WordList, singular: &str, regular: &str) -> bool {
    /// Endings with an irregular plural, and what each becomes. They are as
    /// long as it takes to leave out other words: "on" to "a" would make
    /// "coda" the plural of "codon".
    const IRREGULAR: &[(&str, &str)] = &[
        ("um", "a"),
        ("criterion", "criteria"),
        ("phenomenon", "phenomena"),
        ("chondrion", "chondria"),
        ("ganglion", "ganglia"),
        ("taxon", "taxa"),
        ("zoon", "zoa"),
        ("automaton", "automata"),
        ("hedron", "hedra"),
        ("a", "ae"),
        ("a", "ata"),
        ("is", "es"),
        ("us", "i"),
        ("us", "era"),
        ("us", "ora"),
        ("ex", "ices"),
        ("ix", "ices"),
        ("ax", "aces"),
        ("eaf", "eaves"),
        ("lf", "lves"),
        ("ife", "ives"),
        ("man", "men"),
        ("mouse", "mice"),
        ("louse", "lice"),
        ("goose", "geese"),
    ];
    let known = common(list, regular);
    ends(singular, &["foot", "tooth", "child"])
        || IRREGULAR.iter().any(|(from, to)| {
            singular
                .strip_suffix(from)
                .is_some_and(|stem| common(list, &format!("{stem}{to}")) > known)
        })
}

/// How common `word` is, or 0 for one the list can't be asked about: it
/// reads only ASCII, and would answer for a part of any other word.
fn common(list: &WordList, word: &str) -> f64 {
    if word.is_ascii() {
        list.zipf(word).value()
    } else {
        0.0
    }
}

/// Whether `word` ends in one of `endings`.
fn ends(word: &str, endings: &[&str]) -> bool {
    endings.iter().any(|e| word.ends_with(e))
}

/// Where `text` first has `term` as a fix writes it, in bytes: the term as
/// it's listed, in any (ASCII) case, with its regular plural's ending if
/// that's there too. `None` if it has neither.
///
/// ```
/// use nota_checks::written_term;
///
/// assert_eq!(written_term("the Priapulids,", "priapulid"), Some(4..14));
/// assert_eq!(written_term("phylogenies", "phylogeny"), Some(0..11));
/// assert_eq!(written_term("priapulid", "priapulid"), Some(0..9));
/// assert_eq!(written_term("the worms", "priapulid"), None);
/// ```
#[must_use]
pub fn written_term(text: &str, term: &str) -> Option<Range<usize>> {
    let singular = repeat::words(term).pop().unwrap_or_default();
    let plural = |word: &str| is_english_plural(word, &singular);
    // Lowercasing ASCII alone moves no byte, so a place found is `text`'s.
    let (text, term) = (text.to_ascii_lowercase(), term.to_ascii_lowercase());
    if let Some(start) = text.find(&term) {
        let end = start + term.len();
        let added: String = text[end..]
            .chars()
            .take_while(|c| c.is_alphanumeric())
            .collect();
        let end = if plural(&format!("{singular}{added}")) {
            end + added.len()
        } else {
            end
        };
        return Some(start..end);
    }
    let written = format!("{}ies", term.strip_suffix('y')?);
    let start = text
        .find(&written)
        .filter(|_| repeat::words(&written).last().is_some_and(|w| plural(w)))?;
    Some(start..start + written.len())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod props;
