//! Session-level tests: every case drives real messages through the real
//! codec into the real dispatcher, so framing, coordinate translation and
//! feature behavior are all exercised together.

use super::*;
use crate::lsp::codec::{read_message, write_message, Incoming};

/// Run a session over in-memory pipes and collect everything the server
/// sent back.
fn session(messages: &[Value]) -> Vec<Value> {
    let mut input = Vec::new();
    for message in messages {
        write_message(&mut input, message).unwrap();
    }
    let mut output = Vec::new();
    let mut server = Server::new(&mut output);
    server.serve(&mut io::BufReader::new(&input[..])).unwrap();

    let mut reader = io::BufReader::new(&output[..]);
    let mut sent = Vec::new();
    while let Incoming::Message(message) = read_message(&mut reader).unwrap() {
        sent.push(message);
    }
    sent
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// `initialize` advertising a modern client, so symbols come back nested.
fn initialize() -> Value {
    request(
        1,
        "initialize",
        json!({
            "capabilities": {
                "textDocument": {
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                },
            },
        }),
    )
}

const URI: &str = "file:///work/roles/web/tasks/main.yml";

fn did_open(uri: &str, text: &str) -> Value {
    notification(
        "textDocument/didOpen",
        json!({ "textDocument": { "uri": uri, "version": 1, "text": text } }),
    )
}

fn reply_to(sent: &[Value], id: i64) -> &Value {
    sent.iter()
        .find(|message| message["id"] == json!(id))
        .unwrap_or_else(|| panic!("no reply for request {id}; got {sent:?}"))
}

fn diagnostics_for(sent: &[Value], uri: &str) -> Vec<Value> {
    sent.iter()
        // The most recent publish wins: a session may republish a
        // document several times, and only the last state is current.
        .rfind(|message| {
            message["method"] == json!("textDocument/publishDiagnostics")
                && message["params"]["uri"] == json!(uri)
        })
        .map(|message| message["params"]["diagnostics"].as_array().unwrap().clone())
        .unwrap_or_default()
}

fn rules_in(diagnostics: &[Value]) -> Vec<String> {
    diagnostics
        .iter()
        .map(|d| d["code"].as_str().unwrap().to_string())
        .collect()
}

// ---- lifecycle ---------------------------------------------------------

#[test]
fn handshake_advertises_the_implemented_capabilities() {
    let sent = session(&[initialize()]);
    let capabilities = &reply_to(&sent, 1)["result"]["capabilities"];
    assert_eq!(capabilities["textDocumentSync"]["openClose"], json!(true));
    // Full sync (1), not incremental.
    assert_eq!(capabilities["textDocumentSync"]["change"], json!(1));
    assert_eq!(capabilities["hoverProvider"], json!(true));
    assert_eq!(capabilities["documentSymbolProvider"], json!(true));
    assert_eq!(
        capabilities["codeActionProvider"]["codeActionKinds"],
        json!(["quickfix"])
    );
}

#[test]
fn requests_before_initialize_are_refused() {
    let sent = session(&[request(1, "textDocument/hover", json!({}))]);
    assert_eq!(
        reply_to(&sent, 1)["error"]["code"],
        json!(SERVER_NOT_INITIALIZED)
    );
}

#[test]
fn initializing_twice_is_refused() {
    let sent = session(&[initialize(), request(2, "initialize", json!({}))]);
    assert!(reply_to(&sent, 1)["result"].is_object());
    assert_eq!(reply_to(&sent, 2)["error"]["code"], json!(INVALID_REQUEST));
}

#[test]
fn unknown_requests_get_method_not_found_and_notifications_are_ignored() {
    let sent = session(&[
        initialize(),
        request(2, "textDocument/formatting", json!({})),
        notification("$/setTrace", json!({ "value": "verbose" })),
    ]);
    assert_eq!(reply_to(&sent, 2)["error"]["code"], json!(METHOD_NOT_FOUND));
}

#[test]
fn shutdown_then_exit_is_a_clean_session() {
    let mut input = Vec::new();
    for message in [
        initialize(),
        request(2, "shutdown", Value::Null),
        notification("exit", Value::Null),
    ] {
        write_message(&mut input, &message).unwrap();
    }
    let mut output = Vec::new();
    let mut server = Server::new(&mut output);
    assert_eq!(
        server.serve(&mut io::BufReader::new(&input[..])).unwrap(),
        0
    );
}

#[test]
fn stream_ending_without_shutdown_reports_a_failure_code() {
    let mut input = Vec::new();
    write_message(&mut input, &initialize()).unwrap();
    let mut output = Vec::new();
    let mut server = Server::new(&mut output);
    assert_eq!(
        server.serve(&mut io::BufReader::new(&input[..])).unwrap(),
        1
    );
}

#[test]
fn a_malformed_message_does_not_end_the_session() {
    let mut input = Vec::new();
    write_message(&mut input, &initialize()).unwrap();
    input.extend_from_slice(b"Content-Length: 3\r\n\r\n{ ,");
    write_message(&mut input, &request(3, "textDocument/hover", json!({}))).unwrap();

    let mut output = Vec::new();
    let mut server = Server::new(&mut output);
    server.serve(&mut io::BufReader::new(&input[..])).unwrap();

    let mut reader = io::BufReader::new(&output[..]);
    let mut sent = Vec::new();
    while let Incoming::Message(message) = read_message(&mut reader).unwrap() {
        sent.push(message);
    }
    assert!(sent
        .iter()
        .any(|m| m["error"]["code"] == json!(PARSE_ERROR)));
    // The request after the damaged frame was still served.
    assert!(sent.iter().any(|m| m["id"] == json!(3)));
}

// ---- diagnostics -------------------------------------------------------

#[test]
fn opening_a_buffer_publishes_diagnostics() {
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- ansible.builtin.ping:\n"),
    ]);
    let diagnostics = diagnostics_for(&sent, URI);
    assert!(rules_in(&diagnostics).contains(&"name[missing]".to_string()));
    assert_eq!(diagnostics[0]["source"], json!("alint"));
}

