# alint test corpus

A small project made of the edge cases met while matching alint to
ansible-lint, one concern per file where a failure in one would hide
another (upstream reports nothing else in a playbook that fails its
syntax check). Each file says at the top what it is about.

- `expected.txt` — alint's findings on the corpus with the test fixtures
  (`tests/fixtures`), checked by `tests/corpus.rs`. After a deliberate
  change, regenerate it with `ALINT_BLESS=1 cargo test --test corpus`
  and review the diff. `expected-6.22.2.txt` and
  `expected-6.22.2-clean.txt` are the same as alint finds it matching
  ansible-lint 6.x, on the whole corpus and under `.ansible-lint-clean`.
- `.ansible-lint-clean` — the corpus without the files that fail to load
  or fail the syntax check. ansible-lint 6.x reports nothing but those
  failures while one exists anywhere in a project, so its other rules
  can only be compared on what is left (`-c .ansible-lint-clean`).
- `upstream.txt` — ansible-lint's findings on the corpus (`ansible-lint
  -f pep8`, run from this directory), captured with the version named on
  its first line. `scripts/corpus-compare.py` compares them with what the
  release alint finds here with the real installed ansible, and lists
  every difference not explained in `divergences.txt`.
- `upstream-<version>.txt` — the same, from an older ansible-lint
  release (and `upstream-6.22.2-clean.txt` under `.ansible-lint-clean`),
  and `versions.txt` — each way 24.x and 25.x differ from `upstream.txt`,
  with the upstream commit behind it. alint reproduces each release, and
  `scripts/corpus-compare.py --ansible-lint-version <version>` checks it
  against its files, expecting the differences in
  `divergences-<version>.txt`; it needs that release's ansible-core and
  collections on `PATH`, as when they were captured. `tests/corpus.rs`
  checks alint's own findings in each mode (`expected-<version>*.txt`).
  To capture one, install the release in its own virtualenv, with the
  `ansible` package for its collections and every dependency frozen at
  its release date:

      uv venv -p 3.12 /tmp/al-6.22.2
      uv pip install -p /tmp/al-6.22.2/bin/python --exclude-newer 2024-01-20 \
          ansible-lint==6.22.2 ansible
      PATH=/tmp/al-6.22.2/bin:$PATH scripts/corpus-compare.py --ansible-lint-version 6.22.2

  Then run it on a fresh copy of the corpus, with its own `git init`
  and `git add -A`, so that no `.ansible/` is left over from another
  release. ansible-lint lists files through git.

Adding a case: put it in the file for its concern (or a new one), run
the comparison, explain any intended difference in `divergences.txt`,
refresh `upstream.txt` and bless `expected.txt`. Refresh the older
releases' `upstream-<version>*.txt` too, and explain a difference
between releases in `versions.txt`. A file that fails the syntax check
belongs in `.ansible-lint-clean`'s `exclude_paths` as well. Keep invalid files away
from the places ansible-lint acts on before linting — an invalid
`requirements.yml` at the root makes it abort the whole run, which is
why that example lives in `roles/web/meta/`.
