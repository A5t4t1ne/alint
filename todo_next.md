# What's next

Ordered by leverage, not by size. Each item says what it costs and why it
matters, so the list can be re-prioritized without re-deriving the
reasoning. Anything already shipped is recorded at the bottom.

---

## Tier 1 — keep the knowledge copied from upstream fresh

### Scheduled check against the newest ansible-core
Two things in the source are copies of upstream facts, and nothing
notices when upstream moves on:

- `src/ansible/keyword_types.rs`, generated from ansible-core 2.21.2. The
  CI drift check regenerates it with *that* version, so it catches hand
  edits and generator changes, not a newer ansible-core adding or
  retyping keywords.
- `SUPPORTED_ANSIBLE` in `src/rules/meta.rs`, which names ansible-core
  branches literally, as upstream does (it currently stops at 2.19).
  When a branch leaves support, `meta-runtime` starts recommending
  versions nobody should target. `supported_ansible_also` lets a project
  work around it, but the list itself still needs updating.

Fix both with one scheduled workflow (weekly is plenty): install the
newest ansible-core and ansible-lint, regenerate the keyword table,
compare `SUPPORTED_ANSIBLE` with upstream's, and fail with a readable
diff. ansible-core 2.22+ needs Python 3.13; `actions/setup-python`
provides it. It should be a separate workflow from `ci` (`schedule:`
plus `workflow_dispatch:`):
a new upstream release is a reason to update, not a broken commit.

Keep the generator's `rustfmt --edition 2021` step if it is ever
rewritten: without it, `cargo fmt` would reformat the generated file and
the drift check would fail against a file nobody edited.

### Before the first public release
- The macOS release binaries are cross-built on Linux. CI tests on
  macOS, but run one of the built binaries on a Mac before announcing a
  release.
- `Cargo.toml` has no `repository` or `authors`; crates.io wants
  `repository` for the sidebar link.
- `scripts/bench.sh` is run by hand only. Nothing fails when a rule
  goes quadratic; a coarse time budget in CI would catch that, though
  shared runners make tight limits flaky.

---

## Tier 2 — adoption first, then editor ergonomics

### `.pre-commit-hooks.yaml`
ansible-lint users overwhelmingly drive it through pre-commit. A hook
definition is a dozen lines and is the most likely way anyone else
adopts this. Now that release binaries exist, a `language: system` hook
or a cargo-installed one are both viable.

### stdin support (`alint -`)
Needed for editor pipelines, `pre-commit`, and quick one-off checks.
`lint_source` already takes a buffer, so this is CLI plumbing plus a
decision about what path to report (`--stdin-filename`, since file kind
is derived from the path).

### `source.fixAll` + `textDocument/formatting`
`fix.rs` already produces verified edits and the LSP already offers them
per-finding. Advertising the `source.fixAll` code-action kind and a
formatting provider would give "fix all alint issues on save" in every
editor, which is the single biggest ergonomic win available. Perhaps a
day, almost entirely plumbing.

### `--show-source` context in pretty output
Currently a finding is one `line:col` line. Printing the offending source
line with a caret under the span (ruff/rustc style) makes findings
readable without jumping to the file. The spans are already exact enough
to render this.

### LSP: register the config-file watcher
`src/lsp/server.rs` already reloads the config and re-lints on
`workspace/didChangeWatchedFiles`, but never asks for it: most clients
(VS Code included) only send that notification for globs the server
registers through `client/registerCapability`. Until it does, config
reloads in practice only when `.ansible-lint` is saved inside the editor,
and a `git checkout` or a `sed` goes unnoticed. What is left is sending
the registration after `initialized` (when the client advertises
`dynamicRegistration`) and tracking the outgoing request id.

### Completion gaps
`src/lsp/completion.rs` covers task keywords, module names, arguments,
`notify:` and `# noqa:` ids. Deliberately deferred as lower value:
- `when:`/Jinja → variables from `register:` and `vars:` earlier in the
  document. Needs a scope model (which variables are in scope at this
  point) that none of the other contexts required.
- `include_role:`/`import_role:` → role names from the workspace, which
  means walking `roles/` and caching it.
- Rule ids inside `.ansible-lint` itself (hover already does this; the
  completion context detector does not yet special-case config files).

---

## Tier 3 — coverage and correctness

### More autofixes
Each blocked on something specific rather than on effort:

- `jinja[spacing]` and `yaml[octal-values]`/`risky-octal` — both need the
  scalar's **source** text, not its parsed value. Jinja is almost always
  quoted (`msg: '{{x}}'`), so the value is not what is in the file, and
  the loader's octal warnings carry no original token. Fixing either
  means teaching the loader to record a scalar's source extent, which is
  worth doing once for both.
