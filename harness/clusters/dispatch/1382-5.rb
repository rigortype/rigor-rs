# Issue: rigor-rs#1382 (https://github.com/rigortype/rigor-rs/issues/1382)
# Subcluster: model
# probe-project: 1382-f23
# Row provenance: F. Private definitions go silent.
# Recorded reference/port tuples from the issue:
#   reference def.method-visibility-mismatch; head silent; base wrong ATC

class G; private; def m(x) = x; end; x = G.new.m(nil); puts 1 if x
