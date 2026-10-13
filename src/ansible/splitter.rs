//! Ansible's `key=value` argument parsing, ported from
//! `ansible/parsing/splitter.py` (`split_args`, `parse_kv`, `join_args`)
//! and `ansible/parsing/quoting.py` (`unquote`).
//!
//! A task may pass its module arguments as one string —
//! `file: path=/etc/x state=directory`, `action: copy src=a dest=b` —
//! and Ansible turns that string into the same mapping the dict form
//! would have given it before anything looks at it. Rules that ask "is
//! `mode` set?" or "is `state` `latest`?" have to ask the question of
//! that mapping, or every task written the old way slips past them.
//!
//! The port is faithful rather than tidy, because the edge cases are the
//! point: a quoted value keeps its spaces (`msg="a b"`), a Jinja
//! expression is never split (`{{ x | default('a b') }}`), an escaped
//! `\=` is not a separator, and a token without `=` is a free-form
//! parameter rather than an error.

/// Split an argument string on spaces, keeping quoted strings and Jinja
/// blocks together. `None` for unbalanced quotes or Jinja delimiters,
/// which Ansible rejects with a parser error.
pub fn split_args(args: &str) -> Option<Vec<String>> {
    if args.is_empty() {
        return Some(Vec::new());
    }
    let mut params: Vec<String> = Vec::new();
    let items: Vec<&str> = args.split('\n').collect();
    let mut quote_char: Option<char> = None;
    let mut inside_quotes = false;
    let mut print_depth = 0usize;
    let mut block_depth = 0usize;
    let mut comment_depth = 0usize;

    for (item_idx, item) in items.iter().enumerate() {
        let mut line_continuation = false;
        for (idx, token) in item.split(' ').enumerate() {
            // Consecutive spaces: keep them on the token being built.
            if token.is_empty() && idx != 0 {
                if params.is_empty() {
                    params.push(String::new());
                }
                params.last_mut()?.push(' ');
                continue;
            }
            if token == "\\" && !inside_quotes {
                line_continuation = true;
                continue;
            }
            let was_inside_quotes = inside_quotes;
            quote_char = quote_state(token, quote_char);
            inside_quotes = quote_char.is_some();
            let in_jinja = print_depth > 0 || block_depth > 0 || comment_depth > 0;

            let mut appended = false;
            if inside_quotes && !was_inside_quotes && !in_jinja {
                params.push(token.to_string());
                appended = true;
            } else if in_jinja || inside_quotes || was_inside_quotes {
                let last = params.last_mut()?;
                if idx > 0 {
                    last.push(' ');
                }
                last.push_str(token);
                appended = true;
            }

            for (depth, open, close) in [
                (&mut print_depth, "{{", "}}"),
                (&mut block_depth, "{%", "%}"),
                (&mut comment_depth, "{#", "#}"),
            ] {
                let before = *depth;
                *depth = count_jinja_blocks(token, *depth, open, close);
                if *depth != before && !appended {
                    params.push(token.to_string());
                    appended = true;
                }
            }

            let in_jinja = print_depth > 0 || block_depth > 0 || comment_depth > 0;
            if !in_jinja && !inside_quotes && !appended && !token.is_empty() {
                params.push(token.to_string());
            }
        }
        if items.len() > 1 && item_idx != items.len() - 1 && !line_continuation {
            if params.is_empty() {
                params.push(String::new());
            }
            params.last_mut()?.push('\n');
        }
    }

    if print_depth > 0 || block_depth > 0 || comment_depth > 0 || inside_quotes {
        return None;
    }
    Some(params)
}

/// Whether a token ends inside a quoted string, given the quote state it
/// started in (`_get_quote_state`).
fn quote_state(token: &str, mut quote_char: Option<char>) -> Option<char> {
    let mut prev: Option<char> = None;
    for c in token.chars() {
        if (c == '"' || c == '\'') && prev != Some('\\') {
            match quote_char {
                Some(q) if q == c => quote_char = None,
                Some(_) => {}
                None => quote_char = Some(c),
            }
        }
        prev = Some(c);
    }
    quote_char
}

/// The Jinja nesting depth after `token` (`_count_jinja2_blocks`).
fn count_jinja_blocks(token: &str, depth: usize, open: &str, close: &str) -> usize {
    let opened = token.matches(open).count();
    let closed = token.matches(close).count();
    if opened == closed {
        depth
    } else {
        (depth + opened).saturating_sub(closed)
    }
}

