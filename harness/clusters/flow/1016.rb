# frozen_string_literal: false
# Issue: rigor-rs#1016 (https://github.com/rigortype/rigor-rs/issues/1016)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `for "a" | "t"`; port: silent.

x = "a"; if true; (x = "s"; case x; when "s"; begin; raise; rescue; x = "t"; end; end); end; x.w
