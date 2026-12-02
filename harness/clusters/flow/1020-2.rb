# Issue: rigor-rs#1020 (https://github.com/rigortype/rigor-rs/issues/1020)
# Subcluster: F1a
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent; port: `call.undefined-method` for `w` on `{}` (same as the preceding ivar-write row)
#   @h = {}; begin; raise; rescue => @h[0]; end; @h.w # same

@h = {}; begin; raise; rescue => @h[0]; end; @h.w        # same
