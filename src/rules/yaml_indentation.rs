//! `yaml[indentation]` — yamllint's `indentation` rule, which ansible-lint
//! runs, ported token for token.
//!
//! yamllint walks PyYAML's token stream keeping a stack of open block
//! and flow collections, keys and values, each with the column its
//! children must start at; every token that begins a line is checked
//! against the top of that stack. yaml-rust2's scanner descends from the
//! same libyaml design and produces the same tokens in the same places —
//! no `BlockSequenceStart` for a sequence indented level with its key, a
//! zero-width `Key` before an implicit key — so the algorithm carries
//! over unchanged, step for step, including its first-seen rule for
//! `spaces: consistent` and `indent-sequences: consistent`.
//!
//! The one thing yaml-rust2's tokens lack is an end position, which
//! yamllint needs to know where a multi-line scalar's last line is; the
//! vendored scanner records it (see `vendor/yaml-rust2/ALINT-PATCHES.md`).
//! `check-multi-line-strings` is not supported (it is off by default).

use yaml_rust2::scanner::{Scanner, TScalarStyle, TokenType};

use crate::config::{IndentSequences, Indentation};

/// One problem: 1-based line, 0-based column, message.
pub type Problem = (u32, u32, String);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Root,
    BlockMap,
    FlowMap,
    BlockSeq,
    FlowSeq,
    BlockEntry,
    Key,
    Value,
}

#[derive(Debug)]
struct Parent {
    kind: Kind,
    indent: i64,
    line_indent: i64,
    explicit_key: bool,
    implicit_block_seq: bool,
}

impl Parent {
    fn new(kind: Kind, indent: i64) -> Self {
        Parent {
            kind,
            indent,
            line_indent: 0,
            explicit_key: false,
            implicit_block_seq: false,
        }
    }
}

/// A token with what the rule needs to know about it.
struct Tok {
    ty: TokenType,
    /// 1-based.
    line: usize,
    col: usize,
    /// The line it really ends on: a scalar's last line with content.
    end_line: usize,
    explicit_key: bool,
}

impl Tok {
    fn is(&self, f: fn(&TokenType) -> bool) -> bool {
        f(&self.ty)
    }
}

fn is_block_end(t: &TokenType) -> bool {
    matches!(t, TokenType::BlockEnd)
}
fn is_block_entry(t: &TokenType) -> bool {
    matches!(t, TokenType::BlockEntry)
}
fn is_key(t: &TokenType) -> bool {
    matches!(t, TokenType::Key)
}
fn is_value(t: &TokenType) -> bool {
    matches!(t, TokenType::Value)
}
fn is_anchor_or_tag(t: &TokenType) -> bool {
    matches!(t, TokenType::Anchor(_) | TokenType::Tag(..))
}
fn is_flow_end(t: &TokenType) -> bool {
    matches!(t, TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd)
}

