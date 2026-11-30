# frozen_string_literal: false
# Issue: rigor-rs#1036 (https://github.com/rigortype/rigor-rs/issues/1036)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   [1].each do; x = 1; if true; x = "s"; raise; end; x.upcase; end # reference: `for 1` @1:53; port: silent

[1].each do; x = 1; if true; x = "s"; raise; end; x.upcase; end
# reference: `for 1` @1:53; port: silent
