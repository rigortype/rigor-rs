# Upstream #3347 (v0.4.9), the rest of `OpaqueMutation` — PR #1406 review,
# B1. A literal shape does not outlive: a lambda body's storing mutator
# beyond `<<` / `push` / `[]=`, a `send` with a computed name, a `Method`
# object called under a computed name, an `instance_eval` that mutates
# `self`, a literal `send` of a mutator in a `begin` body (for its
# `rescue`), and an opaque proc called with the local.

# Controls: a remover or reorderer spelled on the local in a lambda, and
# `default=`, leave the shape.
c1 = [1]; l1 = -> { c1.clear }; c1[0].zork        # for 1
c2 = [1]; l2 = -> { c2.pop }; c2[0].zork          # for 1
c3 = [1]; l3 = -> { c3.reverse! }; c3[0].zork     # for 1
c4 = [1]; l4 = -> { c4.uniq! }; c4[0].zork        # for 1
c5 = {a: 1}; l5 = -> { c5.delete(:a) }; c5[:a].zork # for 1
c6 = {a: 1}; l6 = -> { c6.default = 2 }; c6[:a].zork # for 1

# Controls: calls that hand the local to nothing that mutates it.
def ctl201(blk)
  a = [1]; a.send(:size); a[0].zork               # for 1
  b = [1]; b.instance_eval { size }; b[0].zork    # for 1
  c = [1]; c.method(:size).call; c[0].zork        # for 1
  d = [1]; blk.call(1); d[0].zork                 # for 1
  e = [1]; e.public_send(:first); e[0].zork       # for 1
end

# The retracted rows.
s1 = {a: 1}; m1 = -> { s1.merge!(b: 2) }; s1[:a].zork           # silent
s2 = [1]; m2 = -> { s2.map! { |x| x } }; s2[0].zork             # silent
s3 = {a: 1}; m3 = -> { s3.update(b: 2) }; s3[:a].zork           # silent
s4 = {a: 1}; m4 = -> { s4.transform_values!(&:to_s) }; s4[:a].zork # silent
s5 = [1]; m5 = -> { s5.flatten! }; s5[0].zork                   # silent
s6 = [1]; m6 = -> { s6.collect!(&:to_s) }; s6[0].zork           # silent
s7 = [1]; s7.instance_eval { clear }; s7[0].zork                # silent

def ret201(name, blk)
  a = [1]; a.send(name); a[0].zork                # silent
  b = [1]; b.method(name).call; b[0].zork         # silent
  c = [1]; blk.call(c); c[0].zork                 # silent
  d, e = [1], 2; yield d; d[0].zork               # silent
  f = [1]; f.send(name); f.zork                   # for Array[Dynamic[Integer]] — the class is kept
end

def resc201
  h = [1]
  begin
    h.send(:clear)
    foo201
  rescue
    h[0].zork                                     # silent
  end
end
