# frozen_string_literal: false
# Issue: rigor-rs#190 (https://github.com/rigortype/rigor-rs/issues/190)
# Subcluster: F1f
# Row provenance: table row in comment 1
# Recorded reference/port tuples from the issue:
#   columns: row | reference | port | status
#   | `v = 1; ["ab"].map { \|v\| v.upcase }` | silent | silent | **FP fixed** |

v = 1; ["ab"].map { |v| v.upcase }
