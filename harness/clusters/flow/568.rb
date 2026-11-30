# Issue: rigor-rs#568 (https://github.com/rigortype/rigor-rs/issues/568)
# Subcluster: F1c
# Row provenance: inline row in issue body; only the syntactically required final `end` is supplied
# Recorded reference/port tuples from the issue:
#   reference fires `frob` for Integer; port silent

case v = Object.new; when Integer then v.frob; end
