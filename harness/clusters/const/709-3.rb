# Issue: rigor-rs#709 (https://github.com/rigortype/rigor-rs/issues/709)
# Subcluster: Kc
# Row provenance: the body's un-probed literal_constant candidate; K2 measures it
# Recorded reference/port tuples from the issue:
#   module M; FOO = 1; ::FOO.upcase with toplevel FOO = "s" — reference silent;
#     the body says the port may type ::FOO as M::FOO today

FOO = "s"
module M
  FOO = 1
  ::FOO.upcase
end
