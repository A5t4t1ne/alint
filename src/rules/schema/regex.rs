//! A small backtracking regex engine with Python's `re.search`
//! semantics, for the `pattern` and `patternProperties` keywords of
//! ansible-lint's schemas.
//!
//! It covers what those patterns use — literals and escapes, `.`,
//! classes with ranges, `\d \w \s` (Unicode-aware, as Python's are on
//! `str`), groups, alternation, quantifiers (greedy or lazy: whether a
//! pattern matches does not depend on which), `^`, `$`,
//! `\b` and lookaheads — and nothing more: a pattern it cannot read
//! is reported as such rather than guessed at.

#[derive(Debug)]
enum Node {
    Char(char),
    /// A run of literal characters.
    Literal(Vec<char>),
    /// An alternation of literals, sorted by first character. (Whether a
    /// pattern matches does not depend on the order alternatives are
    /// tried in, only which match is found, and nothing here asks that.)
    Literals(Vec<Vec<char>>),
    /// `.`: anything but a newline.
    Any,
    Class {
        items: Vec<ClassItem>,
        negated: bool,
    },
    Start,
    /// `$`: the end, or just before a final newline.
    End,
    WordBoundary(bool),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: usize,
        max: usize,
    },
    Look {
        node: Box<Node>,
        negated: bool,
    },
}

#[derive(Debug)]
enum ClassItem {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

impl ClassItem {
    fn matches(&self, c: char) -> bool {
        match *self {
            ClassItem::Range(lo, hi) => (lo..=hi).contains(&c),
            ClassItem::Digit(yes) => is_digit(c) == yes,
            ClassItem::Word(yes) => is_word(c) == yes,
            ClassItem::Space(yes) => c.is_whitespace() == yes,
        }
    }
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric())
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Debug)]
pub struct Regex {
    root: Node,
    /// Starts with `^`, so only a match at the start can succeed.
    anchored: bool,
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut parser = ParseState {
            chars: &chars,
            pos: 0,
        };
        let root = parser.alternation()?;
        if parser.pos != chars.len() {
            return Err(format!("unbalanced ')' in {pattern:?}"));
        }
        let root = simplify(root);
        let anchored = match &root {
            Node::Concat(items) => matches!(items.first(), Some(Node::Start)),
            _ => false,
        };
        Ok(Regex { root, anchored })
    }

    /// `re.match(pattern, text) is not None`: a match at the start.
    pub fn matches_start(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        matches(&self.root, &chars, 0, &mut |_| true)
    }

    /// `re.search(pattern, text) is not None`.
    pub fn search(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let last = if self.anchored { 0 } else { chars.len() };
        (0..=last).any(|start| matches(&self.root, &chars, start, &mut |_| true))
    }
}

struct ParseState<'a> {
    chars: &'a [char],
    pos: usize,
}

