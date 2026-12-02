# Issue: rigor-rs#1020 (https://github.com/rigortype/rigor-rs/issues/1020)
# Subcluster: F1a
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent; port: `call.undefined-method` for `w` on `{}` (same as the preceding ivar-write row)
#   $g = {}; begin; raise; rescue => $g[:e]; end; $g.w # same (gvar)

$g = {}; begin; raise; rescue => $g[:e]; end; $g.w       # same (gvar)