/// `keyword` has no ansible-lint counterpart, so the command line keeps
/// it off to stay diffable. An editor is not being diffed against
/// anything, so it gets the check.
#[test]
fn the_editor_runs_the_opt_in_keyword_check() {
    let sent = session(&[
        initialize(),
        did_open(
            URI,
            "---\n- name: Ping the host\n  ansible.builtin.ping:\n  become: absolutely\n",
        ),
    ]);
    assert!(rules_in(&diagnostics_for(&sent, URI)).contains(&"keyword[type]".to_string()));
}

#[test]
fn the_buffer_path_decides_which_rules_apply() {
    // The same text under a vars path is not a tasks file, so the task
    // rules must not fire. This is the check that proves URI-to-relative
    // path translation feeds `classify` correctly.
    let vars_uri = "file:///work/group_vars/all.yml";
    let sent = session(&[
        request(
            1,
            "initialize",
            json!({ "rootUri": "file:///work", "capabilities": {} }),
        ),
        did_open(URI, "---\n- ansible.builtin.ping:\n"),
        did_open(vars_uri, "---\nhttp_port: 80\n"),
    ]);
    assert!(rules_in(&diagnostics_for(&sent, URI)).contains(&"name[missing]".to_string()));
    assert!(diagnostics_for(&sent, vars_uri).is_empty());
}

#[test]
fn editing_republishes_and_a_clean_buffer_clears_the_gutter() {
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- ansible.builtin.ping:\n"),
        notification(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": URI, "version": 2 },
                "contentChanges": [{ "text": "---\n- name: Ping the host\n  ansible.builtin.ping:\n" }],
            }),
        ),
    ]);
    assert!(diagnostics_for(&sent, URI).is_empty());
}

#[test]
fn closing_a_buffer_clears_its_diagnostics() {
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- ansible.builtin.ping:\n"),
        notification(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": URI } }),
        ),
    ]);
    assert!(diagnostics_for(&sent, URI).is_empty());
}

#[test]
fn a_parse_error_is_reported_where_the_parser_failed() {
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- name: T\n  foo: [unclosed\n  bar: {\n"),
    ]);
    let diagnostics = diagnostics_for(&sent, URI);
    let failure = diagnostics
        .iter()
        .find(|d| d["code"] == json!("load-failure[yaml]"))
        .expect("expected a load-failure diagnostic");
    // Not pinned to line 0: mid-edit buffers are invalid constantly, and
    // an editor that always squiggles line 1 is useless.
    assert!(
        failure["range"]["start"]["line"].as_u64().unwrap() > 0,
        "load-failure should point at the failure, got {failure}"
    );
}

