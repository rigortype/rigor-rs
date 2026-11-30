# Issue: rigor-rs#353 (https://github.com/rigortype/rigor-rs/issues/353)
# Subcluster: F1e
# Row provenance: inline row in issue body; seed `@h = {a: 1}` for the recorded slot union
# Recorded reference/port tuples from the issue:
#   ref fires `frobnicate` for `"s" | 1`; port silent

@h = {a: 1}
@h[:a] ||= "s"; @h[:a].frobnicate
