# frozen_string_literal: false
# Issue: rigor-rs#626 (https://github.com/rigortype/rigor-rs/issues/626)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for 2` — `removed_keys_shape` keeps every value,
#   ref: `for 1`
#   port: silent — the whole narrowing is dropped

f = {a: 1}
h = {a: 2}
(c ? f : h).delete(:a)
h[:a].nope   # ref: `for 2` — `removed_keys_shape` keeps every value,
             # keys optional only
f[:a].nope   # ref: `for 1`
             # port: silent — the whole narrowing is dropped