- `key-order[task]` — moving `name:` to the front is a structural rewrite
  that must carry comments and blank lines with it. Real work.
- `no-free-form` — converting `command: foo=bar baz` to an `args:` dict
  changes shape, not just tokens.
- `deprecated-local-action` — `local_action:` → `delegate_to: localhost`
  plus reshaping the module call. Structural.
- `literal-compare` — `when: x == true` → `when: x` is tempting but
  changes semantics for non-boolean values. Probably should stay manual.

### `args` rule extensions
The spec table already carries more than the rule consumes:

- `required_together` / `mutually_exclusive` / `required_one_of` are not
  modelled at all; they are a common source of real runtime failures.
- Deprecated parameters — ansible-doc exposes deprecation metadata; an
  `args[deprecated]` variant would be nearly free.
- `elements:` on list parameters (element type is currently ignored).
- `suboptions` (exactly one builtin parameter has them today).
- Optional `ansible-doc` enrichment for third-party collections, strictly
  opt-in and LSP-only, so the CLI keeps its no-Python guarantee.

### Config coverage
Supported today: `profile`, `exclude_paths`, `skip_list`, `warn_list`,
`enable_list`, `supported_ansible_also`, `mock_modules`, `mock_roles`,
`loop_var_prefix`, `max_tasks`, `max_block_depth`, and `.yamllint` read
the way yamllint reads it (`extends:` included). Missing:

- `var_naming_pattern` — `src/rules/vars.rs` hardcodes
  `^[a-z_][a-z0-9_]*$` as *both* a display string (`PATTERN_DESC`) and a
  hand-written `is_valid_var_name`. Teams with a house style currently
  cannot use `var-naming` at all. The earlier blocker (no regex engine)
  is gone: `src/rules/schema/regex.rs` is a small engine with Python
  `re.search` semantics, and `loop_var_prefix` already uses it. Same
  pattern here: compile once from config, fall back to the hand-written
  check when the key is absent, report a pattern the engine cannot read
  rather than guessing.
- `kinds` for projects that lean on it.

### Rules not yet implemented
Of the upstream findings measured on the sample projects in 2026-10,
only `jinja[invalid]` is still without a rule (it exists in `noqa.rs`
as an alias target only). `syntax-check[*]` is covered as far as it can
be without running Ansible (`src/rules/syntax_check.rs`). Re-measure
against the current ansible-lint before picking the next batch.

### `schema` without ansible-lint installed
`schema` reads ansible-lint's JSON schemas from where it is installed,
so a machine with alint alone validates nothing. Bundling the schemas
(about 330 KB, `include_str!`) would fix that, but their licensing needs
settling first: the files' README says MIT (they came from
ansible-community/schemas), the ansible-lint package that ships them is
GPL-3.0-or-later, and alint is MIT. The rulebook and navigator schemas
come from other repositories again.

Also open: a play's `collections:` keyword and the collection a role or
test target lives in are not used for resolving short module names
(neither does upstream; in a collection's own test targets that makes
`group:` read as the builtin); files git tracks despite `.gitignore`.

---

## Tier 4 — robustness

### Fuzzing
Two components parse untrusted input: the YAML loader and the LSP codec.
"Reliability first" and "hostile input must never panic or OOM" are the
project's stated top priority, and both currently rest on hand-written
tests. `cargo-fuzz` targets for `parse_str` and `read_message` would test
that claim properly. The loader's node budget and depth cap are exactly
the kind of invariant a fuzzer checks better than a person.

### Commit the ansible-doc corpus as a fixture
The 71 `EXAMPLES` blocks used to validate `args` and `--fix` were
generated ad hoc and thrown away. Vendoring a snapshot turns the strongest
regression signal in the project into something CI can run on every
commit — it is what proved autofix touched nothing it should not.

### More output formats
GitHub Actions annotations (`::error file=…,line=…::`) is the obvious
one: it makes findings show up inline on pull requests, and it is ~20
lines. `codeclimate` and `junit` follow if anyone asks.

---

## Tier 5 — distribution

Nothing here is interesting, but all of it is between the project and
anyone actually using it: publishing to crates.io, shell completions (clap generates them), a man
page, `CHANGELOG.md`, and `CONTRIBUTING.md` describing the "one file in
`src/rules/`, one `REGISTRY` line, tests via `testutil`" loop.

---

## Known exposures worth remembering

