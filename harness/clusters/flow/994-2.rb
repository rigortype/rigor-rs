# frozen_string_literal: false
# Issue: rigor-rs#994 (https://github.com/rigortype/rigor-rs/issues/994)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port (#985) | master
#   | `a = [[1]]; a.first.first.upcase; a.first << "s"` | fires | silent | fires |

a = [[1]]; a.first.first.upcase; a.first << "s"
