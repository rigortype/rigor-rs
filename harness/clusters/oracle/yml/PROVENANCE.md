# Provenance: vendored `oracle_rows` yml

These five files are a verbatim export of upstream `spec/fixtures/oracle_rows/`
at tag **`v0.5.1`** (commit `39fb67d80b97d044312c47961a9985a312dd8eba`,
2026-12-22), taken on 2027-01-01.

They first exist at `v0.5.0` and do **not** exist at the rigor-rs pin
(`reference/rigor` stays at `v0.4.9`, commit
`d4a04a505a2e4534492027e9726c08bac9cfc3f5`). The pin is not changed by this
export.

## Extraction command

Run from the rigor-rs repo root (the submodule stays at `d4a04a505`; this
`git archive` reads the committed `v0.5.1` tree only, never a working tree):

```sh
SCRATCH=$(mktemp -d)
git -C reference/rigor archive v0.5.1 spec/fixtures/oracle_rows | tar -x -C "$SCRATCH"
cp "$SCRATCH"/spec/fixtures/oracle_rows/*.yml harness/clusters/oracle/yml/
rm -rf "$SCRATCH"
```

Never read the yml from a checkout at another ref, never re-check out the
submodule at `v0.5.1`, and never point `REFERENCE_RIGOR_DIR` at another tree.

## Files and sha256

| File | Lines | Bytes | sha256 |
|---|---:|---:|---|
| `edge_matrix.yml` | 292 | 19,199 | `1b35be0b7f1cf7341dc7f05f8bcc3da5f2ae6dcc770dd8b0dda79f7c58dc42b9` |
| `mut_soundness_matrix.yml` | 3,627 | 109,739 | `c77f46039afd5e41ad188b282888e2367879185eaae925254cb4aad1cee18072` |
| `run_point_matrix.yml` | 1,708 | 48,809 | `b08e434d483418809dc982fdfdb89d2cc57149e94006e330d6ea896bc2f5760a` |
| `slot_landing_sites.yml` | 92 | 5,216 | `85796c68998ab5d210b06cb054a341ea992162ec0981eac8ae33db808343412e` |
| `registry.yml` | 95 | 7,752 | `71a0dfb7eb37dc590e3dd7e1ba603f0eb078146724b6a51f40195f0f12dd19fc` |

`slot_landing_sites.yml` is vendored for directory completeness and the
registry cross-check; its rows (`witness: kernel`, no programs) are **not**
imported (Phase 1.6 / I6).

## Ruby 4.0.10 hazard

The `v0.5.x` tree's `.tool-versions` asks for `ruby 4.0.10` (the pin's asks
for `4.0.5`). A bare `ruby` run with its working directory inside a `v0.5.x`
tree or export makes mise download and re-point Ruby to 4.0.10, which lacks the
oracle's host gems (`rbs 4.2.0`, `prism 1.9.0`, …). Read these yml only through
`git show` / `git archive`; never run a bare `ruby` under a `v0.5.x` tree or
export. The importer's optional `--witness` runs Ruby 4.0.5 explicitly from a
temp cwd outside every repository.
