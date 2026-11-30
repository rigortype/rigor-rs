# frozen_string_literal: false
# Issue: rigor-rs#593 (https://github.com/rigortype/rigor-rs/issues/593)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: silent. Port: `call.undefined-method` for `Hash` (also with `retry`; this is distinct from #393's stale `h[:a]` record).

h = {a: 1}
begin
  1
rescue
  h[:a] ||= "t"
end
h.frobnicate
