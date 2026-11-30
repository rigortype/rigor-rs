# frozen_string_literal: false
# Issue: rigor-rs#994 (https://github.com/rigortype/rigor-rs/issues/994)
# Subcluster: F1e
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference / master | port (#985)
#   | `h = {a: []}; h[:a] << 2 if rand > 0; h[:a] << 3; h.w` | fires | silent |

h = {a: []}; h[:a] << 2 if rand > 0; h[:a] << 3; h.w
