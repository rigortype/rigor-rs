# frozen_string_literal: false
# Issue: rigor-rs#167 (https://github.com/rigortype/rigor-rs/issues/167)
# Subcluster: F1a
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: probe (top level) | reference | port before #154 (`eef0e63`) | port master
#   | `w = "s"; (w = 1) rescue nil; w.frob` | `for "s" \| 1` | — | silent |

w = "s"; (w = 1) rescue nil; w.frob
