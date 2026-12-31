# Oracle-row corpus (imported)

The port's parity rows generated from upstream's machine-readable CRuby-oracle
matrices (`spec/fixtures/oracle_rows/*.yml`, H-F0 #3554). The five input files
are vendored verbatim under `yml/` from a `git archive` export of upstream
**`v0.5.1`** (`39fb67d80b97d044312c47961a9985a312dd8eba`); they first exist at
`v0.5.0` and do not exist at the rigor-rs pin (`v0.4.9`, `d4a04a505`, which is
unchanged). See [yml/PROVENANCE.md](yml/PROVENANCE.md) for the command and
per-file sha256s.

The corpus measures one direction: **correct-Ruby programs must not grow
port-only diagnostics**. Its matches are a soundness datum, **never coverage**
(I14): a `stale(#N)` row is run but never counts as coverage to win, and a port
fire there is tracked as a future FP.

## Layout

| Path | Contents |
|---|---|
| `yml/` | The five v0.5.1 yml verbatim + `PROVENANCE.md` |
| `import.py` | Deterministic generator; `--check` is the bump regeneration gate; optional `--witness` |
| `run.py` | Clusters-style runner (probe.py shell-out, filtered tuples, `--jobs`, `--repeat`) |
| `edge/<edge>.<storage>.rb` | 168 per-cell programs (one cell method + one call; no sentinel) |
| `mut/<id>.rb` | 227 programs (HEADER + `program` verbatim + `MATRIX_DONE` + sentinel) |
| `run_point/<id>.rb` | 90 programs (named prelude prepended; 35 use `drain`) |
| `projects/<id>/` | The 5 `sig:` rows' `.rigor.yml` (auto-detect off) + verbatim `sig/*.rbs` |
| `manifest.json` | Generated index: rows, pins, counts, covers/filed/preludes/classes |

`slot_landing_sites.yml` is vendored for directory completeness and the
registry cross-check, but its rows (`witness: kernel`, no programs) are **not**
imported: Phase 1.6 / I6 owns the sites table. The 2 `ruby_prelude` mut rows
are witness-only upstream; their prelude is **not** included in the row file.
The 5 `sig:` rows run inside `projects/<id>` via `probe.py --dir`.

The generated row files carry a leading comment header (`oracle-id`,
`oracle-state`, pins like `oracle-fires` / `oracle-dumps`, provenance fields).
The yml `dumps`/`fires` pins are **v0.5.1 metadata** for the bump diff, not
enforced against the engines.

## Runner verdicts

`python3 harness/clusters/oracle/run.py` shells `harness/probe.py [-f row]
[--dir projects/<id>]` per row and judges the filtered tuples itself — it does
not key on probe.py's exit code. The reference side drops `dump.type` tuples
(the structural exclusion: the port has no `dump.type` emitter and no
`Rigor::Testing` universe); the runner fails loudly if the port ever emits one.
On mut/run_point rows the sentinel line is checked on the port as the
anti-vacuity control and then stripped from both sides' findings; a missing
port sentinel is a `harness-error`.

| Status | Condition | Exit effect |
|---|---|---|
| `match` | filtered tuple sets equal (incl. both silent, and both firing identical tuples) | 0 |
| `ref-only` | reference fires, port silent — FP-safe, listed, **never counted as coverage** (I14) | 0 |
| `future-fp` | `stale(#N)` rows where both engines fire the same tuples — parity today, a scheduled FP at the bump; listed loudly (I14) | 0 |
| `gap` | `control: must-report` rows where the port is silent — coverage loss | 0 |
| `drift` | both fire, tuples differ | 0 |
| `fp` | port fires where the pin reference is silent — **the hard bar** | **1** |
| `harness-error` | probe.py exit 2 / no JSON / missing project / a sentinel row where the port reports no sentinel | **2** |

`--jobs N` runs the first row serially (probe.py's one-time binary resolution)
then probes in parallel; `--repeat N` marks a row whose diagnostic signatures
disagree across runs unstable and exits 2.

## Regeneration and the bump

```sh
# regenerate in place from yml/
python3 harness/clusters/oracle/import.py

# bump gate: regenerate into a temp dir and require byte-identity with the tree
python3 harness/clusters/oracle/import.py --check

# optional: run every generated program once under Ruby 4.0.5 (temp cwd outside
# any repo, upstream's stub rigor/testing.rb on -I, ruby_prelude loaded for its
# two witness-only rows) and require MATRIX_DONE
python3 harness/clusters/oracle/import.py --witness

# live pin-oracle comparison (needs a fresh target/release/rigor)
python3 harness/clusters/oracle/run.py
```

At a pin bump: replace `yml/` with the new tag's `git archive` export, update
`yml/PROVENANCE.md`, run `import.py` (the diff of `manifest.json` and the row
files is the per-cell diff between the two pins), require `import.py --check`
green, and run `run.py` against the new oracle. `stale → sound` flips upstream
become the port's scheduled FP obligations; the runner's `future-fp` list is
exactly the rows to re-check. The runner is not wired into CI (CI has no
reference); the Phase 3 pin PR's gate list switches it on.

Ruby hazard: the `v0.5.x` tree's `.tool-versions` asks for Ruby 4.0.10. Read
the yml only via `git archive` / `git show`; never run a bare `ruby` under a
`v0.5.x` tree or export. `--witness` uses Ruby 4.0.5 explicitly.
