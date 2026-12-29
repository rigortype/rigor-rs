# Upstream #3446 (v0.4.9) — a `case`/`when` without `else` whose clauses
# exhaust the subject has no "nothing matched" path: no `nil` arm, and a
# local every clause assigns is not nil-injected
# (`Narrowing.exhausted_when_case?`).
def e198_class(s)
  x = s ? 1 : "a"
  r = case x when Integer then "i" when String then "s" end
  r.upcase                   # silent
end

def e198_nil(s)
  x = s ? 1 : nil
  r = case x when Integer then "i" when nil then "n" end
  r.upcase                   # silent
end

def e198_locals(s)
  x = s ? 1 : "a"
  case x
  when Integer then z = "i"
  when String then z = "s"
  end
  z.upcase                   # silent
end

# Controls: a clause is missing, so the `nil` arm stays.
def c198_class(s)
  x = s ? 1 : "a"
  r = case x when Integer then "i" end
  r.upcase                   # possible nil
end

def c198_locals(s)
  x = s ? 1 : "a"
  case x
  when Integer then z = "i"
  end
  z.upcase                   # possible nil
end

# A subject with no slot (a call) is never exhausted.
def c198_call(o)
  r = case o.kind when Integer then "i" when String then "s" end
  r.upcase                   # possible nil
end

# A parameter is `Dynamic`: no clause empties it.
def c198_param(x)
  r = case x when Integer then "i" when String then "s" end
  r.upcase                   # possible nil
end

# Top level.
t1 = [1, "a"].sample
u1 = case t1 when Integer then "i" when String then "s" end
u1.upcase                    # silent

t2 = ARGV.empty?
u2 = case t2 when true then "a" when false then "b" end
u2.upcase                    # silent

t3 = rand(1..6)
case t3 when 1..3 then z3 = "low" when 4..6 then z3 = "high" end
z3.upcase                    # silent

u4 = case ARGV[0] when "a" then 1 when "b" then 2 end
u4.succ                      # possible nil
