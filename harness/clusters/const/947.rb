# Issue: rigor-rs#947 (https://github.com/rigortype/rigor-rs/issues/947)
# Subcluster: Kd
# probe-project: 947
# Row provenance: the issue's a.rb; the project's b.rb is the second reopened file.
#   probe.py writes this row as a.rb and checks it, and the project config indexes b.rb.
# Recorded reference/port tuples from the issue:
#   rigor check a.rb b.rb — reference fires a.rb:4:5 for "a"; port silent
#     (merged order [B, A] hits B::K's write-stop first)

module A; K = "a"; end
class C
  include A
  K.bogus
end
