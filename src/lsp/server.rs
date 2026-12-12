//! The server: message dispatch and the four features it provides.
//!
//! Single-threaded and synchronous by design. A lint is measured in tens
//! of microseconds, so there is nothing to gain from a worker pool or a
//! debounce timer, and plenty to lose: no shared state means no locking,
//! no cancellation protocol, and no way for a stale lint to overwrite a
//! fresh one. Requests are answered in the order they arrive.
//!
//! Two invariants hold everywhere below:
//!
//! * **stdout belongs to the protocol.** Anything printed there corrupts
//!   the framing and the session dies. Diagnostics about the server go to
//!   the client as `window/logMessage`, and anything else goes to stderr.
//! * **linting is never modified, only called.** Every feature here reads
//!   [`lint_source`] output or the parse tree; nothing reaches back into
//!   the rule pipeline. An editor session and a `alint` command line see
//!   exactly the same findings from the same config.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::ansible::Workspace;
use crate::config::{discover_config_for, discover_yamllint, load_config, load_yamllint, Config};
use crate::discovery::display_path;
use crate::fix::Fix;
use crate::lsp::codec::{read_message, write_message, Incoming};
use crate::lsp::completion;
use crate::lsp::document::{Document, PositionEncoding};
use crate::lsp::symbols::{self, Symbol};
use crate::noqa::{self, Directive};
use crate::rules::{active_rules, Rule, REGISTRY};
use crate::runner::lint_source_in;
use crate::violation::Severity;
use crate::yaml::{parse_str, Span};

/// JSON-RPC and LSP error codes used in replies.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const SERVER_NOT_INITIALIZED: i64 = -32002;

/// `window/logMessage` levels.
const LOG_ERROR: u32 = 1;
const LOG_WARNING: u32 = 2;
const LOG_INFO: u32 = 3;

/// Upper bound on quick fixes returned for one request, so selecting a
/// whole file cannot build a menu with thousands of entries in it.
const MAX_CODE_ACTIONS: usize = 64;

/// Serve one LSP session on stdin/stdout until the client disconnects.
/// Returns the process exit code the spec asks for: 0 after a clean
/// `shutdown`/`exit` handshake, 1 if the stream ended without one.
pub fn run() -> io::Result<i32> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut server = Server::new(io::BufWriter::new(stdout.lock()));
    server.serve(&mut reader)
}

/// A finding, already converted into the client's coordinate system.
/// Kept after publishing so code actions and hover can answer from what
/// the editor is actually showing instead of re-linting.
struct Diagnostic {
    rule: &'static str,
    message: String,
    severity: Severity,
    start: (u32, u32),
    end: (u32, u32),
    /// The rule's own repair, when it has one. Offered as a quick fix
    /// alongside the `# noqa` suppressions — the same [`Fix`] value
    /// `--fix` applies, so the editor and the command line perform
    /// byte-identical edits.
    fix: Option<Fix>,
}

struct Server<W: Write> {
    writer: W,
    documents: HashMap<String, Document>,
    diagnostics: HashMap<String, Vec<Diagnostic>>,
    root: Option<PathBuf>,
    config: Config,
    rules: Vec<&'static dyn Rule>,
    encoding: PositionEncoding,
    /// Whether the client understands nested `DocumentSymbol`s; older ones
    /// only take a flat `SymbolInformation` list.
    hierarchical_symbols: bool,
    initialized: bool,
    shutdown_requested: bool,
    running: bool,
    /// Notices from config loading, held until `initialized` arrives so
    /// nothing is sent before the handshake completes.
    pending_log: Vec<(u32, String)>,
}

impl<W: Write> Server<W> {
    fn new(writer: W) -> Self {
        Server {
            writer,
            documents: HashMap::new(),
            diagnostics: HashMap::new(),
            root: None,
            config: Config::default(),
            rules: REGISTRY.to_vec(),
            encoding: PositionEncoding::Utf16,
            hierarchical_symbols: false,
            initialized: false,
            shutdown_requested: false,
            running: true,
            pending_log: Vec::new(),
        }
    }

    fn serve(&mut self, reader: &mut impl BufRead) -> io::Result<i32> {
        while self.running {
            match read_message(reader)? {
                Incoming::Eof => break,
                Incoming::Message(message) => self.handle(message)?,
                // Framing survived, so the session can continue; there is
                // no id to attach the error to, so it goes out unattached.
                Incoming::Malformed(detail) => {
                    self.send_error(Value::Null, PARSE_ERROR, format!("invalid JSON: {detail}"))?
                }
            }
        }
        Ok(if self.shutdown_requested { 0 } else { 1 })
    }

