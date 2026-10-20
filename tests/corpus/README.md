# alint test corpus

A small project made of the edge cases met while matching alint to
ansible-lint, one concern per file where a failure in one would hide
another (upstream reports nothing else in a playbook that fails its
syntax check). Each file says at the top what it is about.

- `expected.txt` — alint's findings on the corpus with the test fixtures
  (`tests/fixtures`), checked by `tests/corpus.rs`. After a deliberate
  change, regenerate it with `ALINT_BLESS=1 cargo test --test corpus`
  and review the diff.
- `upstream.txt` — ansible-lint's findings on the corpus (`ansible-lint
  -f pep8`, run from this directory), captured with the version named on
  its first line. `scripts/corpus-compare.py` compares them with what the
  release alint finds here with the real installed ansible, and lists
  every difference not explained in `divergences.txt`.

Adding a case: put it in the file for its concern (or a new one), run
the comparison, explain any intended difference in `divergences.txt`,
refresh `upstream.txt` and bless `expected.txt`. Keep invalid files away
from the places ansible-lint acts on before linting — an invalid
`requirements.yml` at the root makes it abort the whole run, which is
why that example lives in `roles/web/meta/`.