/// The rule's findings for `content`, or none when it does not scan.
pub fn check(content: &str, options: Indentation) -> Vec<Problem> {
    let chars: Vec<char> = content.chars().collect();
    let mut scanner = Scanner::new(chars.iter().copied());
    let raw: Vec<_> = scanner.by_ref().collect();
    if scanner.get_error().is_some() {
        return Vec::new();
    }
    // The line each char index is on, for where scalars end.
    let mut line_of = Vec::with_capacity(chars.len() + 1);
    let mut line = 1usize;
    for c in &chars {
        line_of.push(line);
        if *c == '\n' {
            line += 1;
        }
    }
    line_of.push(line);

    let tokens: Vec<Tok> = raw
        .into_iter()
        .map(|token| {
            // Where PyYAML starts the token: yaml-rust2 marks a block entry
            // past its `- ` and a block scalar at its content. (The next
            // token shares a block entry's marker, so only ask for these.)
            let moved = matches!(
                token.1,
                TokenType::BlockEntry
                    | TokenType::Scalar(TScalarStyle::Literal | TScalarStyle::Folded, _)
            );
            let mark = moved
                .then(|| scanner.token_start(token.0.index()))
                .flatten()
                .unwrap_or(token.0);
            let start = mark.index();
            let end_line = match &token.1 {
                TokenType::Scalar(..) => {
                    let end = scanner
                        .scalar_end(token.0.index())
                        .unwrap_or(start)
                        .min(chars.len());
                    // The last character that is not whitespace.
                    (start..end)
                        .rev()
                        .find(|&i| !chars[i].is_whitespace())
                        .map_or(mark.line(), |i| line_of[i])
                }
                _ => mark.line(),
            };
            let explicit_key = matches!(token.1, TokenType::Key)
                && chars.get(start) == Some(&'?')
                && chars.get(start + 1).map_or(true, |c| c.is_whitespace());
            Tok {
                ty: token.1,
                line: mark.line(),
                col: mark.col(),
                end_line,
                explicit_key,
            }
        })
        .collect();

    // yaml-rust2 marks a `BlockMappingStart` where the scanner stood when
    // it found the mapping (at the first key's `:`); PyYAML marks it at
    // the key, which is what the rule measures. The key is the next token.
    let mut tokens = tokens;
    for i in 0..tokens.len().saturating_sub(1) {
        if matches!(tokens[i].ty, TokenType::BlockMappingStart) {
            let (line, col) = (tokens[i + 1].line, tokens[i + 1].col);
            tokens[i].line = line;
            tokens[i].col = col;
            tokens[i].end_line = line;
        }
    }

    let mut state = State {
        stack: vec![Parent::new(Kind::Root, 0)],
        cur_line: 0,
        cur_line_indent: 0,
        spaces: options.spaces.map(|s| s as i64),
        indent_sequences: options.indent_sequences,
        problems: Vec::new(),
    };
    for i in 0..tokens.len() {
        let prev = i.checked_sub(1).map(|p| &tokens[p]);
        let next = tokens.get(i + 1);
        let nextnext = tokens.get(i + 2);
        if state.step(&tokens[i], prev, next, nextnext).is_none() {
            let token = &tokens[i];
            state.problems.push((
                token.line as u32,
                token.col as u32,
                "Cannot infer indentation: unexpected token".to_string(),
            ));
        }
    }
    state.problems
}

struct State {
    stack: Vec<Parent>,
    /// The line the last visible token ended on (0 before any).
    cur_line: usize,
    cur_line_indent: i64,
    /// `None` until `consistent` has seen its first indentation.
    spaces: Option<i64>,
    indent_sequences: IndentSequences,
    problems: Vec<Problem>,
}

impl State {
    fn top(&self) -> Option<&Parent> {
        self.stack.last()
    }

    fn detect_indent(&mut self, base: i64, next: &Tok) -> i64 {
        let spaces = *self.spaces.get_or_insert(next.col as i64 - base);
        base + spaces
    }

