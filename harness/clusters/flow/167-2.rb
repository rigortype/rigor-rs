# frozen_string_literal: false
# Issue: rigor-rs#167 (https://github.com/rigortype/rigor-rs/issues/167)
# Subcluster: F1a
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: probe (top level) | reference | port before #154 (`eef0e63`) | port master
#   | `w = 5; (w = 6) rescue nil; [w].frob` | `for [5 \| 6]` | `for [6]` (wrong) | `for [Dynamic[top]]` |

w = 5; (w = 6) rescue nil; [w].frob
