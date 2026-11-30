# frozen_string_literal: false
# Issue: rigor-rs#982 (https://github.com/rigortype/rigor-rs/issues/982)
# Subcluster: F1g
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | oracle | port (#978) | master
#   | `n = rand(5); if c; n = 0; n += 1; end; n.w` | `1 \| Integer` | `Integer` | silent |

n = rand(5); if c; n = 0; n += 1; end; n.w
