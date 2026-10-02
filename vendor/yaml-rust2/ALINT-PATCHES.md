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

## Updating

To move to a newer yaml-rust2: copy its `src/` over this one, reapply the
`ALINT PATCH` changes, and check whether the files in alint's tests that
cover them (search for `vendored parser`) still pass.
