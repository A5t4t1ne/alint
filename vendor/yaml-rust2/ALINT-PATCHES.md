# alint's changes to yaml-rust2 0.11.0

This is yaml-rust2 0.11.0 as published on crates.io (library sources
only), used by alint through `[patch.crates-io]` in alint's `Cargo.toml`.
Every change is marked `ALINT PATCH` in `src/scanner.rs`.

## Why

yaml-rust2 enforces the YAML 1.2 spec's indentation rules inside flow
collections (`{ … }`, `[ … ]`) and quoted scalars. PyYAML and ruamel —
the parsers Ansible and ansible-lint use — do not, and real projects rely
on that, e.g. a `galaxy.yml` of the form

```yaml
dependencies: {
  "community.general": ">=12.5.0,<13.0.0",
}
```

whose closing brace sits in column 0. yaml-rust2 rejected such files
("invalid indentation"), so alint reported a `load-failure` on files
Ansible reads without complaint. On the 96 collections of the `ansible`
package, all 8 indentation-related load failures were files PyYAML
parses.

The latest yaml-rust2 (0.13.0) and its successor saphyr-parser (0.1.0)
behave the same, so updating does not help.

## What changed

All in `src/scanner.rs`:

1. `fetch_more_tokens`: the "invalid indentation" check applies only in
   block context (`flow_level == 0`).
2. `scan_flow_scalar`: the "invalid indentation in quoted scalar" check is
   removed.
3. `scan_plain_scalar`: the "invalid indentation in flow construct" check
   is removed.

Indentation still structures block context exactly as before; only these
three spots, where PyYAML applies no indentation rule, are relaxed.

4. `Scanner::scalar_end` (and the `scalar_ends` field it reads): every
   scalar's end position is recorded as it is scanned. yaml-rust2's tokens
   carry only a start marker, and yamllint's token rules (which alint
   ports for `yaml[indentation]`) need to know on which line a multi-line
   scalar ends. Parsing is unaffected.
5. `Scanner::token_start` (and the `token_starts` field it reads): where
   a block entry and a block scalar really start. yaml-rust2 marks a
   block entry past its `- ` (and any comment after it) and a block
   scalar at its first content line; PyYAML marks them at the `-` and at
   the `|`/`>`, and yamllint's indentation rule measures those columns.
   The tokens' own markers are left as they were, so parsing and every
   position derived from events are unaffected.

6. `scan_block_scalar_content_line`: the position moves on by the
   characters of a block scalar's line, not its bytes. Upstream counts
   bytes there, so every position after a block scalar line holding a
   non-ASCII character was off by one column (and one index) per extra
   byte, for the rest of the file.

## Updating

To move to a newer yaml-rust2: copy its `src/` over this one, reapply the
`ALINT PATCH` changes, and check whether the files in alint's tests that
cover them (search for `vendored parser`) still pass.
