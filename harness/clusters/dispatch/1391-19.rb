# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-foo
# Row provenance: comment C, receiverless fetch_or inside Foo#go. Written as the issue's one line.
# Recorded reference/port tuples from the issue:
#   reference silent; head and base ATC falsey

class Foo; def go; x = fetch_or(:k, false) { true }; puts 1 if x; end; end