    fn handle(&mut self, message: Value) -> io::Result<()> {
        let Some(object) = message.as_object() else {
            // JSON-RPC batches are legal but LSP never uses them.
            return self.send_error(Value::Null, INVALID_REQUEST, "expected a JSON-RPC object");
        };
        let Some(method) = object
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            // No method means this is a response. We only ever send
            // notifications, so there is nothing here to correlate.
            return Ok(());
        };
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        match object.get("id").filter(|id| !id.is_null()).cloned() {
            Some(id) => self.handle_request(id, &method, &params),
            None => self.handle_notification(&method, &params),
        }
    }

    fn handle_request(&mut self, id: Value, method: &str, params: &Value) -> io::Result<()> {
        if method == "initialize" {
            if self.initialized {
                return self.send_error(id, INVALID_REQUEST, "server is already initialized");
            }
            let result = self.initialize(params);
            return self.send_result(id, result);
        }
        if !self.initialized {
            return self.send_error(id, SERVER_NOT_INITIALIZED, "initialize has not been called");
        }
        let result = match method {
            "shutdown" => {
                self.shutdown_requested = true;
                Some(Value::Null)
            }
            "textDocument/codeAction" => Some(self.code_action(params)),
            "textDocument/completion" => Some(self.completion(params)),
            "textDocument/hover" => Some(self.hover(params)),
            "textDocument/documentSymbol" => Some(self.document_symbol(params)),
            _ => None,
        };
        match result {
            Some(value) => self.send_result(id, value),
            None => self.send_error(
                id,
                METHOD_NOT_FOUND,
                format!("unsupported request: {method}"),
            ),
        }
    }

    fn handle_notification(&mut self, method: &str, params: &Value) -> io::Result<()> {
        match method {
            // `exit` is honored whatever the handshake state: the client
            // is gone either way.
            "exit" => {
                self.running = false;
                Ok(())
            }
            "initialized" => {
                for (level, text) in std::mem::take(&mut self.pending_log) {
                    self.log(level, text)?;
                }
                Ok(())
            }
            "textDocument/didOpen" => self.did_open(params),
            "textDocument/didChange" => self.did_change(params),
            "textDocument/didSave" => self.did_save(params),
            "textDocument/didClose" => self.did_close(params),
            "workspace/didChangeWatchedFiles" => self.reload_config_and_relint(),
            // Unknown notifications are ignored, as the spec requires;
            // that includes `$/cancelRequest`, which cannot apply to a
            // server that answers every request before reading the next.
            _ => Ok(()),
        }
    }

    // ---- lifecycle ----------------------------------------------------

    fn initialize(&mut self, params: &Value) -> Value {
        self.encoding = negotiate_encoding(params);
        self.hierarchical_symbols = params
            .pointer("/capabilities/textDocument/documentSymbol/hierarchicalDocumentSymbolSupport")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.root = workspace_root(params);
        self.pending_log = self.reload_config();
        self.initialized = true;

        json!({
            "capabilities": {
                "positionEncoding": self.encoding.as_str(),
                "textDocumentSync": {
                    "openClose": true,
                    // Full sync. Ansible files are kilobytes, so resending
                    // the buffer costs nothing measurable, and it removes
                    // a whole class of incremental-edit bugs where the
                    // server's mirror silently diverges from the editor.
                    "change": 1,
                    "save": { "includeText": false },
                },
                "codeActionProvider": { "codeActionKinds": ["quickfix"] },
                "hoverProvider": true,
                "documentSymbolProvider": true,
                "completionProvider": {
                    // `.` so a partly typed FQCN re-queries mid-name, and
                    // `:`/space so a value position offers its choices as
                    // soon as the key is closed.
                    "triggerCharacters": [".", ":", " "],
                },
            },
            "serverInfo": { "name": "alint", "version": env!("CARGO_PKG_VERSION") },
        })
    }

    /// Re-read `.ansible-lint` and `.yamllint` from the workspace root and
    /// rebuild the active rule set. Returns notices for the client log.
    fn reload_config(&mut self) -> Vec<(u32, String)> {
        let root = self.root.clone().unwrap_or_else(|| PathBuf::from("."));
        let mut notices = Vec::new();
        let upstream = match crate::upstream::select(
            None,
            crate::ansible::collections::installed_ansible_lint_version,
        ) {
            Ok((upstream, _)) => upstream,
            Err(e) => {
                notices.push((
                    LOG_WARNING,
                    format!("{e}; matching the latest ansible-lint"),
                ));
                crate::upstream::Upstream::Latest
            }
        };
        if upstream != crate::upstream::Upstream::Latest {
            notices.push((
                LOG_INFO,
                format!("matching ansible-lint {}", upstream.label()),
            ));
        }
        let mut config = match discover_config_for(&root, upstream) {
            Some(path) => match load_config(&path) {
                Ok(config) => {
                    notices.push((LOG_INFO, format!("using config {}", path.display())));
                    config
                }
                Err(e) => {
                    notices.push((LOG_ERROR, format!("{e}; falling back to defaults")));
                    Config::default()
                }
            },
            None => {
                notices.push((
                    LOG_INFO,
                    "no .ansible-lint found; using defaults".to_string(),
                ));
                Config::default()
            }
        };
        if let Some(path) = discover_yamllint(&root) {
            match load_yamllint(&path) {
                Ok(yamllint) => {
                    config.yamllint = yamllint;
                    notices.push((
                        LOG_INFO,
                        format!("using yamllint config {}", path.display()),
                    ));
                }
                Err(e) => notices.push((LOG_WARNING, format!("{e}; ignoring it"))),
            }
        }
        // Fold in the same no-CLI-options merge the binary performs, so a
        // session and a command line agree on the default warn_list — and
        // therefore on which findings are warnings rather than errors.
        // The editor always gets the extras. The reason the command line
        // withholds them — that its output should be diffable against an
        // ansible-lint run — has no force in a buffer being typed into,
        // where the only question is whether the line is wrong.
        let mut config = config.merge_cli(None, &[], &[], &[]);
        config.extra_checks = true;
        config.upstream = upstream;
        // A fresh one on every reload, which is also how an editor picks
        // up a collection upgraded while it was open.
        config.collections = Some(std::sync::Arc::new(
            crate::ansible::collections::Collections::for_project(root.clone()),
        ));
        let rules = active_rules(config.profile, config.extra_checks, |id, tags| {
            config.is_enabled_extra(id, id, tags)
        });
        self.config = config;
        self.rules = rules;
        notices
    }

    fn reload_config_and_relint(&mut self) -> io::Result<()> {
        for (level, text) in self.reload_config() {
            self.log(level, text)?;
        }
        self.publish_all()
    }

    // ---- documents ----------------------------------------------------

    fn did_open(&mut self, params: &Value) -> io::Result<()> {
        let Some(uri) = uri_of(params) else {
            return Ok(());
        };
        let text = params
            .pointer("/textDocument/text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let version = params
            .pointer("/textDocument/version")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        self.documents
            .insert(uri.clone(), Document::new(text, version));
        self.publish(&uri)
    }

    fn did_change(&mut self, params: &Value) -> io::Result<()> {
        let Some(uri) = uri_of(params) else {
            return Ok(());
        };
        // Full sync: the last change carries the whole buffer.
        let Some(text) = params
            .get("contentChanges")
            .and_then(Value::as_array)
            .and_then(|changes| changes.last())
            .and_then(|change| change.get("text"))
            .and_then(Value::as_str)
        else {
            return Ok(());
        };
        let version = params
            .pointer("/textDocument/version")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        match self.documents.get_mut(&uri) {
            Some(document) => document.replace(text.to_string(), version),
            // A change for a buffer we were never told about: adopt it
            // rather than dropping the client's edits on the floor.
            None => {
                self.documents
                    .insert(uri.clone(), Document::new(text.to_string(), version));
            }
        }
        self.publish(&uri)
    }

    fn did_save(&mut self, params: &Value) -> io::Result<()> {
        let Some(uri) = uri_of(params) else {
            return Ok(());
        };
        // Saving a config file changes the rules for every open buffer.
        if affects_config(&self.rel_path(&uri)) {
            return self.reload_config_and_relint();
        }
        if let Some(text) = params.get("text").and_then(Value::as_str) {
            if let Some(document) = self.documents.get_mut(&uri) {
                let version = document.version;
                document.replace(text.to_string(), version);
            }
        }
        self.publish(&uri)
    }

    fn did_close(&mut self, params: &Value) -> io::Result<()> {
        let Some(uri) = uri_of(params) else {
            return Ok(());
        };
        self.documents.remove(&uri);
        self.diagnostics.remove(&uri);
        // An empty list is what clears the editor's gutter; dropping the
        // entry silently would leave stale squiggles behind.
        self.notify(
            "textDocument/publishDiagnostics",
            json!({ "uri": uri, "diagnostics": [] }),
        )
    }

    // ---- diagnostics --------------------------------------------------

    fn publish(&mut self, uri: &str) -> io::Result<()> {
        let rel_path = self.rel_path(uri);
        // The buffer's directory on disk, so the checks that ask about
        // sibling files (`galaxy[no-changelog]`) answer the same in the
        // editor as they do on the command line. An unsaved or non-file
        // buffer has no directory and simply skips them.
        let directory = uri_to_path(uri).and_then(|path| path.parent().map(PathBuf::from));
        let Some(document) = self.documents.get(uri) else {
            return Ok(());
        };
        let version = document.version;
        let diagnostics = compute_diagnostics(
            &rel_path,
            document,
            &self.config,
            &self.rules,
            self.encoding,
            directory
                .as_deref()
                .map_or_else(Workspace::default, Workspace::at),
        );
        let rendered: Vec<Value> = diagnostics.iter().map(render_diagnostic).collect();
        self.diagnostics.insert(uri.to_string(), diagnostics);
        self.notify(
            "textDocument/publishDiagnostics",
            json!({ "uri": uri, "version": version, "diagnostics": rendered }),
        )
    }

    fn publish_all(&mut self) -> io::Result<()> {
        let uris: Vec<String> = self.documents.keys().cloned().collect();
        for uri in uris {
            self.publish(&uri)?;
        }
        Ok(())
    }

    // ---- code actions -------------------------------------------------

    /// Quick fixes that add a `# noqa` comment for findings on the
    /// selected lines.
    fn code_action(&self, params: &Value) -> Value {
        let Some(uri) = uri_of(params) else {
            return json!([]);
        };
        if !wants_quickfix(params) {
            return json!([]);
        }
        let (Some(document), Some(diagnostics)) =
            (self.documents.get(&uri), self.diagnostics.get(&uri))
        else {
            return json!([]);
        };
        let Some((first, last)) = requested_lines(params) else {
            return json!([]);
        };

        let mut actions: Vec<Value> = Vec::new();
        let last = last.min(document.line_count().saturating_sub(1));
        for line in first..=last {
            let on_line: Vec<&Diagnostic> = diagnostics
                .iter()
                .filter(|d| d.start.0 == line && is_suppressible(d.rule))
                .collect();
            if on_line.is_empty() {
                continue;
            }
            // Real repairs come first: fixing a finding is nearly always
            // preferable to silencing it, and editors present the list in
            // the order it is returned.
            for diagnostic in &on_line {
                let Some(fix) = &diagnostic.fix else { continue };
                let Some(edits) = fix_edits(document, fix, self.encoding) else {
                    continue;
                };
                actions.push(quick_fix_edits(
                    fix.title.clone(),
                    &uri,
                    edits,
                    std::slice::from_ref(diagnostic),
                ));
            }

            // A comment cannot be added to a blank line without making
            // it non-blank, which changes the very thing a finding
            // anchored there is measuring (`yaml[empty-lines]`). Offering
            // a suppression that moves the squiggle instead of silencing
            // it is worse than offering nothing.
            if document.line(line).trim().is_empty() {
                continue;
            }

            let existing = noqa::find_directive(document.line(line));
            // A blanket directive already covers everything here.
            if matches!(existing, Some((_, Directive::All))) {
                continue;
            }

            let mut offered: Vec<&str> = Vec::new();
            for diagnostic in &on_line {
                if offered.contains(&diagnostic.rule) {
                    continue;
                }
                offered.push(diagnostic.rule);
                if let Some((_, Directive::Rules(ids))) = &existing {
                    if ids.iter().any(|id| id == diagnostic.rule) {
                        continue;
                    }
                }
                let (range, new_text) = noqa_edit(
                    document,
                    line,
                    existing.as_ref(),
                    Some(diagnostic.rule),
                    self.encoding,
                );
                actions.push(quick_fix(
                    format!("Suppress {} on this line", diagnostic.rule),
                    &uri,
                    range,
                    new_text,
                    std::slice::from_ref(diagnostic),
                ));
            }
            if existing.is_none() {
                let (range, new_text) = noqa_edit(document, line, None, None, self.encoding);
                actions.push(quick_fix(
                    "Suppress all alint findings on this line".to_string(),
                    &uri,
                    range,
                    new_text,
                    &on_line,
                ));
            }
            if actions.len() >= MAX_CODE_ACTIONS {
                actions.truncate(MAX_CODE_ACTIONS);
                break;
            }
        }
        Value::Array(actions)
    }

    // ---- completion ----------------------------------------------------

    fn completion(&self, params: &Value) -> Value {
        let empty = json!({ "isIncomplete": false, "items": [] });
        let Some(uri) = uri_of(params) else {
            return empty;
        };
        let Some(document) = self.documents.get(&uri) else {
            return empty;
        };
        let Some((line, character)) = requested_position(params) else {
            return empty;
        };
        // The completer counts in characters, like the rest of alint.
        let column = document.decode_col(line, character, self.encoding);
        let Some(completions) = completion::complete(
            &self.rel_path(&uri),
            document.text(),
            line,
            column,
            self.config.collections.as_deref(),
        ) else {
            return empty;
        };

        // One explicit range shared by every item. Without it the client
        // derives its own from word boundaries, and `.` is not one — so
        // accepting `ansible.builtin.apt` after typing `ansible.bu` would
        // leave `ansible.ansible.builtin.apt` behind.
        let range = range_json(
            (
                line,
                document.encode_col(line, completions.replace_from, self.encoding),
            ),
            (line, character),
        );

        let items: Vec<Value> = completions
            .items
            .iter()
            .map(|item| {
                let mut value = json!({
                    "label": item.label,
                    "kind": item.kind,
                    // Sorting is ours: the label alone would interleave
                    // keywords with modules alphabetically, and a
                    // substring hit would outrank an exact prefix.
                    "sortText": format!(
                        "{}{}{}",
                        u8::from(!item.prefix_match),
                        item.group,
                        item.label
                    ),
                    // Filtering is ours too, for the same dotted-prefix
                    // reason the range exists.
                    "filterText": item.label,
                    "textEdit": { "range": range, "newText": item.label },
                });
                if let Some(detail) = &item.detail {
                    value["detail"] = json!(detail);
                }
                if let Some(documentation) = &item.documentation {
                    value["documentation"] = json!({ "kind": "markdown", "value": documentation });
                }
                value
            })
            .collect();
        json!({ "isIncomplete": false, "items": items })
    }

    // ---- hover ---------------------------------------------------------

    /// Rule documentation, offered in the three places a rule id can
    /// legitimately appear. Deliberately not offered for arbitrary words:
    /// several rule ids (`name`, `key-order`) are also ordinary YAML keys,
    /// and popping a rule doc over `name:` in a playbook would be wrong.
    fn hover(&self, params: &Value) -> Value {
        let Some(uri) = uri_of(params) else {
            return Value::Null;
        };
        let Some(document) = self.documents.get(&uri) else {
            return Value::Null;
        };
        let Some((line, character)) = requested_position(params) else {
            return Value::Null;
        };
        if line >= document.line_count() {
            return Value::Null;
        }
        let text = document.line(line);
        let char_col = document.decode_col(line, character, self.encoding);

        // 1. Inside the rule list of a `# noqa:` comment.
        if let Some((offset, Directive::Rules(_))) = noqa::find_directive(text) {
            if char_col as usize > text[..offset].chars().count() {
                if let Some(markdown) = token_at(text, char_col).as_deref().and_then(rule_doc) {
                    return hover_json(markdown, line, character);
                }
            }
        }

        // 2. On a published finding: explain the rule behind it.
        if let Some(diagnostic) = self
            .diagnostics
            .get(&uri)
            .and_then(|list| list.iter().find(|d| covers(d, line, character)))
        {
            let mut markdown = format!("**{}**\n\n{}\n\n", diagnostic.rule, diagnostic.message);
            if let Some(doc) = rule_doc(diagnostic.rule) {
                markdown.push_str(&doc);
            }
            return hover_json(markdown, line, character);
        }

        // 3. On a rule id listed in an `.ansible-lint` config file.
        if is_config_path(&self.rel_path(&uri)) {
            if let Some(markdown) = token_at(text, char_col).as_deref().and_then(rule_doc) {
                return hover_json(markdown, line, character);
            }
        }
        Value::Null
    }

    // ---- document symbols ----------------------------------------------

    fn document_symbol(&self, params: &Value) -> Value {
        let Some(uri) = uri_of(params) else {
            return json!([]);
        };
        let Some(document) = self.documents.get(&uri) else {
            return json!([]);
        };
        // A buffer that does not parse simply has no outline; the parse
        // error is already reported as a diagnostic.
        let Ok(parsed) = parse_str(document.text()) else {
            return json!([]);
        };
        let outline = symbols::outline(&self.rel_path(&uri), &parsed.docs);
        if self.hierarchical_symbols {
            Value::Array(
                outline
                    .iter()
                    .map(|symbol| self.render_symbol(document, symbol))
                    .collect(),
            )
        } else {
            let mut flat = Vec::new();
            self.flatten_symbols(&uri, document, &outline, None, &mut flat);
            Value::Array(flat)
        }
    }

    fn render_symbol(&self, document: &Document, symbol: &Symbol) -> Value {
        let mut value = json!({
            "name": symbol_name(symbol),
            "kind": symbol.kind,
            "range": symbol_range(document, symbol.span, self.encoding),
            "selectionRange": symbol_range(document, symbol.selection, self.encoding),
            "children": symbol.children.iter()
                .map(|child| self.render_symbol(document, child))
                .collect::<Vec<_>>(),
        });
        if let Some(detail) = &symbol.detail {
            value["detail"] = json!(detail);
        }
        value
    }

    /// The pre-3.10 `SymbolInformation[]` shape, for clients that did not
    /// advertise hierarchical support.
    fn flatten_symbols(
        &self,
        uri: &str,
        document: &Document,
        symbols: &[Symbol],
        container: Option<&str>,
        out: &mut Vec<Value>,
    ) {
        for symbol in symbols {
            let name = symbol_name(symbol);
            let mut value = json!({
                "name": name,
                "kind": symbol.kind,
                "location": {
                    "uri": uri,
                    "range": symbol_range(document, symbol.span, self.encoding),
                },
            });
            if let Some(container) = container {
                value["containerName"] = json!(container);
            }
            out.push(value);
            self.flatten_symbols(uri, document, &symbol.children, Some(&name), out);
        }
    }

    // ---- helpers -------------------------------------------------------

    /// The workspace-relative, `/`-separated path a URI denotes.
    ///
    /// This is not cosmetic: [`crate::ansible::classify`] reads the path to
    /// decide whether a buffer is a tasks file, a handlers file or a vars
    /// file, which decides which rules apply at all. Getting it wrong
    /// would silently lint the file as something it is not.
    fn rel_path(&self, uri: &str) -> String {
        let Some(path) = uri_to_path(uri) else {
            return uri.to_string();
        };
        let relative = self
            .root
            .as_deref()
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(&path);
        display_path(relative)
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        write_message(&mut self.writer, &message)
    }

    fn send_result(&mut self, id: Value, result: Value) -> io::Result<()> {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn send_error(&mut self, id: Value, code: i64, message: impl Into<String>) -> io::Result<()> {
        let message: String = message.into();
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }))
    }

    fn notify(&mut self, method: &str, params: Value) -> io::Result<()> {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    fn log(&mut self, level: u32, message: impl Into<String>) -> io::Result<()> {
        let message: String = message.into();
        self.notify(
            "window/logMessage",
            json!({ "type": level, "message": message }),
        )
    }
}

