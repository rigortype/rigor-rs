# Issue: rigor-rs#932 (https://github.com/rigortype/rigor-rs/issues/932)
# Subcluster: Kc
# probe-project: 932-2
# Row provenance: the issue's membered sig decl
# Recorded reference/port tuples from the issue:
#   class Foo::Bar; end + sig class Foo::Bar with def self.present; Foo::Bar.bogus
#     reference fires call.undefined-method for singleton(Foo::Bar); port silent

class Foo::Bar; end
Foo::Bar.bogus
