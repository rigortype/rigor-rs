# frozen_string_literal: false
# Issue: rigor-rs#294 (https://github.com/rigortype/rigor-rs/issues/294)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: source | reference | port
#   | `c = true; w = [1, 2]; if c; w << 4; end; w.frob` | `call.undefined-method` for `Array[1 \| 2 \| Dynamic[top] \| Integer]` | silent — joined type is broad enough that `frob` resolves |

c = true; w = [1, 2]; if c; w << 4; end; w.frob
