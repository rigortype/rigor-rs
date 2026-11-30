# frozen_string_literal: false
# Issue: rigor-rs#1036 (https://github.com/rigortype/rigor-rs/issues/1036)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method` `undefined method 'upcase' for 1` @1:47
#   port: silent
#   reference: `for 1` @1:74
#   port: silent

def f; x = 1; if true; x = "s"; begin; raise; rescue; retry; end; end; x.upcase; end
