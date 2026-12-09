// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Words and queries, after Nicotine+'s word index.
//!
//! A file is indexed under the lowercase words of its virtual path: the text between
//! punctuation and whitespace. A query is parsed the way Nicotine+ parses an incoming search:
//!
//! | In the query     | Means                                                        |
//! |------------------|--------------------------------------------------------------|
//! | `word`           | the path has the whole word (`foo-bar` is the words foo, bar) |
//! | `*part`          | some word of the path contains `part`                         |
//! | `-word`          | the path does not have the word                               |
//! | `"two words"`    | the path has the words next to each other, in that order      |
//! | `-"two words"`   | the path does not have that phrase                            |
//!
//! A query needs at least one whole word or phrase to match anything: `*part` and `-word` alone
//! would scan everything, which Soulseek clients refuse to answer.

use unicode_general_category::{GeneralCategory, get_general_category};

/// Whether `c` separates words: whitespace, ASCII punctuation and symbols, and any Unicode
/// punctuation (Nicotine+'s list).
#[must_use]
pub fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || (!c.is_ascii()
            && matches!(
                get_general_category(c),
                GeneralCategory::ConnectorPunctuation
                    | GeneralCategory::DashPunctuation
                    | GeneralCategory::OpenPunctuation
                    | GeneralCategory::ClosePunctuation
                    | GeneralCategory::InitialPunctuation
                    | GeneralCategory::FinalPunctuation
                    | GeneralCategory::OtherPunctuation
            ))
}

/// The words of already lowercase `text`.
pub fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_separator).filter(|word| !word.is_empty())
}

/// A parsed search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// Whole words every result has.
    pub included: Vec<String>,
    /// Fragments some word of every result contains.
    pub partial: Vec<String>,
    /// Whole words no result has.
    pub excluded: Vec<String>,
    /// Word sequences every result has.
    pub phrases: Vec<Vec<String>>,
    /// Word sequences no result has.
    pub excluded_phrases: Vec<Vec<String>>,
}

impl Query {
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut query = Self::default();
        let lower = text.to_lowercase();
        for Token {
            negative,
            quoted,
            text,
        } in tokens(&lower)
        {
            if quoted {
                let phrase: Vec<String> = words(text).map(str::to_owned).collect();
                match phrase.len() {
                    0 => {}
                    1 if negative => push_unique(&mut query.excluded, phrase.into_iter()),
                    1 => push_unique(&mut query.included, phrase.into_iter()),
                    _ if negative => query.excluded_phrases.push(phrase),
                    _ => {
                        push_unique(&mut query.included, phrase.clone().into_iter());
                        query.phrases.push(phrase);
                    }
                }
            } else if negative {
                push_unique(&mut query.excluded, words(text).map(str::to_owned));
            } else if let Some(part) = text.strip_prefix('*') {
                push_unique(&mut query.partial, words(part).map(str::to_owned));
            } else {
                push_unique(&mut query.included, words(text).map(str::to_owned));
            }
        }
        // A word both wanted and unwanted: the exclusion wins over nothing, so drop the
        // inclusion rather than answer with an empty set later.
        query.included.retain(|word| !query.excluded.contains(word));
        query
    }

    /// Whether the query can match anything at all.
    #[must_use]
    pub fn is_searchable(&self) -> bool {
        !self.included.is_empty()
    }
}

fn push_unique(into: &mut Vec<String>, items: impl Iterator<Item = String>) {
    for item in items {
        if !into.contains(&item) {
            into.push(item);
        }
    }
}

struct Token<'a> {
    /// The token started with `-`.
    negative: bool,
    /// The text was inside double quotes.
    quoted: bool,
    /// Without the dash and the quotes.
    text: &'a str,
}

/// Splits on whitespace, keeping `"quoted runs"` whole.
fn tokens(text: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let (negative, body) = match rest.strip_prefix('-') {
            Some(body) => (true, body),
            None => (false, rest),
        };
        if let Some(quoted) = body.strip_prefix('"') {
            let (inner, after) = quoted.split_once('"').unwrap_or((quoted, ""));
            out.push(Token {
                negative,
                quoted: true,
                text: inner,
            });
            rest = after.trim_start();
        } else {
            let end = body.find(char::is_whitespace).unwrap_or(body.len());
            let (token, after) = body.split_at(end);
            out.push(Token {
                negative,
                quoted: false,
                text: token,
            });
            rest = after.trim_start();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(text: &str) -> Query {
        Query::parse(text)
    }

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn punctuation_splits_words_in_every_script() {
        let found: Vec<_> = words("01 - mötley_crüe.(live)  «x»–y").collect();
        assert_eq!(found, ["01", "mötley", "crüe", "live", "x", "y"]);
        assert!(is_separator('\\') && is_separator('+') && is_separator('、'));
        assert!(!is_separator('é') && !is_separator('語') && !is_separator('7'));
    }

    #[test]
    fn plain_terms_are_whole_words_and_dashes_inside_split_them() {
        assert_eq!(q("Foo-Bar baz").included, strs(&["foo", "bar", "baz"]));
        assert_eq!(q("a a a").included, strs(&["a"]));
    }

    #[test]
    fn a_leading_dash_excludes_and_a_leading_star_is_partial() {
        let query = q("enya -live *ron -foo-bar");
        assert_eq!(query.included, strs(&["enya"]));
        assert_eq!(query.excluded, strs(&["live", "foo", "bar"]));
        assert_eq!(query.partial, strs(&["ron"]));
    }

    #[test]
    fn quotes_make_phrases_and_excluded_phrases() {
        let query = q("\"blue monday\" -\"live at\" new");
        assert_eq!(query.phrases, [strs(&["blue", "monday"])]);
        assert_eq!(query.excluded_phrases, [strs(&["live", "at"])]);
        assert_eq!(query.included, strs(&["blue", "monday", "new"]));
        // A one-word phrase is just a word; an unterminated quote runs to the end.
        assert_eq!(q("\"solo\"").included, strs(&["solo"]));
        assert_eq!(q("\"open phrase").phrases, [strs(&["open", "phrase"])]);
    }

    #[test]
    fn a_query_needs_a_whole_word() {
        assert!(!q("*part").is_searchable());
        assert!(!q("-only").is_searchable());
        assert!(!q("   ").is_searchable());
        assert!(!q("---").is_searchable());
        assert!(q("x -y").is_searchable());
    }

    #[test]
    fn a_word_that_is_also_excluded_is_not_required() {
        let query = q("live -live enya");
        assert_eq!(query.included, strs(&["enya"]));
    }
}
