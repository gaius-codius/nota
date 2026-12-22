use super::*;
use crate::language::{Language, english};

/// `term` as a fix on the words `heard` writes it.
fn written(heard: &str, term: &str) -> String {
    let plural = english().plural_for(heard, term);
    plural.unwrap_or_else(|| term.to_owned())
}

/// Checks that each term of `cases` (heard words, term, text) is written
/// as its text.
#[track_caller]
fn assert_written(cases: &[(&str, &str, &str)]) {
    for (heard, term, text) in cases {
        assert_eq!(written(heard, term), *text, "{heard} -> {term}");
    }
}

/// The lost plurals T2 found (#170) are kept, whole-word or split, and so
/// is one with a capital.
#[test]
fn a_plural_heard_is_kept() {
    assert_written(&[
        ("priopulids", "priapulid", "priapulids"),
        ("angia sperms", "angiosperm", "angiosperms"),
        ("onicopharans", "onychophoran", "onychophorans"),
        ("multi-tubercules", "multituberculate", "multituberculates"),
        ("see locants", "coelacanth", "coelacanths"),
        ("Seelacants", "coelacanth", "coelacanths"),
        ("mass extinkshuns", "mass extinction", "mass extinctions"),
    ]);
}

/// Words that don't end as a plural leave the term as listed: a singular,
/// the endings that are seldom a plural, a possessive with either
/// apostrophe, and a word too short to be one.
#[test]
fn words_not_plural_write_the_term_as_listed() {
    assert_written(&[
        ("priopulid", "priapulid", "priapulid"),
        ("breadliness", "breathless", "breathless"),
        ("abdominus", "abdomen", "abdomen"),
        ("amnis", "amnion", "amnion"),
        ("priopulid's", "priapulid", "priapulid"),
        ("priopulid\u{2019}s", "priapulid", "priapulid"),
        ("as", "assay", "assay"),
        ("vitamin ks", "vitamer", "vitamer"),
        ("priopuliss", "priapulid", "priapulid"),
        ("priopulids 2", "priapulid", "priapulid"),
        ("--", "priapulid", "priapulid"),
    ]);
}

/// An everyday word that only looks like a plural isn't one, and one whose
/// singular is common too is.
#[test]
fn an_everyday_word_is_a_plural_only_of_a_known_word() {
    assert_written(&[
        ("diabetes", "diabetic", "diabetic"),
        ("always", "allele", "allele"),
        ("series", "ceramide", "ceramide"),
        ("nailers", "inhaler", "inhalers"),
        ("loaves", "lobe", "lobes"),
        ("bodies", "antibody", "antibodies"),
        ("boxes", "botox", "botoxes"),
    ]);
}

/// The plural takes the term's own ending, in its regular form; of two
/// regular forms, the commoner.
#[test]
fn the_plural_takes_the_terms_ending() {
    assert_written(&[
        ("filogenies", "phylogeny", "phylogenies"),
        ("asseys", "assay", "assays"),
        ("epocks", "epoch", "epochs"),
        ("brantches", "bundle branch", "bundle branches"),
        ("embreos", "embryo", "embryos"),
        ("volkanos", "volcano", "volcanoes"),
        ("kwizes", "quiz", "quizzes"),
        ("waltses", "waltz", "waltzes"),
        ("n sades", "NSAID", "NSAIDs"),
        ("glueseeds", "glucid\u{e9}", "glucid\u{e9}s"),
    ]);
}

/// An "s" heard at the end of a term that ends in that sound is the term's
/// own; the plural is heard with another syllable.
#[test]
fn the_terms_own_last_sound_is_not_a_plural() {
    assert_written(&[
        ("lack toes", "lactose", "lactose"),
        ("lacktoses", "lactose", "lactoses"),
        ("thoracks", "thorax", "thorax"),
        ("matricks", "matrix", "matrix"),
        ("matrickses", "matrix", "matrix"),
        ("komplexes", "complex", "complexes"),
        ("vyrs", "virus", "virus"),
        ("vyruses", "virus", "viruses"),
        ("abcesses", "abscess", "abscesses"),
        ("branks", "branch", "branch"),
        ("rashs", "rash", "rash"),
        ("sars", "SARS", "SARS"),
    ]);
}

/// A term with an irregular plural stays as listed, by the word list; its
/// neighbours with the same ending and a regular plural don't.
#[test]
fn an_irregular_plural_leaves_the_term_as_listed() {
    assert_written(&[
        ("filums", "phylum", "phylum"),
        ("albems", "album", "albums"),
        ("criterians", "criterion", "criterion"),
        ("newrons", "neuron", "neurons"),
        ("larvers", "larva", "larva"),
        ("stomers", "stoma", "stoma"),
        ("camras", "camera", "cameras"),
        ("leefs", "leaf", "leaf"),
        ("reafs", "reef", "reefs"),
        ("wolfes", "dire wolf", "dire wolf"),
        ("nyves", "knife", "knife"),
        ("wimmins", "woman", "woman"),
        ("jermans", "German", "Germans"),
        ("deer mouses", "deer mouse", "deer mouse"),
        ("club foots", "clubfoot", "clubfoot"),
        ("sweet tooths", "sweet tooth", "sweet tooth"),
        ("snow gooses", "snow goose", "snow goose"),
        ("chilleds", "child", "child"),
        ("irises", "iris", "irises"),
        ("axzes", "axis", "axis"),
    ]);
}

