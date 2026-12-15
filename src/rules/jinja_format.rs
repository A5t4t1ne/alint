//! The spacing ansible-lint's `jinja[spacing]` asks of a template.
//!
//! Upstream lexes a template with Jinja2's own lexer and runs each
//! expression — what sits between `{{ }}`, a `{% %}` after its verb, a
//! `{# #}` comment — through the Python formatter *black*; a template is
//! reported when the result differs from what was written. This module
//! reproduces that without Python: a lexer for the template, and a
//! formatter that prints an expression the way black prints it.
//!
//! Where black would refuse an expression (Jinja's `~`, `x is
//! divisibleby 3`, a multi-line expression, free text in a comment),
//! upstream gives up on the *whole* template and reports nothing, and so
//! does [`reformat`]. Where this formatter does not know an expression's
//! shape for certain (a lambda), it gives up too: an unreported template
//! is a missed warning, a wrong suggestion would be a false one. A
//! "magic" trailing comma (`f(a, )`) is certain to be rewritten, across
//! lines: the template is reported, without a suggestion.

/// The template as upstream would rewrite it, or `None` when it cannot
/// be judged (see the module docs). `implicit` is for the keywords that
/// hold a bare expression rather than a template (`when`, `changed_when`,
/// `failed_when`, `until`), which upstream wraps in `{{ }}` to check.
pub fn reformat(text: &str, implicit: bool) -> Option<String> {
    if implicit {
        // A `when` that is already a template is no-jinja-when's
        // business; upstream's own handling of it produces nonsense.
        if text.contains("{{") || text.contains("{%") || text.contains("{#") {
            return None;
        }
        let cooked = format!("{{{{ {text} }}}}");
        let formatted = reformat_template(&cooked)?;
        return Some(
            formatted
                .get(3..formatted.len().checked_sub(3)?)?
                .to_string(),
        );
    }
    if !has_jinja(text) {
        return Some(text.to_string());
    }
    reformat_template(text)
}

/// Upstream's `has_jinja`: `{[{%#].*[%#}]}` anywhere.
fn has_jinja(text: &str) -> bool {
    let bytes = text.as_bytes();
    let Some(open) = (0..bytes.len().saturating_sub(1))
        .find(|&i| bytes[i] == b'{' && matches!(bytes[i + 1], b'{' | b'%' | b'#'))
    else {
        return false;
    };
    (open + 2..bytes.len().saturating_sub(1))
        .any(|i| matches!(bytes[i], b'%' | b'#' | b'}') && bytes[i + 1] == b'}')
}

// ---- the template ----------------------------------------------------------

fn reformat_template(text: &str) -> Option<String> {
    let rewritten = rewrite_template(text)?;
    // Upstream's `_is_block_indent_only_change`: lexing cannot restore
    // the indentation a `{%-` trims before itself, and that is not a
    // spacing problem.
    if rewritten != text && strip_block_indent(&rewritten) == strip_block_indent(text) {
        return Some(text.to_string());
    }
    Some(rewritten)
}

/// `(?m)^[ \t]+(?=\{%)` removed.
fn strip_block_indent(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let trimmed = line.trim_start_matches([' ', '\t']);
            if trimmed.starts_with("{%") {
                trimmed
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The template lexed and printed back the way upstream's lex/unlex
/// round trip prints it, with every expression reformatted.
fn rewrite_template(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 8);
    // The text of the last token printed: upstream's unlex re-inserts a
    // newline the lexer dropped, unless that token already had one.
    let mut last_value: &str = "";
    let mut rest = text;
    loop {
        let Some(open) = find_tag_start(rest) else {
            out.push_str(rest);
            break;
        };
        let (data, tag) = rest.split_at(open);
        let kind = tag.as_bytes()[1];
        let trim_before = tag.as_bytes().get(2) == Some(&b'-');
        if trim_before {
            // `{{-`, `{%-`, `{#-` strip the whitespace before them; Jinja's
            // lexer drops it from the data, and unlex puts back one
            // newline of it if the line changed without a newline showing.
            let kept = data.trim_end();
            out.push_str(kept);
            if !kept.is_empty() {
                last_value = kept;
            }
            if data[kept.len()..].contains('\n') && !last_value.contains('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(data);
        }
        let begin_len = if trim_before || tag.as_bytes().get(2) == Some(&b'+') {
            3
        } else {
            2
        };
        let body = &tag[begin_len..];

        let (inner, end_start, close) = match kind {
            b'#' => {
                let close = body.find("#}")?;
                match body[..close].strip_suffix('-') {
                    Some(inner) => (inner, close - 1, close),
                    None => (&body[..close], close, close),
                }
            }
            _ => {
                let close_char = if kind == b'{' { b'}' } else { b'%' };
                let close = find_expression_end(body, close_char)?;
                if close > 0 && body.as_bytes()[close - 1] == b'-' {
                    (&body[..close - 1], close - 1, close)
                } else {
                    (&body[..close], close, close)
                }
            }
        };
        // A `-` before the closing delimiter swallows the whitespace
        // after it into the end token.
        let mut end_len = close + 2 - end_start;
        if end_start < close {
            let after = &body[close + 2..];
            end_len += after.len() - after.trim_start().len();
        }
        let end = &body[end_start..end_start + end_len];
        let after = &body[end_start + end_len..];
        out.push_str(&tag[..begin_len]);

        match kind {
            b'%' => {
                // The verb (`if`, `for`, `set`, ...) and the whitespace
                // before it are kept as written; the rest is the
                // expression.
                let lead = inner.len() - inner.trim_start().len();
                let after_lead = &inner[lead..];
                let verb_len = after_lead
                    .char_indices()
                    .find(|(i, c)| {
                        !(c.is_alphanumeric() || *c == '_') || (*i == 0 && c.is_ascii_digit())
                    })
                    .map_or(after_lead.len(), |(i, _)| i);
                let verb = &after_lead[..verb_len];
                if verb == "raw" && after_lead[verb_len..].trim().is_empty() {
                    // `{% raw %}...{% endraw %}`: copied, not lexed.
                    let (raw, end_tag, rest_after) = split_raw(after)?;
                    out.push_str(inner);
                    out.push_str(end);
                    out.push_str(raw);
                    out.push_str(end_tag);
                    last_value = end_tag;
                    rest = rest_after;
                    continue;
                }
                out.push_str(&inner[..lead + verb_len]);
                let last_is_whitespace = verb.is_empty() && lead > 0;
                out.push_str(&format_expression(
                    &after_lead[verb_len..],
                    last_is_whitespace,
                )?);
            }
            _ => out.push_str(&format_expression(inner, false)?),
        }
        out.push_str(end);
        last_value = end;
        rest = after;
    }
    Some(out)
}

/// The first `{{`, `{%` or `{#`.
fn find_tag_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..bytes.len().saturating_sub(1))
        .find(|&i| bytes[i] == b'{' && matches!(bytes[i + 1], b'{' | b'%' | b'#'))
}

