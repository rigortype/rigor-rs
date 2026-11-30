# frozen_string_literal: false
# Issue: rigor-rs#995 (https://github.com/rigortype/rigor-rs/issues/995)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port (#985) | master
#   | `a = [0, 1]; a[-1] << 1 rescue nil; a.w` | `[0, 1]` | silent | `[0, 1]` |

a = [0, 1]; a[-1] << 1 rescue nil; a.w