/// A term already plural, or whose ending may be irregular and whose
/// regular plural isn't a known word, stays as listed; so does one that
/// doesn't end in a letter.
#[test]
fn a_doubtful_term_stays_as_listed() {
    assert_written(&[
        ("siberian trapses", "Siberian Traps", "Siberian Traps"),
        ("diabeteses", "diabetes", "diabetes"),
        ("lenzes", "lens", "lenses"),
        ("opavinias", "Opabinia", "Opabinia"),
        ("eustinopterons", "eusthenopteron", "eusthenopterons"),
        ("glip ones", "GLP-1", "GLP-1"),
        ("interferons", "interferon (beta)", "interferon (beta)"),
        ("words", "--", "--"),
    ]);
}

/// A word ending in "on" whose last letters could be changed into another
/// word ("codon" and "coda") still takes its regular plural; the few with a
/// plural in "a" don't.
#[test]
fn an_unrelated_word_is_not_an_irregular_plural() {
    assert_written(&[
        ("coddons", "codon", "codons"),
        ("intrens", "intron", "introns"),
        ("calcium eye ons", "calcium ion", "calcium ions"),
        ("spowses", "spouse", "spouses"),
        ("saifs", "safe", "safes"),
        ("mitokondrions", "mitochondrion", "mitochondrion"),
        ("tacksons", "taxon", "taxon"),
        ("new cleuses", "nucleus", "nucleus"),
        ("jeenuses", "genus", "genus"),
        ("sighnuses", "sinus", "sinuses"),
    ]);
}

/// A word stays as listed where the list has its irregular plural as the
/// commoner, though it has the regular one too.
#[test]
fn a_commoner_irregular_plural_leaves_the_term_as_listed() {
    let terms = [
        "curriculum",
        "criterion",
        "phenomenon",
        "ganglion",
        "protozoon",
        "automaton",
        "polyhedron",
        "supernova",
        "viscus",
        "subgenus",
        "cortex",
        "knife",
        "fireman",
        "mouse",
        "woodlouse",
        "goose",
    ];
    for term in terms {
        assert_eq!(written(&format!("{term}s"), term), term);
        assert_eq!(written(&format!("{term}es"), term), term);
    }
    assert_eq!(written("faxes", "fax"), "faxes");
}

/// A term that's plural already, or a species' name, gains no "s".
#[test]
fn a_plural_term_gains_no_ending() {
    assert_written(&[
        ("algees", "algae", "algae"),
        ("larvees", "larvae", "larvae"),
        ("daters", "data", "data"),
        ("bakterias", "bacteria", "bacteria"),
        ("kriterias", "criteria", "criteria"),
        ("sheaps", "sheep", "sheep"),
        (
            "lacto kasies",
            "Lacticaseibacillus casei",
            "Lacticaseibacillus casei",
        ),
    ]);
}

/// Initials take an "s", listed ("mris") or not ("tnfrs"); a capital alone
/// is a name.
#[test]
fn one_capital_alone_takes_no_plural() {
    assert_written(&[
        ("em are eyes", "MRI", "MRIs"),
        ("tea en fars", "TNFR", "TNFRs"),
        ("my crow are en ays", "miRNA", "miRNAs"),
        ("hepatitis bees", "hepatitis B", "hepatitis B"),
    ]);
}

/// A heard word with a plural of its own isn't one, and one in "us" or "is"
/// is a plural only of a known word.
#[test]
fn a_singular_in_s_is_not_a_plural() {
    assert_written(&[
        ("oxygen gas", "dioxygen", "dioxygen"),
        ("lens", "lentil", "lentil"),
        ("menus", "manual", "manuals"),
        ("skis", "skid", "skids"),
        ("basis", "basin", "basin"),
        ("genus", "genome", "genome"),
    ]);
}

/// A name takes a plural only if it's a known word ("Naranjos" is listed,
/// but nearly unknown): an "s" heard at a name's end is seldom one. Its last
/// word's capital is what counts.
#[test]
fn a_name_takes_only_a_known_plural() {
    assert_written(&[
        ("Narancos", "Naranjo", "Naranjo"),
        ("neandertals", "Neanderthal", "Neanderthals"),
        ("priopulids", "Priapulid", "Priapulid"),
        ("Copes rools", "Cope's rule", "Cope's rules"),
    ]);
}

/// The written term is found with its plural's ending, and without an
/// ending that isn't one.
#[test]
fn a_written_term_is_found_with_its_plural() {
    let found = |text: &'static str, term: &str| written_term(text, term).map(|r| &text[r]);
    assert_eq!(found("(priapulids), here", "priapulid"), Some("priapulids"));
    assert_eq!(found("NSAIDs", "NSAID"), Some("NSAIDs"));
    assert_eq!(found("the viruses", "virus"), Some("viruses"));
    assert_eq!(found("two phylogenies.", "phylogeny"), Some("phylogenies"));
    assert_eq!(found("a priapulid worm", "priapulid"), Some("priapulid"));
    assert_eq!(found("priapulidsx", "priapulid"), Some("priapulid"));
    assert_eq!(found("the assaies", "assay"), None);
    assert_eq!(found("Priapulids", "priapulid"), Some("Priapulids"));
    assert_eq!(found("Two PHYLOGENIES", "Phylogeny"), Some("PHYLOGENIES"));
}

/// Words exactly on a limit, or tied, are read as the docs say: a plural
/// at `RARE_ZIPF` ("codas") is known, as is a singular there ("tegu"); a
/// singular rarer by `SINGULAR_GAP` (that of "jenkins") isn't far rarer,
/// nor is one rarer by less ("footstep"); and a tie goes to the first
/// regular plural.
#[test]
fn a_word_on_a_limit_is_known() {
    assert_written(&[
        ("koders", "coda", "codas"),
        ("tegus", "tegument", "teguments"),
        ("jenkins", "junction", "junctions"),
        ("footsteps", "epitope", "epitopes"),
        ("uteruses", "uterus", "uteruses"),
        ("bdellos", "bdello", "bdellos"),
    ]);
}
