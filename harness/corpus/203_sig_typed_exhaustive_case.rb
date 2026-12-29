# Issue #1412 — a `case`/`when` without `else` whose subject gets its type
# from the project `sig/` (v0.4.9 `Narrowing.exhausted_when_case?`): the
# reference narrows the subject to Bot and drops the nil arm. Every row below
# marked silent is silent on both engines; the controls keep
# `call.possible-nil-receiver`.
class Q
  def f(x)
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # M1 silent
  end

  def f_locals(x)
    case x
    when Integer then z = "i"
    when String then z = "s"
    end
    z.upcase                   # M2 silent
  end

  def g(x: nil)
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # M4 silent
  end

  def h(b)
    r = case b when true then "t" when false then "f" end
    r.upcase                   # M5 silent
  end

  def m
    x = value
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # M7 silent
  end

  def self.s(x)
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # M8 silent
  end

  def n
    x = k
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # N9 silent
  end

  def other_new
    x = Other.new.k
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # N10 silent
  end

  def other_arg(o)
    x = o.k
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # N10 arg silent
  end

  def r(x)
    v = case x when Integer then "i" when String then "s" end
    v + 1                      # N12 silent
  end

  # Controls: a missing clause keeps the nil arm; an `else` supplies a value.
  def missing(x)
    r = case x when Integer then "i" end
    r.upcase                   # possible nil
  end

  def with_else(x)
    r = case x when Integer then "i" else "o" end
    r.upcase                   # silent
  end

  # Counterexamples: single-class subject, 3-member union, optional parameter.
  def one(x)
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # silent
  end

  def three(x)
    r = case x when Integer then "i" when String then "s" when Symbol then "y" end
    r.upcase                   # silent
  end

  def three_missing(x)
    r = case x when Integer then "i" when String then "s" end
    r.upcase                   # possible nil
  end

  def opt(x)
    r = case x when String then "s" when nil then "n" end
    r.upcase                   # silent
  end

  def opt_missing(x)
    r = case x when String then "s" end
    r.upcase                   # possible nil
  end
end

# Core-typed exhaustive case control (fixture 198) still silent.
def core_control(s)
  x = s ? 1 : "a"
  r = case x when Integer then "i" when String then "s" end
  r.upcase                     # silent
end
