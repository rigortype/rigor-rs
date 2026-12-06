# Issue: rigor-rs#791 (https://github.com/rigortype/rigor-rs/issues/791)
# Subcluster: Kc
# Row provenance: the issue's must-still-fire control
# Recorded reference/port tuples from the issue:
#   rescue StandardError duplicated pair — shadowed-rescue-clause fires in BOTH engines

begin
rescue StandardError
rescue StandardError
end
