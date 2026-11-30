# frozen_string_literal: false
# Issue: rigor-rs#337 (https://github.com/rigortype/rigor-rs/issues/337)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

b = [1, 2, 3]
begin
  b.unshift("s")
rescue
  nil
end
b.push(6)
b.frobnicate
