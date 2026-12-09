// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Python literals Nicotine+ writes into its settings: strings, numbers, `True`, `False`,
//! `None`, tuples, lists and dictionaries.

/// A parsed Python literal.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    None,
    /// A list or a tuple.
    List(Vec<Literal>),
    Dict(Vec<(Literal, Literal)>),
}

impl Literal {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(number) => Some(*number),
            Self::Bool(flag) => Some(i64::from(*flag)),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(flag) => Some(*flag),
            Self::Int(number) => Some(*number != 0),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }
}

/// Parses one literal; anything after it, apart from white space, is an error.
pub fn parse(text: &str) -> Result<Literal, String> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        at: 0,
    };
    let value = parser.value(0)?;
    parser.skip_space();
    match parser.peek() {
        None => Ok(value),
        Some(other) => Err(format!("unexpected '{other}' after the value")),
    }
}

/// Nesting deeper than any real setting, so that hostile input cannot overflow the stack.
const MAX_DEPTH: usize = 32;

struct Parser {
    chars: Vec<char>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.at += 1;
        }
    }

    fn expect(&mut self, wanted: char) -> Result<(), String> {
        match self.bump() {
            Some(c) if c == wanted => Ok(()),
            Some(c) => Err(format!("expected '{wanted}', found '{c}'")),
            None => Err(format!("expected '{wanted}', found the end")),
        }
    }

    fn value(&mut self, depth: usize) -> Result<Literal, String> {
        if depth > MAX_DEPTH {
            return Err("nested too deeply".to_owned());
        }
        self.skip_space();
        match self.peek() {
            None => Err("the value is empty".to_owned()),
            Some(quote @ ('\'' | '"')) => {
                self.at += 1;
                self.string(quote).map(Literal::Str)
            }
            Some('[') => self.sequence(']', depth),
            Some('(') => self.sequence(')', depth),
            Some('{') => self.dict(depth),
            Some(c) if c.is_ascii_digit() || c == '-' || c == '+' || c == '.' => self.number(),
            Some(c) if c.is_ascii_alphabetic() => {
                let word = self.word();
                match word.as_str() {
                    "True" => Ok(Literal::Bool(true)),
                    "False" => Ok(Literal::Bool(false)),
                    "None" => Ok(Literal::None),
                    other => Err(format!("unknown word '{other}'")),
                }
            }
            Some(c) => Err(format!("unexpected '{c}'")),
        }
    }

    fn word(&mut self) -> String {
        let mut word = String::new();
        while let Some(c) = self
            .peek()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            word.push(c);
            self.at += 1;
        }
        word
    }

    fn number(&mut self) -> Result<Literal, String> {
        let mut text = String::new();
        while let Some(c) = self
            .peek()
            .filter(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E' | '_'))
        {
            text.push(c);
            self.at += 1;
        }
        let text = text.replace('_', "");
        if let Ok(number) = text.parse::<i64>() {
            return Ok(Literal::Int(number));
        }
        text.parse::<f64>()
            .map(Literal::Float)
            .map_err(|_| format!("'{text}' is not a number"))
    }

    fn string(&mut self, quote: char) -> Result<String, String> {
        let mut text = String::new();
        loop {
            match self.bump() {
                None => return Err("a string is not closed".to_owned()),
                Some(c) if c == quote => return Ok(text),
                Some('\\') => match self.bump() {
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some('r') => text.push('\r'),
                    Some('0') => text.push('\0'),
                    Some('x') => text.push(self.hex(2)?),
                    Some('u') => text.push(self.hex(4)?),
                    Some('U') => text.push(self.hex(8)?),
                    // `\\`, `\'`, `\"`, and an unknown escape, which Python keeps whole.
                    Some(c @ ('\\' | '\'' | '"')) => text.push(c),
                    Some(c) => {
                        text.push('\\');
                        text.push(c);
                    }
                    None => return Err("a string is not closed".to_owned()),
                },
                Some(c) => text.push(c),
            }
        }
    }

    fn hex(&mut self, digits: usize) -> Result<char, String> {
        let mut code = 0u32;
        for _ in 0..digits {
            let digit = self
                .bump()
                .and_then(|c| c.to_digit(16))
                .ok_or_else(|| "a bad hexadecimal escape".to_owned())?;
            code = code.checked_mul(16).map_or(0, |code| code | digit);
        }
        char::from_u32(code).ok_or_else(|| "an escape is not a character".to_owned())
    }

    fn sequence(&mut self, close: char, depth: usize) -> Result<Literal, String> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.skip_space();
            if self.peek() == Some(close) {
                self.at += 1;
                return Ok(Literal::List(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_space();
            match self.bump() {
                Some(',') => {}
                Some(c) if c == close => return Ok(Literal::List(items)),
                Some(c) => return Err(format!("expected ',' or '{close}', found '{c}'")),
                None => return Err(format!("expected '{close}', found the end")),
            }
        }
    }

    fn dict(&mut self, depth: usize) -> Result<Literal, String> {
        self.at += 1;
        let mut entries = Vec::new();
        loop {
            self.skip_space();
            if self.peek() == Some('}') {
                self.at += 1;
                return Ok(Literal::Dict(entries));
            }
            let key = self.value(depth + 1)?;
            self.skip_space();
            self.expect(':')?;
            let value = self.value(depth + 1)?;
            entries.push((key, value));
            self.skip_space();
            match self.bump() {
                Some(',') => {}
                Some('}') => return Ok(Literal::Dict(entries)),
                Some(c) => return Err(format!("expected ',' or '}}', found '{c}'")),
                None => return Err("expected '}', found the end".to_owned()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars() {
        assert_eq!(parse("True").unwrap(), Literal::Bool(true));
        assert_eq!(parse(" None ").unwrap(), Literal::None);
        assert_eq!(parse("-12").unwrap(), Literal::Int(-12));
        assert_eq!(parse("1.5").unwrap(), Literal::Float(1.5));
        assert_eq!(parse("'it\\'s'").unwrap(), Literal::Str("it's".into()));
        assert_eq!(parse(r#""a\\b""#).unwrap(), Literal::Str("a\\b".into()));
        assert_eq!(parse("'\\xe9\\u00e8'").unwrap(), Literal::Str("éè".into()));
        assert_eq!(parse("''").unwrap(), Literal::Str(String::new()));
    }

    #[test]
    fn containers_nest_and_allow_trailing_commas() {
        let value = parse("[('a', 1), ['b', False,],]").unwrap();
        let items = value.as_list().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].as_list().unwrap()[0].as_str(), Some("a"));
        assert_eq!(items[1].as_list().unwrap()[1].as_bool(), Some(false));
        assert_eq!(parse("()").unwrap(), Literal::List(vec![]));
        let dict = parse("{'1.2.3.4': 'bob', '10.*': ''}").unwrap();
        assert_eq!(
            dict,
            Literal::Dict(vec![
                (Literal::Str("1.2.3.4".into()), Literal::Str("bob".into())),
                (Literal::Str("10.*".into()), Literal::Str(String::new())),
            ])
        );
        assert_eq!(parse("{}").unwrap(), Literal::Dict(vec![]));
    }

    #[test]
    fn malformed_input_is_an_error() {
        for bad in [
            "", "[1, 2", "'open", "{1 2}", "foo", "[1] 2", "(1,", "'\\xZZ'",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse(&"[".repeat(100)).is_err(), "deep nesting is refused");
    }
}
