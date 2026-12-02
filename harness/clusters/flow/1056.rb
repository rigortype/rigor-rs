# Issue: rigor-rs#1056 (https://github.com/rigortype/rigor-rs/issues/1056)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent; port: `undefined method 'w' for "a" | 1` (an FP)
#   reference: **silent** (it declines wider through the rescue begin)

x = "a"; while rand > 0; begin; if rand > 1; x = "s"; else; x = 1; break; end; rescue; end; end; x.w
