// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! File naming with Picard's naming script: `%tag%` variables and `$function(…)` calls, e.g.
//! `$if2(%albumartist%,%artist%)/%album%/$num(%tracknumber%,2) %title%`.
//!
//! A script is parsed once into a tree ([`Script::parse`]) and evaluated for each file
//! ([`Script::render`]).
//!
//! Functions, with Picard's meaning (an empty string is false, anything else true):
//!
//! | Function | Result |
//! |---|---|
//! | `$if(c,then[,else])`, `$if2(a,b,…)`, `$noop(…)` | the branch for `c`; the first non-empty argument; nothing (arguments are not evaluated) |
//! | `$and(…)`, `$or(…)`, `$not(x)` | `1` or empty; `$and`/`$or` stop at the first deciding argument |
//! | `$eq(x,y)`, `$ne(x,y)` | text equality |
//! | `$gt`, `$gte`, `$lt`, `$lte` `(x,y)` | numeric comparison when both are numbers, else text order |
//! | `$left(t,n)`, `$right(t,n)`, `$truncate(t,n)`, `$firstwords(t,n)` | the first or last `n` characters; the first `n` characters, trimmed; as many whole words as fit in `n` characters |
//! | `$num(n,width)`, `$pad(t,width,fill)` | zero-padded number; `t` padded on the left with `fill` |
//! | `$lower`, `$upper`, `$title`, `$trim(t[,chars])`, `$strip`, `$len` | case, trimming, whitespace squeezing, length |
//! | `$replace(t,from,to)`, `$rsearch(t,regex)` | substitution; the first capture group (or the match) of a regular expression |
//! | `$firstalphachar(t[,other])`, `$initials(t)` | upper-case first letter or `other` (`#`); first letters of the words |
//! | `$swapprefix(t[,prefix…])`, `$delprefix(t[,prefix…])` | `The Who` → `Who, The` (default prefixes `A`, `The`); `The Who` → `Who` |
//! | `$set(name,value)`, `$get(name)` | sets a variable for the rest of the script (no output); reads one |
//!
//! Variables are the file's tags (several values are joined with `; `), plus the hidden
//! `%_length%` (`m:ss`, from `~length`), `%_extension%` and any other `%_name%`, which reads
//! the hidden tag `~name`.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;

use regex::Regex;
use tagcore::Metadata;

/// A path segment is cut to this many bytes, to leave room for an extension and ` (1)` under
/// the usual 255-byte file name limit.
const SEGMENT_MAX_BYTES: usize = 200;

/// Padding and zero-fill widths are limited to this.
const MAX_WIDTH: usize = 255;

/// Calls nested deeper than this do not parse.
const MAX_DEPTH: usize = 32;

/// A naming script that did not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("naming script, at character {position}: {message}")]
pub struct NamingError {
    pub position: usize,
    pub message: String,
}