#[test]
fn diagnostics_never_span_more_than_their_own_line() {
    let sent = session(&[
        initialize(),
        did_open(
            URI,
            "---\n- ansible.builtin.command: echo hi\n  changed_when: false\n",
        ),
    ]);
    for diagnostic in diagnostics_for(&sent, URI) {
        assert_eq!(
            diagnostic["range"]["start"]["line"], diagnostic["range"]["end"]["line"],
            "range crossed lines: {diagnostic}"
        );
    }
}

#[test]
fn columns_account_for_multi_unit_characters() {
    // The emoji is one char but two UTF-16 units, so the trailing-space
    // finding after it must be reported at char column + 1.
    let text = "---\n- name: Deploy 🎉  \n  ansible.builtin.ping:\n";
    let sent = session(&[initialize(), did_open(URI, text)]);
    let diagnostics = diagnostics_for(&sent, URI);
    let trailing = diagnostics
        .iter()
        .find(|d| d["code"] == json!("yaml[trailing-spaces]"))
        .expect("expected a trailing-spaces finding");
    let line: &str = "- name: Deploy 🎉  ";
    let chars_before_spaces = line.trim_end().chars().count() as u64;
    let utf16_before_spaces = line.trim_end().encode_utf16().count() as u64;
    assert_ne!(
        chars_before_spaces, utf16_before_spaces,
        "test needs a multi-unit char"
    );
    assert_eq!(
        trailing["range"]["start"]["character"].as_u64().unwrap(),
        utf16_before_spaces
    );
}

#[test]
fn a_client_negotiating_utf8_gets_byte_columns() {
    let text = "---\n- name: Deploy 🎉  \n  ansible.builtin.ping:\n";
    let sent = session(&[
        request(
            1,
            "initialize",
            json!({ "capabilities": { "general": { "positionEncodings": ["utf-8", "utf-16"] } } }),
        ),
        did_open(URI, text),
    ]);
    assert_eq!(
        reply_to(&sent, 1)["result"]["capabilities"]["positionEncoding"],
        json!("utf-8")
    );
    let diagnostics = diagnostics_for(&sent, URI);
    let trailing = diagnostics
        .iter()
        .find(|d| d["code"] == json!("yaml[trailing-spaces]"))
        .expect("expected a trailing-spaces finding");
    let expected = "- name: Deploy 🎉".len() as u64;
    assert_eq!(
        trailing["range"]["start"]["character"].as_u64().unwrap(),
        expected
    );
}

// ---- code actions ------------------------------------------------------

fn code_action(uri: &str, line: u32) -> Value {
    request(
        9,
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": line, "character": 0 },
                "end": { "line": line, "character": 0 },
            },
            "context": { "diagnostics": [] },
        }),
    )
}