/// Rejoin split parameters, keeping the newlines `split_args` kept.
pub fn join_args(parts: &[String]) -> String {
    let mut result = String::new();
    for part in parts {
        if !(result.is_empty() || result.ends_with('\n')) {
            result.push(' ');
        }
        result.push_str(part);
    }
    result
}

/// Strip one pair of matching outer quotes, as `quoting.unquote` does.
pub fn unquote(data: &str) -> &str {
    let bytes = data.as_bytes();
    let quoted = bytes.len() > 1
        && bytes[0] == bytes[bytes.len() - 1]
        && (bytes[0] == b'"' || bytes[0] == b'\'')
        && bytes[bytes.len() - 2] != b'\\';
    if quoted {
        &data[1..data.len() - 1]
    } else {
        data
    }
}

/// The parameters `command`/`shell` accept as `key=value` inside their
/// command line; any other `key=value` there is part of the command.
const COMMAND_INLINE_PARAMS: &[&str] = &[
    "creates",
    "removes",
    "chdir",
    "executable",
    "warn",
    "stdin",
    "stdin_add_newline",
    "strip_empty_ends",
];

/// An argument string as Ansible's `parse_kv` reads it.
#[derive(Debug, Default, PartialEq)]
pub struct KeyValues {
    /// `key=value` pairs in first-seen order; a repeated key keeps its
    /// first position and its last value, as a Python dict does.
    pub pairs: Vec<(String, String)>,
    /// The free-form remainder (`_raw_params`), if any token was not a
    /// `key=value` pair.
    pub raw_params: Option<String>,
}

/// Parse `key=value` pairs out of an argument string. With `check_raw`
/// (the modules that take a command line), only the handful of keys
/// those modules accept inline are extracted and everything else stays
/// part of the free-form command. `None` when the string cannot be
/// split, which Ansible reports as a parser error.
pub fn parse_kv(args: &str, check_raw: bool) -> Option<KeyValues> {
    let mut out = KeyValues::default();
    let mut raw: Vec<String> = Vec::new();
    for orig in split_args(args)? {
        let decoded = decode_escapes(&orig);
        let x = decoded.as_str();
        if !x.contains('=') {
            raw.push(orig);
            continue;
        }
        // The first `=` after the first character that is not escaped.
        let bytes = x.as_bytes();
        let pos = (1..bytes.len()).find(|&i| bytes[i] == b'=' && bytes[i - 1] != b'\\');
        let Some(pos) = pos else {
            raw.push(x.replace("\\=", "="));
            continue;
        };
        let key = &x[..pos];
        let value = &x[pos + 1..];
        if check_raw && !COMMAND_INLINE_PARAMS.contains(&key) {
            raw.push(orig);
            continue;
        }
        let key = key.trim().to_string();
        let value = unquote(value.trim()).to_string();
        match out.pairs.iter_mut().find(|(k, _)| *k == key) {
            Some(existing) => existing.1 = value,
            None => out.pairs.push((key, value)),
        }
    }
    if !raw.is_empty() {
        out.raw_params = Some(join_args(&raw));
    }
    Some(out)
}

