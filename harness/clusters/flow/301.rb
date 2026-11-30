# frozen_string_literal: false
# Issue: rigor-rs#301 (https://github.com/rigortype/rigor-rs/issues/301)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   no h binding — ref: fires unresolved-toplevel @1:5 port: silent

for h[:k] in [1]; end   # no h binding — ref: fires unresolved-toplevel @1:5   port: silent
