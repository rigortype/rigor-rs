# frozen_string_literal: false
# Issue: rigor-rs#373 (https://github.com/rigortype/rigor-rs/issues/373)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   oracle propagates the parameter mutation: ref silent; port fires

def m(a); a << 1; end; m(a)