fn actions_of(sent: &[Value]) -> Vec<Value> {
    reply_to(sent, 9)["result"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn edit_of(action: &Value, uri: &str) -> (Value, String) {
    let edit = &action["edit"]["changes"][uri][0];
    (
        edit["range"].clone(),
        edit["newText"].as_str().unwrap().to_string(),
    )
}

/// Apply an action's edit to `text` so the result can be asserted on
/// directly — the only way to be sure a quick fix produces valid YAML.
/// Ranges may span lines: removing surplus blank lines does.
fn apply(text: &str, action: &Value, uri: &str) -> String {
    let (range, new_text) = edit_of(action, uri);
    let position = |end: &str| {
        (
            range[end]["line"].as_u64().unwrap() as usize,
            range[end]["character"].as_u64().unwrap() as usize,
        )
    };
    let (start_line, start_col) = position("start");
    let (end_line, end_col) = position("end");
    let lines: Vec<&str> = text.split('\n').collect();
    let head: String = lines[start_line].chars().take(start_col).collect();
    let tail: String = lines[end_line].chars().skip(end_col).collect();

    let mut out: Vec<String> = lines[..start_line].iter().map(|l| l.to_string()).collect();
    out.push(format!("{head}{new_text}{tail}"));
    out.extend(lines[end_line + 1..].iter().map(|l| l.to_string()));
    out.join("\n")
}

#[test]
fn quick_fixes_suppress_a_rule_and_the_result_is_clean() {
    let text = "---\n- ansible.builtin.ping:\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 1)]);
    let actions = actions_of(&sent);

    let specific = actions
        .iter()
        .find(|a| a["title"] == json!("Suppress name[missing] on this line"))
        .expect("expected a rule-specific suppression");
    assert_eq!(specific["kind"], json!("quickfix"));

    let fixed = apply(text, specific, URI);
    assert_eq!(
        fixed,
        "---\n- ansible.builtin.ping:  # noqa: name[missing]\n"
    );

    // The real proof: re-linting the edited buffer no longer reports it.
    let after = session(&[initialize(), did_open(URI, &fixed)]);
    assert!(!rules_in(&diagnostics_for(&after, URI)).contains(&"name[missing]".to_string()));
}

#[test]
fn a_repair_spanning_lines_survives_the_round_trip() {
    // Removing surplus blank lines is the first fix whose range covers
    // more than one line. The server used to drop any such edit rather
    // than approximate it, so this is the case that proves the
    // verification path actually handles them.
    let text = "---\n- name: Ping\n  ansible.builtin.ping:\n\n\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 4)]);
    let actions = actions_of(&sent);

    let repair = actions
        .iter()
        .find(|a| a["title"] == json!("Remove the extra blank lines"))
        .unwrap_or_else(|| panic!("expected the blank-line repair, got {actions:?}"));
    let range = &repair["edit"]["changes"][URI][0]["range"];
    assert_ne!(
        range["start"]["line"], range["end"]["line"],
        "this fix is only interesting because it spans lines"
    );

    let fixed = apply(text, repair, URI);
    assert_eq!(fixed, "---\n- name: Ping\n  ansible.builtin.ping:\n");
    // ...and byte-identical to what `--fix` would have written.
    let cli = crate::fix::fix_source(
        &rel_for(URI),
        text,
        &Config::default(),
        crate::rules::REGISTRY,
    )
    .expect("--fix should also rewrite this");
    assert_eq!(cli.content, fixed);
}

#[test]
fn a_blank_line_gets_a_repair_but_no_suppression() {
    // `# noqa` on a blank line makes it non-blank, which changes what
    // the finding measured — the squiggle would move rather than go
    // away. Only the real repair is worth offering.
    let text = "---\n- name: Ping\n  ansible.builtin.ping:\n\n\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 4)]);
    let titles: Vec<String> = actions_of(&sent)
        .iter()
        .map(|a| a["title"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(titles, vec!["Remove the extra blank lines"], "{titles:?}");
}

#[test]
fn a_rules_own_repair_is_offered_before_suppressing_it() {
    let text = "---\n- name: Install\n  apt:\n    name: nginx\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 2)]);
    let actions = actions_of(&sent);

    // Fixing beats silencing, so the repair must come first in the menu.
    assert_eq!(
        actions[0]["title"],
        json!("Use `ansible.builtin.apt`"),
        "expected the repair first, got {actions:?}"
    );

    let fixed = apply(text, &actions[0], URI);
    assert_eq!(
        fixed,
        "---\n- name: Install\n  ansible.builtin.apt:\n    name: nginx\n"
    );
    // ...and it is byte-identical to what `--fix` would have written.
    let cli = crate::fix::fix_source(
        &crate::lsp::server::tests::rel_for(URI),
        text,
        &Config::default(),
        REGISTRY,
    )
    .expect("the CLI should fix this too");
    assert_eq!(fixed, cli.content);

    // Suppression is still offered, just after the real repair.
    assert!(actions
        .iter()
        .any(|a| a["title"] == json!("Suppress fqcn[action-core] on this line")));
}

/// The workspace-relative path the server derives for `uri`, so a test can
/// call the CLI fixer with exactly the same input the server used.
fn rel_for(uri: &str) -> String {
    Server::new(Vec::new()).rel_path(uri)
}

#[test]
fn a_repair_is_withheld_when_it_cannot_be_verified() {
    // `key_span` points at the `action` keyword here, not the module, so
    // the rule declines to attach a fix; only suppression is offered.
    let text = "---\n- name: T\n  action:\n    module: copy\n    dest: /b\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 2)]);
    assert!(
        actions_of(&sent).iter().all(|a| a["title"]
            .as_str()
            .is_some_and(|t| t.starts_with("Suppress"))),
        "a rewrite was offered for the action form"
    );
}

#[test]
fn a_blanket_suppression_is_offered_and_silences_the_line() {
    let text = "---\n- ansible.builtin.ping:\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 1)]);
    let blanket = actions_of(&sent)
        .into_iter()
        .find(|a| a["title"] == json!("Suppress all alint findings on this line"))
        .expect("expected a blanket suppression");
    let fixed = apply(text, &blanket, URI);
    assert_eq!(fixed, "---\n- ansible.builtin.ping:  # noqa\n");

    let after = session(&[initialize(), did_open(URI, &fixed)]);
    assert!(diagnostics_for(&after, URI)
        .iter()
        .all(|d| d["range"]["start"]["line"] != json!(1)));
}

#[test]
fn suppressing_a_second_rule_extends_the_existing_directive() {
    // This line trips both `no-changed-when` (already suppressed) and
    // `name[missing]` (not yet), so the fix must append rather than
    // overwrite the directive that is already there.
    let text = "---\n- ansible.builtin.command: echo hi  # noqa: no-changed-when\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 1)]);
    let action = actions_of(&sent)
        .into_iter()
        .find(|a| a["title"] == json!("Suppress name[missing] on this line"))
        .expect("expected a suppression for the rule that is not yet listed");

    let fixed = apply(text, &action, URI);
    assert_eq!(
        fixed,
        "---\n- ansible.builtin.command: echo hi  # noqa: no-changed-when,name[missing]\n"
    );

    // Both rules are genuinely silenced afterwards.
    let after = session(&[initialize(), did_open(URI, &fixed)]);
    let rules = rules_in(&diagnostics_for(&after, URI));
    assert!(!rules.contains(&"name[missing]".to_string()));
    assert!(!rules.contains(&"no-changed-when".to_string()));
}

#[test]
fn a_rule_already_suppressed_is_not_offered_again() {
    let text = "---\n- ansible.builtin.ping:  # noqa: name[missing]\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 1)]);
    assert!(actions_of(&sent)
        .iter()
        .all(|a| a["title"] != json!("Suppress name[missing] on this line")));
}

#[test]
fn a_blanket_directive_leaves_nothing_to_offer() {
    let text = "---\n- ansible.builtin.ping:  # noqa\n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 1)]);
    assert!(actions_of(&sent).is_empty());
}

#[test]
fn suppression_absorbs_trailing_whitespace_rather_than_adding_to_it() {
    let text = "---\n- ansible.builtin.ping:   \n";
    let sent = session(&[initialize(), did_open(URI, text), code_action(URI, 1)]);
    let action = actions_of(&sent)
        .into_iter()
        .find(|a| a["title"] == json!("Suppress name[missing] on this line"))
        .unwrap();
    let fixed = apply(text, &action, URI);
    assert_eq!(
        fixed,
        "---\n- ansible.builtin.ping:  # noqa: name[missing]\n"
    );
    // ...and the fix therefore does not introduce a new finding.
    let after = session(&[initialize(), did_open(URI, &fixed)]);
    assert!(!rules_in(&diagnostics_for(&after, URI)).contains(&"yaml[trailing-spaces]".to_string()));
}

#[test]
fn parse_failures_get_no_suppression_offer() {
    // `load-failure` bypasses noqa filtering entirely, so offering to
    // suppress it would be a fix that provably does nothing.
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- foo: [unclosed\n  bar: {\n"),
        code_action(URI, 1),
    ]);
    assert!(actions_of(&sent).is_empty());
}

#[test]
fn a_client_asking_only_for_refactors_gets_nothing() {
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- ansible.builtin.ping:\n"),
        request(
            9,
            "textDocument/codeAction",
            json!({
                "textDocument": { "uri": URI },
                "range": {
                    "start": { "line": 1, "character": 0 },
                    "end": { "line": 1, "character": 0 },
                },
                "context": { "diagnostics": [], "only": ["refactor"] },
            }),
        ),
    ]);
    assert!(actions_of(&sent).is_empty());
}

// ---- hover -------------------------------------------------------------

fn hover(uri: &str, line: u32, character: u32) -> Value {
    request(
        7,
        "textDocument/hover",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
        }),
    )
}

