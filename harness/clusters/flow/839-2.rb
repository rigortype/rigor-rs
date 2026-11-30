# frozen_string_literal: false
# Issue: rigor-rs#839 (https://github.com/rigortype/rigor-rs/issues/839)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `frob for nil` (literal fold — the call is skipped).
#   port: silent.
#   reference: `frob for bool` (`nil.frozen?` dispatches to the `bool` nominal).
#   port: silent (folds `nil.frozen?` to `true`, which later declines).
#   reference: `frob for nil` (literal fold wins over dispatch).
#   port: `frob for true` — the port dispatches `nil?` on the literal `nil` instead of answering the skipped-call `nil`.

x = nil; y = x&.frozen?; y.frob
