# frozen_string_literal: false
# Issue: rigor-rs#1058 (https://github.com/rigortype/rigor-rs/issues/1058)
# Subcluster: F1b
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   ref `for "a" | "s" | 1`; port `for "a" | "s"`

x = "a"; while rand > 0; if rand > 1; x = "s"; else; x = 1; if rand > 2; break; else; raise; end; end; end; x.w
