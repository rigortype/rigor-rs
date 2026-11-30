# frozen_string_literal: false
# Issue: rigor-rs#732 (https://github.com/rigortype/rigor-rs/issues/732)
# Subcluster: F1d
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port
#   | `a = ([1] if rand > 0.5); a&.first&.itself.zzz` | silent | `call.undefined-method@1:43 … for 1` |

a = ([1] if rand > 0.5); a&.first&.itself.zzz
