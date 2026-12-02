# Issue: rigor-rs#1026 (https://github.com/rigortype/rigor-rs/issues/1026)
# Subcluster: F1f
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent; port: `undefined method 'w' for "s" | 1` (same as the Kernel.loop row)
#   x = "b"; if rand > 0; x = "s"; else; x = "t"; loop { x = 1; break }; end; x.w # same

x = "b"; if rand > 0; x = "s"; else; x = "t"; loop { x = 1; break }; end; x.w       # same