fn hover_text(sent: &[Value]) -> Option<String> {
    let result = &reply_to(sent, 7)["result"];
    result["contents"]["value"].as_str().map(str::to_string)
}

#[test]
fn hovering_a_finding_explains_its_rule() {
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- ansible.builtin.ping:\n"),
        hover(URI, 1, 3),
    ]);
    let text = hover_text(&sent).expect("expected hover content");
    assert!(text.contains("name[missing]"), "got: {text}");
    assert!(text.contains("profile"), "got: {text}");
}

#[test]
fn hovering_a_noqa_rule_id_explains_it() {
    let sent = session(&[
        initialize(),
        did_open(
            URI,
            "---\n- name: T\n  ansible.builtin.ping:  # noqa: fqcn\n",
        ),
        hover(URI, 2, 33),
    ]);
    let text = hover_text(&sent).expect("expected hover content");
    assert!(
        text.contains("fully qualified collection names"),
        "got: {text}"
    );
}

#[test]
fn hovering_an_ordinary_yaml_key_offers_nothing() {
    // `name` is a rule id *and* a task keyword. Explaining the rule when
    // someone hovers the key would be actively misleading.
    let sent = session(&[
        initialize(),
        did_open(URI, "---\n- name: Ping the host\n  ansible.builtin.ping:\n"),
        hover(URI, 1, 3),
    ]);
    assert_eq!(reply_to(&sent, 7)["result"], Value::Null);
}