// ---- lint -> diagnostics ----------------------------------------------

fn compute_diagnostics(
    rel_path: &str,
    document: &Document,
    config: &Config,
    rules: &[&'static dyn Rule],
    encoding: PositionEncoding,
    workspace: Workspace<'_>,
) -> Vec<Diagnostic> {
    // The pipeline is built not to panic, and a CLI run that did would
    // simply abort. Here it would take down a long-lived server and leave
    // the editor showing stale diagnostics with no explanation, so the
    // unwind is caught and turned into something visible instead.
    let linted = catch_unwind(AssertUnwindSafe(|| {
        lint_source_in(rel_path, document.text(), config, rules, workspace)
    }));
    let violations = match linted {
        Ok(violations) => violations,
        Err(_) => {
            return vec![Diagnostic {
                rule: "internal-error",
                message: "alint panicked while linting this buffer".to_string(),
                severity: Severity::Error,
                start: (0, 0),
                end: (0, 0),
                fix: None,
            }]
        }
    };
    violations
        .into_iter()
        .map(|violation| {
            let (start, end) = diagnostic_range(document, violation.span, encoding);
            Diagnostic {
                rule: violation.rule,
                message: violation.message,
                severity: violation.severity,
                start,
                end,
                fix: violation.fix,
            }
        })
        .collect()
}

/// Turn a finding's span into a single-line range.
///
/// alint is line-anchored throughout: `# noqa` suppresses per line, the
/// `pep8` output prints one `line:col`, and violations sort by start
/// position. Container spans, meanwhile, cover a whole task — squiggling
/// twelve lines because a task has no `name:` would be noise. So a range
/// never leaves the line it starts on: it covers the token under the
/// anchor, or the rest of the line when the anchor is not on a token.
fn diagnostic_range(
    document: &Document,
    span: Span,
    encoding: PositionEncoding,
) -> ((u32, u32), (u32, u32)) {
    let (line, start_col) = document.to_lsp(span.start.line, span.start.col, encoding);
    let end_char = if span.end.line == span.start.line && span.end.col > span.start.col {
        span.end.col
    } else {
        token_end(document.line(line), span.start.col)
    };
    (
        (line, start_col),
        (line, document.encode_col(line, end_char, encoding)),
    )
}

/// Char column just past the token starting at `start`, or the end of the
/// line when `start` is not on one (trailing whitespace, punctuation, past
/// the end). The fallback is what makes `yaml[trailing-spaces]` and
/// `yaml[line-length]` highlight the offending run of text.
fn token_end(line: &str, start: u32) -> u32 {
    let is_token = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '[' | ']');
    let mut rest = line.chars().skip(start as usize).peekable();
    match rest.peek() {
        Some(&c) if is_token(c) => start + rest.take_while(|&c| is_token(c)).count() as u32,
        _ => line.chars().count() as u32,
    }
}

