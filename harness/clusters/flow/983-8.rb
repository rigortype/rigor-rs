# frozen_string_literal: false
# Issue: rigor-rs#983 (https://github.com/rigortype/rigor-rs/issues/983)
# Subcluster: F1g
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | oracle | port (#978)
#   | `x = {a: 1}.size; x += 2; x.w` | `3` | `Integer` |

x = {a: 1}.size; x += 2; x.w
