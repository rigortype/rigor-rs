# frozen_string_literal: false
# Issue: rigor-rs#1026 (https://github.com/rigortype/rigor-rs/issues/1026)
# Subcluster: F1f
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x = "b"; if rand > 0; x = "s"; else; x = "t"; Kernel.loop { x = 1; break }; end; x.w # ref: silent port: for "s" | 1

x = "b"; if rand > 0; x = "s"; else; x = "t"; Kernel.loop { x = 1; break }; end; x.w
# ref: silent        port: for "s" | 1
