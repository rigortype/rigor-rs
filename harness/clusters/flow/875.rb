# frozen_string_literal: false
# Issue: rigor-rs#875 (https://github.com/rigortype/rigor-rs/issues/875)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   T | nil on both engines (annotate: "1"? / ref "1" | nil)
#   ref : call.possible-nil-receiver — `upcase' is undefined on NilClass
#   port: silent

x = c ? 1 : nil
y = x&.to_s      # T | nil on both engines (annotate: "1"? / ref "1" | nil)
y.upcase
# ref : call.possible-nil-receiver — `upcase' is undefined on NilClass
# port: silent
