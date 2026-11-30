# frozen_string_literal: false
# Issue: rigor-rs#1036 (https://github.com/rigortype/rigor-rs/issues/1036)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   while rand > 0; x = 1; if true; x = "s"; raise; end; x.upcase; break; end # reference: `for 1` @1:56; port: silent

while rand > 0; x = 1; if true; x = "s"; raise; end; x.upcase; break; end
# reference: `for 1` @1:56; port: silent
