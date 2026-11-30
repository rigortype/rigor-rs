# frozen_string_literal: false
# Issue: rigor-rs#302 (https://github.com/rigortype/rigor-rs/issues/302)
# Subcluster: F1f
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: fires port: silent — outer h widened by the block's store

h = nil
[1].each { |h| h[:a], z = 1, 2 }
puts "x" if h.nil? == false   # ref: fires   port: silent — outer h widened by the block's store
