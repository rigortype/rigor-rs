# frozen_string_literal: false
# Issue: rigor-rs#583 (https://github.com/rigortype/rigor-rs/issues/583)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: silent (the no-else edge can reach the continuation, so `q` is not guaranteed bound). Port: `call.undefined-method` for `Float`. Implicit `raise` shows the same divergence.

if $c
  q = 1
  Kernel.raise
end
Float(q).w
