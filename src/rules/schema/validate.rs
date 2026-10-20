//! JSON Schema validation as Python's `jsonschema` does it with the
//! `Draft202012Validator` ansible-lint uses: the same keywords, applied
//! in each schema's own key order, yielding the same errors in the same
//! order with the same messages — which is what decides the one error
//! ansible-lint reports for a file.

use std::collections::HashMap;

use super::json::{equal, str_repr, J};
use super::regex::Regex;

/// One schema file, with its patterns compiled.
pub struct Doc {
    /// Its file name, which cross-file `$ref`s use (`role-arg-spec.json`).
    pub name: String,
    pub root: J,
    /// Every `pattern` and `patternProperties` key in it; `None` for one
    /// the regex engine cannot read, which then never fails a value.
    regexes: HashMap<String, Option<Regex>>,
}

impl Doc {
    pub fn new(name: String, root: J) -> Doc {
        let mut regexes = HashMap::new();
        collect_patterns(&root, &mut regexes);
        Doc {
            name,
            root,
            regexes,
        }
    }

    /// The names of the other files its `$ref`s point into.
    pub fn referenced_files(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_ref_files(&self.root, &mut out);
        out.sort();
        out.dedup();
        out
    }
}

fn collect_patterns(schema: &J, out: &mut HashMap<String, Option<Regex>>) {
    match schema {
        J::Obj(entries) => {
            for (key, value) in entries {
                match (key.as_str(), value) {
                    ("pattern", J::Str(pattern)) => {
                        out.entry(pattern.clone())
                            .or_insert_with(|| Regex::new(pattern).ok());
                    }
                    ("patternProperties", J::Obj(patterns)) => {
                        for (pattern, _) in patterns {
                            out.entry(pattern.clone())
                                .or_insert_with(|| Regex::new(pattern).ok());
                        }
                    }
                    _ => {}
                }
                collect_patterns(value, out);
            }
        }
        J::Arr(items) => items.iter().for_each(|item| collect_patterns(item, out)),
        _ => {}
    }
}

fn collect_ref_files(schema: &J, out: &mut Vec<String>) {
    match schema {
        J::Obj(entries) => {
            for (key, value) in entries {
                if let ("$ref", J::Str(reference)) = (key.as_str(), value) {
                    let file = reference.split('#').next().unwrap_or_default();
                    if !file.is_empty() {
                        out.push(file.to_string());
                    }
                }
                collect_ref_files(value, out);
            }
        }
        J::Arr(items) => items.iter().for_each(|item| collect_ref_files(item, out)),
        _ => {}
    }
}

/// A step from a value to one inside it.
#[derive(Clone, Debug, PartialEq)]
pub enum Seg {
    Key(String),
    Index(usize),
}

/// A `jsonschema.ValidationError`.
#[derive(Debug)]
pub struct Error<'s> {
    pub message: String,
    /// The keyword that failed (`error.validator`).
    pub keyword: &'s str,
    /// The schema holding that keyword (`error.schema`).
    pub schema: &'s J,
    /// From the validated document to the failing value
    /// (`error.absolute_path`).
    pub path: Vec<Seg>,
    /// How much of `path` is relative to the error this one is context
    /// of — all of it for a top-level error (`len(error.path)`).
    pub rel_len: usize,
    /// Each subschema's errors, for `anyOf`/`oneOf` (`error.context`).
    pub context: Vec<Error<'s>>,
}

/// Where errors go: all of them (an `anyOf` branch, whose errors become
/// context), only the first (the top level), or nowhere — a validity
/// check only needs to know that there was one, and building messages
/// (each a `repr` of the value) for errors nobody reads is most of the
/// cost of validating.
struct Sink<'s> {
    errors: Vec<Error<'s>>,
    first_only: bool,
    quiet: bool,
    failed: bool,
}

impl<'s> Sink<'s> {
    fn new(first_only: bool) -> Self {
        Sink {
            errors: Vec::new(),
            first_only,
            quiet: false,
            failed: false,
        }
    }

    fn quiet() -> Self {
        Sink {
            quiet: true,
            ..Sink::new(true)
        }
    }

    fn push(&mut self, make: impl FnOnce() -> Error<'s>) {
        self.failed = true;
        if !self.quiet {
            self.errors.push(make());
        }
    }

    fn full(&self) -> bool {
        self.first_only && self.failed
    }
}

