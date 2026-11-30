# frozen_string_literal: false
# Issue: rigor-rs#773 (https://github.com/rigortype/rigor-rs/issues/773)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   | `x = nil; x ||= 5; if x; y = 1; end; y.w` | `for 1` + `always-truthy` | `always-truthy` only | silent |

x = nil; x ||= 5; if x; y = 1; end; y.w