fn render_diagnostic(diagnostic: &Diagnostic) -> Value {
    json!({
        "range": range_json(diagnostic.start, diagnostic.end),
        "severity": match diagnostic.severity {
            Severity::Error => 1,
            Severity::Warning => 2,
        },
        "code": diagnostic.rule,
        "source": "alint",
        "message": diagnostic.message,
    })
}

fn covers(diagnostic: &Diagnostic, line: u32, character: u32) -> bool {
    diagnostic.start.0 == line && character >= diagnostic.start.1 && character <= diagnostic.end.1
}

/// `load-failure` and `internal-error` are reported outside the rule
/// pipeline and never pass through `# noqa` filtering, so a suppression
/// quick fix for them would silently do nothing.
fn is_suppressible(rule: &str) -> bool {
    !rule.starts_with("load-failure") && rule != "internal-error"
}

// ---- noqa editing ------------------------------------------------------

/// The range and replacement text that add `rule` — or a blanket directive
/// when `rule` is `None` — to one line.
fn noqa_edit(
    document: &Document,
    line: u32,
    existing: Option<&(usize, Directive)>,
    rule: Option<&str>,
    encoding: PositionEncoding,
) -> (Value, String) {
    let text = document.line(line);
    let end = document.line_end_col(line, encoding);
    match existing {
        // Extend the directive already there. Everything after `# noqa:`
        // is its rule list by definition, so the replacement spans from
        // the `#` to the end of the line.
        Some((offset, Directive::Rules(ids))) => {
            let start_char = text[..*offset].chars().count() as u32;
            let mut ids = ids.clone();
            if let Some(rule) = rule {
                ids.push(rule.to_string());
            }
            (
                range_json(
                    (line, document.encode_col(line, start_char, encoding)),
                    (line, end),
                ),
                format!("# noqa: {}", ids.join(",")),
            )
        }
        // Nothing there yet: append, absorbing any trailing whitespace so
        // the fix cannot introduce a `yaml[trailing-spaces]` finding.
        _ => {
            let start_char = text.trim_end().chars().count() as u32;
            let body = match rule {
                Some(rule) => format!("  # noqa: {rule}"),
                None => "  # noqa".to_string(),
            };
            (
                range_json(
                    (line, document.encode_col(line, start_char, encoding)),
                    (line, end),
                ),
                body,
            )
        }
    }
}

