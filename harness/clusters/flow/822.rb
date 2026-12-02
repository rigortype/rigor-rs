# Issue: rigor-rs#822 (https://github.com/rigortype/rigor-rs/issues/822)
# Subcluster: F1c
# Row provenance: curated row in issue body; minimal opaque `x = foo` binding required for the issue’s dynamic subject
# Recorded reference/port tuples from the issue:
#   reference silent; port fires foo_b

x = foo
return unless x.is_a?(Integer); case x; when Integer; else x.foo_b; end
