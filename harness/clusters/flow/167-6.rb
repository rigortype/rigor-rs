# frozen_string_literal: false
# Issue: rigor-rs#167 (https://github.com/rigortype/rigor-rs/issues/167)
# Subcluster: F1a
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: probe (top level) | reference | port before #154 (`eef0e63`) | port master
#   | `w = 5; (w = 5) rescue nil; [w, 1].frob`, `[[w]].frob` | `for [5, 1]`, `for [[5]]` | — | `Dynamic[top]` in place of `5` |

w = 5; (w = 5) rescue nil; [w, 1].frob
