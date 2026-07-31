Bigger projects (multi-day to multi-week)

┌─────────────────────────┬───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐
│          Item           │                                                                                    Assessment                                                                                     │
├─────────────────────────┼───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│                         │ Architecture already supports it (lint_source is a buffer-in, violations-out function with no filesystem dependency) — this is "just" wiring tower-lsp's didOpen/didChange to     │
│ LSP server              │ that function and publishing diagnostics. 2–4 days for something useful. This is where Rust's speed actually changes the user experience qualitatively (on-keystroke linting is a │
│                         │  non-starter for Python ansible-lint), so I'd rank it high despite the size.                                                                                                      │
├─────────────────────────┼───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ Jinja parsing           │ Needed for real template validity checking (unbalanced braces, unknown filters) beyond the current spacing heuristic. Real dependency + integration work, 3–5 days for a first    │
│ (minijinja integration) │ useful version. Worth doing eventually, not urgent — the spacing rule already covers the most common complaint.                                                                   │
├─────────────────────────┼───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│                         │ Valuable and frequently requested, but risky: turning span-based findings into safe text rewrites without corrupting files needs surgical edits, idempotency tests, and probably  │
│ --fix autofix           │ a dry-run/diff mode before trusting it on someone's repo. Given "reliability first" is the explicit priority, I'd sequence this after rule coverage is broader and after          │
│                         │ noqa/multi-doc land — a buggy autofix is strictly worse than no autofix.                                                                                                          │
├─────────────────────────┼───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ args\[module] (module   │ I'd actually recommend not doing this one. It requires extracting DOCUMENTATION blocks from installed collections' Python source — hacky, and only works if the user has          │
│ arg-spec validation)    │ collections vendored alongside the repo, which most CI setups don't. High effort, narrow applicability.                                                                           │
├─────────────────────────┼───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ syntax-check via        │ I'd recommend explicitly not implementing this. It requires shelling out to Python/ansible-core, which is the exact dependency alint exists to eliminate — it would undo the      │
│ ansible-core            │ speed, memory, and "no execution of untrusted content" security properties that are the whole point of the rewrite.                                                               │
└─────────────────────────┴───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘


1. # noqa support first — it's the biggest real-world adoption blocker, medium effort.
2. Batch the seven quick-win rules right after — cheap, additive, meaningfully closes the coverage gap for almost no risk.
3. Multi-document linting alongside those (it's nearly free once you're touching that code).
4. ~~Then LSP server~~ — DONE. `src/lsp/`, run with `alint --lsp`. Hand-rolled JSON-RPC over
   `Content-Length` frames on the existing serde_json (zero new dependencies, binary unchanged
   at 2.6 MB), single-threaded and synchronous. Provides diagnostics, `# noqa` quick fixes,
   rule-doc hover and a plays/tasks/handlers outline. Completion was considered and deferred:
   task keywords, FQCN-first builtin modules, `notify:`/`when:` candidates and rule ids are all
   free from existing tables, but module *argument* completion would need an arg-spec table
   generated from ansible-core and vendored in — see the Roadmap in the README.
5. --fix and Jinja/minijinja after that, once rule coverage and `#noqa` are solid enough that `autofix` has something trustworthy to act on.
6. Explicitly shelve args\[module\] and syntax-check — bad effort-to-value ratio, and the latter actively contradicts the project's design goals.


Both previously-noted gaps are now closed:
- `.yamllint` is now discovered and parsed (`discover_yamllint`/`load_yamllint` in
  config.rs), layered on top of ansible-lint's own yamllint overlay defaults
  (document-start disabled, line-length 160, trailing-spaces/new-line-at-end-of-file
  enabled — see `YamllintConfig::default()`). `yaml[line-length]`, `yaml[trailing-spaces]`,
  `yaml[document-start]` and `yaml[new-line-at-end-of-file]` all honor it; key-duplicates
  and truthy stay always-on (loader-level), matching yamllint's own non-overridden
  defaults for those two.
- risky-octal is implemented (src/rules/permissions.rs, RiskyOctalRule), ported bit-for-bit
  from ansible-lint's `OctalPermissionsRule.is_invalid_permission`. Only checks the same
  module list upstream does (assemble, copy, file, ini_file, lineinfile, replace,
  synchronize, template, unarchive) and only fires on a bare/unquoted `mode:` — a quoted
  string mode is always exempt, matching upstream.
- yaml[octal-values] (yamllint's own rule — distinct from risky-octal above: it applies to
  *any* unquoted scalar in the file, not just `mode:` on specific modules, and fires on the
  literal digits regardless of whether they'd form a sane permission bit pattern) is now
  detected during parsing (src/yaml/loader.rs: `is_implicit_octal`/`is_explicit_octal`,
  ported from yamllint's own regexes) and independently configurable via
  `forbid_implicit_octal`/`forbid_explicit_octal` in YamllintConfig — both default `true`,
  matching ansible-lint's bundled `.yamllint` overlay (vanilla yamllint ships this rule
  disabled).

short_module() gap is partially addressed: `KNOWN_COLLECTION_MODULES` in
src/ansible/task.rs now resolves a short explicit list of third-party FQCNs
(community.general.htpasswd, .pacman, .archive, etc.) to their short names, but it's
still not a generic collection-prefix strip — an unlisted third-party module keeps its
full FQCN and won't match rule tables keyed on the bare name. Extending the list (or
making the strip generic) is still open if more collections come up.
