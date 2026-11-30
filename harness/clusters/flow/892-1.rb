# frozen_string_literal: false
# Issue: rigor-rs#892 (https://github.com/rigortype/rigor-rs/issues/892)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for [1] — port: silent

3.times { y = ([1] || next); y.zzz }   # ref: for [1] — port: silent