/// A parsed naming script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Text(String),
    Var(String),
    Call { func: Func, args: Vec<Vec<Node>> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Func {
    If,
    If2,
    Noop,
    Left,
    Right,
    Num,
    Pad,
    Lower,
    Upper,
    Title,
    Replace,
    Trim,
    Strip,
    Len,
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
    Ne,
    Not,
    And,
    Or,
    FirstAlphaChar,
    FirstWords,
    Truncate,
    SwapPrefix,
    DelPrefix,
    Set,
    Get,
    Initials,
    RSearch,
}

const MANY: usize = usize::MAX;

/// Name, function, fewest and most arguments.
const FUNCTIONS: &[(&str, Func, usize, usize)] = &[
    ("if", Func::If, 2, 3),
    ("if2", Func::If2, 1, MANY),
    ("noop", Func::Noop, 0, MANY),
    ("left", Func::Left, 2, 2),
    ("right", Func::Right, 2, 2),
    ("num", Func::Num, 2, 2),
    ("pad", Func::Pad, 3, 3),
    ("lower", Func::Lower, 1, 1),
    ("upper", Func::Upper, 1, 1),
    ("title", Func::Title, 1, 1),
    ("replace", Func::Replace, 3, 3),
    ("trim", Func::Trim, 1, 2),
    ("strip", Func::Strip, 1, 1),
    ("len", Func::Len, 1, 1),
    ("gt", Func::Gt, 2, 2),
    ("gte", Func::Gte, 2, 2),
    ("lt", Func::Lt, 2, 2),
    ("lte", Func::Lte, 2, 2),
    ("eq", Func::Eq, 2, 2),
    ("ne", Func::Ne, 2, 2),
    ("not", Func::Not, 1, 1),
    ("and", Func::And, 1, MANY),
    ("or", Func::Or, 1, MANY),
    ("firstalphachar", Func::FirstAlphaChar, 1, 2),
    ("firstwords", Func::FirstWords, 2, 2),
    ("truncate", Func::Truncate, 2, 2),
    ("swapprefix", Func::SwapPrefix, 1, MANY),
    ("delprefix", Func::DelPrefix, 1, MANY),
    ("set", Func::Set, 2, 2),
    ("get", Func::Get, 1, 1),
    ("initials", Func::Initials, 1, 1),
    ("rsearch", Func::RSearch, 2, 2),
];

impl Script {
    /// Parses Picard's syntax: literal text, `%name%` variables (Picard's tag names; hidden
    /// ones start with `_`, e.g. `%_extension%`), `$name(arg,arg,…)` calls, `\` escapes for
    /// `\$ \% \( \) \, \\`. An unknown function is an error.
    pub fn parse(text: &str) -> Result<Self, NamingError> {
        let mut parser = Parser {
            chars: text.chars().collect(),
            pos: 0,
        };
        let nodes = parser.sequence(false, 0)?;
        Ok(Self { nodes })
    }

    /// Renders the script for one file's tags into a relative path without extension. `/` in
    /// the output separates folders; `/` and characters invalid in file names that come from
    /// tag values are replaced, each segment is trimmed of spaces and trailing dots, empty
    /// segments are dropped and `.` / `..` never survive, so the result can never leave the
    /// library. An empty result becomes the file's title, else `untitled`.
    ///
    /// A `/` you write in the script separates folders; one in a tag value becomes `_` (so
    /// `$replace(%album%,/,-)` finds none). Control characters are removed and a segment is
    /// cut to 200 bytes.
    #[must_use]
    pub fn render(&self, metadata: &Metadata) -> PathBuf {
        self.render_file(metadata, None)
    }

    /// [`render`](Self::render) with the file's extension for `%_extension%`.
    pub(crate) fn render_file(&self, metadata: &Metadata, extension: Option<&str>) -> PathBuf {
        let mut scope = Scope {
            metadata,
            extension,
            vars: HashMap::new(),
        };
        let text = scope.eval(&self.nodes);
        let mut path: PathBuf = text.split('/').filter_map(clean_segment).collect();
        if path.as_os_str().is_empty() {
            let title = clean_value(&metadata.display("title"));
            path = clean_segment(&title).map_or_else(|| PathBuf::from("untitled"), PathBuf::from);
        }
        path
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn error(position: usize, message: impl Into<String>) -> NamingError {
        NamingError {
            position,
            message: message.into(),
        }
    }

    /// Nodes up to the end of the text, or inside a call up to the `,` or `)` that ends the
    /// argument.
    fn sequence(&mut self, in_args: bool, depth: usize) -> Result<Vec<Node>, NamingError> {
        let mut nodes = Vec::new();
        let mut text = String::new();
        while let Some(c) = self.peek() {
            match c {
                ',' | ')' if in_args => break,
                '\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some(next @ ('$' | '%' | '(' | ')' | ',' | '\\')) => {
                            text.push(next);
                            self.pos += 1;
                        }
                        _ => text.push('\\'),
                    }
                }
                '%' => {
                    flush(&mut nodes, &mut text);
                    nodes.push(self.variable()?);
                }
                '$' => {
                    flush(&mut nodes, &mut text);
                    nodes.push(self.call(depth)?);
                }
                _ => {
                    text.push(c);
                    self.pos += 1;
                }
            }
        }
        flush(&mut nodes, &mut text);
        Ok(nodes)
    }

    fn variable(&mut self) -> Result<Node, NamingError> {
        let start = self.pos;
        self.pos += 1;
        let mut name = String::new();
        loop {
            match self.peek() {
                Some('%') => {
                    self.pos += 1;
                    break;
                }
                Some(c) if c.is_alphanumeric() || matches!(c, '_' | ':') => {
                    name.push(c);
                    self.pos += 1;
                }
                Some(c) => {
                    return Err(Self::error(
                        self.pos,
                        format!("'{c}' cannot be in a variable name (write \\% for a literal %)"),
                    ));
                }
                None => return Err(Self::error(start, "variable without a closing %")),
            }
        }
        if name.is_empty() {
            return Err(Self::error(start, "variable without a name"));
        }
        Ok(Node::Var(name))
    }

    fn call(&mut self, depth: usize) -> Result<Node, NamingError> {
        let start = self.pos;
        self.pos += 1;
        let mut name = String::new();
        while let Some(c) = self
            .peek()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            name.push(c);
            self.pos += 1;
        }
        if name.is_empty() || self.peek() != Some('(') {
            return Err(Self::error(
                start,
                "a $ starts a function call, $name(…); write \\$ for a literal $",
            ));
        }
        let Some(&(_, func, min, max)) = FUNCTIONS.iter().find(|(known, ..)| *known == name) else {
            return Err(Self::error(start, format!("unknown function ${name}")));
        };
        if depth >= MAX_DEPTH {
            return Err(Self::error(start, "calls nested too deeply"));
        }
        self.pos += 1;
        let mut args = Vec::new();
        if self.peek() == Some(')') {
            self.pos += 1;
        } else {
            loop {
                args.push(self.sequence(true, depth + 1)?);
                match self.peek() {
                    Some(',') => self.pos += 1,
                    Some(_) => {
                        self.pos += 1;
                        break;
                    }
                    None => {
                        return Err(Self::error(start, format!("${name}( without a closing )")));
                    }
                }
            }
        }
        if args.len() < min || args.len() > max {
            let wanted = match (min, max) {
                (min, max) if min == max => format!("{min}"),
                (min, MANY) => format!("at least {min}"),
                (min, max) => format!("{min} to {max}"),
            };
            return Err(Self::error(
                start,
                format!("${name} takes {wanted} arguments, not {}", args.len()),
            ));
        }
        if func == Func::RSearch
            && let Some(pattern) = args.get(1).and_then(|arg| literal(arg))
            && let Err(error) = Regex::new(&pattern)
        {
            return Err(Self::error(start, format!("$rsearch pattern: {error}")));
        }
        Ok(Node::Call { func, args })
    }
}

