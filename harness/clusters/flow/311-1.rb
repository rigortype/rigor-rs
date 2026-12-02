# Issue: rigor-rs#311 (https://github.com/rigortype/rigor-rs/issues/311)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Port fires `'upcase' for 1` (heredoc's interpolated mutation never applies — parts unlinked); the reference applies the `unshift` effect and is silent. Direction: port FP on master already (read fires before the unlinked effect), verify direction on probe before fixing.
#   Oracle silent; port fires `call.undefined-method@5:3 … for []`.

b = [1, 2, 3]
puts(<<~EOS, b.first.upcase)
  #{b.unshift("s")}
EOS
