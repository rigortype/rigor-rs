# frozen_string_literal: false
# Issue: rigor-rs#1035 (https://github.com/rigortype/rigor-rs/issues/1035)
# Subcluster: F1a
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference silent / port fires (inventory row)

c = [1]; begin; $g = c; $g.nope; rescue; $h = $g; $h << 2; retry; end