impl ParseState<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn alternation(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.concat()?);
        }
        Ok(if branches.len() == 1 {
            branches.pop().unwrap_or(Node::Concat(Vec::new()))
        } else {
            Node::Alt(branches)
        })
    }

    fn concat(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            items.push(self.quantified(atom)?);
        }
        Ok(Node::Concat(items))
    }

    fn quantified(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            Some('?') => (0, 1),
            Some('{') => match self.braces() {
                Some(bounds) => bounds,
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        // Past the `*`, `+`, `?` or closing `}`.
        self.pos += 1;
        // A lazy quantifier finds a different match, not a different
        // answer.
        if self.peek() == Some('?') {
            self.pos += 1;
        }
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
        })
    }

    /// `{n}`, `{n,}`, `{,m}` or `{n,m}`, leaving the position on the
    /// closing brace; `None` (a literal `{`) when it is none of those.
    fn braces(&mut self) -> Option<(usize, usize)> {
        let rest: String = self.chars[self.pos + 1..].iter().collect();
        let close = rest.find('}')?;
        let body = &rest[..close];
        let parse = |s: &str| -> Option<Option<usize>> {
            if s.is_empty() {
                Some(None)
            } else {
                s.parse().ok().map(Some)
            }
        };
        let bounds = match body.split_once(',') {
            None => {
                let n = parse(body)??;
                (n, n)
            }
            Some((lo, hi)) => (parse(lo)?.unwrap_or(0), parse(hi)?.unwrap_or(usize::MAX)),
        };
        self.pos += 1 + body.chars().count();
        Some(bounds)
    }

    fn atom(&mut self) -> Result<Node, String> {
        let c = self.peek().ok_or("unexpected end")?;
        self.pos += 1;
        Ok(match c {
            '.' => Node::Any,
            '^' => Node::Start,
            '$' => Node::End,
            '(' => {
                let mut look = None;
                if self.peek() == Some('?') {
                    match self.chars.get(self.pos + 1) {
                        Some(':') => self.pos += 2,
                        Some('=') => {
                            self.pos += 2;
                            look = Some(false);
                        }
                        Some('!') => {
                            self.pos += 2;
                            look = Some(true);
                        }
                        _ => return Err("unsupported group".to_string()),
                    }
                }
                let inner = self.alternation()?;
                if self.peek() != Some(')') {
                    return Err("missing ')'".to_string());
                }
                self.pos += 1;
                match look {
                    Some(negated) => Node::Look {
                        node: Box::new(inner),
                        negated,
                    },
                    None => inner,
                }
            }
            '[' => self.class()?,
            '\\' => match self.escape()? {
                Escaped::Char(c) => Node::Char(c),
                Escaped::Class(item) => Node::Class {
                    items: vec![item],
                    negated: false,
                },
                Escaped::Boundary(yes) => Node::WordBoundary(yes),
            },
            '*' | '+' | '?' => return Err("nothing to repeat".to_string()),
            c => Node::Char(c),
        })
    }

    fn escape(&mut self) -> Result<Escaped, String> {
        let c = self.peek().ok_or("trailing backslash")?;
        self.pos += 1;
        Ok(match c {
            'd' => Escaped::Class(ClassItem::Digit(true)),
            'D' => Escaped::Class(ClassItem::Digit(false)),
            'w' => Escaped::Class(ClassItem::Word(true)),
            'W' => Escaped::Class(ClassItem::Word(false)),
            's' => Escaped::Class(ClassItem::Space(true)),
            'S' => Escaped::Class(ClassItem::Space(false)),
            'b' => Escaped::Boundary(true),
            'B' => Escaped::Boundary(false),
            'n' => Escaped::Char('\n'),
            'r' => Escaped::Char('\r'),
            't' => Escaped::Char('\t'),
            c if c.is_ascii_alphanumeric() => return Err(format!("unsupported escape \\{c}")),
            c => Escaped::Char(c),
        })
    }

    fn class(&mut self) -> Result<Node, String> {
        let negated = self.peek() == Some('^');
        if negated {
            self.pos += 1;
        }
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let c = self.peek().ok_or("unterminated character class")?;
            self.pos += 1;
            if c == ']' && !first {
                break;
            }
            first = false;
            let lo = if c == '\\' {
                match self.escape()? {
                    Escaped::Char(c) => c,
                    Escaped::Class(item) => {
                        items.push(item);
                        continue;
                    }
                    Escaped::Boundary(_) => '\u{8}',
                }
            } else {
                c
            };
            // A range, unless the `-` is last in the class.
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']') {
                self.pos += 1;
                let c = self.peek().ok_or("unterminated character class")?;
                self.pos += 1;
                let hi = if c == '\\' {
                    match self.escape()? {
                        Escaped::Char(c) => c,
                        _ => return Err("bad range".to_string()),
                    }
                } else {
                    c
                };
                if hi < lo {
                    return Err("bad character range".to_string());
                }
                items.push(ClassItem::Range(lo, hi));
            } else {
                items.push(ClassItem::Range(lo, lo));
            }
        }
        Ok(Node::Class { items, negated })
    }
}

enum Escaped {
    Char(char),
    Class(ClassItem),
    Boundary(bool),
}

/// The same pattern, with literal runs and alternations of literals in
/// forms that match without a step per character.
fn simplify(node: Node) -> Node {
    match node {
        Node::Concat(items) => {
            let mut out: Vec<Node> = Vec::new();
            for item in items.into_iter().map(simplify) {
                match (out.last_mut(), item) {
                    (Some(Node::Literal(run)), Node::Char(c)) => run.push(c),
                    (_, Node::Char(c)) => out.push(Node::Literal(vec![c])),
                    (_, item) => out.push(item),
                }
            }
            if out.len() == 1 && matches!(out[0], Node::Literal(_)) {
                return out.pop().unwrap_or(Node::Concat(Vec::new()));
            }
            Node::Concat(out)
        }
        Node::Alt(branches) => {
            let branches: Vec<Node> = branches.into_iter().map(simplify).collect();
            if branches.iter().all(|b| matches!(b, Node::Literal(_))) {
                let mut literals: Vec<Vec<char>> = branches
                    .into_iter()
                    .filter_map(|b| match b {
                        Node::Literal(run) => Some(run),
                        _ => None,
                    })
                    .collect();
                literals.sort();
                return Node::Literals(literals);
            }
            Node::Alt(branches)
        }
        Node::Repeat { node, min, max } => Node::Repeat {
            node: Box::new(simplify(*node)),
            min,
            max,
        },
        Node::Look { node, negated } => Node::Look {
            node: Box::new(simplify(*node)),
            negated,
        },
        other => other,
    }
}

