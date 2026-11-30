# frozen_string_literal: false
# Issue: rigor-rs#1065 (https://github.com/rigortype/rigor-rs/issues/1065)
# Subcluster: F1b
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: source shape (`for x in coll`) | reference | port
#   | `[1].select { break }.each` | element pin `1` / relevant witness fires | silent |

[1].select { break }.each
