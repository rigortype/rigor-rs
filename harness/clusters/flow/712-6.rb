# frozen_string_literal: false
# Issue: rigor-rs#712 (https://github.com/rigortype/rigor-rs/issues/712)
# Subcluster: F1d
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port
#   | `begin; 1; rescue k::ArgumentError => e; e.bogus_zz if e.is_a?(ArgumentError); end` | same | silent |

begin; 1; rescue k::ArgumentError => e; e.bogus_zz if e.is_a?(ArgumentError); end