    /// One token: yamllint's `_check`. `None` where yamllint's own
    /// assertions would fail.
    fn step(
        &mut self,
        token: &Tok,
        prev: Option<&Tok>,
        next: Option<&Tok>,
        nextnext: Option<&Tok>,
    ) -> Option<()> {
        let is_visible = !matches!(
            token.ty,
            TokenType::StreamStart(_) | TokenType::StreamEnd | TokenType::BlockEnd
        ) && !matches!(&token.ty, TokenType::Scalar(_, value) if value.is_empty());
        let first_in_line = is_visible && token.line > self.cur_line;

        // Step 1: lint.
        let found = token.col as i64;
        if first_in_line {
            let top = self.top()?;
            let mut expected = top.indent;
            if token.is(is_flow_end) {
                expected = top.line_indent;
            } else if top.kind == Kind::Key && top.explicit_key && !token.is(is_value) {
                expected = self.detect_indent(expected, token);
            }
            if found != expected {
                let message = if expected < 0 {
                    format!("Wrong indentation: expected at least {}", found + 1)
                } else {
                    format!("Wrong indentation: expected {expected} but found {found}")
                };
                self.problems
                    .push((token.line as u32, token.col as u32, message));
            }
        }

        // Step 2.a.
        if is_visible {
            self.cur_line = token.end_line;
            if first_in_line {
                self.cur_line_indent = found;
            }
        }

        // Step 2.b: update the stack.
        match &token.ty {
            TokenType::BlockMappingStart => {
                let next = next?;
                if !next.is(is_key) || next.line != token.line {
                    return None;
                }
                self.stack.push(Parent::new(Kind::BlockMap, found));
            }
            TokenType::FlowMappingStart | TokenType::FlowSequenceStart => {
                let next = next?;
                let indent = if next.line == token.line {
                    next.col as i64
                } else {
                    self.detect_indent(self.cur_line_indent, next)
                };
                let kind = if matches!(token.ty, TokenType::FlowMappingStart) {
                    Kind::FlowMap
                } else {
                    Kind::FlowSeq
                };
                let mut parent = Parent::new(kind, indent);
                parent.line_indent = self.cur_line_indent;
                self.stack.push(parent);
            }
            TokenType::BlockSequenceStart => {
                let next = next?;
                if !next.is(is_block_entry) || next.line != token.line {
                    return None;
                }
                self.stack.push(Parent::new(Kind::BlockSeq, found));
            }
            TokenType::BlockEntry
                if next.is_some_and(|n| !n.is(is_block_entry) && !n.is(is_block_end)) =>
            {
                let next = next?;
                // An indentless sequence gets no BlockSequenceStart.
                if self.top()?.kind != Kind::BlockSeq {
                    let mut parent = Parent::new(Kind::BlockSeq, found);
                    parent.implicit_block_seq = true;
                    self.stack.push(parent);
                }
                let indent = if next.line == token.line || next.col == token.col {
                    next.col as i64
                } else {
                    self.detect_indent(found, next)
                };
                self.stack.push(Parent::new(Kind::BlockEntry, indent));
            }
            TokenType::Key => {
                let indent = self.top()?.indent;
                let mut parent = Parent::new(Kind::Key, indent);
                parent.explicit_key = token.explicit_key;
                self.stack.push(parent);
            }
            TokenType::Value => {
                if self.top()?.kind != Kind::Key {
                    return None;
                }
                let prev = prev?;
                let mut next = next;
                // `key: &anchor` / `key: !!tag` followed by the value on
                // the next line: the value is what counts.
                if let (Some(n), Some(nn)) = (next, nextnext) {
                    if n.is(is_anchor_or_tag) && n.line == prev.line && n.line < nn.line {
                        next = Some(nn);
                    }
                }
                if let Some(next) = next {
                    let empty = matches!(
                        next.ty,
                        TokenType::BlockEnd
                            | TokenType::FlowMappingEnd
                            | TokenType::FlowSequenceEnd
                            | TokenType::Key
                    );
                    if !empty {
                        let top_indent = self.top()?.indent;
                        let indent = if self.top()?.explicit_key {
                            self.detect_indent(top_indent, next)
                        } else if next.line == prev.line {
                            next.col as i64
                        } else if matches!(
                            next.ty,
                            TokenType::BlockSequenceStart | TokenType::BlockEntry
                        ) {
                            self.sequence_value_indent(top_indent, next)
                        } else {
                            self.detect_indent(top_indent, next)
                        };
                        self.stack.push(Parent::new(Kind::Value, indent));
                    }
                }
            }
            _ => {}
        }

        // Pop what this token closes.
        let mut consumed = false;
        loop {
            let top = self.top()?;
            let kind = top.kind;
            let second = self.stack.len().checked_sub(2).map(|i| &self.stack[i]);
            // The token ends the collection on top (each end closes one).
            let closes = match token.ty {
                TokenType::FlowSequenceEnd => kind == Kind::FlowSeq,
                TokenType::FlowMappingEnd => kind == Kind::FlowMap,
                TokenType::BlockEnd => {
                    matches!(kind, Kind::BlockMap | Kind::BlockSeq) && !top.implicit_block_seq
                }
                _ => false,
            };
            if closes && !consumed {
                self.stack.pop();
                consumed = true;
            } else if kind == Kind::BlockEntry
                && !token.is(is_block_entry)
                && second.is_some_and(|s| s.implicit_block_seq)
                && !token.is(is_anchor_or_tag)
                && !next.is_some_and(|n| n.is(is_block_entry))
            {
                self.stack.pop();
                self.stack.pop();
            } else if kind == Kind::BlockEntry
                && next.is_some_and(|n| n.is(is_block_entry) || n.is(is_block_end))
            {
                self.stack.pop();
            } else if kind == Kind::Value && !token.is(is_value) && !token.is(is_anchor_or_tag) {
                if second.map(|s| s.kind) != Some(Kind::Key) {
                    return None;
                }
                self.stack.pop();
                self.stack.pop();
            } else if kind == Kind::Key
                && next.is_some_and(|n| {
                    matches!(
                        n.ty,
                        TokenType::BlockEnd
                            | TokenType::FlowMappingEnd
                            | TokenType::FlowSequenceEnd
                            | TokenType::Key
                    )
                })
            {
                // A key without a value: part of a set.
                self.stack.pop();
            } else {
                break;
            }
        }
        Some(())
    }

