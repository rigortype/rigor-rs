# frozen_string_literal: false
# Issue: rigor-rs#1031 (https://github.com/rigortype/rigor-rs/issues/1031)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `nope for [9]` (the read evaluates before the re-executed write)

c = [1]; $g = [9]; begin; $g.nope; $g = c; rescue; c << 2; retry; end
