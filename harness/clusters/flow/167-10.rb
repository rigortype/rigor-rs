# frozen_string_literal: false
# Issue: rigor-rs#167 (https://github.com/rigortype/rigor-rs/issues/167)
# Subcluster: F1a
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   #167 measured table row (reference / port-before-#154 / port-master columns in the issue)

w = 5; (w = 5) rescue nil; [w].first.frob