#[test]
fn hovering_a_rule_id_in_a_config_file_explains_it() {
    let config_uri = "file:///work/.ansible-lint";
    let sent = session(&[
        request(
            1,
            "initialize",
            json!({ "rootUri": "file:///work", "capabilities": {} }),
        ),
        did_open(config_uri, "skip_list:\n  - no-changed-when\n"),
        hover(config_uri, 1, 6),
    ]);
    let text = hover_text(&sent).expect("expected hover content");
    assert!(text.contains("no-changed-when"), "got: {text}");
    assert!(text.contains("profile"), "got: {text}");
}

// ---- document symbols --------------------------------------------------

fn document_symbol(uri: &str) -> Value {
    request(
        5,
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": uri } }),
    )
}

const PLAYBOOK: &str = "\
---
- name: Provision web servers
  hosts: web
  tasks:
    - name: Install nginx
      ansible.builtin.apt:
        name: nginx
  handlers:
    - name: Restart nginx
      ansible.builtin.service:
        name: nginx
        state: restarted
";

#[test]
fn document_symbols_outline_plays_and_their_tasks() {
    let uri = "file:///work/site.yml";
    let sent = session(&[initialize(), did_open(uri, PLAYBOOK), document_symbol(uri)]);
    let symbols = reply_to(&sent, 5)["result"].as_array().unwrap().clone();
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0]["name"], json!("Provision web servers"));
    let children = symbols[0]["children"].as_array().unwrap();
    assert_eq!(children[0]["name"], json!("Install nginx"));
    assert_eq!(children[1]["name"], json!("Restart nginx"));
}

#[test]
fn a_client_without_hierarchical_support_gets_a_flat_list() {
    let uri = "file:///work/site.yml";
    let sent = session(&[
        request(1, "initialize", json!({ "capabilities": {} })),
        did_open(uri, PLAYBOOK),
        document_symbol(uri),
    ]);
    let symbols = reply_to(&sent, 5)["result"].as_array().unwrap().clone();
    assert_eq!(symbols.len(), 3);
    assert!(symbols.iter().all(|s| s["location"]["uri"] == json!(uri)));
    assert_eq!(symbols[1]["containerName"], json!("Provision web servers"));
}

