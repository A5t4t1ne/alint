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
4. Then LSP server — biggest differentiated value relative to effort, plays directly to the "fast" thesis.
5. --fix and Jinja/minijinja after that, once rule coverage and noqa are solid enough that autofix has something trustworthy to act on.
6. Explicitly shelve args[module] and syntax-check — bad effort-to-value ratio, and the latter actively contradicts the project's design goals.
