# frozen_string_literal: false
# Issue: rigor-rs#181 (https://github.com/rigortype/rigor-rs/issues/181)
# Subcluster: F1b
# Row provenance: table row in comment 1
# Recorded reference/port tuples from the issue:
#   columns: row | reference | port
#   | `x = [1, 2].each { break "s" }; x.upcase` | silent | **`upcase for Array` @2:3** (FP) |

x = [1, 2].each { break "s" }; x.upcase
