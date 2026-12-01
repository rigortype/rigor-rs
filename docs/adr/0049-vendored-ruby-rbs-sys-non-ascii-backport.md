# Vendored `ruby-rbs-sys` with a strict backport of ruby/rbs#3082

Status: proposed 2026-12-02 (issue
[#169](https://github.com/rigortype/rigor-rs/issues/169), code in PR #1129).

## Context

The port parses every RBS source (bundled, project `sig/`, inline `#:`)
through crates.io `ruby-rbs` 0.3.0 over `ruby-rbs-sys` 0.3.0. That `-sys`
crate is the latest on crates.io. It was published from ruby/rbs `ca09597`
and vendors the **rbs v4.0.2** C parser, whose lexer is ASCII-only
(`word = [a-zA-Z0-9_]`). The reference runs rbs **4.2.0**. ruby/rbs PR #3082
("Support non-ASCII identifiers", merge `0870d211dc`, first in v4.2.0) lets
a method, parameter or ivar name start with or contain a non-ASCII
character, via a `tNONASCIIIDENT` token. Class and constant names stay
ASCII-led, because the kind of a name is read off the case of its first
character.

So a project `.rbs` with `def été: () -> void` parsed in the reference and
failed in the port. The port then dropped the whole file, so every
declaration in it went missing. ruby/rbs master's Rust crate still vendors
v4.1.2, and a `git` dependency does not build (`vendor/rbs/` is untracked
upstream). The maintainer decided on 2026-09-26 to carry a patched crate
until an official one catches up.

## Decision

Vendor `ruby-rbs-sys` 0.3.0 as `vendor/ruby-rbs-sys/` and wire it in
through the workspace `[patch.crates-io]`. `ruby-rbs` stays the crates.io
0.3.0: the Rust side never names the token enum, and the bindings are
regenerated from the vendored headers. The tree is excluded from the
workspace, so clippy and fmt never touch it.

Apply **only** PR #3082's hunks: `lexer.re`, `parser.c`,
`util/rbs_encoding.c` and `lexstate.c` as written, and `lexer.h` merged by
hand, because its context carries 4.2's `kMODULESELF`. Regenerate
`lexer.c` from the patched `lexer.re` with re2c 4.5.1 and clang-format 20,
the versions upstream's CI pins. Do **not** copy 4.2.0's generated
`lexer.c`: it brings the `module-self` token, CRLF comments and the
invalid-byte U+FFFD sentinel, none of which the port's typed AST (generated
from 4.0.2's `config.yml`) expects.

`vendor/ruby-rbs-sys/VENDORED.md` holds the exact commits, the
regeneration recipe and the measured equivalence. The recipe was shown to
reproduce upstream's committed `lexer.c` byte for byte on both sides of
#3082. `UPSTREAM.md` names the parser as a surface the rbs re-vendor does
not move.

**Exit condition.** Delete the tree and the patch entry once crates.io has
an official `ruby-rbs-sys` built on rbs ≥ 4.2. That bump is its own slice,
because it also brings in every other 4.1/4.2 grammar change.

## Measured outcome

On 2026-12-02:

- Accept/reject matches rbs 4.2.0's `RBS::Parser.parse_signature` on all
  2,765 generated non-ASCII snippets (79 positions × 35 names): 1,607
  accepted and 1,158 rejected. The stock crate accepted 173.
- On 1,058 real `.rbs` files (every installed gem, rbs core and stdlib),
  stock and patched gave byte-identical results.
- End to end, a hand-built project with `def été`, `@été`, `(Integer ñ)`,
  `def ñ!`, `def self.ç` and `:été` now loads. Every port row matches the
  reference's full tuple. The rows the port still misses are ones it also
  misses with ASCII names (#286 attr reads, project-sig `wrong-arity`).
  `class Été` drops the file on both sides with identical diagnostics.
- PR #1129 has the gate numbers, the standing-set sweep and the musl
  cross-build.

## Alternatives

- **Copy rbs 4.2.0's C tree.** This brings every other 4.1/4.2 grammar
  change, and the typed AST, generated from 4.0.2's `config.yml`, would no
  longer match the nodes. It is a much larger and riskier slice. It is the
  right move only once an official crate does it.
- **Pre-process the RBS source** (transliterate names before parsing). Every
  name, location and message would need mapping back, and that cannot be
  byte-faithful.
- **Wait for upstream.** Every non-ASCII project RBS file stays dropped
  silently until then.

## Consequences

- The port's RBS grammar is "4.0.2 + #3082" while the oracle's is 4.2.0.
  Any other parser divergence between the two is unchanged by this ADR and
  stays out of scope.
- Every rbs pin move must check the exit condition (`UPSTREAM.md`).
- The reference prints a stderr banner (`skipped N RBS file(s) … QUARANTINED`)
  for a project `.rbs` that does not parse or that collides with bundled RBS.
  The port prints nothing, for ASCII and non-ASCII files alike. That gap
  predates this ADR and is recorded on #169 as a follow-up. Diagnostics
  and exit codes already match.
