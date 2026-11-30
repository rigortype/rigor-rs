# frozen_string_literal: false
# Issue: rigor-rs#917 (https://github.com/rigortype/rigor-rs/issues/917)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for String — port: silent

@x = "s"
x = (@x = "q") << "t"
@x.zzz           # ref: for String — port: silent
