//! TeX-style input processing with category codes.
//!
//! Source is tokenized on demand so a `\catcode` assignment can affect the
//! characters that follow it. `tokenize` still exposes the eager convenience
//! API using the default category table.

use std::borrow::Cow;
use std::path::PathBuf;

use crate::error::{Error, Position, Result};

const ACTIVE_KEY_PREFIX: &str = "\0active:";

/// The syntactic category and payload of a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    /// An ordinary printable character.
    Character(char),
    /// One or more collapsed horizontal whitespace characters.
    Space,
    /// A paragraph boundary produced by a blank source line.
    Paragraph,
    /// A math shift character (`$`).
    MathShift,
    /// A superscript marker (`^`).
    Superscript,
    /// A subscript marker (`_`).
    Subscript,
    /// A backslash followed by one or more ASCII letters.
    ControlWord(String),
    /// A backslash followed by one non-letter character.
    ControlSymbol(char),
    /// An opening brace that begins a group.
    BeginGroup,
    /// A closing brace that ends a group.
    EndGroup,
}

/// A token together with the source location where it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Token category and associated character or control-sequence name.
    pub kind: TokenKind,
    /// One-based line and column in the original source.
    pub position: Position,
    pub(crate) catcode: u8,
    pub(crate) protected: bool,
}

