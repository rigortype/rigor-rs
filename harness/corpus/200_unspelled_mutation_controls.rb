# Upstream #3347 (v0.4.9), the controls of fixture 194's decline — PR #1406
# review, part A. Every `# reported` row is one the reference still
# reports past a `yield`, a storing lambda or a mutating `begin` body, and
# the decline must not take with it. The `# silent` rows are the
# retractions that must stay.
def it200; yield; end

# The row is before the yield.
def a200
  xs = [1]; n = xs[0]; n.zork; yield xs         # reported — zork for 1
end

# A rebind ends the floor; a conditional one does not.
def b200(c)
  o = {a: 1}; yield o; o = {a: 1}; puts 1 if o[:a] == 1   # reported
  q = {a: 1}; yield q; q = {a: 1} if c; puts 2 if q[:a] == 1 # silent
end

# The other arm never runs after the yield, unless a loop brings it back.
def c200(c)
  o = {a: 1}
  if c; yield o; else; puts 1 if o[:a] == 1; end  # reported
  q = {a: 1}
  while c
    if c; yield q; else; puts 2 if q[:a] == 1; end # silent
  end
end

# Only a statement yield floors, and only a bare local argument.
def d200(c)
  o = {a: 1}
  return yield(o) if c; puts 1 if o[:a] == 1    # reported
end

def e200(c)
  a = [1]; yield(*a); a[0].zork                  # reported — zork for 1
  b = [1]; yield [b]; b[0].zork                  # reported
  d = [1]; yield(c ? d : nil); d[0].zork         # reported
  e = [1]; f = e; yield f; e[0].zork             # reported
  g = [1]; foo200(yield g); g[0].zork            # reported
  h = [1]; yield(h) && bar200; h[0].zork         # reported
  i = [1]; x = yield(i); i[0].zork               # silent
  j = [1]; yield k: j; j[0].zork                 # silent
  k = [1]; yield(k:); k[0].zork                  # silent
  l = [1]; yield l if c; l[0].zork               # silent
end

# A local born in the lambda, or in a sibling block, is another local.
f200 = -> { out = []; out << 1; out }; out = [3]; out[0].upcase # reported — upcase for 3
it200 do
  acc = []
  g200 = ->(v) { acc << v }
end
it200 do
  acc = [3]; acc[0].upcase                       # reported — upcase for 3
end
p200 = [1]
h200 = ->(p200) { p200 << 2 }
p200[0].zork                                     # silent — a parameter does not hide it

# A rescue clause that rebinds the local.
def i200
  xs = [1]
  begin
    xs << 1
    foo200
  rescue ArgumentError
    xs = [2]
    xs[0].zork                                   # reported — zork for 2
  rescue
    xs[0].zork                                   # silent
  end
end

# Rows that depend on the class alone.
def j200
  s = "x"; yield s; s.upcas                      # reported — upcas for String
  t = "x"; yield t; t.upcase(1, 2, 3, 4)         # reported — wrong arity
  u = [1]; yield u; u.zork; u[0].zork            # reported, then silent
  log = []; begin; log << 1; foo200; rescue; log.siz; end # reported
end
errors200 = []; add200 = ->(m) { errors200 << m }; errors200.lenght # reported

# A copy taken before the construct keeps its shape; one taken after does not.
def k200
  c = [1]; d = c; yield c; d.zork                # reported
  e = [1]; yield e; f = e; f[0].zork             # silent
end