fn quick_fix(
    title: String,
    uri: &str,
    range: Value,
    new_text: String,
    diagnostics: &[&Diagnostic],
) -> Value {
    quick_fix_edits(
        title,
        uri,
        vec![json!({ "range": range, "newText": new_text })],
        diagnostics,
    )
}

fn quick_fix_edits(
    title: String,
    uri: &str,
    edits: Vec<Value>,
    diagnostics: &[&Diagnostic],
) -> Value {
    json!({
        "title": title,
        "kind": "quickfix",
        "diagnostics": diagnostics.iter().map(|d| render_diagnostic(d)).collect::<Vec<_>>(),
        "edit": { "changes": { uri: edits } },
    })
}

/// Translate a rule's [`Fix`] into LSP text edits.
///
/// Returns `None` if any edit fails to resolve or does not match the text
/// it expects — the same all-or-nothing verification `--fix` performs, so
/// an edit the CLI would refuse is never offered in the editor either.
fn fix_edits(document: &Document, fix: &Fix, encoding: PositionEncoding) -> Option<Vec<Value>> {
    let mut out = Vec::with_capacity(fix.edits.len());
    for edit in &fix.edits {
        let start_line = edit.start.line.checked_sub(1)?;
        let end_line = edit.end.line.checked_sub(1)?;
        if start_line >= document.line_count() || end_line >= document.line_count() {
            return None;
        }
        let start = document.offset(start_line, edit.start.col)?;
        let end = document.offset(end_line, edit.end.col)?;
        // The same check the applier makes (guard 1 in [`crate::fix`]):
        // the range must hold exactly what the rule believes it holds.
        // Comparing bytes rather than characters is what makes a CRLF
        // buffer drop the edit instead of being handed a rewrite that
        // silently eats a carriage return.
        if start > end || document.text().get(start..end) != Some(edit.expected.as_str()) {
            return None;
        }
        out.push(json!({
            "range": range_json(
                (start_line, document.encode_col(start_line, edit.start.col, encoding)),
                (end_line, document.encode_col(end_line, edit.end.col, encoding)),
            ),
            "newText": edit.replacement,
        }));
    }
    Some(out)
}