fn flush(nodes: &mut Vec<Node>, text: &mut String) {
    if !text.is_empty() {
        nodes.push(Node::Text(std::mem::take(text)));
    }
}

/// The text of an argument that holds no variable or call.
fn literal(nodes: &[Node]) -> Option<String> {
    let mut text = String::new();
    for node in nodes {
        match node {
            Node::Text(part) => text.push_str(part),
            _ => return None,
        }
    }
    Some(text)
}

struct Scope<'a> {
    metadata: &'a Metadata,
    extension: Option<&'a str>,
    /// Variables the script set; they shadow the tags.
    vars: HashMap<String, String>,
}

impl Scope<'_> {
    fn eval(&mut self, nodes: &[Node]) -> String {
        let mut out = String::new();
        for node in nodes {
            match node {
                Node::Text(text) => out.push_str(text),
                Node::Var(name) => out.push_str(&self.variable(name)),
                Node::Call { func, args } => out.push_str(&self.call(*func, args)),
            }
        }
        out
    }

    fn variable(&self, name: &str) -> String {
        let key = name.to_ascii_lowercase();
        if let Some(value) = self.vars.get(&key) {
            return value.clone();
        }
        let raw = match key.as_str() {
            "_length" => self
                .metadata
                .length()
                .map(|length| {
                    let secs = (length.as_millis() + 500) / 1000;
                    format!("{}:{:02}", secs / 60, secs % 60)
                })
                .unwrap_or_default(),
            "_extension" => self.extension.map_or_else(
                || self.metadata.display("~extension"),
                |extension| extension.to_owned(),
            ),
            _ => match key.strip_prefix('_') {
                Some(hidden) => self.metadata.display(&format!("~{hidden}")),
                None => self.metadata.display(&key),
            },
        };
        clean_value(&raw)
    }

    fn call(&mut self, func: Func, args: &[Vec<Node>]) -> String {
        // Functions that decide which arguments to evaluate.
        match func {
            Func::If => {
                let condition = args.first().map(|arg| self.eval(arg)).unwrap_or_default();
                let branch = if condition.is_empty() {
                    args.get(2)
                } else {
                    args.get(1)
                };
                return branch.map(|arg| self.eval(arg)).unwrap_or_default();
            }
            Func::If2 => {
                for arg in args {
                    let value = self.eval(arg);
                    if !value.is_empty() {
                        return value;
                    }
                }
                return String::new();
            }
            Func::Noop => return String::new(),
            Func::And => {
                for arg in args {
                    if self.eval(arg).is_empty() {
                        return String::new();
                    }
                }
                return truth(true);
            }
            Func::Or => {
                for arg in args {
                    if !self.eval(arg).is_empty() {
                        return truth(true);
                    }
                }
                return String::new();
            }
            _ => {}
        }

        let values: Vec<String> = args.iter().map(|arg| self.eval(arg)).collect();
        let arg = |index: usize| values.get(index).map_or("", String::as_str);
        match func {
            Func::Left => prefix(arg(0), count(arg(1))),
            Func::Right => {
                let wanted = count(arg(1));
                let total = arg(0).chars().count();
                arg(0).chars().skip(total.saturating_sub(wanted)).collect()
            }
            Func::Num => match arg(0).trim().parse::<i64>() {
                Ok(number) => format!("{number:0width$}", width = count(arg(1)).min(MAX_WIDTH)),
                Err(_) => String::new(),
            },
            Func::Pad => {
                let missing = count(arg(1))
                    .min(MAX_WIDTH)
                    .saturating_sub(arg(0).chars().count());
                format!("{}{}", arg(2).repeat(missing), arg(0))
            }
            Func::Lower => arg(0).to_lowercase(),
            Func::Upper => arg(0).to_uppercase(),
            Func::Title => title_case(arg(0)),
            Func::Replace => {
                if arg(1).is_empty() {
                    arg(0).to_owned()
                } else {
                    arg(0).replace(arg(1), arg(2))
                }
            }
            Func::Trim => match values.get(1) {
                Some(chars) => arg(0).trim_matches(|c| chars.contains(c)).to_owned(),
                None => arg(0).trim().to_owned(),
            },
            Func::Strip => arg(0).split_whitespace().collect::<Vec<_>>().join(" "),
            Func::Len => arg(0).chars().count().to_string(),
            Func::Gt => truth(compare(arg(0), arg(1)).is_gt()),
            Func::Gte => truth(compare(arg(0), arg(1)).is_ge()),
            Func::Lt => truth(compare(arg(0), arg(1)).is_lt()),
            Func::Lte => truth(compare(arg(0), arg(1)).is_le()),
            Func::Eq => truth(arg(0) == arg(1)),
            Func::Ne => truth(arg(0) != arg(1)),
            Func::Not => truth(arg(0).is_empty()),
            Func::FirstAlphaChar => match arg(0).chars().next() {
                Some(first) if first.is_alphabetic() => first.to_uppercase().collect(),
                _ => values.get(1).cloned().unwrap_or_else(|| "#".to_owned()),
            },
            Func::FirstWords => {
                let text = arg(0);
                let length = count(arg(1));
                if text.chars().count() <= length {
                    text.to_owned()
                } else if text.chars().nth(length) == Some(' ') {
                    prefix(text, length)
                } else {
                    let head = prefix(text, length);
                    head.rsplit_once(' ')
                        .map_or(head.as_str(), |(words, _)| words)
                        .to_owned()
                }
            }
            Func::Truncate => prefix(arg(0), count(arg(1))).trim().to_owned(),
            Func::SwapPrefix | Func::DelPrefix => {
                let given = values.get(1..).unwrap_or_default();
                let defaults = ["A".to_owned(), "The".to_owned()];
                let prefixes = if given.is_empty() {
                    &defaults[..]
                } else {
                    given
                };
                match arg(0).split_once(' ') {
                    Some((word, rest)) if prefixes.iter().any(|known| known == word) => {
                        if func == Func::SwapPrefix {
                            format!("{rest}, {word}")
                        } else {
                            rest.to_owned()
                        }
                    }
                    _ => arg(0).to_owned(),
                }
            }
            Func::Set => {
                self.vars
                    .insert(arg(0).trim().to_ascii_lowercase(), arg(1).to_owned());
                String::new()
            }
            Func::Get => self.variable(arg(0).trim()),
            Func::Initials => arg(0)
                .split(' ')
                .filter_map(|word| word.chars().next().filter(|c| c.is_alphabetic()))
                .collect(),
            Func::RSearch => match Regex::new(arg(1)) {
                Ok(pattern) => pattern
                    .captures(arg(0))
                    .and_then(|found| {
                        let group = usize::from(pattern.captures_len() > 1);
                        found.get(group).map(|part| part.as_str().to_owned())
                    })
                    .unwrap_or_default(),
                Err(_) => String::new(),
            },
            Func::If | Func::If2 | Func::Noop | Func::And | Func::Or => String::new(),
        }
    }
}