#[test]
fn symbol_ranges_stay_inside_the_document() {
    let uri = "file:///work/site.yml";
    let sent = session(&[initialize(), did_open(uri, PLAYBOOK), document_symbol(uri)]);
    let symbols = reply_to(&sent, 5)["result"].as_array().unwrap().clone();
    let line_count = PLAYBOOK.split('\n').count() as u64;
    fn check(symbols: &[Value], line_count: u64) {
        for symbol in symbols {
            let end = symbol["range"]["end"]["line"].as_u64().unwrap();
            assert!(end < line_count, "range past end of file: {symbol}");
            if let Some(children) = symbol["children"].as_array() {
                check(children, line_count);
            }
        }
    }
    check(&symbols, line_count);
}

#[test]
fn an_unparseable_buffer_has_no_outline_but_still_answers() {
    let uri = "file:///work/site.yml";
    let sent = session(&[
        initialize(),
        did_open(uri, "- foo: [unclosed\n  bar: {\n"),
        document_symbol(uri),
    ]);
    assert_eq!(reply_to(&sent, 5)["result"], json!([]));
}

// ---- unit-level helpers ------------------------------------------------

#[test]
fn uris_decode_to_paths() {
    assert_eq!(
        uri_to_path("file:///work/roles/web/tasks/main.yml"),
        Some(PathBuf::from("/work/roles/web/tasks/main.yml"))
    );
    assert_eq!(
        uri_to_path("file:///work/my%20roles/a.yml"),
        Some(PathBuf::from("/work/my roles/a.yml"))
    );
    // An authority component is skipped, not treated as a path segment.
    assert_eq!(
        uri_to_path("file://localhost/work/a.yml"),
        Some(PathBuf::from("/work/a.yml"))
    );
    // Percent-encoded UTF-8 survives the round trip.
    assert_eq!(
        uri_to_path("file:///work/caf%C3%A9.yml"),
        Some(PathBuf::from("/work/café.yml"))
    );
    assert_eq!(uri_to_path("untitled:Untitled-1"), None);
    assert_eq!(uri_to_path("file:///work/%zz.yml"), None);
}

#[test]
fn relative_paths_are_taken_from_the_workspace_root() {
    let mut server = Server::new(Vec::new());
    server.root = Some(PathBuf::from("/work"));
    assert_eq!(
        server.rel_path("file:///work/roles/web/tasks/main.yml"),
        "roles/web/tasks/main.yml"
    );
    // A file outside the workspace keeps its absolute path, which still
    // classifies correctly because `classify` reads path components.
    assert_eq!(
        server.rel_path("file:///elsewhere/roles/web/tasks/main.yml"),
        "/elsewhere/roles/web/tasks/main.yml"
    );
}

#[test]
fn token_end_covers_words_and_falls_back_to_the_line() {
    // Dots are part of the token, so an FQCN highlights as one unit.
    assert_eq!(token_end("  ansible.builtin.ping:", 2), 22);
    // Not on a token: highlight through the end of the line.
    assert_eq!(token_end("- name: T   ", 9), 12);
    assert_eq!(token_end("", 0), 0);
    assert_eq!(token_end("abc", 99), 3);
}

#[test]
fn rule_docs_resolve_both_full_and_base_ids() {
    assert!(rule_doc("name[missing]").is_some());
    assert!(rule_doc("name").is_some());
    assert!(rule_doc("no-such-rule").is_none());
}

#[test]
fn config_file_names_are_recognized() {
    assert!(is_config_path("/work/.ansible-lint"));
    assert!(is_config_path(".config/ansible-lint.yml"));
    assert!(affects_config("/work/.yamllint"));
    assert!(!affects_config("roles/web/tasks/main.yml"));
}

#[test]
fn encoding_negotiation_prefers_the_cheapest_offered() {
    let utf16_only = json!({ "capabilities": {} });
    assert_eq!(negotiate_encoding(&utf16_only), PositionEncoding::Utf16);

    let offers =
        |list: Value| json!({ "capabilities": { "general": { "positionEncodings": list } } });
    assert_eq!(
        negotiate_encoding(&offers(json!(["utf-16"]))),
        PositionEncoding::Utf16
    );
    assert_eq!(
        negotiate_encoding(&offers(json!(["utf-16", "utf-8"]))),
        PositionEncoding::Utf8
    );
    assert_eq!(
        negotiate_encoding(&offers(json!(["utf-16", "utf-8", "utf-32"]))),
        PositionEncoding::Utf32
    );
}
