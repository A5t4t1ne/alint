//! YAML tokens where PyYAML puts them, for porting yamllint's token rules.
//!
//! yamllint's rules read PyYAML's token stream: each token's start and
//! end mark (0-based line and column, and a char offset), and the text
//! between tokens, where it finds comments. yaml-rust2's scanner, which
//! descends from the same libyaml design, makes the same tokens in the
//! same order, but marks some of them elsewhere and gives none an end.
//! This module moves the starts to where PyYAML has them and works out
//! the ends, so a rule can be ported line for line. The vendored scanner
//! records what is needed for that (see `vendor/yaml-rust2/ALINT-PATCHES.md`).

use yaml_rust2::scanner::{Scanner, TScalarStyle, TokenType};

/// A position, as PyYAML's `Mark`: everything 0-based, `pointer` in chars.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Mark {
    pub line: usize,
    pub column: usize,
    pub pointer: usize,
}

#[derive(Debug)]
pub struct Token {
    pub ty: TokenType,
    pub start: Mark,
    pub end: Mark,
}

impl Token {
    pub fn is_scalar(&self) -> bool {
        matches!(self.ty, TokenType::Scalar(..))
    }

    /// A plain (unquoted, not block) scalar's text.
    pub fn plain(&self) -> Option<&str> {
        match &self.ty {
            TokenType::Scalar(TScalarStyle::Plain, text) => Some(text),
            _ => None,
        }
    }

    pub fn is_tag(&self) -> bool {
        matches!(self.ty, TokenType::Tag(..))
    }
}

/// A scanned file: its characters, its tokens, and where each line starts.
pub struct Stream {
    pub chars: Vec<char>,
    pub tokens: Vec<Token>,
    line_starts: Vec<usize>,
}

impl Stream {
    /// The mark for a char offset.
    pub fn mark(&self, pointer: usize) -> Mark {
        let line = self.line_starts.partition_point(|&s| s <= pointer) - 1;
        Mark {
            line,
            column: pointer - self.line_starts[line],
            pointer,
        }
    }

    /// The text of the (0-based) line, without its line break.
    pub fn line_text(&self, line: usize) -> String {
        let start = self
            .line_starts
            .get(line)
            .copied()
            .unwrap_or(self.chars.len());
        self.chars[start..]
            .iter()
            .take_while(|c| **c != '\n' && **c != '\r')
            .collect()
    }

    /// yamllint's `get_line_indent`: the spaces that start the token's line.
    pub fn line_indent(&self, token: &Token) -> usize {
        let start = self.line_starts[token.start.line];
        self.chars[start..]
            .iter()
            .take_while(|c| **c == ' ')
            .count()
    }
}

/// Scan `content`, or `None` when it is not YAML the scanner can read.
pub fn scan(content: &str) -> Option<Stream> {
    let chars: Vec<char> = content.chars().collect();
    let mut line_starts = vec![0];
    for (i, c) in chars.iter().enumerate() {
        // PyYAML breaks lines at `\r\n`, a lone `\r`, and `\n`.
        if *c == '\n' || (*c == '\r' && chars.get(i + 1) != Some(&'\n')) {
            line_starts.push(i + 1);
        }
    }
    let mut scanner = Scanner::new(content.chars());
    let raw: Vec<_> = scanner.by_ref().collect();
    if scanner.get_error().is_some() {
        return None;
    }
    let mut stream = Stream {
        chars,
        tokens: Vec::with_capacity(raw.len()),
        line_starts,
    };
    let len = stream.chars.len();
    for token in raw {
        let index = token.0.index();
        let start = match token.1 {
            // yaml-rust2 marks a block entry past its `- ` and a block
            // scalar at its first line of content; PyYAML at the `-` and
            // at the `|` or `>`.
            TokenType::BlockEntry
            | TokenType::Scalar(TScalarStyle::Literal | TScalarStyle::Folded, _) => scanner
                .token_start(index)
                .map_or(index, |mark| mark.index()),
            _ => index,
        }
        .min(len);
        let width = |n: usize| (start + n).min(len);
        let end = match &token.1 {
            TokenType::StreamStart(_)
            | TokenType::StreamEnd
            | TokenType::BlockEnd
            | TokenType::BlockMappingStart
            | TokenType::BlockSequenceStart => start,
            // An implicit key is a zero-width mark at the key; `?` is one.
            TokenType::Key => {
                if stream.chars.get(start) == Some(&'?')
                    && stream
                        .chars
                        .get(start + 1)
                        .map_or(true, |c| c.is_whitespace())
                {
                    width(1)
                } else {
                    start
                }
            }
            TokenType::DocumentStart | TokenType::DocumentEnd => width(3),
            TokenType::Alias(name) | TokenType::Anchor(name) => width(1 + name.chars().count()),
            TokenType::Tag(..) => (start..len)
                .find(|&i| stream.chars[i].is_whitespace())
                .unwrap_or(len),
            TokenType::VersionDirective(..) | TokenType::TagDirective(..) => {
                let line_end = (start..len)
                    .find(|&i| matches!(stream.chars[i], '\n' | '\r' | '#'))
                    .unwrap_or(len);
                (start..line_end)
                    .rev()
                    .find(|&i| !stream.chars[i].is_whitespace())
                    .map_or(line_end, |i| i + 1)
            }
            TokenType::Scalar(style, _) => {
                let scanned = scanner.scalar_end(index).unwrap_or(start).min(len);
                match style {
                    // PyYAML ends a block scalar at the start of the line
                    // after the last line break it took, or at the end of
                    // a file whose last line has none.
                    TScalarStyle::Literal | TScalarStyle::Folded => {
                        let last_line = (start..scanned)
                            .rev()
                            .find(|&i| stream.chars[i] == '\n')
                            .map_or(scanned, |i| i + 1);
                        if scanned == len
                            && stream.chars[last_line..].iter().any(|c| !c.is_whitespace())
                        {
                            len
                        } else {
                            last_line
                        }
                    }
                    TScalarStyle::SingleQuoted | TScalarStyle::DoubleQuoted => {
                        closing_quote(&stream.chars, start).map_or(scanned, |i| i + 1)
                    }
                    _ => (start..scanned)
                        .rev()
                        .find(|&i| !stream.chars[i].is_whitespace())
                        .map_or(start, |i| i + 1),
                }
            }
            _ => width(1),
        };
        stream.tokens.push(Token {
            ty: token.1,
            start: stream.mark(start),
            end: stream.mark(end),
        });
    }
    // PyYAML marks a block collection's start at its first key or entry,
    // which comes next; yaml-rust2 where the scanner found out.
    for i in (0..stream.tokens.len().saturating_sub(1)).rev() {
        if matches!(
            stream.tokens[i].ty,
            TokenType::BlockMappingStart | TokenType::BlockSequenceStart
        ) {
            let at = stream.tokens[i + 1].start;
            stream.tokens[i].start = at;
            stream.tokens[i].end = at;
        }
    }
    Some(stream)
}

/// The index of the quote that closes the quoted scalar opening at `start`.
fn closing_quote(chars: &[char], start: usize) -> Option<usize> {
    let quote = *chars.get(start)?;
    let mut i = start + 1;
    while i < chars.len() {
        match chars[i] {
            '\\' if quote == '"' => i += 1,
            '\'' if quote == '\'' && chars.get(i + 1) == Some(&'\'') => i += 1,
            c if c == quote => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}