/// Where an expression's closing `}}`/`%}` starts: the first one outside
/// a string literal and outside any bracket the expression opened — the
/// same balancing Jinja's lexer does.
fn find_expression_end(body: &str, close: u8) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b'}' if depth > 0 => depth -= 1,
            c if c == close && depth == 0 && bytes.get(i + 1) == Some(&b'}') => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// After `{% raw %}`: the raw text, the `{% endraw %}` tag, and the rest.
fn split_raw(text: &str) -> Option<(&str, &str, &str)> {
    let mut from = 0;
    while let Some(i) = text[from..].find("{%").map(|i| i + from) {
        let body = text[i + 2..].strip_prefix('-').unwrap_or(&text[i + 2..]);
        let body = body.trim_start();
        if let Some(after) = body.strip_prefix("endraw") {
            let after = after.trim_start();
            let after = after.strip_prefix('-').unwrap_or(after);
            if let Some(after) = after.strip_prefix("%}") {
                let end = text.len() - after.len();
                return Some((&text[..i], &text[i..end], after));
            }
        }
        from = i + 2;
    }
    None
}

/// Upstream's `_format_expression`: black applied to the expression, its
/// leading whitespace kept as that many spaces, and one space at each end
/// guaranteed.
fn format_expression(expr: &str, last_is_whitespace: bool) -> Option<String> {
    if expr.contains('\n') || expr.contains('\r') {
        return None;
    }
    let stripped = expr.trim_start();
    let leading = expr[..expr.len() - stripped.len()].chars().count();
    let mut out = " ".repeat(leading);
    out.push_str(&blacken(stripped)?);
    if !last_is_whitespace && !out.starts_with(' ') {
        out.insert(0, ' ');
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    Some(out)
}

// ---- black, for one line of Python ----------------------------------------

/// What black makes of `source` as a one-line Python file, or `None` if
/// it would not parse (or would not stay on one line).
fn blacken(source: &str) -> Option<String> {
    let tokens = tokenize(source)?;
    if tokens.is_empty() {
        return Some(String::new());
    }
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
    };
    let statement = parser.statement()?;
    if parser.pos != tokens.len() {
        return None;
    }
    EXPLODES.with(|flag| flag.set(false));
    statement.check()?;
    if EXPLODES.with(std::cell::Cell::get) {
        // black spreads the brackets over lines, one item per line; what
        // exactly it prints is not modelled, but it is not this line.
        return Some(format!("{}\n", statement.print()));
    }
    Some(statement.print())
}

thread_local! {
    /// Set by [`Expr::check`] when black would explode a bracket.
    static EXPLODES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A "magic" trailing comma: black puts each item of the brackets on a
/// line of its own, so the expression is certain to change.
fn explodes() {
    EXPLODES.with(|flag| flag.set(true));
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Name(String),
    Number(String),
    Str(String),
    Op(&'static str),
}

const OPERATORS: &[&str] = &[
    "**=", "//=", ">>=", "<<=", "...", "->", ":=", "**", "//", "<<", ">>", "<=", ">=", "==", "!=",
    "+=", "-=", "*=", "/=", "%=", "@=", "&=", "|=", "^=", "+", "-", "*", "/", "%", "@", "|", "&",
    "^", "~", "<", ">", "(", ")", "[", "]", "{", "}", ",", ":", ".", ";", "=",
];

/// Python's reserved words, none of which can stand where a name does.
const KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

fn tokenize(source: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\x0c' {
            i += 1;
            continue;
        }
        // A string, with an optional prefix.
        let prefix_len = (0..=2).rev().find(|&n| {
            i + n < chars.len()
                && matches!(chars[i + n], '\'' | '"')
                && chars[i..i + n]
                    .iter()
                    .all(|p| matches!(p.to_ascii_lowercase(), 'r' | 'b' | 'u' | 'f'))
        });
        if let Some(n) = prefix_len {
            let start = i;
            let quote = chars[i + n];
            let triple =
                chars.get(i + n + 1) == Some(&quote) && chars.get(i + n + 2) == Some(&quote);
            let mut j = i + n + if triple { 3 } else { 1 };
            loop {
                let ch = *chars.get(j)?;
                if ch == '\\' {
                    j += 2;
                    continue;
                }
                if ch == quote {
                    if !triple {
                        j += 1;
                        break;
                    }
                    if chars.get(j + 1) == Some(&quote) && chars.get(j + 2) == Some(&quote) {
                        j += 3;
                        break;
                    }
                }
                j += 1;
            }
            tokens.push(Tok::Str(chars[start..j].iter().collect()));
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(Tok::Name(chars[start..i].iter().collect()));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) {
            let start = i;
            let (radix_prefix, mut j) = if c == '0'
                && matches!(
                    chars.get(i + 1).map(char::to_ascii_lowercase),
                    Some('x' | 'o' | 'b')
                ) {
                (true, i + 2)
            } else {
                (false, i)
            };
            if radix_prefix {
                while j < chars.len() && (chars[j].is_ascii_hexdigit() || chars[j] == '_') {
                    j += 1;
                }
            } else {
                while j < chars.len()
                    && (chars[j].is_ascii_digit() || chars[j] == '_' || chars[j] == '.')
                {
                    j += 1;
                }
                if j < chars.len() && matches!(chars[j], 'e' | 'E') {
                    let mut k = j + 1;
                    if matches!(chars.get(k), Some('+' | '-')) {
                        k += 1;
                    }
                    if chars.get(k).is_some_and(char::is_ascii_digit) {
                        j = k;
                        while j < chars.len() && (chars[j].is_ascii_digit() || chars[j] == '_') {
                            j += 1;
                        }
                    }
                }
                if j < chars.len() && matches!(chars[j], 'j' | 'J') {
                    j += 1;
                }
            }
            // `1abc`, `1.2.3`: not a number Python would accept.
            if j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '.')
            {
                return None;
            }
            let text: String = chars[start..j].iter().collect();
            if !radix_prefix && text.matches('.').count() > 1 {
                return None;
            }
            tokens.push(Tok::Number(text));
            i = j;
            continue;
        }
        let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
        let op = OPERATORS.iter().find(|op| rest.starts_with(**op))?;
        tokens.push(Tok::Op(op));
        i += op.chars().count();
    }
    Some(tokens)
}

/// black's numeric literal normalization (`normalize_numeric_literal`):
/// lower-case prefixes, exponent and imaginary marks, upper-case hex
/// digits, no `+` in an exponent, and a digit on both sides of a point.
fn normalize_number(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if let Some(digits) = lower.strip_prefix("0x") {
        return format!("0x{}", digits.to_ascii_uppercase());
    }
    if lower.starts_with("0o") || lower.starts_with("0b") {
        return lower;
    }
    if let Some((before, after)) = lower.split_once('e') {
        let (sign, after) = match after.as_bytes().first() {
            Some(b'-') => ("-", &after[1..]),
            Some(b'+') => ("", &after[1..]),
            _ => ("", after),
        };
        return format!("{}e{sign}{after}", float_digits(before));
    }
    if let Some(number) = lower.strip_suffix('j') {
        return format!("{}j", float_digits(number));
    }
    float_digits(&lower)
}