/// Decode the escape sequences `_decode_escapes` handles: `\\`, `\'`,
/// `\"`, the single-letter C escapes, `\xHH`, `\uHHHH` and `\UHHHHHHHH`.
/// (`\N{name}` is left as written; nothing in a lint depends on it.)
fn decode_escapes(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(&(_, next)) = chars.peek() else {
            out.push(c);
            break;
        };
        let simple = match next {
            '\\' => Some('\\'),
            '\'' => Some('\''),
            '"' => Some('"'),
            'a' => Some('\x07'),
            'b' => Some('\x08'),
            'f' => Some('\x0c'),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            'v' => Some('\x0b'),
            _ => None,
        };
        if let Some(decoded) = simple {
            out.push(decoded);
            chars.next();
            continue;
        }
        let width = match next {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            _ => 0,
        };
        let digits = text.get(i + 2..i + 2 + width);
        let code = digits
            .filter(|d| width > 0 && d.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|d| u32::from_str_radix(d, 16).ok())
            .and_then(char::from_u32);
        match code {
            Some(decoded) => {
                out.push(decoded);
                for _ in 0..=width {
                    chars.next();
                }
            }
            None => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(s: &str) -> Vec<String> {
        split_args(s).expect("balanced")
    }

    fn kv(s: &str) -> Vec<(String, String)> {
        parse_kv(s, false).expect("balanced").pairs
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// The cases from ansible-core's own `test_splitter.py`.
    #[test]
    fn splits_the_way_ansible_does() {
        assert_eq!(split("a"), ["a"]);
        assert_eq!(split("a=b"), ["a=b"]);
        assert_eq!(split("a=\"foo bar\""), ["a=\"foo bar\""]);
        assert_eq!(split("a='foo bar'"), ["a='foo bar'"]);
        assert_eq!(
            split("a=\"foo bar\" b='baz bang' c=d"),
            ["a=\"foo bar\"", "b='baz bang'", "c=d"]
        );
        assert_eq!(split("a=b\nc=d"), ["a=b\n", "c=d"]);
        assert_eq!(split("a={{ b }} c=d"), ["a={{ b }}", "c=d"]);
        assert_eq!(
            split("a={{ b | default('x y') }} c=d"),
            ["a={{ b | default('x y') }}", "c=d"]
        );
        assert_eq!(
            split("a={% if x %}y{% endif %}"),
            ["a={% if x %}y{% endif %}"]
        );
        assert_eq!(split("a  b"), ["a ", "b"]);
        assert_eq!(split("{{ packager }} pkg=x"), ["{{ packager }}", "pkg=x"]);
    }

    #[test]
    fn unbalanced_input_is_rejected() {
        assert_eq!(split_args("a=\"foo"), None);
        assert_eq!(split_args("a={{ b"), None);
    }

    #[test]
    fn key_values_are_parsed_and_unquoted() {
        assert_eq!(kv("a=b c=d"), pairs(&[("a", "b"), ("c", "d")]));
        assert_eq!(kv("a=\"b c\" d='e'"), pairs(&[("a", "b c"), ("d", "e")]));
        assert_eq!(kv("a=b a=c"), pairs(&[("a", "c")]));
        assert_eq!(kv("a=b=c"), pairs(&[("a", "b=c")]));
        assert_eq!(
            kv("path={{ x }}/y state=directory"),
            pairs(&[("path", "{{ x }}/y"), ("state", "directory")])
        );
        // An escaped separator is not one.
        assert_eq!(
            parse_kv("a\\=b", false).unwrap().raw_params.as_deref(),
            Some("a=b")
        );
        // A leading `=` is never a separator either.
        assert_eq!(
            parse_kv("=a", false).unwrap().raw_params.as_deref(),
            Some("=a")
        );
    }

    #[test]
    fn free_form_tokens_become_raw_params() {
        let parsed = parse_kv("echo hi creates=/x", true).unwrap();
        assert_eq!(parsed.pairs, pairs(&[("creates", "/x")]));
        assert_eq!(parsed.raw_params.as_deref(), Some("echo hi"));
        // Only the inline parameters of `command` are pulled out of a
        // command line; `dd if=... of=...` is the command.
        let parsed = parse_kv("dd if=/dev/zero of=/x chdir=/tmp", true).unwrap();
        assert_eq!(parsed.pairs, pairs(&[("chdir", "/tmp")]));
        assert_eq!(parsed.raw_params.as_deref(), Some("dd if=/dev/zero of=/x"));
        // Elsewhere, a lone word is free-form too.
        let parsed = parse_kv("nginx state=present", false).unwrap();
        assert_eq!(parsed.raw_params.as_deref(), Some("nginx"));
    }

    #[test]
    fn escapes_are_decoded_in_values() {
        assert_eq!(kv("a=x\\ty"), pairs(&[("a", "x\ty")]));
        assert_eq!(kv("a=\\x41\\u00e9"), pairs(&[("a", "Aé")]));
        assert_eq!(kv("a=\\q"), pairs(&[("a", "\\q")]));
    }

    #[test]
    fn unquote_needs_matching_unescaped_quotes() {
        assert_eq!(unquote("\"a\""), "a");
        assert_eq!(unquote("'a'"), "a");
        assert_eq!(unquote("\"a'"), "\"a'");
        assert_eq!(unquote("\"a\\\""), "\"a\\\"");
        assert_eq!(unquote("\""), "\"");
    }
}
