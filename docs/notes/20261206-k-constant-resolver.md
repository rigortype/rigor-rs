# K1 — constant resolver + declaration-site nesting table (2026-12-06)

Slice K1 of epic #1180 (cluster `const`). `Kind: neutral`, `review:neutral`:
it installs the constant-path module, the per-declaration-site nesting table
and the resolver type, and wires **no** production consumer. The diagnostic
surface is therefore byte-identical to `master`.

## What landed

- `crates/rigor-parse/src/ast/constant_path.rs` (pub, re-exported from
  `lib.rs`): the one owner of `Source::ConstantPath`. K3 migrates the five
  hand-rolled copies onto it.
- `crates/rigor-infer/src/const_resolver/`:
  - `nesting.rs` — `HeaderNestings`: the three-valued body `Module.nesting`
    (recorded list / lost / absent-peel) plus the reference's
    `discovered_header_nestings` buckets (class → ancestor spelling → cref,
    and the unkeyed union). Built per file and merged across files.
  - `resolver.rs` — `ConstantResolver` over a `ConstantOracle` trait: the
    `resolve_constant_type` ladder and the segment-wise path walk, reduced to
    the name level ("which qualified constant does Ruby read?").
- Test-only disagreement tables (inline curated rows and an `#[ignore]`d
  sweep over `harness/corpus`). No production code reads the resolver.

## Reference → Rust mapping

Reference is `reference/rigor/lib/rigor/` at pin `bbea1bac`.

| Reference | Port |
|---|---|
| `source/constant_path.rb:33` `qualified_name` | `rigor_parse::constant_path::qualified_name` |
| `:41` `render` | `render` |
| `:52` `qualified_name_or_nil` | `qualified_name_or_nil` |
| `:72` `rooted?` | `rooted` |
| `:94` `declaration_prefix` | `declaration_prefix` / `declaration_prefix_of` |
| `:124` `pushed_nesting` | `pushed_nesting` / `pushed_nesting_of` |
| `inference/scope_indexer.rb:7090` `walk_def_nestings` | `nesting::walk` + `DeclarationSite` |
| `:7396` `verified_superclass_tables` | `HeaderNestings::build` |
| `:7662` `add_header_nesting` | `HeaderBucket::add` |
| `:7669` `merge_header_nestings` | `HeaderNestings::merge` |
| `scope/discovery_index.rb:33`, `:148` `discovered_header_nestings` | `HeaderNestings::bucket` / `class_names` |
| `:194` `UNKEYED_HEADER_NESTING` | `HeaderBucket::unkeyed` |
| `reflection.rb:158` `resolve_constant_type` | `ConstantResolver::resolve` |
| `:182` `lexical_constant_type` | `lexical` |
| `:224` `first_constant_hit` | `first_constant_hit` |
| `:284` `toplevel_first_constant_type` | `toplevel_first` |
| `:326` `constant_type_at` | `constant_type_at` / `ConstantOracle::constant` |
| `:363` `enclosing_class_path` | `Query::enclosing` |
| `:395` `lexical_nesting_chain` | `chain_for` |
| `:408` `peeled_nesting` | `peeled_nesting` |
| `reflection/constant_path.rb:37` `resolve_constant_path_name` | `constant_path_type` |
| `:44` `walk_constant_path` | `walk_constant_path` |
| `:78` `path_head_owner` | `path_head_owner` |
| `:108` `constant_in_namespace` | `constant_in_namespace` |
| `:160` `namespace_known?` | `ConstantOracle::namespace_known` |
| `constant_ancestors.rb:58` `ancestor_constant_scopes` | `ConstantOracle::ancestors` |

Deferred by contract: the ancestor graph and mixin-stop wiring (K7), the
`WRITTEN_CANDIDATE` → `Dynamic[top]` replacement (K9), and every consumer
switch (K3–K9). `Resolution::Stopped` exists so K1 reports the reference's
`MIXIN_ANCESTRY_STOP` instead of silently skipping it.

## Disagreement table vs the legacy `use_prefix` peel

The legacy peel
(`crates/rigor-infer/src/source_index/resolution_chain.rs:821`
`resolve_constant_scope`) splits the flattened enclosing name into the chain
the NESTED spelling would have produced. On a compact or rooted header that
chain is not Ruby's `Module.nesting`, so the peel can invent a rung.

Curated rows (asserted by `const_resolver::disagreement_tests`):

| Input | Recorded chain | Resolver | Legacy peel |
|---|---|---|---|
| `module Outer; class Compact::Inner` read `M`; `Outer::Compact::M` and `Outer::M` exist | `[Outer::Compact::Inner, Outer]` | `Outer::M` | `Outer::Compact::M` |
| `module Scope; class ::Rooted::Leaf` read `M` | `[Rooted::Leaf, Scope]` | `Scope::M` | `Rooted::M` |
| `module Outer2; module Compact2; class Inner2` read `M` | `[Outer2::Compact2::Inner2, Outer2::Compact2, Outer2]` | `Outer2::Compact2::M` | same (agrees) |

Corpus sweep (`cargo test -p rigor-infer corpus_disagreement -- --ignored
--nocapture`, 190 files, 2 rows):

| File | Recorded chain | Resolver | Legacy peel |
|---|---|---|---|
| `harness/corpus/118_eval_def_attribution.rb` — read `String` under `class ::M3::N` in `module Outer3` | `[M3::N, Outer3]` | `String` | `M3::String` |
| same file — read `String` under `class A4::B::C` in `module P3` | `[P3::A4::B::C, P3]` | `String` | `P3::A4::B::String` |

Both corpus rows are the file's own documented rows: the reference resolves
the top-level `String`, and the peel's phantom rungs are exactly the
`M3::String` / `P3::A4::B::String` names the corpus comment calls out.

## Measured outcome

- `harness/gate.sh` pass: docs_check, `cargo test -p rigor-infer`,
  `cargo test -p rigor-parse`, debug CLI build, `run_snapshot.rb`
  (0 unregistered FP, zero diagnostic diff).
- 18 resolver/table unit tests + 4 `constant_path` unit tests pass.
- `check` timing unchanged: no production caller exists, so the added code is
  not on any hot path.

## Follow-ups (K3–K9, not this slice)

- K3: migrate the five `constant_path` copies.
- K4: switch the census writers to `HeaderNestings`.
- K7/K9: implement `ConstantOracle` over `SourceIndex` + RBS, wire
  `ancestors` and `external_ancestry_may_own`, and settle
  `Resolution::Written` / `Resolution::Stopped`.
