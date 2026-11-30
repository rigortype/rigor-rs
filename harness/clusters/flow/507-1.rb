# Issue: rigor-rs#507 (https://github.com/rigortype/rigor-rs/issues/507)
# Subcluster: F1b
# Row provenance: measured row in an issue comment
# Recorded reference/port tuples from the issue:
#   x = 1; until RUBY_VERSION >= "3.0"; x = "s"; break; end; x.bogus — reference `"s" | 1`, port silent

x = 1; until RUBY_VERSION >= "3.0"; x = "s"; break; end; x.bogus