fn truth(value: bool) -> String {
    if value { "1".to_owned() } else { String::new() }
}

/// A character count from script text; anything that is not a non-negative number is zero.
fn count(text: &str) -> usize {
    text.trim()
        .parse::<i64>()
        .map_or(0, |n| usize::try_from(n).unwrap_or(0))
}

fn prefix(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// Numeric order when both are numbers, else text order.
fn compare(x: &str, y: &str) -> Ordering {
    let number = |text: &str| text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
    match (number(x), number(y)) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        _ => x.cmp(y),
    }
}

/// Python's `str.title()`: a cased letter after a non-letter is upper-cased, the rest lower.
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_word = false;
    for c in text.chars() {
        let cased = c.is_lowercase() || c.is_uppercase();
        if cased && in_word {
            out.extend(c.to_lowercase());
        } else if cased {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        in_word = cased;
    }
    out
}

/// A tag value as the script sees it: no control characters and no `/`, which would make a
/// folder.
fn clean_value(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '/' { '_' } else { c })
        .collect()
}

/// One path segment: characters invalid in file names replaced, trimmed, cut short; `None`
/// when nothing is left.
fn clean_segment(raw: &str) -> Option<String> {
    let mut segment: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if segment.len() > SEGMENT_MAX_BYTES {
        let mut end = SEGMENT_MAX_BYTES;
        while !segment.is_char_boundary(end) {
            end -= 1;
        }
        segment.truncate(end);
    }
    let trimmed = segment.trim_start_matches(' ').trim_end_matches([' ', '.']);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use orf_core::settings::DEFAULT_NAMING;

    use super::*;

    fn tags(pairs: &[(&str, &str)]) -> Metadata {
        let mut metadata = Metadata::new();
        for (key, value) in pairs {
            metadata.set(key, *value);
        }
        metadata
    }

    fn render(script: &str, metadata: &Metadata) -> String {
        let script = Script::parse(script).unwrap();
        script
            .render(metadata)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The script's text before it becomes a path.
    fn raw(script: &str, metadata: &Metadata) -> String {
        let script = Script::parse(script).unwrap();
        Scope {
            metadata,
            extension: None,
            vars: HashMap::new(),
        }
        .eval(&script.nodes)
    }

    fn eval(script: &str) -> String {
        raw(script, &tags(&[("title", "T")]))
    }

    #[test]
    fn default_naming_single_disc() {
        let metadata = tags(&[
            ("albumartist", "Artist"),
            ("artist", "Someone Else"),
            ("album", "Album"),
            ("date", "1999-05-01"),
            ("tracknumber", "1"),
            ("title", "Title"),
            ("discnumber", "1"),
            ("totaldiscs", "1"),
        ]);
        assert_eq!(
            render(DEFAULT_NAMING, &metadata),
            "Artist/Album (1999)/01 Title"
        );
    }

    #[test]
    fn default_naming_multi_disc() {
        let metadata = tags(&[
            ("artist", "Artist"),
            ("album", "Album"),
            ("date", "1999"),
            ("tracknumber", "3"),
            ("title", "Title"),
            ("discnumber", "2"),
            ("totaldiscs", "2"),
        ]);
        assert_eq!(
            render(DEFAULT_NAMING, &metadata),
            "Artist/Album (1999)/2-03 Title"
        );
    }

    #[test]
    fn default_naming_without_date() {
        let metadata = tags(&[
            ("artist", "Artist"),
            ("album", "Album"),
            ("tracknumber", "12"),
            ("title", "Title"),
        ]);
        assert_eq!(render(DEFAULT_NAMING, &metadata), "Artist/Album/12 Title");
    }

    #[test]
    fn multi_valued_tags_are_joined() {
        let mut metadata = Metadata::new();
        metadata.add("artist", "A");
        metadata.add("artist", "B");
        assert_eq!(render("%artist%", &metadata), "A; B");
    }

    #[test]
    fn hidden_variables() {
        let mut metadata = tags(&[("title", "T")]);
        metadata.set_length(std::time::Duration::from_millis(224_600));
        assert_eq!(raw("%_length%", &metadata), "3:45");
        metadata.set("~extension", "flac");
        assert_eq!(render("%title%.%_extension%", &metadata), "T.flac");
        let script = Script::parse("%_extension%").unwrap();
        assert_eq!(
            script.render_file(&metadata, Some("mp3")),
            PathBuf::from("mp3")
        );
    }

    #[test]
    fn escapes() {
        assert_eq!(eval(r"\$\%\(\)\,\\x"), r"$%(),\x");
        assert_eq!(eval(r"$if(1,a\,b\)c,)"), "a,b)c");
    }

    #[test]
    fn invalid_characters_in_values_are_replaced() {
        let metadata = tags(&[("album", "AC/DC: Live? <1> \"x\" |*\\")]);
        assert_eq!(render("%album%", &metadata), "AC_DC_ Live_ _1_ _x_ ___");
        let metadata = tags(&[("album", "a\u{0}b\u{7}c")]);
        assert_eq!(render("%album%", &metadata), "abc");
    }

    #[test]
    fn script_slash_separates_folders() {
        let metadata = tags(&[("a", "X/Y"), ("b", "Z")]);
        assert_eq!(render("%a%/%b%/t", &metadata), "X_Y/Z/t");
    }

    #[test]
    fn path_traversal_stays_inside() {
        let metadata = tags(&[
            ("artist", "../../etc"),
            ("album", ".."),
            ("title", "/etc/passwd"),
        ]);
        let path = Script::parse("%artist%/%album%/%title%")
            .unwrap()
            .render(&metadata);
        assert!(path.is_relative());
        assert!(
            path.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        );
        assert_eq!(path, PathBuf::from(".._.._etc/_etc_passwd"));
        // Dots in the script itself are dropped too.
        assert_eq!(render("../x/./y/..", &Metadata::new()), "x/y");
    }

    #[test]
    fn segments_are_trimmed_and_empty_ones_dropped() {
        let metadata = tags(&[("a", "  Name. . ")]);
        assert_eq!(render("//%a%///x. /", &metadata), "Name/x");
    }

    #[test]
    fn long_segments_are_cut_on_a_char_boundary() {
        let long = "é".repeat(300);
        let metadata = tags(&[("a", long.as_str())]);
        let out = render("%a%", &metadata);
        assert!(out.len() <= SEGMENT_MAX_BYTES);
        assert!(out.chars().all(|c| c == 'é'));
    }

    #[test]
    fn empty_result_falls_back_to_title_then_untitled() {
        assert_eq!(render("%nothing%", &tags(&[("title", "A/B")])), "A_B");
        assert_eq!(render("%nothing%", &Metadata::new()), "untitled");
        assert_eq!(render("", &Metadata::new()), "untitled");
    }

    #[test]
    fn conditionals() {
        assert_eq!(eval("$if(,a,b)"), "b");
        assert_eq!(eval("$if(x,a,b)"), "a");
        assert_eq!(eval("$if(x,a)"), "a");
        assert_eq!(eval("$if(,a)"), "");
        assert_eq!(eval("$if2(,,c,d)"), "c");
        assert_eq!(eval("$if2(%missing%)"), "");
        assert_eq!(eval("$noop(ignored $set(v,1))%v%x"), "x");
        assert_eq!(eval("$and(a,b,c)|$and(a,,c)"), "1|");
        assert_eq!(eval("$or(,,c)|$or(,)"), "1|");
        assert_eq!(eval("$not(%missing%)|$not(x)"), "1|");
        // Not-taken branches are not evaluated.
        assert_eq!(eval("$if(,$set(v,1),)%v%."), ".");
        assert_eq!(eval("$or(a,$set(v,1))%v%."), "1.");
    }

    #[test]
    fn comparisons() {
        assert_eq!(eval("$gt(10,9)$gt(9,10)"), "1");
        assert_eq!(eval("$gte(2,2)$lt(1,2)$lte(2,1)"), "11");
        assert_eq!(eval("$gt(b,a)$lt(b,a)"), "1");
        assert_eq!(eval("$gt(,1)"), "");
        assert_eq!(eval("$eq(a,a)$eq(a,b)$ne(a,b)$ne(a,a)"), "11");
        assert_eq!(eval("$gt(%missing%,1)"), "");
    }

    #[test]
    fn text_functions() {
        assert_eq!(
            eval("$left(abcdef,3)|$left(ab,9)|$left(ab,x)|$left(ab,0)"),
            "abc|ab||"
        );
        assert_eq!(eval("$right(abcdef,2)|$right(ab,9)|$right(ab,0)"), "ef|ab|");
        assert_eq!(
            eval("$num(7,2)|$num(123,2)|$num(x,2)|$num(5,0)"),
            "07|123||5"
        );
        assert_eq!(
            eval("$pad(5,3,0)|$pad(abcd,2,0)|$pad(a,4,-)"),
            "005|abcd|---a"
        );
        assert_eq!(eval("$lower(AbC)$upper(aBc)"), "abcABC");
        assert_eq!(
            eval("$title(the quick bROWN fox's)"),
            "The Quick Brown Fox'S"
        );
        assert_eq!(eval("$replace(a-b-c,-,+)|$replace(abc,,x)"), "a+b+c|abc");
        assert_eq!(eval("$trim(  x  )|$trim(--x--,-)"), "x|x");
        assert_eq!(eval("$strip(  a   b \t c )"), "a b c");
        assert_eq!(eval("$len(héllo)"), "5");
        assert_eq!(
            eval("$firstalphachar(élan)|$firstalphachar(1984)|$firstalphachar(,-)"),
            "É|#|-"
        );
        assert_eq!(eval("$firstwords(hello big world,9)"), "hello big");
        assert_eq!(eval("$firstwords(hello big world,10)"), "hello big");
        assert_eq!(eval("$firstwords(hello,9)"), "hello");
        assert_eq!(eval("$truncate(hello world,6)"), "hello");
        assert_eq!(eval("$initials(Led zeppelin 4)"), "Lz");
    }

    #[test]
    fn prefixes() {
        assert_eq!(
            eval("$swapprefix(The Who)|$swapprefix(A Tribe)|$swapprefix(Thex Who)"),
            "Who, The|Tribe, A|Thex Who"
        );
        assert_eq!(
            eval("$delprefix(The Who)|$delprefix(Die Ärzte)"),
            "Who|Die Ärzte"
        );
        assert_eq!(eval("$swapprefix(Die Ärzte,Die,Der)"), "Ärzte, Die");
    }

    #[test]
    fn variables_set_and_get() {
        let metadata = tags(&[("artist", "X")]);
        assert_eq!(
            raw("$set(artist,Y)%artist%$get(artist)$get(nope)|", &metadata),
            "YY|"
        );
        assert_eq!(raw("$set(k,)a%k%b", &metadata), "ab");
    }

    #[test]
    fn rsearch() {
        assert_eq!(eval(r"$rsearch(Album-Deluxe,-(\w+\))"), "Deluxe");
        assert_eq!(eval(r"$rsearch(abc123,\d+)"), "123");
        assert_eq!(eval(r"$rsearch(abc,\d+)"), "");
    }

    #[test]
    fn parse_errors() {
        let error = Script::parse("a$bogus(x)").unwrap_err();
        assert_eq!(error.position, 1);
        assert!(error.message.contains("unknown function $bogus"));
        assert!(Script::parse("$if(a").is_err());
        assert!(Script::parse("$if(a,b").is_err());
        assert!(Script::parse("%album").is_err());
        assert!(Script::parse("%a b%").is_err());
        assert!(Script::parse("%%").is_err());
        assert!(Script::parse("$left(a)").is_err());
        assert!(Script::parse("$lower()").is_err());
        assert!(Script::parse("$rsearch(a,()").is_err());
        assert!(Script::parse("cost: 5$").is_err());
        let deep = format!("{}x{}", "$lower(".repeat(100), ")".repeat(100));
        assert!(Script::parse(&deep).is_err());
        // A stray `)` or `,` outside a call is text.
        assert_eq!(eval("a),b"), "a),b");
    }

    #[test]
    fn default_naming_parses() {
        assert!(Script::parse(DEFAULT_NAMING).is_ok());
    }
}
