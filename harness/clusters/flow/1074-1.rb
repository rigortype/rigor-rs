# Issue: rigor-rs#1074 (https://github.com/rigortype/rigor-rs/issues/1074) — epic-filed finding row (PR #1196)
# Subcluster: F1e
# Row provenance: S11a pre-review disclosure; the reference's `stable_receiver`
#   admits ivars (indexed_narrowing.rb:57) but the port's three flat `[]` readers
#   (call_dispatch, nilable, record_guards) are local-only, so S11a's producer
#   records locals only. The reader port is the follow-up slice's.
# Recorded reference/port tuples (master a188df91 and PR #1196 head):
#   reference: `call.undefined-method` `nope` for "s"; port: silent

@h = {}
@h[:a] ||= "s"
@h[:a].nope
