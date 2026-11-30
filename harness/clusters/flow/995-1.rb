# frozen_string_literal: false
# Issue: rigor-rs#995 (https://github.com/rigortype/rigor-rs/issues/995)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port (#985) | master
#   | `h = {k: 1}; h[:k] << 1 rescue nil; h.w` | `{ k: 1 }` | silent | `{ k: 1 }` |

h = {k: 1}; h[:k] << 1 rescue nil; h.w