// ---- hover content -----------------------------------------------------

/// Markdown documentation for a rule id, given either as a full variant id
/// (`name[missing]`) or a base id (`name`).
///
/// Looked up in the whole [`REGISTRY`] rather than the session's active
/// rules: explaining a rule the current profile happens to disable is
/// exactly what someone reading a `skip_list` entry needs.
fn rule_doc(id: &str) -> Option<String> {
    let base = id.split_once('[').map_or(id, |(base, _)| base);
    let rule = REGISTRY.iter().find(|rule| rule.id() == base)?;
    let profile = rule
        .profile()
        .map(|profile| profile.to_string())
        .unwrap_or_else(|| "opt-in".to_string());
    let mut out = format!(
        "{}\n\n- rule: `{}`\n- profile: `{profile}`\n",
        rule.description(),
        rule.id()
    );
    if !rule.tags().is_empty() {
        let tags: Vec<String> = rule.tags().iter().map(|tag| format!("`{tag}`")).collect();
        out.push_str(&format!("- tags: {}\n", tags.join(", ")));
    }
    Some(out)
}

/// The rule-id-shaped token containing `char_col`. Also matches when the
/// cursor sits just past the token's last character, which is where an
/// editor reports it when hovering at a word's trailing edge.
fn token_at(line: &str, char_col: u32) -> Option<String> {
    let is_id = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '[' | ']');
    let chars: Vec<char> = line.chars().collect();
    let index = match chars.get(char_col as usize) {
        Some(&c) if is_id(c) => char_col as usize,
        _ => match char_col.checked_sub(1).map(|i| i as usize) {
            Some(prev) if chars.get(prev).is_some_and(|&c| is_id(c)) => prev,
            _ => return None,
        },
    };
    let mut start = index;
    while start > 0 && is_id(chars[start - 1]) {
        start -= 1;
    }
    let mut end = index;
    while end < chars.len() && is_id(chars[end]) {
        end += 1;
    }
    Some(chars[start..end].iter().collect())
}

