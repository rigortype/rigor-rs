# frozen_string_literal: false
# Issue: rigor-rs#190 (https://github.com/rigortype/rigor-rs/issues/190)
# Subcluster: F1f
# Row provenance: table row in comment 1
# Recorded reference/port tuples from the issue:
#   columns: row | reference | port | status
#   | `v = [1]; "abc".tap { \|; v\| v.upcase }` | `upcase for nil` @2:21 | silent | open (coverage gap; no longer a wrong-type fire) |

v = [1]; "abc".tap { |; v| v.upcase }