pub struct Validator<'s> {
    /// The schema files; the first is the one validated against.
    docs: &'s [std::sync::Arc<Doc>],
}

impl<'s> Validator<'s> {
    pub fn new(docs: &'s [std::sync::Arc<Doc>]) -> Self {
        Validator { docs }
    }

    /// `next(validator.iter_errors(instance))`.
    pub fn first_error(&self, instance: &J) -> Option<Error<'s>> {
        let mut sink = Sink::new(true);
        let mut path = Vec::new();
        self.descend(instance, &self.docs[0].root, 0, &mut path, &mut sink);
        sink.errors.into_iter().next()
    }

    /// Whether `schema`'s `additionalProperties` counts `key` as extra:
    /// neither declared nor matching one of its patterns.
    pub fn is_additional(&self, schema: &J, key: &str) -> bool {
        let declared = schema
            .get("properties")
            .and_then(J::as_obj)
            .is_some_and(|properties| properties.iter().any(|(p, _)| p == key));
        let patterned = schema
            .get("patternProperties")
            .and_then(J::as_obj)
            .is_some_and(|patterns| {
                patterns.iter().any(|(pattern, _)| {
                    self.docs
                        .iter()
                        .find_map(|doc| doc.regexes.get(pattern.as_str())?.as_ref())
                        .is_some_and(|regex| regex.search(key))
                })
            });
        !declared && !patterned
    }

    fn is_valid(&self, instance: &J, schema: &'s J, doc: usize) -> bool {
        let mut sink = Sink::quiet();
        self.descend(instance, schema, doc, &mut Vec::new(), &mut sink);
        !sink.failed
    }

    fn regex(&self, doc: usize, pattern: &str) -> Option<&'s Regex> {
        self.docs[doc].regexes.get(pattern)?.as_ref()
    }

    /// A `$ref`'s target: `#/json/pointer` in the current file, or
    /// `file.json#/pointer` in another one.
    fn resolve(&self, reference: &str, doc: usize) -> Option<(&'s J, usize)> {
        let (file, pointer) = reference.split_once('#').unwrap_or((reference, ""));
        let doc = if file.is_empty() {
            doc
        } else {
            self.docs.iter().position(|d| d.name == file)?
        };
        let mut node = &self.docs[doc].root;
        for token in pointer.split('/').skip(1) {
            let token = percent_decode(token).replace("~1", "/").replace("~0", "~");
            node = match node {
                J::Obj(_) => node.get(&token)?,
                J::Arr(items) => items.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some((node, doc))
    }

    fn descend(
        &self,
        instance: &J,
        schema: &'s J,
        doc: usize,
        path: &mut Vec<Seg>,
        sink: &mut Sink<'s>,
    ) {
        match schema {
            J::Bool(false) => sink.push(|| Error {
                message: format!("False schema does not allow {}", instance.repr()),
                keyword: "",
                schema,
                path: path.clone(),
                rel_len: path.len(),
                context: Vec::new(),
            }),
            J::Obj(entries) => {
                for (key, value) in entries {
                    self.keyword(key, value, instance, schema, doc, path, sink);
                    if sink.full() {
                        return;
                    }
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn keyword(
        &self,
        keyword: &'s str,
        value: &'s J,
        instance: &J,
        schema: &'s J,
        doc: usize,
        path: &mut Vec<Seg>,
        sink: &mut Sink<'s>,
    ) {
        let error = |message: String, path: &[Seg]| Error {
            message,
            keyword,
            schema,
            path: path.to_vec(),
            rel_len: path.len(),
            context: Vec::new(),
        };
        let repr = || instance.repr();
        match keyword {
            "$ref" => {
                if let Some((target, target_doc)) =
                    value.as_str().and_then(|r| self.resolve(r, doc))
                {
                    self.descend(instance, target, target_doc, path, sink);
                }
            }
            "type" => {
                let types: Vec<&str> = match value {
                    J::Str(name) => vec![name],
                    J::Arr(names) => names.iter().filter_map(J::as_str).collect(),
                    _ => return,
                };
                if !types.iter().any(|name| is_type(instance, name)) {
                    let reprs: Vec<String> = types.iter().map(|t| str_repr(t)).collect();
                    sink.push(|| {
                        error(
                            format!("{} is not of type {}", repr(), reprs.join(", ")),
                            path,
                        )
                    });
                }
            }
            "properties" => {
                let (Some(properties), J::Obj(_)) = (value.as_obj(), instance) else {
                    return;
                };
                for (property, subschema) in properties {
                    if let Some(item) = instance.get(property) {
                        path.push(Seg::Key(property.clone()));
                        self.descend(item, subschema, doc, path, sink);
                        path.pop();
                        if sink.full() {
                            return;
                        }
                    }
                }
            }
            "patternProperties" => {
                let (Some(patterns), Some(entries)) = (value.as_obj(), instance.as_obj()) else {
                    return;
                };
                for (pattern, subschema) in patterns {
                    let Some(regex) = self.regex(doc, pattern) else {
                        continue;
                    };
                    for (key, item) in entries {
                        if regex.search(key) {
                            path.push(Seg::Key(key.clone()));
                            self.descend(item, subschema, doc, path, sink);
                            path.pop();
                            if sink.full() {
                                return;
                            }
                        }
                    }
                }
            }
            "additionalProperties" => {
                let Some(entries) = instance.as_obj() else {
                    return;
                };
                let properties = schema.get("properties").and_then(J::as_obj).unwrap_or(&[]);
                let patterns = schema.get("patternProperties").and_then(J::as_obj);
                let extras: Vec<&(String, J)> = entries
                    .iter()
                    .filter(|(key, _)| !properties.iter().any(|(p, _)| p == key))
                    .filter(|(key, _)| {
                        !patterns.is_some_and(|patterns| {
                            patterns
                                .iter()
                                .any(|(p, _)| self.regex(doc, p).is_some_and(|r| r.search(key)))
                        })
                    })
                    .collect();
                if let J::Obj(_) = value {
                    for (key, item) in extras {
                        path.push(Seg::Key(key.clone()));
                        self.descend(item, value, doc, path, sink);
                        path.pop();
                        if sink.full() {
                            return;
                        }
                    }
                } else if matches!(value, J::Bool(false)) && !extras.is_empty() {
                    let mut names: Vec<&str> = extras.iter().map(|(k, _)| k.as_str()).collect();
                    names.sort_unstable();
                    let joined: Vec<String> = names.iter().map(|n| str_repr(n)).collect();
                    let message = match patterns {
                        Some(patterns) => {
                            let verb = if names.len() == 1 { "does" } else { "do" };
                            let mut patterns: Vec<&str> =
                                patterns.iter().map(|(p, _)| p.as_str()).collect();
                            patterns.sort_unstable();
                            let patterns: Vec<String> =
                                patterns.iter().map(|p| str_repr(p)).collect();
                            format!(
                                "{} {verb} not match any of the regexes: {}",
                                joined.join(", "),
                                patterns.join(", ")
                            )
                        }
                        None => {
                            let verb = if names.len() == 1 { "was" } else { "were" };
                            format!(
                                "Additional properties are not allowed ({} {verb} unexpected)",
                                joined.join(", ")
                            )
                        }
                    };
                    sink.push(|| error(message, path));
                }
            }
            "propertyNames" => {
                let Some(entries) = instance.as_obj() else {
                    return;
                };
                for (key, _) in entries {
                    self.descend(&J::Str(key.clone()), value, doc, path, sink);
                    if sink.full() {
                        return;
                    }
                }
            }
            "required" => {
                let (Some(required), J::Obj(_)) = (value.as_arr(), instance) else {
                    return;
                };
                for property in required {
                    if property.as_str().is_some_and(|p| instance.get(p).is_none()) {
                        sink.push(|| {
                            error(format!("{} is a required property", property.repr()), path)
                        });
                        if sink.full() {
                            return;
                        }
                    }
                }
            }
            "enum" => {
                let Some(options) = value.as_arr() else {
                    return;
                };
                if !options.iter().any(|option| equal(option, instance)) {
                    sink.push(|| error(format!("{} is not one of {}", repr(), value.repr()), path));
                }
            }
            "const" => {
                if !equal(instance, value) {
                    sink.push(|| error(format!("{} was expected", value.repr()), path));
                }
            }
            "pattern" => {
                let (J::Str(text), Some(pattern)) = (instance, value.as_str()) else {
                    return;
                };
                if self.regex(doc, pattern).is_some_and(|r| !r.search(text)) {
                    sink.push(|| {
                        error(
                            format!("{} does not match {}", repr(), str_repr(pattern)),
                            path,
                        )
                    });
                }
            }
            "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties"
            | "maxProperties" => {
                let Some(limit) = value.as_number().map(|n| n as usize) else {
                    return;
                };
                let len = match (keyword, instance) {
                    ("minLength" | "maxLength", J::Str(s)) => s.chars().count(),
                    ("minItems" | "maxItems", J::Arr(items)) => items.len(),
                    ("minProperties" | "maxProperties", J::Obj(entries)) => entries.len(),
                    _ => return,
                };
                let message = match keyword {
                    "minLength" | "minItems" if len < limit => {
                        if limit == 1 {
                            "should be non-empty"
                        } else {
                            "is too short"
                        }
                    }
                    "maxLength" | "maxItems" if len > limit => {
                        if limit == 0 {
                            "is expected to be empty"
                        } else {
                            "is too long"
                        }
                    }
                    "minProperties" if len < limit => {
                        if limit == 1 {
                            "should be non-empty"
                        } else {
                            "does not have enough properties"
                        }
                    }
                    "maxProperties" if len > limit => {
                        if limit == 0 {
                            "is expected to be empty"
                        } else {
                            "has too many properties"
                        }
                    }
                    _ => return,
                };
                sink.push(|| error(format!("{} {message}", repr()), path));
            }
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
                let (Some(number), Some(limit)) = (instance.as_number(), value.as_number()) else {
                    return;
                };
                let message = match keyword {
                    "minimum" if number < limit => "is less than the minimum of",
                    "maximum" if number > limit => "is greater than the maximum of",
                    "exclusiveMinimum" if number <= limit => {
                        "is less than or equal to the minimum of"
                    }
                    "exclusiveMaximum" if number >= limit => {
                        "is greater than or equal to the maximum of"
                    }
                    _ => return,
                };
                sink.push(|| error(format!("{} {message} {}", repr(), value.repr()), path));
            }
            "items" => {
                let Some(items) = instance.as_arr() else {
                    return;
                };
                let prefix = schema
                    .get("prefixItems")
                    .and_then(J::as_arr)
                    .map_or(0, <[J]>::len);
                if items.len() <= prefix {
                    return;
                }
                if matches!(value, J::Bool(false)) {
                    let extra = items.len() - prefix;
                    let rest = if extra == 1 {
                        items[prefix].repr()
                    } else {
                        J::Arr(items[prefix..].to_vec()).repr()
                    };
                    let noun = if prefix == 1 { "item" } else { "items" };
                    sink.push(|| {
                        error(
                            format!(
                                "Expected at most {prefix} {noun} but found {extra} extra: {rest}"
                            ),
                            path,
                        )
                    });
                    return;
                }
                for (index, item) in items.iter().enumerate().skip(prefix) {
                    path.push(Seg::Index(index));
                    self.descend(item, value, doc, path, sink);
                    path.pop();
                    if sink.full() {
                        return;
                    }
                }
            }
            "prefixItems" => {
                let (Some(items), Some(schemas)) = (instance.as_arr(), value.as_arr()) else {
                    return;
                };
                for (index, (item, subschema)) in items.iter().zip(schemas).enumerate() {
                    path.push(Seg::Index(index));
                    self.descend(item, subschema, doc, path, sink);
                    path.pop();
                    if sink.full() {
                        return;
                    }
                }
            }
            "uniqueItems" => {
                let (Some(items), J::Bool(true)) = (instance.as_arr(), value) else {
                    return;
                };
                let duplicated = items
                    .iter()
                    .enumerate()
                    .any(|(i, a)| items[i + 1..].iter().any(|b| equal(a, b)));
                if duplicated {
                    sink.push(|| error(format!("{} has non-unique elements", repr()), path));
                }
            }
            "allOf" => {
                for subschema in value.as_arr().unwrap_or(&[]) {
                    self.descend(instance, subschema, doc, path, sink);
                    if sink.full() {
                        return;
                    }
                }
            }
            "anyOf" | "oneOf" => {
                let subschemas = value.as_arr().unwrap_or(&[]);
                let first_valid = subschemas
                    .iter()
                    .position(|subschema| self.is_valid(instance, subschema, doc));
                match first_valid {
                    None => sink.push(|| {
                        // Every branch failed: now collect what each says.
                        let mut context = Vec::new();
                        for subschema in subschemas {
                            let mut branch = Sink::new(false);
                            self.descend(instance, subschema, doc, path, &mut branch);
                            context.extend(branch.errors);
                        }
                        for item in &mut context {
                            item.rel_len = item.path.len() - path.len();
                        }
                        let mut failed = error(
                            format!("{} is not valid under any of the given schemas", repr()),
                            path,
                        );
                        failed.context = context;
                        failed
                    }),
                    Some(index) if keyword == "oneOf" => {
                        let mut more: Vec<&J> = subschemas[index + 1..]
                            .iter()
                            .filter(|subschema| self.is_valid(instance, subschema, doc))
                            .collect();
                        if !more.is_empty() {
                            more.push(&subschemas[index]);
                            sink.push(|| {
                                let reprs: Vec<String> = more.iter().map(|s| s.repr()).collect();
                                error(
                                    format!(
                                        "{} is valid under each of {}",
                                        repr(),
                                        reprs.join(", ")
                                    ),
                                    path,
                                )
                            });
                        }
                    }
                    Some(_) => {}
                }
            }
            "not" => {
                if self.is_valid(instance, value, doc) {
                    sink.push(|| {
                        error(
                            format!("{} should not be valid under {}", repr(), value.repr()),
                            path,
                        )
                    });
                }
            }
            "if" => {
                let branch = if self.is_valid(instance, value, doc) {
                    schema.get("then")
                } else {
                    schema.get("else")
                };
                if let Some(branch) = branch {
                    self.descend(instance, branch, doc, path, sink);
                }
            }
            _ => {}
        }
    }
}

/// Draft 2020-12's type checker: `bool` is no number, and a float with
/// no fractional part is an integer.
fn is_type(instance: &J, name: &str) -> bool {
    match name {
        "object" => matches!(instance, J::Obj(_)),
        "array" => matches!(instance, J::Arr(_)),
        "string" => matches!(instance, J::Str(_)),
        "boolean" => matches!(instance, J::Bool(_)),
        "null" => matches!(instance, J::Null),
        "number" => matches!(instance, J::Int(_) | J::Float(_)),
        "integer" => match instance {
            J::Int(_) => true,
            J::Float(f) => f.is_finite() && f.fract() == 0.0,
            _ => false,
        },
        _ => false,
    }
}

fn percent_decode(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(byte) = text
                .get(i + 1..i + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::json::parse;
    use super::*;

    fn first(schema: &str, instance: &str) -> Option<(String, Vec<Seg>)> {
        let docs = [Arc::new(Doc::new("s.json".into(), parse(schema).unwrap()))];
        let validator = Validator::new(&docs);
        validator
            .first_error(&parse(instance).unwrap())
            .map(|e| (e.message, e.path))
    }

    #[test]
    fn messages_are_jsonschemas() {
        let schema = r#"{"type": "object", "properties": {"a": {"type": "string"}, "b": {"enum": [1, "x"]}, "c": {}},
            "required": ["c"], "additionalProperties": false}"#;
        assert_eq!(
            first(schema, r#"{"a": 1}"#),
            Some((
                "1 is not of type 'string'".into(),
                vec![Seg::Key("a".into())]
            ))
        );
        assert_eq!(
            first(schema, r#"{"b": true}"#).unwrap().0,
            "True is not one of [1, 'x']"
        );
        assert_eq!(
            first(schema, r#"{"c": 1, "z": 2, "y": 3}"#).unwrap().0,
            "Additional properties are not allowed ('y', 'z' were unexpected)"
        );
        assert_eq!(first(schema, "{}").unwrap().0, "'c' is a required property");
        assert_eq!(
            first(schema, "null").unwrap().0,
            "None is not of type 'object'"
        );
    }

    #[test]
    fn refs_and_combinators() {
        let schema = r##"{"$defs": {"s": {"type": "string", "minLength": 1}},
            "items": {"anyOf": [{"$ref": "#/$defs/s"}, {"type": "integer"}]}}"##;
        assert_eq!(first(schema, r#"["a", 2, 2.0]"#), None);
        let (message, path) = first(schema, r#"["a", ""]"#).unwrap();
        assert_eq!(message, "'' is not valid under any of the given schemas");
        assert_eq!(path, vec![Seg::Index(1)]);
        let not = r#"{"not": {"required": ["hosts"]}}"#;
        assert_eq!(
            first(not, r#"{"hosts": 1}"#).unwrap().0,
            "{'hosts': 1} should not be valid under {'required': ['hosts']}"
        );
    }
}
