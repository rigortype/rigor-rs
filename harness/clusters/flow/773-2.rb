# frozen_string_literal: false
# Issue: rigor-rs#773 (https://github.com/rigortype/rigor-rs/issues/773)
# Subcluster: F1c
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: row | reference | port (`d5893d82`) | master
#   | `x = 1; x += 3; if x > 0; y = 1; else; y = 2; end; y.w` | `for 1` + `always-truthy` | `for 1 \| 2` + `always-truthy` | silent |

x = 1; x += 3; if x > 0; y = 1; else; y = 2; end; y.w
