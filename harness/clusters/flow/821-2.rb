# Issue: rigor-rs#821 (https://github.com/rigortype/rigor-rs/issues/821)
# Subcluster: F1c
# Row provenance: case receiver/argument in issue body; reused the Integer binding from family 1
# Recorded reference/port tuples from the issue:
#   reference silent on `foo_b`; port fires

x = 1
(case x
 when Integer then 1
 else x.foo_b
 end).to_s
