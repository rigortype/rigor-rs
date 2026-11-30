# frozen_string_literal: false
# Issue: rigor-rs#407 (https://github.com/rigortype/rigor-rs/issues/407)
# Subcluster: F1b
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   [1].each { break h.merge!({b: 2}) } h[:a].frobnicate # ref: for "s" | 1; port: silent

h = {a: 1}
h[:a] ||= "s"
[1].each { break h.merge!({b: 2}) }
h[:a].frobnicate   # ref: for "s" | 1; port: silent
