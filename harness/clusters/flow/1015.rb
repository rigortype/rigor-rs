# frozen_string_literal: false
# Issue: rigor-rs#1015 (https://github.com/rigortype/rigor-rs/issues/1015)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: the nested begin owns its retry; the outer clause still joins → `for "a" | "t"`.
#   port: silent (whole-begin decline).

x = "a"; if true; begin; begin; raise; rescue; retry; end; rescue; x = "t"; end; end; x.w
