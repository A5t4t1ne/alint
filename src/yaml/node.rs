//! A YAML document tree that preserves source positions.
//!
//! `serde_yaml`-style deserialization throws away line/column information,
//! which a linter cannot live without. This module defines a small spanned
//! node type instead. Mappings preserve key order (needed by rules such as
//! `key-order`) and are stored as a `Vec` of pairs: Ansible mappings are
//! small (a task rarely has more than ~15 keys), so linear lookup beats a
//! hash map in both speed and memory.

/// A position in the source file. `line` is 1-based, `col` is 0-based
/// (converted to 1-based only when displayed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

/// A source range. For scalars only `start` is meaningful.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: Pos,
    pub end: Pos,
}

impl Span {
    pub fn point(pos: Pos) -> Self {
        Span {
            start: pos,
            end: pos,
        }
    }
}

/// A YAML node together with its source span.
#[derive(Clone, Debug)]
pub struct Node {
    pub value: Value,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<Node>),
    /// Key/value pairs in document order.
    Map(Vec<(Node, Node)>),
}

impl Node {
    pub fn as_str(&self) -> Option<&str> {
        match &self.value {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match &self.value {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match &self.value {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_seq(&self) -> Option<&[Node]> {
        match &self.value {
            Value::Seq(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&[(Node, Node)]> {
        match &self.value {
            Value::Map(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self.value, Value::Null)
    }

    /// Look up a mapping entry by string key; returns the value node.
    pub fn get(&self, key: &str) -> Option<&Node> {
        self.entry(key).map(|(_, v)| v)
    }

    /// Look up a mapping entry by string key; returns both key and value
    /// nodes (the key node carries the span used for diagnostics).
    pub fn entry(&self, key: &str) -> Option<(&Node, &Node)> {
        self.as_map()?
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(k, v)| (k, v))
    }

    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Whether the value reads as "true" the way Ansible would interpret it.
    /// Quoted strings like `"yes"` are included because Ansible coerces them.
    pub fn truthy(&self) -> bool {
        match &self.value {
            Value::Bool(b) => *b,
            Value::Str(s) => matches!(s.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"),
            Value::Int(i) => *i != 0,
            _ => false,
        }
    }

    /// Truthiness the way Python — and therefore ansible-lint — reads it:
    /// any non-empty string is true, `"false"` included.
    ///
    /// This is [`Self::truthy`]'s stricter sibling and the two are not
    /// interchangeable. Ansible's own coercion is what `truthy` models,
    /// and it is the right question for "did the user turn this on".
    /// But several ansible-lint rules are written as a bare
    /// `if task.get("ignore_errors")`, which in Python says yes to
    /// `"{{ dr_ignore_error }}"` — a template whose value nobody can
    /// know at lint time. Matching upstream's findings means matching
    /// the question it actually asked.
    pub fn py_truthy(&self) -> bool {
        match &self.value {
            Value::Bool(b) => *b,
            Value::Str(s) => !s.is_empty(),
            Value::Int(i) => *i != 0,
            Value::Float(f) => *f != 0.0,
            Value::Seq(items) => !items.is_empty(),
            Value::Map(entries) => !entries.is_empty(),
            Value::Null => false,
        }
    }

    /// Visit every string scalar in this subtree, including mapping keys.
    pub fn walk_strings(&self, f: &mut impl FnMut(&Node, &str)) {
        match &self.value {
            Value::Str(s) => f(self, s),
            Value::Seq(items) => {
                for item in items {
                    item.walk_strings(f);
                }
            }
            Value::Map(entries) => {
                for (k, v) in entries {
                    k.walk_strings(f);
                    v.walk_strings(f);
                }
            }
            _ => {}
        }
    }
}

impl Value {
    /// Resolve a plain (unquoted) scalar the way Ansible does: YAML 1.1
    /// booleans (`yes`/`no`/`on`/`off`), nulls, integers (including `0o755`
    /// and legacy `0755` octal used for file modes) and floats.
    pub fn from_plain(s: String) -> Value {
        match s.as_str() {
            "" | "~" | "null" | "Null" | "NULL" => return Value::Null,
            "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => {
                return Value::Bool(true)
            }
            "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => {
                return Value::Bool(false)
            }
            _ => {}
        }
        if let Some(i) = parse_int(&s) {
            return Value::Int(i);
        }
        // Only strings containing a dot are candidate floats, so version
        // numbers like "1.2.3" (parse failure) and "1e3" stay strings.
        if s.contains('.') {
            if let Ok(f) = s.parse::<f64>() {
                return Value::Float(f);
            }
        }
        Value::Str(s)
    }
}

fn parse_int(s: &str) -> Option<i64> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if body.is_empty() {
        return None;
    }
    let v = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()?
    } else if let Some(oct) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
        i64::from_str_radix(oct, 8).ok()?
    } else if body.len() > 1
        && body.starts_with('0')
        && body.bytes().all(|b| (b'0'..=b'7').contains(&b))
    {
        // YAML 1.1 octal, e.g. `mode: 0644`.
        i64::from_str_radix(body, 8).ok()?
    } else if body.bytes().all(|b| b.is_ascii_digit()) {
        body.parse::<i64>().ok()?
    } else {
        return None;
    };
    Some(if neg { -v } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_scalar_resolution() {
        assert!(matches!(Value::from_plain("yes".into()), Value::Bool(true)));
        assert!(matches!(
            Value::from_plain("off".into()),
            Value::Bool(false)
        ));
        assert!(matches!(Value::from_plain("~".into()), Value::Null));
        assert!(matches!(Value::from_plain("42".into()), Value::Int(42)));
        assert!(matches!(Value::from_plain("0644".into()), Value::Int(420)));
        assert!(matches!(Value::from_plain("0o755".into()), Value::Int(493)));
        assert!(matches!(Value::from_plain("-7".into()), Value::Int(-7)));
        assert!(matches!(Value::from_plain("1.5".into()), Value::Float(_)));
        // Things that must stay strings.
        assert!(matches!(Value::from_plain("1.2.3".into()), Value::Str(_)));
        assert!(matches!(
            Value::from_plain("127.0.0.1".into()),
            Value::Str(_)
        ));
        assert!(matches!(Value::from_plain("0755x".into()), Value::Str(_)));
        assert!(matches!(Value::from_plain("yes!".into()), Value::Str(_)));
    }
}
