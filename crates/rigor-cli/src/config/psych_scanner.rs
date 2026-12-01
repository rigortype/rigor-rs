//! The regexes of Psych's `ScalarScanner#tokenize` (Psych 5.3.1, the
//! reference's Ruby) that the scalar typing in `crate::baseline`
//! (`tokenize_scalar`) matches against. Both YAML loaders the port shares
//! with the reference — the baseline's `YAML.safe_load_file(path,
//! permitted_classes: [Symbol])` and `.rigor.yml`'s
//! `YAML.safe_load_file(path, aliases: false)` — type plain scalars through
//! them (`crate::psych_doc`, issue #156).

use regex::Regex;
use std::sync::OnceLock;

/// `tokenize`'s ALPHA arm (`%r{^[^\d.:-]?[[:alpha:]_\s!@#$%\^&*(){}<>|/\\~;=]+}`)
/// — takes String/bool/nil spellings before the typed arms run. Ruby's
/// `\s` is ASCII-only (`[ \t\r\n\f\v]`); Rust's `\s` is Unicode-aware,
/// which would kill a timestamp-looking scalar separated by e.g. U+3000
/// (oracle loads it as a String — issue #347 review). Ruby's
/// `[[:alpha:]]` is Unicode; the port's `\p{Alpha}` is ASCII — every
/// value the two disagree on falls to the tokenizer's `else` String arm
/// either way, so the disagreement is invisible to every modeled arm.
pub(crate) fn alpha_match(s: &str) -> bool {
    static ALPHA: OnceLock<Regex> = OnceLock::new();
    ALPHA
        .get_or_init(|| {
            Regex::new(r"^[^\d.:-]?[\p{Alpha}_ \t\r\n\x0b\x0c!@#$%^&*(){}<>|/\\~;=]+").unwrap()
        })
        .is_match(s)
}

/// `tokenize`'s TIME arm — `class_loader.load 'Time'` dies before the
/// parse runs.
pub(crate) fn time_match(s: &str) -> bool {
    static TIME: OnceLock<Regex> = OnceLock::new();
    TIME
        .get_or_init(|| {
            Regex::new(
                r"^-?[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}(?:[Tt]|[ \t\r\n\x0b\x0c]+)[0-9]{1,2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]*)?(?:[ \t\r\n\x0b\x0c]*(?:Z|[-+][0-9]{1,2}:?(?:[0-9]{2})?))?$",
            )
            .unwrap()
        })
        .is_match(s)
}

/// `tokenize`'s DATE arm — validity unchecked (`2024-02-31` dies).
pub(crate) fn date_match(s: &str) -> bool {
    static DATE: OnceLock<Regex> = OnceLock::new();
    DATE
        .get_or_init(|| {
            Regex::new(r"^[0-9]{4}-(?:1[012]|0[0-9]|[0-9])-(?:[12][0-9]|3[01]|0[0-9]|[0-9])$")
                .unwrap()
        })
        .is_match(s)
}

/// `ScalarScanner`'s FLOAT shape — a dot is mandatory, digits optional on
/// both sides of it, the exponent signed.
pub(crate) fn psych_float_match(s: &str) -> bool {
    static FLOAT: OnceLock<Regex> = OnceLock::new();
    FLOAT
        .get_or_init(|| {
            Regex::new(r"^[-+]?(?:[0-9][0-9_,]*)?\.[0-9]*(?:[eE][-+][0-9]+)?$").unwrap()
        })
        .is_match(s)
}

/// The FLOAT arm's bare-dot escape (`\A[-+]?\.\Z` returns the String).
pub(crate) fn bare_dot_match(s: &str) -> bool {
    static BARE: OnceLock<Regex> = OnceLock::new();
    BARE
        .get_or_init(|| Regex::new(r"^[-+]?\.$").unwrap())
        .is_match(s)
}
