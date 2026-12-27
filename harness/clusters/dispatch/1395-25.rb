# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: comment A, same with w ||= 'a'; break w ? 1 : nil. Read as replacing the w = 'a' if v; break ... tail, keeping w = nil.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

x = [1, 2].each { |v| w = nil; w ||= 'a'; break w ? 1 : nil }
x.first
