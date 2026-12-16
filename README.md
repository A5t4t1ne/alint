# alint

A fast, memory-frugal Ansible linter written in Rust — a from-scratch
reimplementation of the most useful parts of
[ansible-lint](https://github.com/ansible/ansible-lint), in the spirit of
what [ruff](https://github.com/astral-sh/ruff) did for Python linting.

```console
$ alint demo
demo/playbook.yml
  3:3      error    name[play]                All plays should be named
  8:7      error    fqcn[action-core]         Use `ansible.builtin.apt` instead of `apt`
  10:16    error    package-latest            Package installs should not use latest; ...
  ...

Failed: 26 error(s), 0 warning(s) in 3 file(s) scanned (300µs)
```

## Design priorities

1. **Reliability.** Malformed, hostile or giant input produces a
   diagnostic, never a panic or an OOM. The YAML loader enforces a node
   budget that defuses alias bombs ("billion laughs"); the runner caps
   file size, skips vault-encrypted files, and turns parse failures into
   `load-failure` findings instead of aborting the run.
2. **Speed.** One parse per file feeds every rule. Rules are stateless
   statics dispatched over a borrowed task/play view (zero-copy), files
   are linted in parallel with rayon, and there are no regex engines —
   every text check is a hand-rolled scan.
3. **Memory.** Nothing about a file outlives its lint. Each worker thread
   holds at most one file's content and parse tree at a time, so peak
   memory is `O(threads × largest file)` — independent of repository
   size. Linting ~25,000 tasks peaks at 25 MiB on one thread, 35 MiB on
   eight.

## Building and installing

Each tagged release on Codeberg carries prebuilt binaries, with a
`SHA256SUMS` file:

| Archive | Runs on |
|---|---|
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | any Linux with glibc 2.17 or newer: RHEL/CentOS 7+, Ubuntu 14.04+, Debian 8+ |
| `aarch64-apple-darwin` | macOS 11+ on Apple silicon |
| `x86_64-apple-darwin` | macOS 10.12+ on Intel |

All four come from one Linux build (`scripts/release.sh`, through
cargo-zigbuild), so they do not depend on what the build machine ran.
There is no musl build, for Alpine and similar: musl's allocator does
not scale across threads, so build from source there.

```sh
cargo build --release --locked                                     # from a checkout
cargo install --locked --git https://codeberg.org/A5t4t1ne/alint   # from anywhere
```

`--locked` builds with the dependency versions in `Cargo.lock`, the ones
the tests ran against. Without it cargo picks the newest compatible
version of every dependency at install time, so two installs a week apart
can be different programs.

`cargo install` puts `alint` in `~/.cargo/bin`, which is what the
[editor integration](#editor-integration-lsp) expects on `PATH`. Add
`--force` when reinstalling, since the version number alone will not tell
cargo that anything changed.

`rust-toolchain.toml` pins the exact Rust release the project builds
with and pulls in `rustfmt` and `clippy`, so every checkout, machine and
pipeline compiles with the same compiler and gets the same lints.
`.tool-versions` is the asdf equivalent and names the same version.

`rust-version` in `Cargo.toml` is a different claim: the oldest compiler
alint supports (1.85, set by clap). CI builds and tests on exactly that
release, so the claim stays true.

### Checks before pushing

`scripts/ci.sh` runs what CI runs, the same way on Linux and macOS:
`cargo fmt --check`, clippy with `-D warnings`, the tests, and a check that
the Rust version is named the same in every file that names it.
`scripts/ci.sh all` adds the tests on the oldest supported Rust and a
check that the generated `src/ansible/keyword_types.rs` is still what
its generator makes. CI (`.forgejo/workflows/ci.yml`, on Codeberg's
amd64 Linux runners) calls nothing else.

## Usage

```console
alint                        # lint the current directory
alint site.yml roles/        # lint specific paths
alint -P safety              # run only min+basic+moderate+safety rules
alint -x yaml,name[casing]   # skip rules or whole variants/tags
alint -w fqcn                # demote a rule to warning
alint -f pep8                # or json, sarif (for CI)
alint --extra                # also report what ansible-lint has no rule for
alint --ansible-lint-version 6.22   # find what ansible-lint 6.x would
alint --fix                  # repair what can be repaired mechanically
alint --diff                 # ...or just show what --fix would change
alint -L                     # list rules
```

Exit codes match ansible-lint: `0` clean, `2` violations, `1` internal
error.

A directory argument already contains everything under it, roles
included. A single playbook (or tasks file) does not, so alint follows
its references and lints what they point to as well: `alint site.yml`
also lints the roles `site.yml` uses, the files it includes, and what
*those* reference in turn — including from inside a role, so a role's
`import_tasks: ../../../shared/x.yml` reaches `shared/x.yml`.

By default this reaches exactly the files ansible-lint itself reaches,
which is narrower than what Ansible can run (each point checked against
ansible-lint):

- A playbook's `roles:`, `import_playbook`, and the includes
  (`include_tasks`/`import_tasks`), role imports
  (`include_role`/`import_role`) and blocks in its task lists.
- In a tasks file, includes and blocks — but not a top-level
  `include_role`, and not a block's `rescue:`/`always:`.
- A role's `tasks/`, `handlers/`, `meta/`, `vars/` and `defaults/`; its
  tasks files are followed further, its handlers are not.
- Not `vars_files`, `include_vars`, the `ansible.legacy.` spellings of
  the include actions, or `meta/main.yml` `dependencies:`.

A file reached this way is linted as the kind its reference implies: a
tasks file included from `shared/` gets the task rules even though
nothing in its path says "tasks", as it does upstream. Under `--extra`,
alint follows everything above that ansible-lint skips as well (except
`dependencies:`), and pulls in whole role directories.

A role is found the way Ansible resolves a bare name — `roles/<name>` in
the referencing file's own directory, then successive parent
directories — so this works whether `roles/` sits next to the playbook
or one level up next to a `playbooks/` directory. A fully qualified
role is followed when it names the collection being linted, per its
`galaxy.yml` (or `MANIFEST.json`, for an installed collection).
`exclude_paths` still applies to anything pulled in this way.

### Inline suppression

A trailing `# noqa` comment suppresses every finding on that line;
`# noqa: rule,rule2` (the colon is optional — `# noqa rule,rule2` works
too, matching upstream) suppresses only the named rules or tags (matched
the same way `skip_list` entries are — full id, base id, or `base[`
prefix):

```yaml
- name: Legacy step, do not touch
  ansible.builtin.command: /opt/legacy/run.sh  # noqa: command-instead-of-module
```

For a task-scoped finding, the directive does not have to sit on the
finding's own line — it reaches the whole enclosing task, the same way
ansible-lint's own does:

```yaml
- name: Install collection requirements  # noqa: no-changed-when
  ansible.builtin.command: ansible-galaxy collection install -r requirements.yml
```

A play's own findings answer to a directive on their line or on the
play's first line, not to one inside its tasks. A `# noqa` alone on a
line also covers the next non-empty line, which is how a comment above
a multi-line value silences it. Retired rule ids (`102`,
`fqcn-builtins`, ...) still mean the rule they were renamed to, with a
`warning[outdated-tag]` as upstream gives.

Detecting the directive itself is textual, the same tradeoff ansible-lint
itself makes — a `#` inside a quoted scalar is not distinguished from a
real comment, which in practice is never an issue since noqa is a
convention placed at the end of a real source line.

yamllint's own directives reach the `yaml[*]` findings too, since
ansible-lint runs yamllint and inherits them: `# yamllint disable` /
`enable` (optionally `rule:<id>` …), `# yamllint disable-line` (its own
line when it trails content, the next line when it stands alone), and
`# yamllint disable-file` on line 1. The syntax is yamllint's exact
pattern, so `#yamllint disable` (no space) is just a comment, as it is
there:

```yaml
# yamllint disable rule:comments
#commented_out_default: 1
```

A `.yamllint`'s `ignore:` (or `ignore-from-file:`) is honored the same
way: files it names get no `yaml[*]` findings, as yamllint skips them.
`truthy` is not reported for files directly in `.github/workflows/`,
whose `on:` keys YAML would read as booleans — ansible-lint makes the
same exception.

ansible-lint's own ids work in `# noqa`, `skip_list` and `warn_list` too
where alint splits one: `args[module]` covers `args[unknown]`,
`args[choice]`, `args[type]`, `args[missing]` and `args[mutex]`.

### Autofix

`--fix` repairs findings whose correction is mechanical and unambiguous;
`--diff` shows the same edits as a unified diff without writing anything,
so you can inspect them first (and use it as a CI gate — it exits `2`
when something would change).

| Rule | Repair |
|---|---|
| `fqcn` | `apt:` → `ansible.builtin.apt:`, `seboolean:` → `ansible.posix.seboolean:`, a redirected name → its canonical one |
| `yaml[trailing-spaces]` | delete the trailing whitespace |
| `yaml[new-line-at-end-of-file]` | append the missing newline |
| `yaml[document-start]` | insert `---` |
| `yaml[empty-lines]` | delete the surplus blank lines |
| `yaml[comments]` | `#note` → `# note`; spaces before an inline comment up to the configured minimum |
| `yaml[truthy]` | `yes`, `On`, `True`, … → `true`; `no`, `Off`, `False`, … → `false` |
| `name[casing]` | `install nginx` → `Install nginx`; with a name prefix, the word after it (`install \| Get nginx`) |
| `command-instead-of-shell` | `shell:` → `command:`, `ansible.builtin.shell:` → `ansible.builtin.command:` |

A fix is only offered where it cannot change what runs. Where it could,
the finding is still reported, without a fix:

- `yaml[comments]` adds no space that would make a comment a directive:
  `#yamllint disable` is not one and `# yamllint disable` is, and the
  same goes for a vim modeline.
- `yaml[truthy]` turns `True`/`FALSE` into `true`/`false` in every file,
  since every YAML parser reads them as booleans. `yes`, `no`, `on` and
  `off` are booleans only under YAML 1.1, which Ansible uses but a
  YAML 1.2 parser does not. So they are rewritten only in files alint
  knows Ansible loads (playbooks, tasks, handlers, vars, role meta,
  `requirements.yml`, `galaxy.yml`), not in a Kubernetes manifest or a
  CI config that sits in the project. An inventory file is not
  recognized as one, so it keeps them too.
- `name[casing]` leaves handlers alone, as well as any file with
  `handler` in its path: a `notify:` names a handler, often from
  another file, and would no longer find it. It also leaves a name
  alone where an escape (`"\u0061bc"`) comes before the letter, or
  where the letter has no single capital (`ß`).
- `command-instead-of-shell` uses ansible-lint's list of shell
  characters, which misses some things sh does differently from
  `command`, so `shell` is kept for:
  - `~` expansion, a `#` comment, a backslash or a `(` subshell;
  - a `VAR=value` prefix;
  - a builtin (`cd`, `export`, `source`, `pwd`, `kill`, …);
  - an `echo` with options (dash's `echo` prints `-e`);
  - a template in the command, whose value could hold any of these;
  - a parameter `command` does not take;
  - the `action:` form.

Everything else is left alone on purpose. Knowing a task should be named
says nothing about what to name it, and `risky-file-permissions` cannot
guess which mode you meant — a wrong autofix is strictly worse than none.

Autofix is the only part of alint that writes to your files, so five
independent guards sit between a rule's arithmetic and your playbook:

1. **A file that does not parse is never rewritten at all.** Only
   text-level findings are available there, and shuffling whitespace
   under someone chasing a syntax error is not worth the risk.
2. **Every edit declares the text it expects to replace**, and the
   applier verifies it against the source first. A span that is subtly
   wrong — a quoted key, a multi-byte character, a CRLF line ending —
   drops the fix instead of corrupting the file.
3. **Fixes are atomic.** If any edit of a multi-edit fix fails
   verification, the whole fix is skipped rather than half-applied.
4. **Overlapping edits are refused**, so two rules cannot compose into
   nonsense; the loser is re-offered on the next pass.
5. **The result must still parse.** If it does not, the entire result is
   discarded and the file is left exactly as it was.

Fixing then runs to a fixpoint (bounded), re-linting between passes so no
rule ever works from a stale position.

Some findings carry a repair but are still reported without one, because
safety is a property of the individual finding rather than of the rule:
`fqcn` can rewrite `apt:`, but the same rule firing on an `action:`
mapping has no module token to rewrite — the module name lives in the
value there — so no fix is offered.

The language server offers these same repairs as quick fixes, ranked
above the `# noqa` suppressions, from the same `Fix` values `--fix`
applies — so the editor and the command line make byte-identical edits.

### Configuration

An existing `.ansible-lint` (or `.ansible-lint.yml`,
`.config/ansible-lint.yml`) file is picked up automatically — in the
working directory or, as ansible-lint looks, in any parent up to the
root of the git checkout. The supported subset is:

```yaml
profile: moderate      # min | basic | moderate | safety | shared | production
exclude_paths:
  - vendor/
skip_list:
  - yaml[line-length]
warn_list:
  - no-changed-when
enable_list: []
supported_ansible_also:  # extra ansible-core branches meta-runtime accepts
  - "2.20."
task_name_prefix: "{stem} | "  # for the opt-in name[prefix]
extra_checks: false      # alint's own key; see --extra below
```

Unknown keys are ignored, so a config shared with ansible-lint keeps
working. CLI list options are appended to the file's lists; `--profile`
overrides the file.

A project's `.yamllint` is picked up too, layered on ansible-lint's own
bundled overlay. The rules alint reads from it are `document-start`,
`trailing-spaces`, `new-line-at-end-of-file`, `line-length`,
`octal-values`, `truthy`, `empty-lines`, `comments` and `indentation` —
each accepting `disable`/`enable` or its usual option mapping:

```yaml
rules:
  comments:
    min-spaces-from-content: 2   # yamllint's default; the overlay uses 1
    require-starting-space: true
  line-length:
    max: 200
  indentation:
    spaces: 2                    # or `consistent` (the default)
    indent-sequences: consistent # true (default), false, whatever
```

`indentation`'s `check-multi-line-strings` (off by default) is not
supported.

`exclude_paths` entries are **gitignore patterns**, the same way
ansible-lint reads them, relative to the config file's directory. A
pattern with no internal slash matches at any
depth (`Docs/` also excludes `roles/web/Docs/`), a leading slash anchors
to the project root (`/build`), and globs and negation work
(`roles/*/molecule`, `!keep.yml`).

A directory scan does **not** skip hidden directories wholesale — only
`.git`, `.tox`, `.mypy_cache`, `__pycache__`, `.ansible`,
`.pytest_cache`, `.ruff_cache`, matching ansible-lint's own short,
specific exclude list, rather than the "anything starting with a dot"
default most directory walkers use. `.github/workflows/*.yml` is the
case this makes a difference for: it stays in scope, matching upstream's
own `DEFAULT_KINDS` entry for it.

Besides `*.yml`/`*.yaml`, files named `.yamllint` and `.ansible-lint`
are linted too (text-level `yaml[*]` checks only), as ansible-lint lints
them.

What kind of file each one is comes from ansible-lint's own
`DEFAULT_KINDS` table, matched in its order: `tasks/**` before
`playbooks/*.yml`, only direct children of `handlers/`, `*.j2` and
`templates/**` not YAML at all, and so on. A file a playbook references
is linted as the kind the reference implies — `import_tasks: setup.yml`
makes `setup.yml` a tasks file wherever it lives — whether the playbook
was given on the command line or found in a directory.

### Severity

Findings are `error` unless the rule's full id, base id, or a tag it
carries appears in `warn_list` (file `warn_list:` and CLI `-w` are
merged). If neither the config file nor `-w` names anything, alint falls
back to upstream ansible-lint's own default — `experimental`,
`jinja[spacing]`, `fqcn[deep]` are warnings out of the box, matching
`ansible-lint`'s behavior exactly. Supplying your own `warn_list` (from
either source) replaces that default rather than adding to it, again
matching upstream.

### What a default run promises

Run with no arguments, alint aims to report **the findings ansible-lint
would report, at the severity ansible-lint would report them** — so its
output can be diffed against the reference implementation and a clean
run means the same thing in both.

The promise is deliberately **one-directional**: alint may report less
than upstream, never more. Nothing it prints should be a surprise to
someone reading `ansible-lint`'s output. Measured on two real
collections, running both tools with default settings:

| corpus | alint findings | also reported by ansible-lint | alint-only |
|---|---|---|---|
| `ovirt.ovirt` (230 files) | 937 | 937 | **0** |
| `community.zabbix` (129 files) | 318 | 317 | **1**\* |

\* a file where ansible-lint stopped at a `syntax-check` failure (an
uninstalled Galaxy role) and therefore ran no other rule on it; alint's
finding is correct.

Where alint reports *fewer*: rules it has not implemented
(`syntax-check`, `jinja[invalid]`, …).
See [Known limitations](#known-limitations).

Where it reports *more*, it is because ansible-lint stopped short, not
because alint guessed:

- **A file upstream could not load.** When `ansible-playbook
  --syntax-check` fails on a playbook — an uninstalled role or module,
  an inventory the run cannot find — ansible-lint reports that failure
  and nothing else in the file. alint reports what is in it.
- **A handful of upstream bugs not copied**, each listed under
  [Deliberate divergences](#deliberate-divergences-from-ansible-lint).

### Checks beyond ansible-lint (`--extra`)

Some things alint can see have no upstream counterpart, so reporting
them by default would break the property above. They are kept, behind
one switch — `alint --extra`, or `extra_checks: true` in
`.ansible-lint` (upstream ignores the unknown key, so the file stays
valid for both tools). **The language server enables them always**: an
editor session is not being diffed against anything.

What belongs here is what is good practice by Ansible's or YAML's own
rules but goes unchecked by ansible-lint — never a project *policy*.
`only-builtins` ("use nothing outside `ansible.builtin`") and
`empty-string-compare` (a comparison style) are choices a project makes,
so neither `--extra` nor the language server turns them on; only
`enable_list` naming them does.

| Under `--extra` | |
|---|---|
| `keyword` | play/task keywords against their declared types (`no_log: asdf`) |
| `role-not-found` | roles in `roles:`, `dependencies`, `import_role` and `include_role` that Ansible would not find — what upstream's `syntax-check` reports as `The role 'x' was not found` (see the rule table) |
| `fqcn[action]` | unqualified modules nothing installed answers to (`mymod:` → `namespace.collection.mymod`); upstream, and alint by default, report only names that resolve |
| `command-instead-of-module` | nine more commands upstream's table omits — `firewall-cmd`, `apt`, `dnf`, `pip`, `iptables`, … |
| `no-free-form` | the value form too (`debug: hello`), not just argument lists |
| `args` | a cloning `git` without `dest`, which the module fails on although its argument spec (and so ansible-lint) does not require it |
| `literal-compare` | `changed_when:`/`failed_when:`/`until:` as well as `when:` (and `empty-string-compare` likewise, once enabled) |
| file classification | a bare list of task-shaped mappings is treated as a tasks file, wherever it lives |
| reference following | from a single file: everything Ansible can reach, not only what ansible-lint follows (see above) |

### Matching an older ansible-lint (`--ansible-lint-version`)

What ansible-lint finds changes from release to release. By default alint
matches the latest; it can also match the last release of each older
line, **6.22.2, 24.12.2 and 25.12.2**. A version in between is matched as
the next one up: 6.13 as 6.22.2, 24.6 as 24.12.2, 25.1 as 25.12.2, 26.4 as
the latest. The release is picked in this order:

1. `--ansible-lint-version` (`6.22`, `24`, `25.12.2`, … or `latest`);
2. the `ALINT_ANSIBLE_LINT_VERSION` environment variable;
3. the installed ansible-lint: the one the `ansible-lint` on `PATH` runs
   from (where alint already looks for ansible-core), read from its
   package metadata without running it;
4. otherwise the latest.

`alint --ansible-lint-version list` shows the releases alint can
match, the exact version each is tested against, and which one it
selects on this machine, and why.

So on a machine whose CI image has ansible-lint 6.22 installed, plain
`alint` already finds what that ansible-lint finds. A run matching an
older release ends its summary with `matching ansible-lint 6.22` (or
`24.12`, `25.12`). The language server picks the release the same way,
without the flag.

What changed, newest first; each older release keeps what came before:

- **26.x** (only the latest):
  - new rules: `complexity[tasks]` (26.2), `event-query` (26.9), and
    the opt-in `jinja-template-extension` and `role-argument-spec`;
  - `no-changed-when`: `async` with `poll: 0` is exempt (26.4).
  - `var-naming[no-role-prefix]`: `ansible_*` names need no prefix (26.8).
- **25.x:**
  - a `# noqa` on a line of its own reaches the next line;
  - a file that is not YAML is `load-failure[yaml]`, not
    `load-failure[runtimeerror]`;
  - `command-instead-of-module` exempts `git clean` and `systemctl
    set-environment`/`unset-environment`;
  - `inline-env-var` expects `argv` and `expand_argument_vars`;
  - `package-latest` exempts `download_only`;
  - `args` reports `cmd` with `argv`;
  - `var-naming[no-role-prefix]` holds a role's `set_fact` and `register`
    to its prefix, in its handlers too (before, only a `register` on an
    `include_role`, to the included role's);
  - `galaxy`: `no-repository` and `no-license`;
  - `meta-runtime` supports 2.18 and 2.19;
  - playbook argument specs (`*.meta.yml`) are validated;
  - a role file whose role fails the syntax check is not validated
    (before, only a failing playbook was not).
- **24.x:**
  - the opt-in `galaxy-version-incorrect` (6.x reported
    `galaxy[version-incorrect]` by default instead);
  - `command-instead-of-module` exempts `yum history`/`info` and
    `systemctl get-default`/`reset-failed`, and no longer honours
    `warn: false`;
  - `command-instead-of-shell` counts `!` as a shell feature;
  - `inline-env-var` no longer expects `warn`;
  - `no-free-form` finds a parameter anywhere in a command line, not only
    at its start;
  - `args` skips a module behind an action plugin (`command`, `copy`,
    `service`, `dnf`, …); before, every module with a `main()` was
    validated;
  - `var-naming`: variables for a fully qualified role are left alone
    (before, its last name part was the prefix, `acme.tools.web` →
    `web_`, and the pattern applied); templated names are no longer
    `var-naming[no-jinja]`;
  - `role-name[path]` reads a role's dependencies whatever their form
    (before, a bare name among them made it report nothing for the
    file);
  - `galaxy`: `version-incorrect` became opt-in; `eda` is a categorizing
    tag; `changelogs/changelog.yml` is a changelog; `tags-format`,
    `tags-length`, `tags-count`;
  - `meta-runtime` supports 2.15 to 2.17 rather than 2.14 to 2.16, and
    `supported_ansible_also` extends it;
  - `no-handler` takes only a file under `handlers/` for a handlers file
    (before, any path containing `handlers`);
  - `.ansible-lint.yml` and `.ansible-lint.yaml` are found as the config
    and validated as one.
  - **A missing role is left to `role-not-found`, under `--extra`.**
    Matching 6.x, alint reports a role Ansible would not find as
    `syntax-check[specific]`, as ansible-lint's syntax check does: one
    named in a play's `roles:`, by an `import_role` in what Ansible loads
    with the playbook or role, or in a role's `dependencies`. A role named
    in the project's own `requirements.yml` (or `roles/`, `collections/` or
    `tests/` one) counts as installed, since ansible-lint installs those
    before it lints; one named only in a `requirements.yml` further down
    does not.

What alint does not reproduce is where an older release gives up. While
any file fails to load or fails its syntax check, 6.x reports those
failures and nothing else, for the whole project. alint reports the
failures and then lints the rest, as it does for the latest (see
[What a default run promises](#what-a-default-run-promises)). Nor does it
copy the bugs fixed since (a sub-rule in `skip_list` skipping the whole
rule before 26.x, for one). The rules are the release's either way.

Some of what differs between releases comes from what is installed, not
from alint, and follows it automatically. The JSON schemas are read from
the installed ansible-lint, so a 6.22 install validates against 6.22's.
Modules, their documentation and their removal are read from the
installed ansible-core: with ansible-core 2.16, which still loads
`include`, a playbook using it passes the syntax check and gets
`deprecated-module` instead.

Each release is checked on alint's test corpus against itself
(`scripts/corpus-compare.py --ansible-lint-version 24.12.2`, and so on);
the differences the corpus does not reach are not known.

## Editor integration (LSP)

`alint --lsp` runs as a language server on stdin/stdout, linting the
buffer you are editing rather than the file on disk. It is the same
pipeline the CLI uses — same config discovery, same profile, same rules —
so the editor and the command line never disagree about a file.

The one deliberate difference is that the editor enables everything
`--extra` covers, which the command line does not: an editor session is
not being diffed against an ansible-lint run, so the parity argument
that keeps those off by default does not apply there.

| Feature | What you get |
|---|---|
| Diagnostics | On open and on every keystroke, from the workspace's own `.ansible-lint` / `.yamllint` |
| Quick fixes | The rule's own repair where it has one (see [Autofix](#autofix)), then "Suppress `<rule>` on this line" / "Suppress all …" inserting or extending a `# noqa` comment |
| Completion | Task keywords, **fully qualified** module names, module arguments with their types and choices, `notify:` handlers, and rule ids after `# noqa:` |
| Hover | A rule's description, profile and tags — over a finding, over an id in a `# noqa:` list, or over one in an `.ansible-lint` file |
| Document symbols | Outline of plays, blocks, tasks and handlers, for breadcrumbs and jump-to-symbol |

#### Completion details

Module names are always offered fully qualified — typing `ansible.bu`,
or just `apt`, gets you `ansible.builtin.apt:` — so accepting a
completion can never produce a `fqcn[action-core]` finding from alint's
own rule. The completer and the linter agree by construction.

Two things this has to do itself rather than leave to the editor, both
because `.` is not a word character:

- **The replace range.** Items carry an explicit `textEdit` spanning the
  whole dotted token. Without it a client replaces only the `bu` in
  `ansible.bu` and you end up with `ansible.ansible.builtin.apt`.
- **Filtering and ranking.** A client filtering on its own idea of the
  typed word would discard every FQCN. Exact prefixes rank above
  substring matches, so typing `st` offers `state:` before
  `auto_install_module_deps:`, and a module matches on its last segment
  so `apt` reaches `ansible.builtin.apt`.

Context is detected by scanning indentation and surrounding lines, not by
parsing — a half-typed key is never valid YAML, which is exactly when
completion is wanted. Values are the exception: `notify: Rest` still
parses, so handler names come from the real extraction. When the context
is not recognized, nothing is offered.

The server adds **no dependencies** — it is JSON-RPC over
`Content-Length` frames built on the `serde_json` that was already there,
so the binary stays the same size and starts just as fast. It is
single-threaded and synchronous: a lint takes tens of microseconds, so
there is no debounce, no worker pool and no chance of a stale result
overwriting a fresh one.

### Neovim

With `nvim-lspconfig` installed, alint has no built-in config, so define
it once:

```lua
vim.lsp.config.alint = {
  cmd = { 'alint', '--lsp' },
  filetypes = { 'yaml', 'yaml.ansible' },
  root_markers = { '.ansible-lint', '.config/ansible-lint.yml', '.git' },
}
vim.lsp.enable('alint')
```

On Neovim older than 0.11, use the `lspconfig` form instead:

```lua
local configs = require('lspconfig.configs')
configs.alint = {
  default_config = {
    cmd = { 'alint', '--lsp' },
    filetypes = { 'yaml', 'yaml.ansible' },
    root_dir = require('lspconfig.util').root_pattern('.ansible-lint', '.git'),
  },
}
require('lspconfig').alint.setup({})
```

Quick fixes come up under `vim.lsp.buf.code_action()`, the outline under
`vim.lsp.buf.document_symbol()`, and hover under `K`.

Restricting the server to Ansible files specifically (rather than all
YAML) is worth doing if you edit unrelated YAML in the same project —
either narrow `filetypes` to `yaml.ansible`, or set `exclude_paths` in
`.ansible-lint`, which the server honors for classification the same way
the CLI does.

### Other editors

Any LSP client works; the server speaks stdio and needs no arguments
beyond `--lsp` (a `--stdio` flag is accepted and ignored, since editors
tend to pass it). It advertises `positionEncoding`, preferring `utf-32`
or `utf-8` when the client offers them and falling back to the protocol's
`utf-16` default. Configuration is read from the workspace root, not from
LSP settings, so there is nothing to configure client-side; saving
`.ansible-lint` or `.yamllint` reloads it and re-lints every open buffer.

## Implemented rules

| Rule | Variants / notes |
|---|---|
| `yaml` | `key-duplicates`, `truthy` (non-canonical `yes`/`On`/`False`/...), `alias-unresolved`, `trailing-spaces`, `document-start`, `new-line-at-end-of-file`, `line-length` (a line that is one unbreakable word, such as a URL, is allowed, as yamllint's `allow-non-breakable-words` has it; `allow-non-breakable-inline-mappings` is not read), `empty-lines`, `comments`, `indentation` (yamllint's rule ported token for token; identical to yamllint on every sample project) |
| `name` | `play` (`import_playbook` entries included), `missing` (an empty name too), `casing`, `template`, and opt-in `prefix` (`task_name_prefix`, default `{stem} \| `) |
| `fqcn` | `action-core`, `action`, `canonical`, `keyword`, `deep` (a plugin in a subfolder of its type's folder) — names resolved the way Ansible's plugin loader resolves them (see [Module resolution](#module-resolution)); `ansible.legacy.` is accepted |
| `no-free-form` | flags k=v smuggled into free-form; non-command modules always |
| `command-instead-of-shell` | upstream's metacharacter set, newlines included (a multi-line script needs a shell); Jinja masked first |
| `command-instead-of-module` | upstream's curl/git/systemctl/... table, with its read-only-subcommand exemptions |
| `inline-env-var` | `command: FOO=bar prog`, or a parameter `command` does not take |
| `no-changed-when` | `command`/`shell`/`raw` (not `script`, as upstream); `creates`/`removes` exempt |
| `risky-shell-pipe` | `\|` without pipefail (`\|\|` is not a pipe, nor a Jinja filter in `{{ }}`/`{% %}`) |
| `risky-file-permissions` | creating modules need `mode`; `create: true` modules included |
| `deprecated-local-action` | |
| `deprecated-module` | upstream's list (`include`, `docker`, `ec2_vpc`, …); a module the installed ansible-core has removed is left to `syntax-check` |
| `deprecated-bare-vars` | `with_items: users` (a bare name, or a fully qualified one) instead of `{{ users }}`, with upstream's per-lookup exceptions (`with_fileglob` globs, `with_filetree` directories, `with_sequence`…) |
| `ignore-errors` | exempt when `register` is used |
| `package-latest` | `state: latest` on upstream's 26 package managers, exempt with `version`, `only_upgrade`, `update_only` or `download_only`; another collection's FQCN (`community.general.pacman`) and `dnf5` under `--extra` |
| `latest` | `git` without `version` or at `HEAD`, `hg` without `revision` or at `default` |
| `partial-become` | `task`, `play` — `become_user` without `become` beside it (an enclosing play's `become` does not count, as upstream: the task should survive being moved) |
| `no-relative-paths` | a `src` reaching back into the folder Ansible searches anyway: `../files` for `copy`, `../templates` for `template` |
| `literal-compare` | `when: x == true` |
| `empty-string-compare` | **opt-in**, as upstream (`enable_list` only, not `--extra`) — `when: x == ""` |
| `no-jinja-when` | `{{ }}` inside `when`, `roles:` entries included |
| `key-order` | `task`, `play` — `name` first, `block`/`rescue`/`always` last |
| `no-handler` | `when:` testing only a change (`.changed`, `is changed`, `\|changed`, `['changed']`) outside a handlers file |
| `run-once` | `play` (`strategy: free`), `task` (any `run_once` in a playbook) |
| `jinja` | `spacing` — every expression printed the way upstream prints it (it runs them through the Python formatter black; see [`jinja[spacing]`](#jinjaspacing)), in task values, `key=value` values, bare `when`-style conditions and vars files |
| `var-naming` | `pattern`, `non-ascii`, `non-string`, `no-keyword` (Python keywords), `no-reserved` (play/task keywords and Jinja globals), `read-only` (inventory/loop/play context), `no-role-prefix` — vars files, play/task vars, `roles:` entries, `set_fact`, `register` |
| `args` | `unknown`, `choice`, `type`, `missing`, `mutex` — checked against the installed module's documentation, `key=value` and `args:` arguments included |
| `keyword` | **opt-in** — `type`: play/task keywords (`no_log`, `check_mode`, `retries`…) against their declared types |
| `role-not-found` | **opt-in** (`--extra`) — a role Ansible would not find: looked for in installed collections (fully qualified names, or short ones under `collections:`), in `roles/<name>` and `<name>` beside the file and above it, and on the roles path (`ANSIBLE_ROLES_PATH`, `roles_path` in `ansible.cfg`, Ansible's default, the project's `roles/` and `.ansible/roles/`). A role named in a `requirements.yml` beside or above the file (or the project's), in `mock_roles`, or templated counts as found |
| `galaxy` | `tags`, `tags-format`, `tags-length`, `tags-count`, `no-changelog`, `version-missing`, `no-runtime`, `no-repository`, `no-license`, `invalid-dependency-version` — a collection's `galaxy.yml` |
| `meta-no-tags` | a role's `galaxy_info.galaxy_tags` (and `categories`, reported in itself) must be a list of lowercase alphanumeric strings |
| `meta-runtime` | `unsupported-version`, `invalid-version` — `requires_ansible` in `meta/runtime.yml` |
| `only-builtins` | **opt-in**, as upstream (`enable_list` only, not `--extra`) — restrict actions to `ansible.builtin`/`ansible.legacy` |
| `no-tabs` | a tab in a task's keys or values, outside templates and `lineinfile`'s `line`/`regexp`/`insertafter`/`insertbefore` |
| `playbook-extension` | a playbook not named `.yml`/`.yaml` |
| `avoid-implicit` | `copy` with `content` that is not a string |
| `meta-incorrect`, `meta-video-links` | `ansible-galaxy role init`'s placeholders left in a role's `galaxy_info`; `video_links` that are not `{url, title}` with a YouTube, Vimeo or Google Drive share link |
| `complexity` | `play` (more than `max_tasks`, 100, tasks), `nesting` (blocks deeper than `max_block_depth`, 20), and in 26.x `tasks` (a tasks file over `max_tasks`, blocks counted) |
| `loop-var-prefix` | `missing`, `wrong` — a loop in a role without a `loop_var` matching `loop_var_prefix` (e.g. `^(__\|{role}_)`); checks nothing unless that is set, as upstream |
| `sanity` | `cannot-ignore`, `bad-ignore` — entries of `tests/sanity/ignore-*.txt` for `plugins/` and `roles/` beyond upstream's short allow list |
| `event-query` | (26.x) AAP's `extensions/audit/event_query.yml`: FQCN keys, a `query` per entry whose output has `name`, `canonical_facts` and `facts` with a known `device_type` |
| `no-same-owner`, `no-prompting`, `no-log-password`, `galaxy-version-incorrect`, `jinja-template-extension`, `role-argument-spec` | **opt-in**, as upstream: archives and `synchronize` keeping owners; `vars_prompt` and `pause` without a time; a looped task with a password and no `no_log`; a collection below 1.0.0; a template `src` not ending in `.j2` (26.x); a role without an argument spec (26.x) |
| `syntax-check` | `specific`, `malformed`, `unknown-module`, `no-file`, `missing-file`, `empty-playbook` — the errors Ansible raises loading a playbook (or a role's `tasks`/`handlers`/`meta` main file, or a tasks file either of them pulls in with `import_tasks`; under `--extra`, any tasks file) that can be decided without running it: a playbook that is not a list of plays, keys no play/block/role metadata/playbook import has, role entries and dependencies that name no role, invalid variable names, task lists and tasks files that are not lists of tasks (a `-` alone is skipped, as Ansible skips it, except inside a block), play keywords of the wrong shape (`tags`, `roles`, `vars_files`, `vars_prompt`, `gather_subset`, `validate_argspec`), `user` beside `remote_user`, handlers' own rules (an include may `listen`; no role, and no block in a block), removed plugins (with the routing table's own message), actions nothing Ansible would load provides, conflicting actions (two keys that are no keyword, whatever they name), bad `include_tasks`/`import_tasks`/`include_role`/`import_role` options, an `import_playbook`/`import_tasks` of a file that is not there. Only the first error per file, as Ansible stops there. Roles that are not installed are `role-not-found`'s, under `--extra` |
| `role-name` | a role directory's name (or its `galaxy_info.role_name`, less an `ansible-role-` prefix) must be `^[a-z][a-z0-9_]*$` — checked for the role of every file a directory walk finds, as upstream; `path` — a role referenced by path in `roles:`, `dependencies:` or `include_role`/`import_role` |
| `schema` | `playbook`, `tasks`, `vars`, `meta`, `meta-runtime`, `galaxy`, `requirements`, `role-arg-spec`, `play-argspec`, `inventory`, `changelog`, `execution-environment`, `ansible-lint-config`, `ansible-navigator-config`, `rulebook` — validated against the installed ansible-lint's JSON schemas (see [`schema`](#schema)); plus `moves` (`with_flattened`/`with_filetree`/`with_cartesian`) and `become_method` naming no installed become plugin |

A plugin's Python source (`plugins/modules/*.py`, and the other plugin
types upstream lists) gets the `yaml[*]` checks on its `EXAMPLES`, at the
file's own lines, as upstream lints them. Upstream also reports a plugin
whose documentation Ansible cannot read; that takes running Ansible, and
alint does not.

Plus `load-failure` for unreadable/unparseable files (a YAML anchor named
twice in one document among them, which PyYAML refuses), and
`load-failure[filenotfounderror]` for an `include_tasks` of a file that is
not there (reported on the include; see [Deliberate
divergences](#deliberate-divergences-from-ansible-lint)).

### Module argument checking (`args`)

`args` validates a task's module arguments against the module's real
argument spec: misspelled parameters (`nmae:`), invalid choices
(`state: presnt`), values that cannot convert to the declared type, and
missing required parameters.

The specs are read at lint time from what is **installed on this
machine** — the same source ansible-lint's own `args` rule uses — and
without running Python: `ansible.builtin` modules from the installed
ansible-core, a module from **any other collection**, named by its FQCN
(`community.general.ufw`), from that collection. alint ships no copy of
any module's documentation, and its checks always describe the versions
actually installed. Without ansible-core, builtin arguments simply go
unchecked (and the editor offers no argument completions); every other
check is unaffected.

Both are found the way Ansible finds them:

- **Where:** ansible-core in the `site-packages` of the Python that
  `ansible-lint`/`ansible` run on — read from those scripts' `#!` line,
  including the `#!/bin/sh` wrapper pip and uv write when the path holds
  a space or is too long — then an activated `VIRTUAL_ENV`/`CONDA_PREFIX`,
  then the user site (`~/.local/lib/python3.X/…`, or
  `~/Library/Python/3.X/…` on macOS). Linux and macOS; native Windows,
  where Ansible itself does not run, finds nothing and stays silent.
  Collections in the project's `collections/`, then `ANSIBLE_COLLECTIONS_PATH`
  (or `collections_path` from `ansible.cfg`, or Ansible's default
  `~/.ansible/collections:/usr/share/ansible/collections`), then the
  `site-packages` of the Python that `ansible-lint`/`ansible` run on —
  read from those scripts' `#!` line, which is where the `ansible`
  package installs its collections. A project that *is* a collection
  (`galaxy.yml` in the working directory) resolves its own modules too,
  and `meta/runtime.yml` redirects are followed.
- **What:** the module's `DOCUMENTATION` block, with the doc fragments it
  extends merged in exactly as `ansible-doc` merges them. ansible-lint
  instead imports the module and runs its `main()` — which executes
  third-party code, and merely importing some modules writes log files
  into the working directory. Measured across every module installed on
  the development machine, the documentation and the spec the code really
  builds agree for 99.8% of modules (7,459 of 7,476); the few exceptions
  are collections whose docs mark a parameter required that the code
  does not, which can produce a false `args[missing]`.
- **Not checked:** the conditional parts of a spec (`required_if`,
  `required_one_of`, `required_together`, `required_by`), which exist
  only as code. And anything alint cannot resolve stays silent, as for
  builtins: a module that is not installed, a module with no `main()` (an
  action plugin or a PowerShell module's stub; ansible-lint skips those
  too). A doc fragment that cannot be found leaves the module's other
  checks on but turns off `args[unknown]` for it, since some of its
  options are then unknown. One that builds its text in `__init__` from
  an f-string (amazon.aws's `boto3`) is read too, its `{...}` left out. One builtin's documentation over-claims:
  `git` marks `dest` required, but its argument spec does not, since
  `clone: false` needs none. ansible-lint checks the spec and never
  reports it; alint reports a cloning `git` without `dest`, which the
  module fails on when it runs, only under `--extra`.
- **Cost:** nothing is read until a task names a third-party module, and
  each module is read once per run — 0.15 ms median, 1.9 ms at the 99th
  percentile. There is deliberately **no cache file**: checking that a
  cached spec is still current costs about as much as reading the module
  again, so a cache would add state on disk to save a few milliseconds.

Arguments are what Ansible sees: a free-form `key=value` string is split
with a port of Ansible's own `split_args`/`parse_kv` (quotes, escapes and
Jinja blocks included), and a task's `args:` mapping is merged in
underneath the module's own arguments. Every rule that asks about a
parameter (`risky-file-permissions`, `package-latest`, `no-changed-when`,
...) asks the same merged view, so `file: path=/x state=directory` is
judged exactly like its mapping form.

### Module resolution

What a task's action name means is decided the way ansible-lint asks
Ansible's plugin loader: an action plugin first, then a module, following
`plugin_routing` redirects through ansible-core's own routing table
(`config/ansible_builtin_runtime.yml`) and then the collections' — so
`seboolean:` is `ansible.posix.seboolean`, `ec2_elb:` lands on
`community.aws.elb_instance` after two hops, and `ansible.legacy.copy` is
`ansible.builtin.copy`. A name the trail ends on a `tombstone` for, or
that nothing installed answers to, resolves to nothing, and the checks
built on resolving stay silent for it.

`fqcn` and `args` both stand on this: `fqcn[action]` names the collection
a short name really belongs to, `fqcn[canonical]` reports a full name that
is only a redirect, and `args` checks `mysql_user:` against the
`community.mysql` module it is routed to. Like ansible-lint, this ignores a
play's `collections:` keyword (which `fqcn[keyword]` reports anyway) and
`library/` directories. `syntax-check[unknown-module]` looks further, as
Ansible itself does when it loads the playbook: the play's, a block's or a
task's own `collections:`, the `library/` and `action_plugins/` beside the
playbook or role and in the roles the play uses, the `collections/` beside
the playbook (also where ansible-core's routing table sends a name there),
and the collections ansible-core carries inside itself
(`ansible._protomatter`). Without ansible-core installed, `fqcn` falls back
to alint's own list of builtin actions and `args` checks only third-party
modules named by their FQCN.

### `schema`

Upstream validates each file it has a JSON schema for — playbooks, tasks
files, vars, role and collection metadata, requirements, inventories,
changelogs, its own config, ... — and reports the one error Python's
`jsonschema` yields first, narrowed to its deepest cause. alint reads
the same schemas from the installed ansible-lint (`ansiblelint/schemas/`,
found the way ansible-core is, through the `ansible-lint` script's
interpreter) and validates with a port of the parts of `jsonschema` they
use: the same keywords in the same order, the same narrowing, the same
messages down to Python's `repr` of the offending value, and a small
regex engine with Python's `re.search` semantics for their patterns. On
the sample projects every upstream `schema` finding is reproduced word
for word. Two differences: the finding is anchored on the value at
fault, where upstream reports every schema error on line 1; and without
ansible-lint installed there are no schemas, so nothing is validated.

The schemas are not shipped with alint. Their licensing is not clear-cut
(the files say MIT, the ansible-lint package they come in is GPL-3.0),
so alint reads them where they are installed rather than copying them.

### `jinja[spacing]`

Upstream reformats every Jinja expression — what sits inside `{{ }}`, a
`{% %}` after its verb, even a `{# #}` comment — with the Python
formatter black, and reports the template if that changes it. alint does
the same without Python: a Jinja lexer for the template, and a formatter
that prints a Python expression the way black prints it (operators,
commas, brackets, slices, `**` hugging, numeric literals, redundant
parentheses after `=`), with upstream's suggested rewrite in the message.

Measured against ansible-lint's own `check_whitespace` on 37,000 template
strings — every one in six real projects, plus variants of each with
their spacing stripped, doubled and randomized — the two agree on every
template but a handful where upstream's answer is a bug, listed under
[Deliberate divergences](#deliberate-divergences-from-ansible-lint).
Where black would reject an expression — Jinja's `~`, `x is divisibleby
3`, an `if` without `else`, free text in a comment — upstream reports
nothing for the whole template, and so does alint. A "magic" trailing
comma (`query(x, )`, `[1, 2,]`, but not the one-element tuple `(1,)`)
makes black spread the brackets over lines: the template is reported,
without a suggestion, as black's exact output is not modelled.

The checks are deliberately asymmetric, because Ansible coerces arguments
far more freely than its documented types suggest and a naive check flags
working playbooks:

- **`str`, `path`, `list` and `dict` are never type-checked.** Ansible
  converts whatever it is given — `paths: /a,/b` is a valid list, and
  `mode: 0644` is a *quoting* problem (`risky-octal` owns that), not a
  type error.
- **`bool`, `int` and `float` are checked**, but only for values that
  genuinely cannot convert. `update_cache: "yes"` is accepted, because
  Ansible's boolean set contains the string `"yes"`; `update_cache:
  "maybe"` is not.
- **Only string values are compared against `choices`.** YAML resolves an
  unquoted `yes` to a boolean before alint sees it, so `apt: upgrade:
  yes` arrives as a bool while the spec lists the *string* `"yes"`;
  comparing those would flag valid input. The misspellings worth catching
  are strings anyway. Ansible's own leniencies are mirrored: a list
  parameter's string is split on commas (untrimmed, as Ansible splits it)
  and each element checked, and `"True"`/`"False"` count as the one
  boolean-like spelling among the choices (`"True"` against `[true,
  false]` is fine).
- **Templated values are skipped entirely** — `state: "{{ desired }}"`
  has no knowable type or content.
- **`args[missing]` stands down** whenever a parameter could arrive from
  outside the task's own mapping: a task-level `args:`, a
  `module_defaults` anywhere up the play/block chain, or a free-form
  string.
- **Open-ended modules are exempt** from unknown-parameter checking:
  `set_fact` takes any fact name and `add_host` any host variable.

Validated against every `EXAMPLES` block ansible-core ships (71 modules,
author-written): zero `args[*]` findings. Read at lint time, the 71
builtin specs match what `ansible-doc` reports for every name, type,
required flag, alias and choice.

### Keyword type checking (`keyword`)

`args` validates what is *inside* a module's argument mapping. Play and
task keywords sit alongside the module rather than within it, so they are
invisible to it — `no_log: asdf` is a hard runtime failure that `args`
never sees. `keyword[type]` closes that gap.

It is **opt-in on the command line** (`--extra`, `--enable-list keyword`,
or `enable_list: [keyword]` in `.ansible-lint`) because it is the one rule
here with no ansible-lint counterpart, and a default run that reports
something upstream cannot report under any configuration is a run you
can no longer diff against the reference implementation. **The language
server enables it regardless** — nothing is comparing an editor session
to a reference run, and this is a mistake worth catching while you type.

```console
main.yml:4:11: keyword[type] `no_log` expects a boolean, which this value cannot convert to
main.yml:7:12: keyword[type] `retries` expects an integer, which this value cannot convert to
```

Types come from `src/ansible/keyword_types.rs`, generated from
ansible-core by `tools/gen-keyword-types.py` and committed, and the
coercion rules are shared with `args` so both agree on what Ansible
actually accepts. Of the 40 task-applicable keywords, 16 carry a checkable
type (9 `bool`, 6 `int`, 1 `float`).

The one trap worth naming: ansible-core types the conditionals (`when`,
`changed_when`, `failed_when`, `until`) as **lists**, yet every real
playbook passes a bare string or boolean. Checking them would flag almost
everything, which is why `list` is never type-checked — the same reason
it is not checked for module arguments.

Keywords are also checked on plays, gated by ansible-core's own
`applies_to`, so a task-only keyword on a play is left to a different
rule rather than reported as a type error. Blocks are checked too: the
task extraction yields the block mapping itself alongside the tasks
inside it, so a keyword written on a block reaches the rules the same
way one written on a task does.

Validated on the same 71-module corpus: 24 checkable keyword occurrences
evaluated, zero findings.

## Architecture

```
src/
├── yaml/          span-preserving YAML: event-driven loader → Node tree
│                  (duplicate-key detection, merge keys, alias-bomb budget)
├── ansible/       semantics: file-kind classification, play/task extraction
│                  (block/rescue/always flattening, become inheritance,
│                  action detection incl. action:/local_action: forms)
│                  + argspecs.rs — module argument spec types
│                  + collections.rs — third-party specs from installed
│                    collections, read lazily without Python
├── rules/         static registry of stateless Rule impls + per-rule tests
├── discovery.rs   gitignore-aware file walking (`ignore` crate); traces
│                  an explicit file argument's role/include references
├── runner.rs      rayon pipeline; per-document extraction, noqa/skip/warn
│                  filtering, severity mapping
├── noqa.rs        `# noqa` inline suppression comment parsing
├── fix.rs         autofix: verified text edits, fixpoint driver, diffs
├── config.rs      .ansible-lint subset, profiles, shared pattern matcher
├── output.rs      pretty | pep8 | json | sarif
└── lsp/           language server: a second front end over the same pipeline
    ├── codec.rs     Content-Length framing + JSON-RPC (no async runtime)
    ├── document.rs  open buffers; alint ↔ LSP coordinate translation
    ├── symbols.rs   plays/tasks/handlers outline
    └── server.rs    dispatch, diagnostics, code actions, hover

vendor/
└── yaml-rust2/    the YAML parser, with three indentation checks relaxed
                   to accept what PyYAML (and so Ansible) accepts, and
                   token positions PyYAML's way for yaml[indentation] —
                   see its ALINT-PATCHES.md
```

The LSP server is deliberately a *caller* of the lint pipeline, never a
second implementation of it: it invokes `runner::lint_source` — the same
buffer-in, findings-out function the tests use — with the config and rule
selection the binary would have picked. Nothing under `lsp/` reaches into
`rules/`, so a rule change cannot regress the editor and an editor change
cannot regress linting.

Adding a rule means: one file in `src/rules/` implementing `Rule`
(usually `check_task`; use `check_document` instead of `check_file` for
AST-based file-level checks — see the `Rule` trait doc comment for the
distinction), one line in the `REGISTRY`, and unit tests via
`rules::testutil::lint_tasks`. The runner, config filtering, noqa,
profiles and all output formats pick it up automatically. A file may
contain multiple `---`-separated YAML documents; each is classified and
extracted independently, so nothing needs to special-case that.

## Performance

`scripts/bench.sh` generates a synthetic repository (default 500 roles /
1,500 files / ~25,500 tasks) and times both linters on it. Measured on
this machine (Linux, 8 threads, 2026-12):

| | wall time | peak RSS |
|---|---|---|
| alint 0.1.7 | **0.20 s** | **35 MiB** |
| ansible-lint 26.11.1 (ansible-core 2.21.7) | 193 s | 352 MiB |

That is ~950× faster using ~10× less memory. The comparison is not
rule-for-rule identical (ansible-lint runs more rules, including a full
ansible-core syntax check), but it reflects the honest end-to-end cost
of linting the same tree in CI.

Peak memory is the kernel's own figure (`getrusage`) for the largest
process. Figures before 2026-12 came from sampling `/proc` every 50 ms,
which missed most of a run as short as alint's and under-reported it.

## Security

alint is designed to be safe to point at untrusted repositories:

- **No execution.** Linted content is never evaluated: no Jinja
  rendering, no Python, no subprocesses, no network. (ansible-lint by
  contrast imports ansible-core machinery over the project it lints.)
- **No writes.** alint only reads; there is no cache, no temp files.
- **Bounded resources on hostile input**, each covered by tests:
  alias bombs are stopped by a node budget; nesting bombs (`- - - ...`)
  by a 512-level depth cap (events are pumped iteratively — the parser's
  recursive `load()` driver is deliberately not used); oversized files
  by a 5 MiB cap.
- **Terminal escape injection is neutralized**: control characters in
  file-derived text (variable names, paths, messages) are replaced with
  U+FFFD before reaching the terminal; JSON/SARIF escape natively.
- **Memory safety:** `unsafe`-free code over five mainstream,
  version-pinned dependencies; symlinks are not followed during
  discovery.

Not yet done: fuzzing. Two components parse untrusted input — the YAML
loader and the LSP codec — and both currently rest on hand-written tests.
`cargo-fuzz` targets for `parse_str` and the codec's `read_message` are
the next hardening step, and the right way to test the budget/depth caps
above.

**No `--fix` on files that do not parse**, so autofix cannot write into a
file alint could not fully model. See [Autofix](#autofix) for the other
four guards.

## Deliberate divergences from ansible-lint

- **Virtualenvs are not linted.** A directory holding a `pyvenv.cfg`
  (`venv`, `.venv`, or whatever it is called) is skipped unless it is
  named on the command line: its `site-packages` are installed software,
  not the project. ansible-lint skips one only when it is gitignored or
  carries its own `.gitignore` (as Python 3.13+ and `uv` write), and
  otherwise lints it down to pip's vendored files. Like ansible-lint,
  alint reads `.gitignore` files outside a git checkout too.
- Rules that require executing Python at lint time are out of scope:
  `syntax-check` runs ansible-core, so alint reports the part of it that
  can be decided statically (see the rule table) and not, for example, a
  role that is not installed (`role-not-found` looks for those under
  `--extra`, as Ansible would, without running it). Where upstream's first error is one alint
  cannot see, alint may report a later one in the same playbook.
  `schema` *is* implemented: it
  reads upstream's JSON schemas as data (see [`schema`](#schema)), and
  `galaxy` and `meta-runtime` read the metadata directly.
- `galaxy[no-changelog]` and `galaxy[no-runtime]` are statements about a
  collection's layout rather than its text, so they need a directory to
  look at. On the command line they always have one. In the language
  server they have one whenever the buffer is a saved file; for anything
  else they stay silent rather than report a missing file that may exist.
- `meta-runtime[unsupported-version]` matches `requires_ansible` against
  a hard-coded list of ansible-core branches, exactly as upstream does —
  including upstream's substring match on `"2.19."` *with* the trailing
  dot, so `>=2.19` is reported and `>=2.19.0` is not. Add branches with
  `supported_ansible_also` in `.ansible-lint` rather than waiting for a
  release.
- `var-naming[no-role-prefix]` reads the role name from the path
  (`roles/<name>/...`). Upstream additionally checks that the directory
  really holds a role; alint does not stat the filesystem for this, so a
  non-role directory called `roles/something/` would be treated as one.
- `args` splits upstream's `args[module]` into five variants (`unknown`,
  `choice`, `type`, `missing`, `mutex`) so each can be skipped
  independently (`args[module]` in a `# noqa` or `skip_list` still
  covers all five), and
  reports every problem in a task where upstream reports only the first
  (Ansible stops validating at the first error). Upstream reports nothing
  for a task whose first error is a type or choice error on a templated
  value, even if the task also has an unknown or missing parameter;
  alint still reports those, since Ansible would reject the task.
- Profile assignments approximate upstream's; a handful of rules sit in
  slightly different profiles.
- `args` additionally skips the modules implemented as action plugins
  (`package`, `service`, `dnf`, `template`, `set_fact`, the `include_*`
  family, ...), the same way upstream does — their documented spec is
  not the one that runs: `package: name=htop` is complete despite the
  docs marking `state` required, and `service: masked: false` is valid on
  a systemd host. Upstream also skips `copy`, `uri`, `unarchive`,
  `assemble`, `command` and `async_status` (measured: it validates 38 of
  the 71 builtin modules); their action plugins pass the arguments
  straight through, so alint checks those under `--extra`.
- Vault-encrypted files are skipped silently (upstream needs a vault
  password to do better; we never will at lint time).
- Most yamllint checks beyond the ones listed above
  (comments-indentation, brackets/braces spacing, ...) are not
  implemented; run yamllint alongside if you need full parity.
- **Upstream bugs not copied.** Each of these is something ansible-lint
  gets wrong, and copying it would make alint wrong in the same way:
  - `jinja[spacing]` on `when`/`changed_when`/`failed_when`/`until`:
    upstream means to check these bare expressions in tasks files too,
    but tests the file kind against `"task"` (the kind is `"tasks"`), so
    it only ever checks playbooks. alint checks both.
  - `jinja[spacing]` on a template that is a lone string literal
    (`{{ ' }}' }}`): black treats it as a docstring and strips the
    spaces inside the quotes, so upstream suggests a rewrite that changes
    the string. alint judges only the spacing around it.
  - `jinja[spacing]` on `when: "{{ x }}"`: upstream's rewrite strips
    three characters off each end and suggests `x`. That is
    `no-jinja-when`'s finding, and alint leaves it there.
  - `no-free-form` on `action: copy src=a dest=b`: upstream looks the
    module up under its own name in the task, finds nothing there, and
    says nothing. The `action:` string is free-form all the same.
  - `latest[hg]` (and the other rules keyed on a module's short name)
    on `community.general.hg`: upstream compares the FQCN against `hg`
    and misses it.
  - `schema` on `become_method: sudo`: upstream checks the value against
    the installed become plugins' fully qualified names only, so it
    reports the everyday short name Ansible accepts. alint accepts a
    short name Ansible resolves to an installed plugin — ansible-core's
    own, or one its routing table sends to a collection (`doas`).
- **A missing file is reported where it is named.** ansible-lint
  reports an `include_tasks` of a file that is not there as a
  `load-failure` on the missing path, line 1; alint reports it on the
  include, the line to change. It is reported where ansible-lint would
  find it missing: not from a handlers file, whose includes upstream does
  not follow, nor for a name that leads out of the project.
- **A syntax error upstream calls an internal error.** Upstream reads
  Ansible's error output with patterns, and some errors are worded so
  that none matches: since ansible-core 2.19 a static import of a missing
  file, an `import_playbook` spelled twice and a `gather_subset` item that
  is no name; before it, `tags: 123` and a bad `vars_files` entry. Those
  come out as `internal-error`. alint reports the syntax error each one
  is, under the id upstream means for it (`syntax-check[missing-file]`,
  `syntax-check[specific]`).
- `warning[outdated-tag]` (a retired rule id such as `102` in a
  `# noqa`) is reported at every use; upstream reports only the first in
  a run.

## Known limitations

Worth knowing before you rely on it:

- **A play's `collections:` list is not read**, nor is the collection a
  role or test target lives in — the same choice ansible-lint makes (see
  [Module resolution](#module-resolution)). It matters where an
  unqualified name means a collection's module rather than ansible-core's:
  in a collection's own `tests/integration/targets`, `group:` means that
  collection's `group`, but both tools read it as `ansible.builtin.group`.
- **Files git tracks despite `.gitignore` are skipped.** ansible-lint
  asks git for its file list, which includes tracked files a
  `.gitignore` pattern also matches; alint's walk honours `.gitignore`
  alone.
- **`roles_path` is not read.** A bare role name resolves by walking up
  from the referencing file looking for `roles/<name>` (and an FQCN
  resolves against the local `galaxy.yml`), which covers the standard
  layouts but not a custom `roles_path` in `ansible.cfg`.
- **Role/include tracing from a single file is best-effort.** It resolves
  a role name the way Ansible does without a custom `roles_path` (walking
  up from the referencing file), but does not read `ansible.cfg`'s
  `roles_path` and skips any target whose name is templated
  (`{{ ... }}`) since that can't be resolved without running Ansible.
  One upstream behavior it cannot mirror: ansible-lint does not follow
  anything from a playbook that fails `ansible-playbook --syntax-check`,
  which alint does not run, so on such a playbook alint lints the roles
  it references and upstream lints none of them.
- **`var-naming`'s pattern is fixed** at `^[a-z_][a-z0-9_]*$`. Upstream's
  `var_naming_pattern` config key is not read, so a project with a
  different house style has to skip the rule outright. (Supporting it
  means either taking a regex dependency or accepting a restricted
  pattern subset — alint has no regex engine by design.)
- **`args` needs what it checks against to be installed**: ansible-core
  for builtin modules, the collection for the rest, and checks only as
  far as their documentation describes them (see [Module argument
  checking](#module-argument-checking-args)).
- **`meta-runtime`'s supported-version list ages.** It names
  ansible-core branches literally, so it goes stale the moment upstream
  retires one. `supported_ansible_also` is the escape hatch until the
  list is updated.
- **No stdin input**, so `pre-commit` and editor pipelines have to go
  through real files.
- **`.yamllint`'s `extends:` is not resolved in general**; the bundled
  ansible-lint overlay is assumed as the base. This is visible where the
  two bases disagree: a project writing `extends: default` means
  yamllint's own numbers, so `comments` wants **2** spaces before an
  inline comment where ansible-lint's overlay wants 1. Spell the option
  out (`comments: {min-spaces-from-content: 2}`) and alint will honor
  it. One specific case *is* handled: `extends: default` (or `relaxed`,
  which itself extends `default`) inherits yamllint's own
  `octal-values: disable`, which — per how ansible-lint actually merges
  a project's `.yamllint` — *replaces* its overlay's forced-on setting
  rather than leaving it in place. Since that shape is close to
  universal in real `.yamllint` files, alint reproduces it directly:
  `octal-values` reads as off under `extends: default`/`relaxed` unless
  the project's own file reconfigures it, matching ansible-lint's actual
  behavior rather than its overlay's nominal default.
- **The language server reloads config only when it is saved in the
  editor** — an external `git checkout` is not noticed.

## Roadmap

`todo_next.md` carries the full list with effort and risk notes. The
short version, in order of leverage:

**Infrastructure.** There is no CI yet, which matters most for
`keyword_types.rs`: it is generated, and nothing detects drift when a
new ansible-core adds keywords. The performance claims above also have no benchmark backing
them.

**Editor experience.** Advertising `source.fixAll` would give "fix all
alint issues on save" in every editor for very little code, since
`fix.rs` already produces verified edits. Completion covers task keys,
modules, arguments, `notify:` and `# noqa:` ids; `when:` variables and
`include_role:` names are the remaining gaps.

**Output and input.** Source-context lines with a caret under the span
(ruff/rustc style), stdin support, a `.pre-commit-hooks.yaml`, and GitHub
Actions annotations so findings appear inline on pull requests.

**More autofixes.** `jinja[spacing]` and `no-jinja-when` both need the
scalar's *source* text rather than its parsed value — templates are
almost always quoted, so the value is not what is in the file. Teaching
the loader to record a scalar's source extent unblocks both at once.
`key-order`, `no-free-form` and `deprecated-local-action` need
structural rewrites instead of token edits. `yaml[octal-values]` can only
be fixed safely for a file module's `mode:`, where `"0644"` means the
same as the number `0644`; anywhere else, quoting it changes its type.
`partial-become` has a fix upstream, but it adds `become: true`, which
changes what the task runs as.

**Rule coverage.** Extending `args` to the `required_together` /
`mutually_exclusive` / `required_one_of` relationships the spec table
already carries, and `jinja[invalid]` and yamllint's remaining rules.

**Hardening.** `cargo-fuzz` targets for the YAML loader and the LSP
codec, and committing the ansible-doc example corpus as a regression
fixture — it is what proved autofix touched nothing it should not.
