# frozen_string_literal: false
# Issue: rigor-rs#765 (https://github.com/rigortype/rigor-rs/issues/765)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method` `for "s" | 1`
#   port: silent

x = 1
if true
  if c
    x = "s"
  end
end
x.zz
