# `.rigor.yml` loads through libyaml events + a Psych visitor port

Status: accepted 2026-12-01 (issue
[#156](https://github.com/rigortype/rigor-rs/issues/156), PR #1108).

## Context

The reference reads `.rigor.yml` (and each `includes:` file) with
`YAML.safe_load_file(path, aliases: false)`: Psych 5.3.1 driving libyaml
0.2.5, YAML 1.1 scalar typing through `Psych::ScalarScanner`, and a
`ClassLoader::Restricted` with no permitted classes. The port parsed with
`serde_yaml` 0.9 (YAML 1.2 core schema), then patched the gaps one key at
a time: a libyaml re-scan to flip bare `off`/`on` severities (#253),
source-text re-reads of `severity_overrides:` key spellings (#476/#490), a
separate visitor-death scan (#347), and a libyaml re-parse to render
syntax errors (#349). Every other key still saw 1.2 types, so
`workers: 1_0`, `bleeding_edge: yes`, `target_ruby: 3.3e0` or
`plugins: [{enabled: no}]` meant something different on each side; the
last produced a port-only `plugin_loader.load-error` row. `serde_yaml` is
also upstream-deprecated.

The maintainer's decision on #156 was to replace the parser with one that
exposes scalar style and node structure, and to port Psych's resolution
faithfully.

## Decision

Load the config through `crate::psych_doc`, the module the baseline loader
already uses (#327): `unsafe-libyaml` driven at the event level for the
FIRST document only, then a port of Psych's `ToRuby`/`NoAliasRuby` visitor
whose scalars type through a port of `ScalarScanner#tokenize`
(`crate::baseline::classify_scalar`). A `symbols` flag selects the
restricted loader. The baseline uses `permitted_classes: [Symbol]`. The
config uses no permitted classes (`visit_config`), so every arm that
produces or resolves `Symbol` dies `DisallowedClass: Symbol`. That covers
a plain `:sym`, `!ruby/sym`, `!ruby/class Symbol`, `Symbol`-named
collection and `!str:` tags, and `revive_data_members`'s `symbolize`.

The loaded tree converts to a `serde_yaml::Value` (`loaded_to_value`), so
`serde_yaml` stays only as a value container for the existing struct
mapping and coercions. It no longer parses the config. All four
compensations above are deleted (about −1,800 lines net with tests). Two
Ruby values have no `Value` variant: an Integer outside `i64`/`u64` and
an `Encoding` object (`!ruby/encoding`). They ride a tagged carrier whose
tag carries the value's text and whose payload is `Bool(false)` — never a
`Tagged` String, which serde_yaml's transparent `as_str`/`get` accessors
would read through — and `untag` stops at those tags so the coercions see
the Ruby Integer / Encoding class and render exact digits / `#<Encoding:NAME>`
(#1110).

## Alternatives

- **`saphyr` / `yaml-rust2`** (pure Rust, maintained, MSRV-compatible, MIT/
  Apache). Both expose scalar style. But they are YAML 1.2 parsers with
  their own scanner. Psych's accept/reject set, the `problem`/`context`
  strings and `context_mark` positions in `not valid YAML: …`, and the
  NEL/LS/PS and tab handling are all libyaml 0.2.5's. Matching them would
  mean re-deriving libyaml's error surface on a different parser.
- **Keep serde_yaml and widen the patches.** Every key needs its own
  plain-vs-quoted re-read. The #253/#476/#490 history shows each patch
  covers only the keys it names.

`unsafe-libyaml` 0.2.11 is a line-for-line transpile of libyaml 0.2.5, the
version this Ruby's Psych reports (`Psych::LIBYAML_VERSION`). It is MIT,
builds on the pinned 1.88 toolchain, and was already in `Cargo.lock`, so
the change adds no dependency. It is frozen rather than maintained. That
is acceptable because libyaml 0.2.5 is itself the latest libyaml release.

## Consequences

The issue's fresh-dir probes match the oracle on stdout, stderr and exit
code. Exit-1 crashes (alias, date, time, symbol, and `!ruby/*` deaths)
match on exit code and `<Class>: <message>`. The Ruby backtrace is not
mirrored, as with every other crash. Closed nesting deeper than 128
levels loads (#580). Deep nesting past the reference's Ruby-stack budget
aborts with `analysis aborted: SystemStackError: stack level too deep`
(exit 70, no rows), calibrated to the pinned Ruby 4.0.5 / Psych 5.3.1
thresholds (1405 nested sequences, 1012 nested mappings; #1110).
`severity_overrides` key names are now the typed keys' `to_s`, so
`1_000:` warns `"1000"` and a quoted `"on":` warns `"on"`, as upstream.
Before, both were silently declined. Duplicate unknown key spellings
(`1:` + `'1':`) warn twice, as the reference's `unknown_keys` array does.

Still out of scope: other YAML readers (`rbs_collection.lock.yaml`, effects
data) still use `serde_yaml::from_str`. The `conforms-to` environment
gate (ADR-0044) still stands down on configs outside its strict subset. It
could be relaxed now that both engines type the same way, but that needs
its own measured slice. Collection keys in `severity_overrides` are still
left out of the key-name audit, because the port's `inspect` only
approximates Ruby's.
