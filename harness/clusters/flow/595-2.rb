# frozen_string_literal: false
# Issue: rigor-rs#595 (https://github.com/rigortype/rigor-rs/issues/595)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

h = {a: 1}; h[:a] ||= "s"
begin
  h[:a].frobnicate
end while h.is_a?(Hash)
