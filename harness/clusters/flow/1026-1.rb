# frozen_string_literal: false
# Issue: rigor-rs#1026 (https://github.com/rigortype/rigor-rs/issues/1026)
# Subcluster: F1f
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: silent port: for Array

x = [1].each { break }; x.w
# ref: silent        port: for Array