    /// Where a block sequence that is a mapping's value must start, per
    /// `indent-sequences`.
    fn sequence_value_indent(&mut self, key_indent: i64, next: &Tok) -> i64 {
        match self.indent_sequences {
            IndentSequences::False => key_indent,
            IndentSequences::True => {
                if self.spaces.is_none() && next.col as i64 - key_indent == 0 {
                    // Not indented, while it should be, before the
                    // indentation width is known: "at least".
                    -1
                } else {
                    self.detect_indent(key_indent, next)
                }
            }
            IndentSequences::Whatever | IndentSequences::Consistent => {
                if next.col as i64 == key_indent {
                    if self.indent_sequences == IndentSequences::Consistent {
                        self.indent_sequences = IndentSequences::False;
                    }
                    key_indent
                } else {
                    if self.indent_sequences == IndentSequences::Consistent {
                        self.indent_sequences = IndentSequences::True;
                    }
                    self.detect_indent(key_indent, next)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(src: &str) -> Vec<(u32, u32, String)> {
        check(src, Indentation::default())
    }

    #[test]
    fn well_indented_yaml_is_clean() {
        let src = "---\n- name: P\n  hosts: all\n  tasks:\n    - name: T\n      ansible.builtin.debug:\n        msg: x\n      loop:\n        - a\n        - b\n";
        assert!(lines(src).is_empty(), "{:?}", lines(src));
    }

    #[test]
    fn a_mis_indented_key_is_reported() {
        // `b` sets the width to 2, so `c` belongs at column 4.
        let src = "a:\n  b:\n     c: 1\n  d:\n    e: 2\n";
        assert_eq!(
            lines(src),
            [(
                3,
                5,
                "Wrong indentation: expected 4 but found 5".to_string()
            )]
        );
    }

    #[test]
    fn indent_sequences_follow_the_first_seen_style_by_default() {
        // yamllint's default is `true`: a sequence must be indented
        // under its key.
        let src = "a:\n- x\n";
        assert_eq!(
            lines(src),
            [(2, 0, "Wrong indentation: expected at least 1".to_string())]
        );
        let consistent = Indentation {
            indent_sequences: IndentSequences::Consistent,
            ..Indentation::default()
        };
        assert!(check("a:\n- x\nb:\n- y\n", consistent).is_empty());
        assert_eq!(
            check("a:\n- x\nb:\n  - y\n", consistent),
            [(
                4,
                2,
                "Wrong indentation: expected 0 but found 2".to_string()
            )]
        );
    }

    #[test]
    fn flow_collections_and_multi_line_scalars() {
        assert!(lines("a: [1,\n    2]\nb: {c: 1,\n    d: 2}\n").is_empty());
        assert!(lines("a: >\n  folded\n  text\nb: 1\n").is_empty());
        // A block scalar starts at its indicator, not its content.
        assert!(lines("- a:\n    - >\n        text\n- b\n").is_empty());
        assert!(lines("a:\n  - |\n      for x\n      do\n  - b\n").is_empty());
        assert!(lines("a: 'quoted\n  across lines'\nb: 1\n").is_empty());
        assert_eq!(
            lines("a: [\n  1, 2\n  ]\n"),
            [(
                3,
                2,
                "Wrong indentation: expected 0 but found 2".to_string()
            )]
        );
    }

    #[test]
    fn spaces_can_be_fixed() {
        let four = Indentation {
            spaces: Some(4),
            ..Indentation::default()
        };
        assert!(check("a:\n    b: 1\n", four).is_empty());
        assert_eq!(
            check("a:\n  b: 1\n", four),
            [(
                2,
                2,
                "Wrong indentation: expected 4 but found 2".to_string()
            )]
        );
    }
}