/// `1.` is `1.0` and `.5` is `0.5` to black.
fn float_digits(text: &str) -> String {
    match text.split_once('.') {
        None => text.to_string(),
        Some((before, after)) => format!(
            "{}.{}",
            if before.is_empty() { "0" } else { before },
            if after.is_empty() { "0" } else { after }
        ),
    }
}

#[derive(Debug)]
enum Expr {
    Name(String),
    Number(String),
    /// Adjacent string literals, as written.
    Strings(Vec<String>),
    Ellipsis,
    Paren(Box<Expr>),
    Tuple {
        items: Vec<Expr>,
        parens: bool,
        trailing_comma: bool,
    },
    List(Vec<Expr>, bool),
    Set(Vec<Expr>, bool),
    Dict(Vec<DictItem>, bool),
    Comprehension {
        open: char,
        element: Box<CompElement>,
        clauses: Vec<CompClause>,
    },
    Attr(Box<Expr>, String),
    Call(Box<Expr>, Vec<Arg>, bool),
    Subscript(Box<Expr>, Vec<SubItem>, bool),
    Unary(&'static str, Box<Expr>),
    Not(Box<Expr>),
    Binary(Box<Expr>, &'static str, Box<Expr>),
    Power(Box<Expr>, Box<Expr>),
    Compare(Box<Expr>, Vec<(&'static str, Expr)>),
    IfExp(Box<Expr>, Box<Expr>, Box<Expr>),
    Star(Box<Expr>),
}

#[derive(Debug)]
enum CompElement {
    Single(Expr),
    Pair(Expr, Expr),
}

#[derive(Debug)]
enum CompClause {
    For(Expr, Expr),
    If(Expr),
}

#[derive(Debug)]
enum DictItem {
    Pair(Expr, Expr),
    Unpack(Expr),
}

#[derive(Debug)]
enum Arg {
    Positional(Expr),
    Keyword(String, Expr),
    Star(Expr),
    DoubleStar(Expr),
    /// `f(x for x in y)`.
    Generator(Expr, Vec<CompClause>),
}

#[derive(Debug)]
enum SubItem {
    Index(Expr),
    Slice(Option<Expr>, Option<Expr>, Option<Option<Expr>>),
}

#[derive(Debug)]
enum Statement {
    Expr(Expr),
    /// `a = b = value`, or an augmented `a += value`.
    Assign(Vec<Expr>, &'static str, Expr),
}

struct Parser<'t> {
    tokens: &'t [Tok],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&Tok> {
        self.tokens.get(self.pos + offset)
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(o)) if *o == op)
    }

    fn is_name(&self, name: &str) -> bool {
        matches!(self.peek(), Some(Tok::Name(n)) if n == name)
    }

    fn eat_op(&mut self, op: &str) -> bool {
        let found = self.is_op(op);
        if found {
            self.pos += 1;
        }
        found
    }

    fn eat_name(&mut self, name: &str) -> bool {
        let found = self.is_name(name);
        if found {
            self.pos += 1;
        }
        found
    }

    fn expect_op(&mut self, op: &str) -> Option<()> {
        self.eat_op(op).then_some(())
    }

    fn statement(&mut self) -> Option<Statement> {
        let first = self.testlist_star()?;
        const AUGMENTED: &[&str] = &[
            "+=", "-=", "*=", "/=", "//=", "%=", "@=", "&=", "|=", "^=", ">>=", "<<=", "**=",
        ];
        if let Some(Tok::Op(op)) = self.peek() {
            if AUGMENTED.contains(op) {
                let op: &'static str = op;
                self.pos += 1;
                let value = self.testlist_star()?;
                return Some(Statement::Assign(vec![first], op, value));
            }
        }
        if !self.is_op("=") {
            return Some(Statement::Expr(first));
        }
        let mut targets = vec![first];
        while self.eat_op("=") {
            targets.push(self.testlist_star()?);
        }
        let value = targets.pop()?;
        Some(Statement::Assign(targets, "=", value))
    }

    /// `a, b, *c` — a tuple without parentheses, or a single expression.
    fn testlist_star(&mut self) -> Option<Expr> {
        let first = self.test_or_star()?;
        if !self.is_op(",") {
            return Some(first);
        }
        let mut items = vec![first];
        let mut trailing_comma = false;
        while self.eat_op(",") {
            if self.at_expression_end() {
                trailing_comma = true;
                break;
            }
            items.push(self.test_or_star()?);
        }
        Some(Expr::Tuple {
            items,
            parens: false,
            trailing_comma,
        })
    }

    fn at_expression_end(&self) -> bool {
        match self.peek() {
            None => true,
            Some(Tok::Op(op)) => matches!(*op, ")" | "]" | "}" | "=" | ";" | ":"),
            _ => false,
        }
    }

    fn test_or_star(&mut self) -> Option<Expr> {
        if self.eat_op("*") {
            return Some(Expr::Star(Box::new(self.expr()?)));
        }
        self.test()
    }

    fn test(&mut self) -> Option<Expr> {
        if self.is_name("lambda") {
            return None;
        }
        let body = self.or_test()?;
        if !self.is_name("if") {
            return Some(body);
        }
        self.pos += 1;
        let condition = self.or_test()?;
        if !self.eat_name("else") {
            return None;
        }
        let orelse = self.test()?;
        Some(Expr::IfExp(
            Box::new(body),
            Box::new(condition),
            Box::new(orelse),
        ))
    }

    fn or_test(&mut self) -> Option<Expr> {
        let mut left = self.and_test()?;
        while self.eat_name("or") {
            left = Expr::Binary(Box::new(left), "or", Box::new(self.and_test()?));
        }
        Some(left)
    }

    fn and_test(&mut self) -> Option<Expr> {
        let mut left = self.not_test()?;
        while self.eat_name("and") {
            left = Expr::Binary(Box::new(left), "and", Box::new(self.not_test()?));
        }
        Some(left)
    }

    fn not_test(&mut self) -> Option<Expr> {
        if self.eat_name("not") {
            return Some(Expr::Not(Box::new(self.not_test()?)));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Option<Expr> {
        let left = self.expr()?;
        let mut rest = Vec::new();
        loop {
            let op: &'static str = match self.peek() {
                Some(Tok::Op(op)) if matches!(*op, "<" | ">" | "==" | ">=" | "<=" | "!=") => {
                    let op: &'static str = op;
                    self.pos += 1;
                    op
                }
                Some(Tok::Name(n)) if n == "in" => {
                    self.pos += 1;
                    "in"
                }
                Some(Tok::Name(n))
                    if n == "not" && matches!(self.peek_at(1), Some(Tok::Name(m)) if m == "in") =>
                {
                    self.pos += 2;
                    "not in"
                }
                Some(Tok::Name(n)) if n == "is" => {
                    self.pos += 1;
                    if self.eat_name("not") {
                        "is not"
                    } else {
                        "is"
                    }
                }
                _ => break,
            };
            rest.push((op, self.expr()?));
        }
        if rest.is_empty() {
            Some(left)
        } else {
            Some(Expr::Compare(Box::new(left), rest))
        }
    }

    fn binary_level(
        &mut self,
        ops: &[&'static str],
        next: fn(&mut Self) -> Option<Expr>,
    ) -> Option<Expr> {
        let mut left = next(self)?;
        while let Some(Tok::Op(op)) = self.peek() {
            let Some(op) = ops.iter().find(|o| **o == *op) else {
                break;
            };
            self.pos += 1;
            left = Expr::Binary(Box::new(left), op, Box::new(next(self)?));
        }
        Some(left)
    }

    fn expr(&mut self) -> Option<Expr> {
        self.binary_level(&["|"], Self::xor_expr)
    }

    fn xor_expr(&mut self) -> Option<Expr> {
        self.binary_level(&["^"], Self::and_expr)
    }

    fn and_expr(&mut self) -> Option<Expr> {
        self.binary_level(&["&"], Self::shift_expr)
    }

    fn shift_expr(&mut self) -> Option<Expr> {
        self.binary_level(&["<<", ">>"], Self::arith_expr)
    }

    fn arith_expr(&mut self) -> Option<Expr> {
        self.binary_level(&["+", "-"], Self::term)
    }

    fn term(&mut self) -> Option<Expr> {
        self.binary_level(&["*", "/", "%", "//", "@"], Self::factor)
    }

    fn factor(&mut self) -> Option<Expr> {
        for op in ["-", "+", "~"] {
            if self.eat_op(op) {
                return Some(Expr::Unary(op, Box::new(self.factor()?)));
            }
        }
        self.power()
    }

    fn power(&mut self) -> Option<Expr> {
        let mut base = self.atom()?;
        loop {
            if self.eat_op(".") {
                match self.peek() {
                    Some(Tok::Name(name)) if !KEYWORDS.contains(&name.as_str()) => {
                        let name = name.clone();
                        self.pos += 1;
                        base = Expr::Attr(Box::new(base), name);
                    }
                    _ => return None,
                }
            } else if self.eat_op("(") {
                let (args, trailing) = self.arguments()?;
                base = Expr::Call(Box::new(base), args, trailing);
            } else if self.eat_op("[") {
                let (items, trailing) = self.subscripts()?;
                base = Expr::Subscript(Box::new(base), items, trailing);
            } else {
                break;
            }
        }
        if self.eat_op("**") {
            return Some(Expr::Power(Box::new(base), Box::new(self.factor()?)));
        }
        Some(base)
    }

    fn arguments(&mut self) -> Option<(Vec<Arg>, bool)> {
        let mut args = Vec::new();
        let mut trailing = false;
        while !self.eat_op(")") {
            let arg = if self.eat_op("**") {
                Arg::DoubleStar(self.test()?)
            } else if self.eat_op("*") {
                Arg::Star(self.test()?)
            } else if matches!(self.peek(), Some(Tok::Name(_)))
                && matches!(self.peek_at(1), Some(Tok::Op("=")))
            {
                let Some(Tok::Name(name)) = self.peek().cloned() else {
                    return None;
                };
                if KEYWORDS.contains(&name.as_str()) {
                    return None;
                }
                self.pos += 2;
                Arg::Keyword(name, self.test()?)
            } else {
                let value = self.test()?;
                if self.is_name("for") {
                    let clauses = self.comprehension_clauses()?;
                    Arg::Generator(value, clauses)
                } else {
                    Arg::Positional(value)
                }
            };
            args.push(arg);
            if self.eat_op(",") {
                if self.is_op(")") {
                    trailing = true;
                }
                continue;
            }
            self.expect_op(")")?;
            break;
        }
        Some((args, trailing))
    }

    fn subscripts(&mut self) -> Option<(Vec<SubItem>, bool)> {
        let mut items = Vec::new();
        let mut trailing = false;
        loop {
            items.push(self.subscript()?);
            if self.eat_op(",") {
                if self.eat_op("]") {
                    trailing = true;
                    break;
                }
                continue;
            }
            self.expect_op("]")?;
            break;
        }
        Some((items, trailing))
    }

    fn subscript(&mut self) -> Option<SubItem> {
        let lower = if self.is_op(":") {
            None
        } else {
            Some(self.test()?)
        };
        if !self.eat_op(":") {
            return Some(SubItem::Index(lower?));
        }
        let upper = if self.is_op(":") || self.is_op("]") || self.is_op(",") {
            None
        } else {
            Some(self.test()?)
        };
        let step = if self.eat_op(":") {
            Some(if self.is_op("]") || self.is_op(",") {
                None
            } else {
                Some(self.test()?)
            })
        } else {
            None
        };
        Some(SubItem::Slice(lower, upper, step))
    }

    fn comprehension_clauses(&mut self) -> Option<Vec<CompClause>> {
        let mut clauses = Vec::new();
        loop {
            if self.eat_name("for") {
                let target = self.target_list()?;
                if !self.eat_name("in") {
                    return None;
                }
                clauses.push(CompClause::For(target, self.or_test()?));
            } else if self.eat_name("if") {
                clauses.push(CompClause::If(self.or_test()?));
            } else {
                break;
            }
        }
        Some(clauses)
    }

    /// A comprehension's `for` target: `x` or `k, v`.
    fn target_list(&mut self) -> Option<Expr> {
        let first = self.expr()?;
        if !self.is_op(",") {
            return Some(first);
        }
        let mut items = vec![first];
        while self.eat_op(",") {
            if self.is_name("in") {
                return None;
            }
            items.push(self.expr()?);
        }
        Some(Expr::Tuple {
            items,
            parens: false,
            trailing_comma: false,
        })
    }

    fn atom(&mut self) -> Option<Expr> {
        let token = self.peek()?.clone();
        self.pos += 1;
        match token {
            Tok::Name(name) => {
                if KEYWORDS.contains(&name.as_str()) {
                    return None;
                }
                Some(Expr::Name(name))
            }
            Tok::Number(text) => Some(Expr::Number(text)),
            Tok::Str(text) => {
                let mut strings = vec![text];
                while let Some(Tok::Str(next)) = self.peek() {
                    strings.push(next.clone());
                    self.pos += 1;
                }
                Some(Expr::Strings(strings))
            }
            Tok::Op("...") => Some(Expr::Ellipsis),
            Tok::Op("(") => {
                if self.eat_op(")") {
                    return Some(Expr::Tuple {
                        items: Vec::new(),
                        parens: true,
                        trailing_comma: false,
                    });
                }
                let first = self.test_or_star()?;
                if self.is_name("for") {
                    let clauses = self.comprehension_clauses()?;
                    self.expect_op(")")?;
                    return Some(Expr::Comprehension {
                        open: '(',
                        element: Box::new(CompElement::Single(first)),
                        clauses,
                    });
                }
                if self.eat_op(")") {
                    return Some(Expr::Paren(Box::new(first)));
                }
                let mut items = vec![first];
                let mut trailing_comma = false;
                while self.eat_op(",") {
                    if self.is_op(")") {
                        trailing_comma = true;
                        break;
                    }
                    items.push(self.test_or_star()?);
                }
                self.expect_op(")")?;
                Some(Expr::Tuple {
                    items,
                    parens: true,
                    trailing_comma,
                })
            }
            Tok::Op("[") => {
                if self.eat_op("]") {
                    return Some(Expr::List(Vec::new(), false));
                }
                let first = self.test_or_star()?;
                if self.is_name("for") {
                    let clauses = self.comprehension_clauses()?;
                    self.expect_op("]")?;
                    return Some(Expr::Comprehension {
                        open: '[',
                        element: Box::new(CompElement::Single(first)),
                        clauses,
                    });
                }
                let (items, trailing) = self.rest_of_list(first, "]")?;
                Some(Expr::List(items, trailing))
            }
            Tok::Op("{") => {
                if self.eat_op("}") {
                    return Some(Expr::Dict(Vec::new(), false));
                }
                if self.eat_op("**") {
                    let first = DictItem::Unpack(self.expr()?);
                    return self.rest_of_dict(first);
                }
                let first = self.test_or_star()?;
                if self.eat_op(":") {
                    let value = self.test()?;
                    if self.is_name("for") {
                        let clauses = self.comprehension_clauses()?;
                        self.expect_op("}")?;
                        return Some(Expr::Comprehension {
                            open: '{',
                            element: Box::new(CompElement::Pair(first, value)),
                            clauses,
                        });
                    }
                    return self.rest_of_dict(DictItem::Pair(first, value));
                }
                if self.is_name("for") {
                    let clauses = self.comprehension_clauses()?;
                    self.expect_op("}")?;
                    return Some(Expr::Comprehension {
                        open: '{',
                        element: Box::new(CompElement::Single(first)),
                        clauses,
                    });
                }
                let (items, trailing) = self.rest_of_list(first, "}")?;
                Some(Expr::Set(items, trailing))
            }
            _ => None,
        }
    }

    fn rest_of_list(&mut self, first: Expr, close: &str) -> Option<(Vec<Expr>, bool)> {
        let mut items = vec![first];
        let mut trailing = false;
        while self.eat_op(",") {
            if self.is_op(close) {
                trailing = true;
                break;
            }
            items.push(self.test_or_star()?);
        }
        self.expect_op(close)?;
        Some((items, trailing))
    }

    fn rest_of_dict(&mut self, first: DictItem) -> Option<Expr> {
        let mut items = vec![first];
        let mut trailing = false;
        while self.eat_op(",") {
            if self.is_op("}") {
                trailing = true;
                break;
            }
            if self.eat_op("**") {
                items.push(DictItem::Unpack(self.expr()?));
                continue;
            }
            let key = self.test()?;
            self.expect_op(":")?;
            items.push(DictItem::Pair(key, self.test()?));
        }
        self.expect_op("}")?;
        Some(Expr::Dict(items, trailing))
    }
}

impl Statement {
    /// Shapes black would not print on one line, or prints in a way not
    /// modelled here: a "magic" trailing comma explodes its brackets
    /// across lines.
    fn check(&self) -> Option<()> {
        match self {
            Statement::Expr(expr) => expr.check(),
            Statement::Assign(targets, _, value) => {
                targets.iter().try_for_each(Expr::check)?;
                value.check()
            }
        }
    }

    fn print(&self) -> String {
        match self {
            Statement::Expr(Expr::Strings(strings)) if strings.len() == 1 => strings[0].clone(),
            Statement::Expr(expr) => expr.print(),
            Statement::Assign(targets, op, value) => {
                let mut out = String::new();
                for target in targets {
                    out.push_str(&target.print());
                    out.push_str(&format!(" {op} "));
                }
                // black drops redundant parentheses around a right-hand side.
                let mut value = value;
                while let Expr::Paren(inner) = value {
                    if matches!(**inner, Expr::Star(_)) {
                        break;
                    }
                    value = inner;
                }
                out.push_str(&value.print());
                out
            }
        }
    }
}

impl Expr {
    fn check(&self) -> Option<()> {
        let all = |items: &[Expr]| items.iter().try_for_each(Expr::check);
        match self {
            Expr::Name(_) | Expr::Number(_) | Expr::Strings(_) | Expr::Ellipsis => Some(()),
            Expr::Paren(inner) | Expr::Star(inner) | Expr::Not(inner) | Expr::Unary(_, inner) => {
                inner.check()
            }
            Expr::Attr(inner, _) => inner.check(),
            Expr::Tuple {
                items,
                parens,
                trailing_comma,
            } => {
                // `(x,)` is how a one-element tuple is spelled, not a
                // magic comma; anything longer explodes.
                if *trailing_comma && !(*parens && items.len() == 1) {
                    explodes();
                }
                all(items)
            }
            Expr::List(items, trailing) | Expr::Set(items, trailing) => {
                if *trailing {
                    explodes();
                }
                all(items)
            }
            Expr::Dict(items, trailing) => {
                if *trailing {
                    explodes();
                }
                items.iter().try_for_each(|item| match item {
                    DictItem::Pair(k, v) => {
                        k.check()?;
                        v.check()
                    }
                    DictItem::Unpack(v) => v.check(),
                })
            }
            Expr::Comprehension {
                element, clauses, ..
            } => {
                match &**element {
                    CompElement::Single(e) => e.check()?,
                    CompElement::Pair(k, v) => {
                        k.check()?;
                        v.check()?;
                    }
                }
                check_clauses(clauses)
            }
            Expr::Call(f, args, trailing) => {
                if *trailing {
                    explodes();
                }
                f.check()?;
                args.iter().try_for_each(|arg| match arg {
                    Arg::Positional(e) | Arg::Keyword(_, e) | Arg::Star(e) | Arg::DoubleStar(e) => {
                        e.check()
                    }
                    Arg::Generator(e, clauses) => {
                        e.check()?;
                        check_clauses(clauses)
                    }
                })
            }
            Expr::Subscript(v, items, trailing) => {
                if *trailing && items.len() > 1 {
                    explodes();
                }
                v.check()?;
                items.iter().try_for_each(|item| match item {
                    SubItem::Index(e) => e.check(),
                    SubItem::Slice(a, b, c) => a
                        .iter()
                        .chain(b.iter())
                        .chain(c.iter().flatten())
                        .try_for_each(Expr::check),
                })
            }
            Expr::Binary(l, _, r) | Expr::Power(l, r) => {
                l.check()?;
                r.check()
            }
            Expr::Compare(l, rest) => {
                l.check()?;
                rest.iter().try_for_each(|(_, e)| e.check())
            }
            Expr::IfExp(a, b, c) => {
                a.check()?;
                b.check()?;
                c.check()
            }
        }
    }

    fn print(&self) -> String {
        match self {
            Expr::Name(name) => name.clone(),
            Expr::Number(text) => normalize_number(text),
            Expr::Strings(strings) => strings.join(" "),
            Expr::Ellipsis => "...".to_string(),
            Expr::Paren(inner) => format!("({})", inner.print()),
            Expr::Tuple {
                items,
                parens,
                trailing_comma,
            } => {
                let mut body = join(items);
                if *trailing_comma {
                    body.push(',');
                }
                if *parens {
                    format!("({body})")
                } else {
                    body
                }
            }
            Expr::List(items, _) => format!("[{}]", join(items)),
            Expr::Set(items, _) => format!("{{{}}}", join(items)),
            Expr::Dict(items, _) => {
                let body: Vec<String> = items
                    .iter()
                    .map(|item| match item {
                        DictItem::Pair(k, v) => format!("{}: {}", k.print(), v.print()),
                        DictItem::Unpack(v) => format!("**{}", v.print()),
                    })
                    .collect();
                format!("{{{}}}", body.join(", "))
            }
            Expr::Comprehension {
                open,
                element,
                clauses,
            } => {
                let close = match open {
                    '(' => ')',
                    '[' => ']',
                    _ => '}',
                };
                let element = match &**element {
                    CompElement::Single(e) => e.print(),
                    CompElement::Pair(k, v) => format!("{}: {}", k.print(), v.print()),
                };
                format!("{open}{element}{}{close}", print_clauses(clauses))
            }
            Expr::Attr(inner, name) => format!("{}.{name}", inner.print()),
            Expr::Call(f, args, _) => {
                let args: Vec<String> = args
                    .iter()
                    .map(|arg| match arg {
                        Arg::Positional(e) => e.print(),
                        Arg::Keyword(name, e) => format!("{name}={}", e.print()),
                        Arg::Star(e) => format!("*{}", e.print()),
                        Arg::DoubleStar(e) => format!("**{}", e.print()),
                        Arg::Generator(e, clauses) => {
                            format!("{}{}", e.print(), print_clauses(clauses))
                        }
                    })
                    .collect();
                format!("{}({})", f.print(), args.join(", "))
            }
            Expr::Subscript(v, items, trailing) => {
                let mut body: Vec<String> = items.iter().map(SubItem::print).collect::<Vec<_>>();
                if *trailing {
                    if let Some(last) = body.last_mut() {
                        last.push(',');
                    }
                }
                format!("{}[{}]", v.print(), body.join(", "))
            }
            Expr::Unary(op, operand) => {
                // black parenthesizes a power under a unary operator:
                // `-2**8` becomes `-(2**8)` — when the power's base is a
                // bare atom.
                if let Expr::Power(base, _) = &**operand {
                    if base.is_bare_atom() {
                        return format!("{op}({})", operand.print());
                    }
                }
                format!("{op}{}", operand.print())
            }
            Expr::Not(operand) => format!("not {}", operand.print()),
            Expr::Binary(l, op, r) => format!("{} {op} {}", l.print(), r.print()),
            Expr::Power(base, exponent) => {
                if base.is_simple_power_operand() && exponent.is_simple_power_operand() {
                    format!("{}**{}", base.print(), exponent.print())
                } else {
                    format!("{} ** {}", base.print(), exponent.print())
                }
            }
            Expr::Compare(l, rest) => {
                let mut out = l.print();
                for (op, e) in rest {
                    out.push_str(&format!(" {op} {}", e.print()));
                }
                out
            }
            Expr::IfExp(body, condition, orelse) => {
                format!(
                    "{} if {} else {}",
                    body.print(),
                    condition.print(),
                    orelse.print()
                )
            }
            Expr::Star(inner) => format!("*{}", inner.print()),
        }
    }

    /// black's `is_simple_power_operand`: a name, a number, an attribute
    /// chain of names, or a unary operator on one of those.
    fn is_simple_power_operand(&self) -> bool {
        match self {
            Expr::Name(_) | Expr::Number(_) => true,
            Expr::Attr(inner, _) => inner.is_attribute_chain(),
            Expr::Unary(_, inner) => inner.is_simple_power_operand(),
            _ => false,
        }
    }

    fn is_attribute_chain(&self) -> bool {
        match self {
            Expr::Name(_) => true,
            Expr::Attr(inner, _) => inner.is_attribute_chain(),
            _ => false,
        }
    }

    /// An atom with no trailers (`x`, `1`, `(a + b)`), as opposed to
    /// `x.y` or `f(x)`.
    fn is_bare_atom(&self) -> bool {
        !matches!(self, Expr::Attr(..) | Expr::Call(..) | Expr::Subscript(..))
    }

    /// black's `is_complex_subscript`: anything beyond a name, number,
    /// string or unary minus on one — an attribute, a call, an operator.
    fn is_complex(&self) -> bool {
        match self {
            Expr::Name(_) | Expr::Number(_) | Expr::Strings(_) | Expr::Ellipsis => false,
            Expr::Unary(_, inner) | Expr::Paren(inner) => inner.is_complex(),
            Expr::Tuple { items, .. } | Expr::List(items, _) | Expr::Set(items, _) => {
                items.iter().any(Expr::is_complex)
            }
            Expr::Dict(items, _) => items.iter().any(|item| match item {
                DictItem::Pair(k, v) => k.is_complex() || v.is_complex(),
                DictItem::Unpack(_) => true,
            }),
            _ => true,
        }
    }
}

impl SubItem {
    fn print(&self) -> String {
        match self {
            SubItem::Index(e) => e.print(),
            SubItem::Slice(lower, upper, step) => {
                let complex = [
                    lower.as_ref(),
                    upper.as_ref(),
                    step.as_ref().and_then(Option::as_ref),
                ]
                .into_iter()
                .flatten()
                .any(Expr::is_complex);
                let lower = lower.as_ref().map(Expr::print);
                let upper = upper.as_ref().map(Expr::print);
                let step = step.as_ref().map(|s| s.as_ref().map(Expr::print));
                if !complex {
                    let mut out = lower.unwrap_or_default();
                    out.push(':');
                    out.push_str(&upper.unwrap_or_default());
                    if let Some(step) = step {
                        out.push(':');
                        out.push_str(&step.unwrap_or_default());
                    }
                    return out;
                }
                // In a complex slice the colons are spaced like binary
                // operators, except next to an omitted part.
                let mut parts: Vec<Option<String>> = vec![lower, upper];
                if let Some(step) = step {
                    parts.push(step);
                }
                let mut out = String::new();
                for (i, part) in parts.iter().enumerate() {
                    if i > 0 {
                        if parts[i - 1].is_some() {
                            out.push(' ');
                        }
                        out.push(':');
                    }
                    if let Some(text) = part {
                        if i > 0 {
                            out.push(' ');
                        }
                        out.push_str(text);
                    }
                }
                out
            }
        }
    }
}

fn join(items: &[Expr]) -> String {
    items.iter().map(Expr::print).collect::<Vec<_>>().join(", ")
}

fn check_clauses(clauses: &[CompClause]) -> Option<()> {
    clauses.iter().try_for_each(|clause| match clause {
        CompClause::For(target, iter) => {
            target.check()?;
            iter.check()
        }
        CompClause::If(e) => e.check(),
    })
}

fn print_clauses(clauses: &[CompClause]) -> String {
    clauses
        .iter()
        .map(|clause| match clause {
            CompClause::For(target, iter) => format!(" for {} in {}", target.print(), iter.print()),
            CompClause::If(e) => format!(" if {}", e.print()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn black(source: &str) -> Option<String> {
        blacken(source)
    }

    /// Each pair checked against black 26 itself.
    #[test]
    fn expressions_are_printed_the_way_black_prints_them() {
        for (input, expected) in [
            ("x", "x"),
            ("x|default('a')", "x | default('a')"),
            ("a  if b else c", "a if b else c"),
            ("{ 'a' : 1 }", "{'a': 1}"),
            ("f(a = 1)", "f(a=1)"),
            ("x**2", "x**2"),
            ("a.b**c[1]", "a.b ** c[1]"),
            ("a**-b", "a**-b"),
            ("-1**2", "-(1**2)"),
            ("-a.b**2", "-a.b**2"),
            ("x[1:2]", "x[1:2]"),
            ("x[a+1:b]", "x[a + 1 : b]"),
            ("x[a+1:]", "x[a + 1 :]"),
            ("x[: a + 1]", "x[: a + 1]"),
            ("x[f(a)::b]", "x[f(a) :: b]"),
            ("x[a.b:c]", "x[a.b : c]"),
            ("x[-1:]", "x[-1:]"),
            ("x[::2]", "x[::2]"),
            ("x[a:b, c]", "x[a:b, c]"),
            ("x[1,]", "x[1,]"),
            ("(x ,)", "(x,)"),
            ("not(x)", "not (x)"),
            ("x in(a)", "x in (a)"),
            ("x  is   not none", "x is not none"),
            ("a not  in b", "a not in b"),
            ("print( (1) )", "print((1))"),
            ("x = (a | b)", "x = a | b"),
            ("x = ((a))", "x = a"),
            ("x = (a,)", "x = (a,)"),
            ("((a))", "((a))"),
            ("0XFF", "0xFF"),
            ("1.5E3J", "1.5e3j"),
            ("\"a\"  \"b\"", "\"a\" \"b\""),
            ("x.y .z", "x.y.z"),
            ("[i for i in x if i]", "[i for i in x if i]"),
            ("{k:v for k,v in d.items()}", "{k: v for k, v in d.items()}"),
            ("f(x for x in y)", "f(x for x in y)"),
            ("f(*a, **k)", "f(*a, **k)"),
            ("{**a, 'b': 1}", "{**a, 'b': 1}"),
            ("x=y|f", "x = y | f"),
            ("k, v in x.items()", "k, v in x.items()"),
        ] {
            assert_eq!(black(input).as_deref(), Some(expected), "{input}");
        }
    }

    #[test]
    fn what_black_rejects_is_left_alone() {
        for input in [
            "a ~ b",
            "x is divisibleby 3",
            "a if b",
            "lambda x: x",
            "x=1;y=2",
            "foo.0",
            "some free text in a comment.",
            "a $ b",
        ] {
            assert_eq!(black(input), None, "{input}");
        }
    }

    /// A "magic" trailing comma: black spreads the brackets over lines,
    /// so the template changes, whatever exactly it would print; a
    /// one-element tuple's comma is no such comma. Verified against
    /// ansible-lint 26.11.
    #[test]
    fn a_magic_trailing_comma_is_a_change() {
        for input in ["f(a,)", "[1, 2,]", "{'a': 1,}", "query(x, y={}, )"] {
            assert!(
                black(input).is_some_and(|out| out.contains('\n')),
                "{input}"
            );
            assert!(
                reformat(&format!("{{{{ {input} }}}}"), false)
                    .is_some_and(|out| out.contains('\n')),
                "{input}"
            );
        }
        assert_eq!(black("(1,)").as_deref(), Some("(1,)"));
        // Something black refuses elsewhere in the template still wins.
        assert_eq!(reformat("{{ f(a,) }} {{ a ~ b }}", false), None);
    }

    /// Expected values from ansible-lint's own `check_whitespace`, except
    /// where it would print a trailing comma exploded across lines, which
    /// alint does not judge. `None` is "not judged": upstream reports
    /// nothing for those either.
    #[test]
    fn templates_match_upstreams_rewrites() {
        let cases: &[(&str, Option<&str>)] = &[
            ("{{x}}", Some("{{ x }}")),
            ("{{ x}}", Some("{{ x }}")),
            ("{{x }}", Some("{{ x }}")),
            ("{{  x }}", Some("{{  x }}")),
            ("{{ x  }}", Some("{{ x }}")),
            ("{{- x -}}", Some("{{- x -}}")),
            ("{{-x-}}", Some("{{- x -}}")),
            ("a {{x}} b {{ y }}", Some("a {{ x }} b {{ y }}")),
            ("{{ x|default('a') }}", Some("{{ x | default('a') }}")),
            ("{{ x | default( 'a' ) }}", Some("{{ x | default('a') }}")),
            (
                "{{ x|map(attribute='name')|list }}",
                Some("{{ x | map(attribute='name') | list }}"),
            ),
            ("{{ [1,2,3] }}", Some("{{ [1, 2, 3] }}")),
            ("{{ [ 1, 2 ] }}", Some("{{ [1, 2] }}")),
            ("{{ {'a':1,'b':2} }}", Some("{{ {'a': 1, 'b': 2} }}")),
            ("{{ { 'a' : 1 } }}", Some("{{ {'a': 1} }}")),
            ("{{ (a, b) }}", Some("{{ (a, b) }}")),
            ("{{ (a,) }}", Some("{{ (a,) }}")),
            ("{{ f(a,b=1) }}", Some("{{ f(a, b=1) }}")),
            ("{{ f( a ) }}", Some("{{ f(a) }}")),
            ("{{ f(*a,**k) }}", Some("{{ f(*a, **k) }}")),
            ("{{ a.b.c }}", Some("{{ a.b.c }}")),
            ("{{ a['b'][0] }}", Some("{{ a['b'][0] }}")),
            ("{{ a[1:2] }}", Some("{{ a[1:2] }}")),
            ("{{ a[x+1:] }}", Some("{{ a[x + 1 :] }}")),
            ("{{ a[:-1] }}", Some("{{ a[:-1] }}")),
            ("{{ a[::2] }}", Some("{{ a[::2] }}")),
            ("{{ a+b }}", Some("{{ a + b }}")),
            ("{{ a-b*c/d//e%f }}", Some("{{ a - b * c / d // e % f }}")),
            ("{{ a**2 }}", Some("{{ a**2 }}")),
            ("{{ a ** b }}", Some("{{ a**b }}")),
            ("{{ f(a)**2 }}", Some("{{ f(a) ** 2 }}")),
            ("{{ -a }}", Some("{{ -a }}")),
            ("{{ - a }}", Some("{{ -a }}")),
            ("{{ not a }}", Some("{{ not a }}")),
            ("{{ not(a) }}", Some("{{ not (a) }}")),
            ("{{ a and b or c }}", Some("{{ a and b or c }}")),
            ("{{ a==b }}", Some("{{ a == b }}")),
            ("{{ a!=b }}", Some("{{ a != b }}")),
            ("{{ a<b<=c }}", Some("{{ a < b <= c }}")),
            ("{{ a in b }}", Some("{{ a in b }}")),
            ("{{ a not in b }}", Some("{{ a not in b }}")),
            ("{{ a is defined }}", Some("{{ a is defined }}")),
            ("{{ a is not none }}", Some("{{ a is not none }}")),
            ("{{ a if b else c }}", Some("{{ a if b else c }}")),
            ("{{ 'a' if b else 'c' }}", Some("{{ 'a' if b else 'c' }}")),
            ("{{ [x for x in y] }}", Some("{{ [x for x in y] }}")),
            (
                "{{ [x for x in y if x] }}",
                Some("{{ [x for x in y if x] }}"),
            ),
            (
                "{{ {k:v for k,v in d.items()} }}",
                Some("{{ {k: v for k, v in d.items()} }}"),
            ),
            (
                "{{ lookup('env','HOME') }}",
                Some("{{ lookup('env', 'HOME') }}"),
            ),
            ("{{ query('x', y=z) }}", Some("{{ query('x', y=z) }}")),
            ("{{ 0XFF }}", Some("{{ 0xFF }}")),
            ("{{ 1E3 }}", Some("{{ 1e3 }}")),
            ("{{ 'a' 'b' }}", Some("{{ 'a' 'b' }}")),
            ("{{ x.y .z }}", Some("{{ x.y.z }}")),
            ("{{ (a) }}", Some("{{ (a) }}")),
            ("{{ ((a)) }}", Some("{{ ((a)) }}")),
            ("{{ -2**8 }}", Some("{{ -(2**8) }}")),
            (
                "{% if a==b %}x{% endif %}",
                Some("{% if a == b %}x{% endif %}"),
            ),
            ("{%if a%}x{%endif%}", Some("{%if a %}x{%endif %}")),
            (
                "{% for x in y %}{{x}}{% endfor %}",
                Some("{% for x in y %}{{ x }}{% endfor %}"),
            ),
            ("{% set x = (a|b) %}", Some("{% set x = a | b %}")),
            ("{% set x=1 %}", Some("{% set x = 1 %}")),
            (
                "{%- if a -%} b {%- endif -%}",
                Some("{%- if a -%} b{%- endif -%}"),
            ),
            (
                "a {%- if b %}c{% endif %}",
                Some("a{%- if b %}c{% endif %}"),
            ),
            ("{# comment #}", Some("{# comment #}")),
            ("{# x #}", Some("{# x #}")),
            (
                "{% raw %}{{x}}{% endraw %}",
                Some("{% raw %}{{x}}{% endraw %}"),
            ),
            ("{{ a ~ b }}", None),
            ("{{ a is divisibleby 3 }}", None),
            ("{{ x\n}}", None),
            ("{{ '{{' }} x", Some("{{ '{{' }} x")),
            ("{{ '}}' }}", Some("{{ '}}' }}")),
            ("{{ x|int + 1 }}", Some("{{ x | int + 1 }}")),
            ("{{ range(1,10)|list }}", Some("{{ range(1, 10) | list }}")),
            ("{{ a|b(c)|d }}", Some("{{ a | b(c) | d }}")),
            ("{{ a[b|int] }}", Some("{{ a[b | int] }}")),
            (
                "{{ {'a': [1, {'b': 2}]} }}",
                Some("{{ {'a': [1, {'b': 2}]} }}"),
            ),
            (
                "{{ x|selectattr('a','equalto',1) }}",
                Some("{{ x | selectattr('a', 'equalto', 1) }}"),
            ),
            ("{{ 1.5 }}", Some("{{ 1.5 }}")),
            ("{{ .5 }}", Some("{{ 0.5 }}")),
            ("{{ a.b(c).d[e] }}", Some("{{ a.b(c).d[e] }}")),
            ("{{ f(x for x in y) }}", Some("{{ f(x for x in y) }}")),
            ("{{ [*a, *b] }}", Some("{{ [*a, *b] }}")),
            ("{{ {**a, 'b': 1} }}", Some("{{ {**a, 'b': 1} }}")),
        ];
        for (input, expected) in cases {
            assert_eq!(reformat(input, false).as_deref(), *expected, "{input:?}");
        }
    }

    #[test]
    fn templates_are_rewritten_the_way_upstream_rewrites_them() {
        for (input, expected) in [
            ("{{x}}", "{{ x }}"),
            ("{{ x  }}", "{{ x }}"),
            ("{{  x }}", "{{  x }}"),
            ("a {{x|lower}} b", "a {{ x | lower }} b"),
            ("{% if x==1 %}y{% endif %}", "{% if x == 1 %}y{% endif %}"),
            ("{%if x%}", "{%if x %}"),
            ("a {%- if x -%}  b", "a{%- if x -%}  b"),
            ("{{ '{{' }} x", "{{ '{{' }} x"),
            ("{% raw %}{{x}}{% endraw %}", "{% raw %}{{x}}{% endraw %}"),
            ("{{ [ 1 ] }}", "{{ [1] }}"),
        ] {
            assert_eq!(reformat(input, false).as_deref(), Some(expected), "{input}");
        }
        assert_eq!(reformat("x==1", true).as_deref(), Some("x == 1"));
        assert_eq!(reformat("{{ a ~ b }} {{x}}", false), None);
        assert_eq!(reformat("{{ x\n }}", false), None);
        assert_eq!(
            reformat("no template", false).as_deref(),
            Some("no template")
        );
    }
}
