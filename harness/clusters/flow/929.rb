# frozen_string_literal: false
# Issue: rigor-rs#929 (https://github.com/rigortype/rigor-rs/issues/929)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: silent — port: call.undefined-method@2:3 for Array

r = [1, 2].each { |i| break }
r.zzz    # ref: silent — port: call.undefined-method@2:3 for Array
