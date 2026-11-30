# frozen_string_literal: false
# Issue: rigor-rs#1032 (https://github.com/rigortype/rigor-rs/issues/1032)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method` `` `nope' for nil `` — after the ensure rebind the slot is un-narrowed and `h[:a]` reads `nil`.
#   port: silent.
#   reference: `call.possible-nil-receiver` `` possible nil receiver: `[]' is undefined on NilClass `` — the rescue-modifier write may bind `h` to nil, so the `[]` read can land on nil.
#   port: silent.

h = {}
h[:a] ||= "s"
begin
  raise
rescue
  nil
ensure
  h = {}
end
h[:a].nope
