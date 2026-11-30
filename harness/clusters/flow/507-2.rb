# Issue: rigor-rs#507 (https://github.com/rigortype/rigor-rs/issues/507)
# Subcluster: F1b
# Row provenance: item 4 in issue body; added the slot setup for the recorded "s" | 1 union
# Recorded reference/port tuples from the issue:
#   reference: `frobnicate` for "s" | 1; port silent

h = {a: 1}
h[:a] ||= "s"
x = [1].each { break h.merge!({b: 2}) }; h[:a].frobnicate
