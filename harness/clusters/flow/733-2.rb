# frozen_string_literal: false
# Issue: rigor-rs#733 (https://github.com/rigortype/rigor-rs/issues/733)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port (master and pr #730)
#   | `puts 1 if "a".empty? && ARGV.first` | silent | always-falsey (FP) |

puts 1 if "a".empty? && ARGV.first