- **`short_module` aliasing.** Generic prefix stripping is guarded so a
  foreign module is never aliased onto a builtin's name, but the 8
  distinctive non-builtin names rule tables key on (`pacman`, `archive`,
  `htpasswd`, …) would misfire if some collection shipped an unrelated
  module with one of those names. If that ever surfaces, the fix is a
  small deny-list, not reinstating the old mapping.
- **Generated table staleness.** `keyword_types.rs` is generated from
  ansible-core 2.21.2. The CI drift check keeps it consistent with that
  version, but it still decays silently as newer releases ship, until
  the scheduled check in Tier 1 exists. (`argspecs.rs` used to be
  generated too; module specs are now read from the installed
  ansible-core at lint time.)
- **Block-level keywords are unchecked.** `keyword[type]` sees tasks and
  plays, but `collect_tasks` flattens `block`/`rescue`/`always` without
  ever emitting the block mapping itself, so `no_log: asdf` on a block
  slips through. Fixing it means either emitting blocks as their own
  view or giving the rule a `check_block` hook.
- **`args` covers `ansible.builtin` only**, by design. Third-party
  modules produce no findings rather than guesses.

## Explicitly not doing

- **`syntax-check` via ansible-core.** Still the right call: it requires
  shelling out to Python, undoing the speed, memory and
  "no execution of untrusted content" properties the whole project
  exists for.
- **Loading collections at lint time** to extend `args`. The vendored
  table gets the common case without the dependency; runtime loading only
  works if collections happen to be vendored next to the repo, which most
  CI setups do not do.

---
---

# Shipped

## CI, release binaries, LICENSE, benchmark
- `.github/workflows/ci.yml` runs `scripts/ci.sh` on GitHub Actions in
  three jobs: fmt + clippy (`-D warnings`) + tests + toolchain version
  consistency, on Linux and macOS; the tests on `rust-version` (1.85, set by clap:
  the old 1.75 claim was never true); and a drift check that regenerates
  `keyword_types.rs` with the ansible-core its header names.
- `.github/workflows/release.yml` + `scripts/release.sh`: binaries for
  x86_64/aarch64 Linux (glibc 2.17) and macOS, built with
  cargo-zigbuild, attached to the GitHub release of a `v*` tag (created
  if missing) with the workflow's own token.
- `LICENSE`: MIT, `Copyright (c) 2026 A5t4t1ne`, matching the
  pseudonymous git identity the history uses. Copyright vests in the
  author whatever name the notice carries; enforcing it later means
  showing you are behind the handle, which the commit history and
  account ownership do.
- `scripts/bench.sh`: a synthetic repository (500 roles, ~25,500 tasks)
  timed under alint and, when installed, ansible-lint, with peak RSS
  measured on Linux and macOS. Hand-run, not wired into CI.

## Upstream rules batch
no-tabs, playbook-extension, avoid-implicit, meta-incorrect,
meta-video-links, complexity, loop-var-prefix, sanity, fqcn[deep],
event-query, the remaining yamllint token rules, and the opt-in rules
(no-same-owner, no-prompting, no-log-password, galaxy-version-incorrect,
jinja-template-extension, role-argument-spec), each compared with
ansible-lint 26.11, 25.12, 24.12 and 6.22.

## LSP completion
`src/lsp/completion.rs`: task keywords, fully qualified module names,
module arguments with types and choices, `notify:` handlers, and rule
ids after `# noqa:`.

## Collection metadata and role-prefix rules
Four gaps closed at once, all reported by running upstream ansible-lint
on a real project and finding alint silent:

- **`galaxy[*]`** (`src/rules/galaxy.rs`) — ten variants over a
  collection's `galaxy.yml`. Two of them (`no-changelog`, `no-runtime`)
  are statements about the *directory*, not the buffer, which is why
  `LintFile` gained a `Workspace`: an optional filesystem context that
  the CLI and the language server both supply, and that tests and
  buffer-only callers do not. Those two checks stay silent without one
  rather than reporting a missing file that may well exist —
  `lint_source` stays a pure buffer-in, findings-out function, which is
  what made the LSP cheap in the first place.
- **`meta-runtime[*]`** (`src/rules/meta.rs`) — `requires_ansible` must
  name a supported ansible-core branch and parse as a PEP 440 specifier.
  The specifier check is deliberately lenient: a false
  `[invalid-version]` on a file that installs fine is worse than missing
  an exotic one, and the mistakes that actually occur (a bare `2.15`,
  two clauses separated by a space) are all caught by requiring an
  operator followed by something version-shaped.