/// Encodes a token list into a reversible payload for core mark nodes.
#[doc(hidden)]
pub fn encode_tokens(tokens: &[Token]) -> String {
    tokens
        .iter()
        .map(|token| {
            let (kind, payload) = match &token.kind {
                TokenKind::Character(character) => (0_u8, u32::from(*character).to_string()),
                TokenKind::Space => (1, String::new()),
                TokenKind::Paragraph => (2, String::new()),
                TokenKind::MathShift => (3, String::new()),
                TokenKind::Superscript => (4, String::new()),
                TokenKind::Subscript => (5, String::new()),
                TokenKind::ControlWord(name) => (6, name.clone()),
                TokenKind::ControlSymbol(symbol) => (7, u32::from(*symbol).to_string()),
                TokenKind::BeginGroup => (8, String::new()),
                TokenKind::EndGroup => (9, String::new()),
            };
            format!("{}:{}:{}", token.catcode, kind, payload)
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Decodes a token-list payload previously created by [`encode_tokens`].
#[doc(hidden)]
pub fn decode_tokens(encoded: &str) -> Vec<Token> {
    if encoded.is_empty() {
        return Vec::new();
    }
    encoded
        .split('|')
        .filter_map(|entry| {
            let mut parts = entry.splitn(3, ':');
            let catcode = parts.next()?.parse::<u8>().ok()?;
            let kind = parts.next()?.parse::<u8>().ok()?;
            let payload = parts.next().unwrap_or_default();
            let kind = match kind {
                0 => TokenKind::Character(char::from_u32(payload.parse().ok()?)?),
                1 => TokenKind::Space,
                2 => TokenKind::Paragraph,
                3 => TokenKind::MathShift,
                4 => TokenKind::Superscript,
                5 => TokenKind::Subscript,
                6 => TokenKind::ControlWord(payload.to_owned()),
                7 => TokenKind::ControlSymbol(char::from_u32(payload.parse().ok()?)?),
                8 => TokenKind::BeginGroup,
                9 => TokenKind::EndGroup,
                _ => return None,
            };
            Some(Token {
                kind,
                position: Position::default(),
                catcode,
                protected: false,
            })
        })
        .collect()
}

impl Token {
    /// Returns the category code this token had when it was read.
    pub fn catcode(&self) -> u8 {
        self.catcode
    }
}

/// Mutable TeX category-code table with ordinary group scoping.
#[derive(Debug, Clone)]
pub(crate) struct CatCodes {
    values: [u8; 256],
    scopes: Vec<Vec<(u8, u8)>>,
}

impl Default for CatCodes {
    fn default() -> Self {
        let mut values = [12_u8; 256];
        values[0] = 9;
        values[b' ' as usize] = 10;
        values[b'\r' as usize] = 5;
        values[b'%' as usize] = 14;
        values[b'\\' as usize] = 0;
        values[b'A' as usize..=b'Z' as usize].fill(11);
        values[b'a' as usize..=b'z' as usize].fill(11);
        values[127] = 15;
        Self {
            values,
            scopes: Vec::new(),
        }
    }
}

#[cfg(test)]
impl CatCodes {
    fn plain() -> Self {
        let mut values = Self::default();
        values.set(b'\t', 10, true);
        values.set(b'{', 1, true);
        values.set(b'}', 2, true);
        values.set(b'$', 3, true);
        values.set(b'&', 4, true);
        values.set(b'#', 6, true);
        values.set(b'^', 7, true);
        values.set(b'_', 8, true);
        values.set(b'~', 13, true);
        values
    }
}

impl CatCodes {
    pub(crate) fn get(&self, byte: u8) -> u8 {
        self.values[usize::from(byte)]
    }

    pub(crate) fn set(&mut self, byte: u8, value: u8, global: bool) {
        if global {
            for scope in &mut self.scopes {
                scope.retain(|(index, _)| *index != byte);
            }
        } else if let Some(scope) = self.scopes.last_mut()
            && !scope.iter().any(|(index, _)| *index == byte)
        {
            scope.push((byte, self.values[usize::from(byte)]));
        }
        self.values[usize::from(byte)] = value;
    }

    fn enter_group(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn leave_group(&mut self) {
        if let Some(scope) = self.scopes.pop() {
            for (byte, previous) in scope.into_iter().rev() {
                self.values[usize::from(byte)] = previous;
            }
        }
    }
}

#[derive(Clone)]
struct RawChar {
    byte: u8,
    position: Position,
    physical_newline: bool,
}

#[derive(Clone)]
pub(crate) struct Lexer<'a> {
    source: Cow<'a, str>,
    base_dir: Option<PathBuf>,
    cursor: usize,
    line: usize,
    column: usize,
    after_control_word: bool,
    skip_leading_spaces: bool,
    line_has_nonblank: bool,
    leading_space: Option<Position>,
    space_last: bool,
    last_was_paragraph: bool,
    held: Option<RawChar>,
    pending_final_newline: bool,
    end_after_line: bool,
    finished_line: bool,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(source: &'a str) -> Self {
        Self::with_source(Cow::Borrowed(source), None)
    }

    pub(crate) fn new_owned(source: String, base_dir: Option<PathBuf>) -> Self {
        Self::with_source(Cow::Owned(source), base_dir)
    }

    fn with_source(source: Cow<'a, str>, base_dir: Option<PathBuf>) -> Self {
        let pending_final_newline = !source.is_empty() && !source.ends_with(['\n', '\r']);
        Self {
            source,
            base_dir,
            cursor: 0,
            line: 1,
            column: 1,
            after_control_word: false,
            skip_leading_spaces: true,
            line_has_nonblank: false,
            leading_space: None,
            space_last: false,
            last_was_paragraph: false,
            held: None,
            pending_final_newline,
            end_after_line: false,
            finished_line: false,
        }
    }

    fn end_after_line(&mut self) {
        self.end_after_line = true;
    }

    fn base_dir(&self) -> Option<PathBuf> {
        self.base_dir.clone()
    }

    pub(crate) fn next_token(
        &mut self,
        catcodes: &CatCodes,
        endlinechar: Option<u8>,
    ) -> Result<Option<Token>> {
        loop {
            if self.finished_line {
                return Ok(None);
            }
            if self.held.is_none()
                && self.leading_space.is_none()
                && !self.after_control_word
                && !self.skip_leading_spaces
                && self.cursor < self.source.len()
            {
                let byte = self.source.as_bytes()[self.cursor];
                if byte != b'^' && byte != b'\n' && byte != b'\r' && byte.is_ascii() {
                    let category = catcodes.get(byte);
                    if matches!(category, 4 | 6 | 11 | 12 | 13) {
                        let position = Position {
                            line: self.line,
                            column: self.column,
                        };
                        self.cursor += 1;
                        self.column += 1;
                        self.space_last = false;
                        self.last_was_paragraph = false;
                        return Ok(Some(Token {
                            kind: TokenKind::Character(char::from(byte)),
                            position,
                            catcode: category,
                            protected: false,
                        }));
                    }
                    if category == 10 && byte == b' ' && !self.space_last {
                        let position = Position {
                            line: self.line,
                            column: self.column,
                        };
                        self.cursor += 1;
                        self.column += 1;
                        self.space_last = true;
                        self.last_was_paragraph = false;
                        return Ok(Some(Token {
                            kind: TokenKind::Space,
                            position,
                            catcode: 10,
                            protected: false,
                        }));
                    }
                }
            }
            let Some(raw) = self.next_raw(endlinechar)? else {
                if let Some(position) = self.leading_space.take()
                    && !self.space_last
                {
                    let token = Token {
                        kind: TokenKind::Space,
                        position,
                        catcode: 10,
                        protected: false,
                    };
                    return Ok(Some(self.record(token)));
                }
                return Ok(None);
            };
            let category = catcodes.get(raw.byte);
            let physical_newline = raw.physical_newline;
            if physical_newline && self.end_after_line {
                self.finished_line = true;
            }
            if physical_newline && endlinechar.is_none() {
                self.line_has_nonblank = false;
                self.after_control_word = false;
                self.skip_leading_spaces = true;
                self.leading_space = None;
                continue;
            }

            if category == 14 {
                if physical_newline {
                    self.line_has_nonblank = false;
                    self.after_control_word = false;
                    self.skip_leading_spaces = true;
                } else {
                    self.consume_comment();
                }
                continue;
            }
            if category == 9 {
                if physical_newline {
                    self.line_has_nonblank = false;
                    self.after_control_word = false;
                    self.skip_leading_spaces = true;
                }
                continue;
            }
            if category == 10 {
                if physical_newline {
                    let suppress = std::mem::take(&mut self.after_control_word);
                    self.line_has_nonblank = false;
                    self.skip_leading_spaces = true;
                    if suppress || self.space_last {
                        continue;
                    }
                    let token = Token {
                        kind: TokenKind::Space,
                        position: raw.position,
                        catcode: 10,
                        protected: false,
                    };
                    return Ok(Some(self.record(token)));
                }
                if self.after_control_word {
                    continue;
                }
                if self.skip_leading_spaces {
                    continue;
                }
                if !self.line_has_nonblank {
                    self.leading_space.get_or_insert(raw.position);
                    continue;
                }
                if !self.space_last {
                    let token = Token {
                        kind: TokenKind::Space,
                        position: raw.position,
                        catcode: 10,
                        protected: false,
                    };
                    return Ok(Some(self.record(token)));
                }
                continue;
            }
            if category == 5 {
                if let Some(token) = self.end_line(raw.position) {
                    return Ok(Some(self.record(token)));
                }
                continue;
            }

            if let Some(position) = self.leading_space.take()
                && !self.space_last
            {
                self.held = Some(raw);
                let token = Token {
                    kind: TokenKind::Space,
                    position,
                    catcode: 10,
                    protected: false,
                };
                return Ok(Some(self.record(token)));
            }

            self.skip_leading_spaces = false;
            self.line_has_nonblank = true;
            if self.after_control_word {
                self.after_control_word = false;
            }

            let token = match category {
                0 => {
                    let Some(next) = self.next_raw(endlinechar)? else {
                        return Err(Error::at(
                            "an escape character at the end of input is not supported",
                            raw.position,
                        ));
                    };
                    if next.physical_newline {
                        return Err(Error::at(
                            "a backslash at the end of a line is not supported",
                            raw.position,
                        ));
                    }
                    if catcodes.get(next.byte) == 11 {
                        let mut name = String::new();
                        name.push(char::from(next.byte));
                        let start = self.cursor;
                        let bytes = self.source.as_bytes();
                        while self.cursor < bytes.len() {
                            let byte = bytes[self.cursor];
                            if byte.is_ascii()
                                && !matches!(byte, b'^' | b'\n' | b'\r')
                                && catcodes.get(byte) == 11
                            {
                                self.cursor += 1;
                                self.column += 1;
                            } else {
                                break;
                            }
                        }
                        name.push_str(&self.source[start..self.cursor]);
                        while let Some(following) = self.next_raw(endlinechar)? {
                            if catcodes.get(following.byte) == 11 {
                                name.push(char::from(following.byte));
                            } else {
                                self.held = Some(following);
                                break;
                            }
                        }
                        self.after_control_word = true;
                        Token {
                            kind: TokenKind::ControlWord(name),
                            position: raw.position,
                            catcode: 16,
                            protected: false,
                        }
                    } else {
                        Token {
                            kind: TokenKind::ControlSymbol(char::from(next.byte)),
                            position: raw.position,
                            catcode: 16,
                            protected: false,
                        }
                    }
                }
                1 => Token {
                    kind: TokenKind::BeginGroup,
                    position: raw.position,
                    catcode: 1,
                    protected: false,
                },
                2 => Token {
                    kind: TokenKind::EndGroup,
                    position: raw.position,
                    catcode: 2,
                    protected: false,
                },
                3 => Token {
                    kind: TokenKind::MathShift,
                    position: raw.position,
                    catcode: 3,
                    protected: false,
                },
                4 | 6 | 11 | 12 | 13 => Token {
                    kind: TokenKind::Character(char::from(raw.byte)),
                    position: raw.position,
                    catcode: category,
                    protected: false,
                },
                7 => Token {
                    kind: TokenKind::Superscript,
                    position: raw.position,
                    catcode: 7,
                    protected: false,
                },
                8 => Token {
                    kind: TokenKind::Subscript,
                    position: raw.position,
                    catcode: 8,
                    protected: false,
                },
                15 => {
                    return Err(Error::at(
                        format!("invalid character code U+{:02X}", raw.byte),
                        raw.position,
                    ));
                }
                _ => {
                    return Err(Error::at(
                        format!("unsupported category code {category}"),
                        raw.position,
                    ));
                }
            };
            if physical_newline {
                self.line_has_nonblank = false;
                self.after_control_word = false;
                self.skip_leading_spaces = true;
            }
            return Ok(Some(self.record(token)));
        }
    }

    fn record(&mut self, token: Token) -> Token {
        self.space_last = token.kind == TokenKind::Space;
        self.last_was_paragraph = token.kind == TokenKind::Paragraph;
        token
    }

    fn end_line(&mut self, position: Position) -> Option<Token> {
        let was_blank = !self.line_has_nonblank;
        let after_control_word = std::mem::take(&mut self.after_control_word);
        let leading_space = self.leading_space.take();
        self.line_has_nonblank = false;
        self.skip_leading_spaces = true;

        if was_blank {
            if self.last_was_paragraph {
                return None;
            }
            return Some(Token {
                kind: TokenKind::Paragraph,
                position,
                catcode: 5,
                protected: false,
            });
        }
        if leading_space.is_some() || after_control_word || self.space_last {
            return None;
        }
        self.leading_space = Some(position);
        None
    }

    fn consume_comment(&mut self) {
        while self.cursor < self.source.len() {
            match self.source.as_bytes()[self.cursor] {
                b'\n' => {
                    self.cursor += 1;
                    self.line += 1;
                    self.column = 1;
                    break;
                }
                b'\r' => {
                    self.cursor += 1;
                    if self.source.as_bytes().get(self.cursor) == Some(&b'\n') {
                        self.cursor += 1;
                    }
                    self.line += 1;
                    self.column = 1;
                    break;
                }
                _ => {
                    self.cursor += 1;
                    self.column += 1;
                }
            }
        }
        if self.cursor >= self.source.len() {
            self.pending_final_newline = false;
        }
        self.line_has_nonblank = false;
        self.after_control_word = false;
        self.skip_leading_spaces = true;
    }

    fn next_raw(&mut self, endlinechar: Option<u8>) -> Result<Option<RawChar>> {
        if let Some(raw) = self.held.take() {
            return Ok(Some(raw));
        }
        if self.cursor >= self.source.len() {
            if self.pending_final_newline {
                self.pending_final_newline = false;
                return Ok(Some(RawChar {
                    byte: endlinechar.unwrap_or(9),
                    position: Position {
                        line: self.line,
                        column: self.column,
                    },
                    physical_newline: true,
                }));
            }
            return Ok(None);
        }

        let position = Position {
            line: self.line,
            column: self.column,
        };
        let bytes = self.source.as_bytes();
        let byte = bytes[self.cursor];
        if byte == b'\n' || byte == b'\r' {
            self.cursor += 1;
            if byte == b'\r' && bytes.get(self.cursor) == Some(&b'\n') {
                self.cursor += 1;
            }
            self.line += 1;
            self.column = 1;
            return Ok(Some(RawChar {
                byte: endlinechar.unwrap_or(9),
                position,
                physical_newline: true,
            }));
        }
        if byte == b'^'
            && bytes.get(self.cursor + 1) == Some(&b'^')
            && let Some(&third) = bytes.get(self.cursor + 2)
            && third != b'\n'
            && third != b'\r'
        {
            let decoded = if third.is_ascii_alphabetic() {
                third.to_ascii_uppercase() - b'A' + 1
            } else {
                third ^ 64
            };
            self.cursor += 3;
            self.column += 3;
            return Ok(Some(RawChar {
                byte: decoded,
                position,
                physical_newline: false,
            }));
        }
        if !byte.is_ascii() {
            let character = self.source[self.cursor..]
                .chars()
                .next()
                .expect("a non-ASCII byte starts a character");
            return Err(Error::at(
                format!("non-ASCII character '{character}' is not supported yet"),
                position,
            ));
        }
        self.cursor += 1;
        self.column += 1;
        Ok(Some(RawChar {
            byte,
            position,
            physical_newline: false,
        }))
    }
}

/// Active characters share TeX's control-sequence meanings but use a private
/// key so they cannot collide with a control word of the same spelling.
pub(crate) fn active_key(character: char) -> String {
    format!("{ACTIVE_KEY_PREFIX}{character}")
}

/// Describes an unresolved control sequence or active character for diagnostics.
pub(crate) fn undefined_binding_message(name: &str) -> String {
    name.strip_prefix(ACTIVE_KEY_PREFIX).map_or_else(
        || format!("control sequence \\{name}"),
        |character| format!("active character '{character}'"),
    )
}

/// Input stack used by expansion: pushed-back tokens come before live source.
#[derive(Clone)]
pub(crate) struct TokenInput<'a> {
    tokens: Vec<Token>,
    token_lines: Vec<usize>,
    lexers: Vec<Lexer<'a>>,
    deferred_tokens: Vec<Vec<Token>>,
    deferred_lines: Vec<Vec<usize>>,
    catcodes: CatCodes,
    endlinechar: i32,
    endlinechar_scopes: Vec<Option<i32>>,
    current_line: usize,
    error: Option<Error>,
}

impl<'a> TokenInput<'a> {
    pub(crate) fn from_tokens(tokens: Vec<Token>) -> Self {
        let mut tokens = tokens;
        let mut token_lines: Vec<usize> = tokens.iter().map(|token| token.position.line).collect();
        tokens.reverse();
        token_lines.reverse();
        Self {
            tokens,
            token_lines,
            lexers: Vec::new(),
            deferred_tokens: Vec::new(),
            deferred_lines: Vec::new(),
            catcodes: CatCodes::default(),
            endlinechar: 13,
            endlinechar_scopes: Vec::new(),
            current_line: 1,
            error: None,
        }
    }

    pub(crate) fn from_source(source: &'a str) -> Self {
        Self::from_source_with_base(source, std::env::current_dir().ok())
    }

    pub(crate) fn from_source_with_base(source: &'a str, base_dir: Option<PathBuf>) -> Self {
        let base_dir = base_dir.or_else(|| std::env::current_dir().ok());
        Self {
            tokens: Vec::new(),
            token_lines: Vec::new(),
            lexers: vec![Lexer::with_source(Cow::Borrowed(source), base_dir)],
            deferred_tokens: Vec::new(),
            deferred_lines: Vec::new(),
            catcodes: CatCodes::default(),
            endlinechar: 13,
            endlinechar_scopes: Vec::new(),
            current_line: 1,
            error: None,
        }
    }

    pub(crate) fn push_source(&mut self, source: String, base_dir: Option<PathBuf>) {
        self.deferred_tokens.push(std::mem::take(&mut self.tokens));
        self.deferred_lines
            .push(std::mem::take(&mut self.token_lines));
        self.lexers.push(Lexer::new_owned(source, base_dir));
    }

    pub(crate) fn end_current_source(&mut self) {
        if let Some(lexer) = self.lexers.last_mut() {
            lexer.end_after_line();
        }
    }

    pub(crate) fn tokenize_line(&self, line: &str) -> Result<Vec<Token>> {
        let mut source = line.to_owned();
        source.push('\n');
        let mut lexer = Lexer::new_owned(source, None);
        let endlinechar = u8::try_from(self.endlinechar).ok();
        let mut tokens = Vec::new();
        while let Some(token) = lexer.next_token(&self.catcodes, endlinechar)? {
            tokens.push(token);
        }
        Ok(tokens)
    }

    pub(crate) fn current_base_dir(&self) -> Option<PathBuf> {
        self.lexers.last().and_then(Lexer::base_dir)
    }

    pub(crate) fn source_depth(&self) -> usize {
        self.lexers.len()
    }

    fn fill(&mut self, index: usize) {
        while self.tokens.len() <= index {
            let Some(lexer) = self.lexers.last_mut() else {
                break;
            };
            match lexer.next_token(&self.catcodes, u8::try_from(self.endlinechar).ok()) {
                Ok(Some(token)) => {
                    let line = lexer.line;
                    self.tokens.insert(0, token);
                    self.token_lines.insert(0, line);
                }
                Ok(None) => {
                    self.lexers.pop();
                    if let Some(tokens) = self.deferred_tokens.pop() {
                        self.tokens = tokens;
                        self.token_lines = self.deferred_lines.pop().unwrap_or_default();
                    }
                }
                Err(error) => {
                    self.error = Some(error);
                    self.lexers.clear();
                }
            }
        }
    }

    pub(crate) fn front(&mut self) -> Option<&Token> {
        self.fill(0);
        self.tokens.last()
    }

    pub(crate) fn get(&mut self, index: usize) -> Option<&Token> {
        self.fill(index);
        self.tokens
            .len()
            .checked_sub(index + 1)
            .and_then(|position| self.tokens.get(position))
    }

    pub(crate) fn pop_front(&mut self) -> Option<Token> {
        self.fill(0);
        let token = self.tokens.pop();
        let line = self.token_lines.pop();
        if token.is_some() {
            self.current_line = line.unwrap_or(self.current_line);
        }
        token
    }

    pub(crate) fn push_front(&mut self, token: Token) {
        self.tokens.push(token);
        self.token_lines.push(self.current_line);
    }

    pub(crate) fn len(&self) -> usize {
        self.tokens.len()
    }

    pub(crate) fn catcode(&self, byte: u8) -> u8 {
        self.catcodes.get(byte)
    }

    pub(crate) fn set_catcode(&mut self, byte: u8, value: u8, global: bool) {
        self.catcodes.set(byte, value, global);
    }

    pub(crate) fn enter_group(&mut self) {
        self.catcodes.enter_group();
        self.endlinechar_scopes.push(None);
    }

    pub(crate) fn leave_group(&mut self) {
        self.catcodes.leave_group();
        if let Some(previous) = self.endlinechar_scopes.pop()
            && let Some(value) = previous
        {
            self.endlinechar = value;
        }
    }

    pub(crate) fn set_endlinechar(&mut self, value: i32, global: bool) {
        if global {
            self.endlinechar_scopes.fill(None);
        } else if let Some(saved) = self.endlinechar_scopes.last_mut()
            && saved.is_none()
        {
            *saved = Some(self.endlinechar);
        }
        self.endlinechar = value;
    }

    pub(crate) fn current_line(&self) -> usize {
        self.current_line
    }

    pub(crate) fn take_error(&mut self) -> Option<Error> {
        self.error.take()
    }
}

/// Converts source text into a flat token stream using TeX82 INITEX categories.
///
/// Comments consume the rest of their line, runs of spaces collapse, and a
/// blank line produces a single paragraph token. Unsupported characters and
/// malformed control sequences return an error carrying their source position.
pub fn tokenize(source: &str) -> Result<Vec<Token>> {
    let catcodes = CatCodes::default();
    tokenize_with_catcodes(source, &catcodes)
}

fn tokenize_with_catcodes(source: &str, catcodes: &CatCodes) -> Result<Vec<Token>> {
    let mut lexer = Lexer::new(source);
    let mut tokens = Vec::with_capacity(source.len().min(1_000_000));
    while let Some(token) = lexer.next_token(catcodes, Some(13))? {
        tokens.push(token);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokenize_plain(source: &str) -> Result<Vec<Token>> {
        tokenize_with_catcodes(source, &CatCodes::plain())
    }

    fn kinds(source: &str) -> Vec<TokenKind> {
        tokenize_plain(source)
            .unwrap()
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    #[test]
    fn collapses_spaces_and_single_newlines() {
        assert_eq!(
            kinds("hello   world\nagain"),
            vec![
                TokenKind::Character('h'),
                TokenKind::Character('e'),
                TokenKind::Character('l'),
                TokenKind::Character('l'),
                TokenKind::Character('o'),
                TokenKind::Space,
                TokenKind::Character('w'),
                TokenKind::Character('o'),
                TokenKind::Character('r'),
                TokenKind::Character('l'),
                TokenKind::Character('d'),
                TokenKind::Space,
                TokenKind::Character('a'),
                TokenKind::Character('g'),
                TokenKind::Character('a'),
                TokenKind::Character('i'),
                TokenKind::Character('n'),
                TokenKind::Space,
            ]
        );
    }

    #[test]
    fn emits_one_paragraph_for_blank_lines() {
        let tokens = kinds("one\n\n\n two");

        assert_eq!(
            tokens
                .iter()
                .filter(|kind| **kind == TokenKind::Paragraph)
                .count(),
            1
        );
        assert!(tokens.contains(&TokenKind::Paragraph));
    }

    #[test]
    fn comments_remove_the_end_of_line() {
        let mut expected: Vec<_> = "hello".chars().map(TokenKind::Character).collect();
        expected.push(TokenKind::Space);
        assert_eq!(kinds("hel% ignored\nlo"), expected);
        assert!(kinds("% only a comment").is_empty());
    }

    #[test]
    fn reads_control_words_and_symbols() {
        let tokens = tokenize_plain("\\hello  \\% world").unwrap();

        assert_eq!(tokens[0].kind, TokenKind::ControlWord("hello".into()));
        assert_eq!(tokens[1].kind, TokenKind::ControlSymbol('%'));
        assert_eq!(tokens[2].kind, TokenKind::Space);
        assert_eq!(tokens[0].position, Position { line: 1, column: 1 });
    }

    #[test]
    fn recognizes_math_shift_and_script_markers() {
        assert_eq!(
            kinds("$x^2_1$"),
            [
                TokenKind::MathShift,
                TokenKind::Character('x'),
                TokenKind::Superscript,
                TokenKind::Character('2'),
                TokenKind::Subscript,
                TokenKind::Character('1'),
                TokenKind::MathShift,
                TokenKind::Space,
            ]
        );
    }

    #[test]
    fn records_default_special_categories() {
        let tokens = tokenize("~&@").unwrap();
        assert_eq!(tokens[0].catcode, 12);
        assert_eq!(tokens[1].catcode, 12);
        assert_eq!(tokens[2].catcode, 12);
        assert_eq!(tokens.len(), 4);
        assert_eq!(tokens[3].kind, TokenKind::Space);

        let plain = tokenize_plain("~&@").unwrap();
        assert_eq!(plain[0].catcode, 13);
        assert_eq!(plain[1].catcode, 4);
        assert_eq!(plain[2].catcode, 12);
    }

    #[test]
    fn decodes_caret_caret_notation() {
        assert_eq!(
            kinds("^^K"),
            [TokenKind::Character('\u{0b}'), TokenKind::Space]
        );
        assert_eq!(
            kinds("^^A"),
            [TokenKind::Character('\u{01}'), TokenKind::Space]
        );
        assert!(tokenize_plain("^^?").is_err());
    }

    #[test]
    fn reports_source_positions_for_unsupported_input() {
        let non_ascii = tokenize_plain("ok\n中文").unwrap_err();
        assert_eq!((non_ascii.line(), non_ascii.column()), (2, 1));
        assert!(non_ascii.message().contains("non-ASCII"));

        let trailing = tokenize_plain("ok\\").unwrap_err();
        assert!(trailing.message().contains("backslash"));
    }
}