/// Whether `node` matches at `pos` with a continuation `k` that accepts
/// where the match ended.
fn matches(node: &Node, text: &[char], pos: usize, k: &mut dyn FnMut(usize) -> bool) -> bool {
    match node {
        Node::Char(c) => text.get(pos) == Some(c) && k(pos + 1),
        Node::Literal(run) => text[pos..].starts_with(run) && k(pos + run.len()),
        Node::Literals(literals) => {
            // The empty one sorts first; then those starting with the
            // next character.
            let next = text.get(pos);
            let lo = literals.partition_point(|run| run.first() < next);
            literals
                .iter()
                .take_while(|run| run.is_empty())
                .chain(literals[lo..].iter().take_while(|run| run.first() == next))
                .any(|run| text[pos..].starts_with(run) && k(pos + run.len()))
        }
        Node::Any => text.get(pos).is_some_and(|&c| c != '\n') && k(pos + 1),
        Node::Class { items, negated } => {
            text.get(pos)
                .is_some_and(|&c| items.iter().any(|item| item.matches(c)) != *negated)
                && k(pos + 1)
        }
        Node::Start => pos == 0 && k(pos),
        Node::End => (pos == text.len() || (pos + 1 == text.len() && text[pos] == '\n')) && k(pos),
        Node::WordBoundary(yes) => {
            let before = pos > 0 && is_word(text[pos - 1]);
            let after = text.get(pos).is_some_and(|&c| is_word(c));
            ((before != after) == *yes) && k(pos)
        }
        Node::Concat(items) => concat(items, text, pos, k),
        Node::Alt(branches) => branches.iter().any(|branch| matches(branch, text, pos, k)),
        Node::Repeat { node, min, max } => match single_char(node, ' ') {
            // One character at a time: take the run, then give back.
            Some(_) => {
                let run = text[pos..]
                    .iter()
                    .take(*max)
                    .take_while(|&&c| single_char(node, c) == Some(true))
                    .count();
                if run < *min {
                    return false;
                }
                (*min..=run).rev().any(|n| k(pos + n))
            }
            None => repeat(node, *min, *max, 0, text, pos, k),
        },
        Node::Look { node, negated } => {
            let found = matches(node, text, pos, &mut |_| true);
            found != *negated && k(pos)
        }
    }
}

/// For a node that always consumes exactly one character, whether it
/// takes `c`; `None` for any other node.
fn single_char(node: &Node, c: char) -> Option<bool> {
    match node {
        Node::Any => Some(c != '\n'),
        Node::Class { items, negated } => {
            Some(items.iter().any(|item| item.matches(c)) != *negated)
        }
        Node::Literal(run) if run.len() == 1 => Some(run[0] == c),
        _ => None,
    }
}

fn concat(items: &[Node], text: &[char], pos: usize, k: &mut dyn FnMut(usize) -> bool) -> bool {
    match items.split_first() {
        None => k(pos),
        Some((first, rest)) => matches(first, text, pos, &mut |next| concat(rest, text, next, k)),
    }
}

fn repeat(
    node: &Node,
    min: usize,
    max: usize,
    count: usize,
    text: &[char],
    pos: usize,
    k: &mut dyn FnMut(usize) -> bool,
) -> bool {
    let more = |k: &mut dyn FnMut(usize) -> bool| {
        count < max
            && matches(node, text, pos, &mut |next| {
                // An empty iteration past the minimum cannot help.
                (next != pos || count < min) && repeat(node, min, max, count + 1, text, next, k)
            })
    };
    if count < min {
        return more(k);
    }
    more(k) || k(pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(pattern: &str, text: &str) -> bool {
        Regex::new(pattern).unwrap().search(text)
    }

    #[test]
    fn the_schema_patterns_behave_like_python() {
        assert!(search("^[a-z][a-z0-9_]+$", "my_role"));
        assert!(!search("^[a-z][a-z0-9_]+$", "invalid-due-to-meta"));
        assert!(search(r"^\{[\{%](.|[\r\n])*[\}%]\}$", "{{ items }}"));
        assert!(search(
            r"^\{[\{%](.|[\r\n])*[\}%]\}$",
            "{% if x %}\n{% endif %}"
        ));
        assert!(!search(r"^\{[\{%](.|[\r\n])*[\}%]\}$", "my_list"));
        // `search`, not `fullmatch`: unanchored patterns match anywhere.
        assert!(search("[a-zA-Z0-9_]+", "--x--"));
        assert!(!search(r"\S", "   "));
        assert!(search(r"^\d+\s(seconds?|minutes?)$", "5 minutes"));
        assert!(search(r"\d\d\d\d-\d\d-\d\d", "on 2023-01-02"));
        // `$` also matches before a final newline, as in Python.
        assert!(search("^abc$", "abc\n"));
        assert!(!search("^abc$", "abc\n\n"));
    }

    #[test]
    fn negative_lookahead_and_unicode_words() {
        let pattern = r"^(?!(False|None|and|hosts)$)[a-zA-Z_][\w]*$";
        assert!(search(pattern, "my_var"));
        assert!(search(pattern, "hostsx"));
        assert!(!search(pattern, "hosts"));
        assert!(!search(pattern, "123"));
        assert!(!search(pattern, "é"));
        assert!(search(pattern, "aé"));
        assert!(search("[a-zA-Z.-_0-9]", "Z"));
    }

    #[test]
    fn semver() {
        let pattern = r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+([0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?$";
        assert!(search(pattern, "1.2.3"));
        assert!(search(pattern, "1.2.3-rc.1+build.5"));
        assert!(!search(pattern, "1.2"));
        assert!(!search(pattern, "01.2.3"));
    }
}