- **`var-naming[no-role-prefix]`** — the one rule here that is about
  collisions rather than syntax. Verified against upstream across the
  whole `ovirt.ovirt` collection: 654 findings, identical file-for-file
  and name-for-name, plus one extra in a `roles/*/examples/` playbook
  that ansible-lint does not lint at all.
- **`yaml[empty-lines]`** — yamllint's `max`/`max-start`/`max-end`,
  configurable through `.yamllint` like the other `yaml[*]` checks, and
  autofixable.

Two things fell out of this. The blank-line fix is the first repair
whose range spans lines, so the language server's `fix_edits` stopped
refusing multi-line edits and started verifying them against real bytes
instead of characters — which also means a CRLF buffer now drops an
inapplicable edit rather than being handed one. And `FileKind` gained
`Galaxy` and `MetaRuntime`, split out from `Meta` because
`meta/runtime.yml` describes a collection while `meta/main.yml`
describes a role.

Whole-corpus check against the installed community bundle (5,071 files):
no finding that existed before disappeared, and every new one came from
one of the four new checks.

## LSP server
`src/lsp/`, run with `alint --lsp`. Hand-rolled JSON-RPC over
`Content-Length` frames on the existing serde_json — zero new
dependencies, binary unchanged at 2.6 MB — single-threaded and
synchronous, because a lint takes tens of microseconds and that removes
stale-result races rather than managing them. Provides diagnostics,
quick fixes (rule repairs ranked above `# noqa` suppressions), rule-doc
hover and a plays/tasks/handlers outline. Full-text sync deliberately,
to avoid a class of incremental-edit divergence bugs.

Also improved `load-failure` to report where parsing actually failed
rather than always line 1 — mid-edit buffers are invalid constantly, and
an editor that always squiggles line 1 is useless.

## `args` rule with vendored argument specs
`src/rules/args.rs` + `src/ansible/argspecs.rs`, generated by
`tools/gen-argspecs.py` and committed. 71 modules, 818 parameters, no
Python at lint time. (Superseded since: the builtin specs are read from
the installed ansible-core at lint time by `src/ansible/collections.rs`,
and the generated table and its generator are gone.)

This reverses the earlier recommendation to shelve `args[module]` — but
the original objection was to extracting DOCUMENTATION from *installed
collections* at lint time, which is still not done. Scoping to
`ansible.builtin` and generating once made it a different, safer feature.

The checks are asymmetric because Ansible coerces far more freely than its
documented types suggest: `str`/`path`/`list`/`dict` are never
type-checked, `bool`/`int`/`float` only for genuinely uncoercible values,
and only string values are compared against `choices` (YAML resolves an
unquoted `yes` to a bool before the rule sees it, while the spec lists the
string `"yes"` — affects `apt.upgrade`, `uri.follow_redirects`,
`iptables.log_level`, `yum_repository.ip_resolve`). `set_fact`/`add_host`
are exempt from unknown-parameter checks; `args[missing]` stands down when
`args:`, `module_defaults` or a free-form string could supply a value.

## `--fix` / `--diff`
`src/fix.rs`. Repairs `fqcn[action-core]`, `yaml[trailing-spaces]`,
`yaml[new-line-at-end-of-file]` and `yaml[document-start]`. Five guards
stand between a rule's span arithmetic and a user's file: unparseable
files are never rewritten, every edit declares and verifies the text it
expects to replace, fixes are atomic, overlapping edits are refused, and
the result must still parse or it is discarded. Bounded fixpoint with a
re-lint between passes.

Whether a repair is safe turned out to be a property of the *finding*,
not the rule — `fqcn` can rewrite `apt:` but must decline on the
`action:` mapping form, where `key_span` points at the keyword and the
module name lives in the value. Rewriting there would have destroyed the
task. Hence `Ctx::report_fix` taking an `Option`.

## `short_module()` generalization
`KNOWN_COLLECTION_MODULES` is gone. Its 8 entries were exactly the
non-builtin short names the rule tables key on — a hand-approximation of
one rule, one collection at a time. That rule is now stated directly: a
third-party FQCN resolves to its last segment only when that segment is
not itself a builtin's name. `kewlfft.aur.pacman` now resolves where only
`community.general.pacman` did; `some.other.service` still does not. An
exhaustive test asserts no `BUILTIN_MODULES` entry is reachable from a
foreign FQCN.

## Earlier
`# noqa` inline suppression; multi-document linting (each document
classified and extracted independently); `.yamllint` discovery layered
on ansible-lint's own overlay defaults; `risky-octal` ported from
upstream's `OctalPermissionsRule`; `yaml[octal-values]` detected during
parsing with independently configurable implicit/explicit sub-checks.
