# Upstream #3347 (v0.4.9) — a literal shape does not outlive a mutation the
# call site does not spell as a mutator on the variable: a `yield` passing
# it, a lambda body that stores into it (or mutates an in-body alias of
# it), a `rescue` clause entered after the `begin` body mutated it. The
# port declines the rows that read the local from there on
# (`unspelled_mutation_writes`); the `# for …` rows are the controls that
# must still fire.

def y194
  xs = [1]
  yield xs
  xs[0].nope                 # silent
end

def y194_kw
  o = { a: 1 }
  yield k: o
  puts 1 if o[:a] == 1       # silent
end

def y194_before
  o = { a: 1 }
  puts 2 if o[:a] == 1       # always truthy — before the yield
  yield o
  puts 3 if o[:a] == 1       # silent
end

def y194_other
  o = { a: 1 }
  q = { b: 2 }
  yield q
  puts 4 if o[:a] == 1       # always truthy — another local
end

def s194(h)
  o = { a: 1 }
  super(o)
  puts 5 if o[:a] == 1       # always truthy — `super` is not a `yield`
end

def r194
  xs = [1]
  begin
    xs.clear
    foo194
  rescue
    xs[0].nope               # silent
  end
end

def r194_read
  o = { a: 1 }
  begin
    o.size
    foo194
  rescue
    puts 6 if o[:a] == 1     # always truthy — the body only reads
  end
  puts 7 if o[:a] == 1       # always truthy
end

def r194_after
  o = { a: 1 }
  puts 8 if o[:a] == 1       # always truthy — before the begin
  begin
    o.clear
    foo194
  rescue
    puts 9 if o[:a] == 1     # silent
  end
end

f1 = [1]
-> { f1 << 2 }
f1[0].nope                   # silent

f2 = [1]
-> { g2 = (f2 rescue nil); g2 << 2 }
f2[0].nope                   # silent — flow row 626-1

f3 = [1]
-> { g3 = f3; g3.clear }
f3[0].nope                   # silent

h4 = { a: 1 }
-> { h4[:b] = 2 }
h4[:a].nope                  # silent

f5 = [1]
[1].each { g5 = (f5 rescue nil); g5 << 2 }
f5[0].nope                   # silent

# Controls: a remover spelled on the local, and a body that only reads.
f6 = [1]
-> { f6.clear }
f6[0].nope                   # for 1

h7 = { a: 1 }
d7 = -> { h7.delete(:a) }
h7[:a].nope                  # for 1

f8 = [1]
-> { g8 = (f8 rescue nil) }
f8[0].nope                   # for 1

f9 = [1]
rd9 = -> { f9.size }
f9[0].nope                   # for 1