fn hover_json(markdown: String, line: u32, character: u32) -> Value {
    json!({
        "contents": { "kind": "markdown", "value": markdown },
        "range": range_json((line, character), (line, character)),
    })
}

// ---- symbols -----------------------------------------------------------

fn symbol_name(symbol: &Symbol) -> String {
    // LSP requires a non-empty name; an empty `name: ""` in a playbook
    // would otherwise produce one.
    if symbol.name.trim().is_empty() {
        "(unnamed)".to_string()
    } else {
        symbol.name.replace(['\n', '\r'], " ")
    }
}

fn symbol_range(document: &Document, span: Span, encoding: PositionEncoding) -> Value {
    let start = document.to_lsp(span.start.line, span.start.col, encoding);
    let end = document.to_lsp(span.end.line, span.end.col, encoding);
    // Tuples compare lexicographically, which is exactly position order.
    range_json(start, end.max(start))
}

// ---- protocol plumbing -------------------------------------------------

fn range_json(start: (u32, u32), end: (u32, u32)) -> Value {
    json!({
        "start": { "line": start.0, "character": start.1 },
        "end": { "line": end.0, "character": end.1 },
    })
}

fn uri_of(params: &Value) -> Option<String> {
    params
        .pointer("/textDocument/uri")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn requested_position(params: &Value) -> Option<(u32, u32)> {
    let line = params.pointer("/position/line")?.as_u64()? as u32;
    let character = params.pointer("/position/character")?.as_u64()? as u32;
    Some((line, character))
}

fn requested_lines(params: &Value) -> Option<(u32, u32)> {
    let first = params.pointer("/range/start/line")?.as_u64()? as u32;
    let last = params.pointer("/range/end/line")?.as_u64()? as u32;
    Some((first.min(last), first.max(last)))
}

/// Honor `context.only`: when a client asks for a specific kind of action
/// and quick fixes are not among them, we have nothing to offer.
fn wants_quickfix(params: &Value) -> bool {
    match params.pointer("/context/only").and_then(Value::as_array) {
        None => true,
        Some(kinds) => kinds.iter().any(|kind| {
            kind.as_str()
                .is_some_and(|kind| kind == "quickfix" || kind.starts_with("quickfix."))
        }),
    }
}

fn negotiate_encoding(params: &Value) -> PositionEncoding {
    let Some(offered) = params
        .pointer("/capabilities/general/positionEncodings")
        .and_then(Value::as_array)
    else {
        // Pre-3.17 clients do not negotiate, and the protocol default is
        // UTF-16.
        return PositionEncoding::Utf16;
    };
    let has = |name: &str| offered.iter().any(|value| value.as_str() == Some(name));
    // Preference order is cheapest-first: utf-32 is alint's own unit and
    // needs no conversion, utf-8 is a byte count, utf-16 needs a width
    // lookup per character. utf-16 is last but is also the fallback,
    // since every client supports it.
    if has("utf-32") {
        PositionEncoding::Utf32
    } else if has("utf-8") {
        PositionEncoding::Utf8
    } else {
        PositionEncoding::Utf16
    }
}

fn workspace_root(params: &Value) -> Option<PathBuf> {
    let from_uri = params
        .pointer("/workspaceFolders/0/uri")
        .or_else(|| params.get("rootUri"))
        .and_then(Value::as_str)
        .and_then(uri_to_path);
    from_uri.or_else(|| {
        params
            .get("rootPath")
            .and_then(Value::as_str)
            .map(PathBuf::from)
    })
}

/// Decode a `file:` URI into a path. Hand-rolled rather than pulling in a
/// URL crate: the only form clients send is `file://[host]/percent/encoded
/// /path`, and anything else is not a local file we could lint anyway.
fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // An authority component ("localhost") precedes the path.
    let path = &rest[rest.find('/')?..];
    Some(PathBuf::from(percent_decode(path)?))
}

fn percent_decode(text: &str) -> Option<String> {
    if !text.contains('%') {
        return Some(text.to_string());
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 3 <= bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16)?;
            let low = (bytes[index + 2] as char).to_digit(16)?;
            out.push((high * 16 + low) as u8);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn file_name_of(rel_path: &str) -> &str {
    rel_path.rsplit('/').next().unwrap_or(rel_path)
}

fn is_config_path(rel_path: &str) -> bool {
    matches!(
        file_name_of(rel_path),
        ".ansible-lint"
            | ".ansible-lint.yml"
            | ".ansible-lint.yaml"
            | "ansible-lint.yml"
            | "ansible-lint.yaml"
    )
}

/// Whether saving this file should invalidate the loaded configuration.
fn affects_config(rel_path: &str) -> bool {
    is_config_path(rel_path)
        || matches!(
            file_name_of(rel_path),
            ".yamllint" | ".yamllint.yml" | ".yamllint.yaml"
        )
}

#[cfg(test)]
mod tests;
