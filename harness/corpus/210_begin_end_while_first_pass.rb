# `begin … end while/until` first-pass reads (upstream #4084 at the v0.5.1
# pin): `post_condition_entry` joins the first-iteration scope (the pre-loop
# scope with the pass's content widening) with the predicate's continue edge,
# and `single_pass` routes through `loop_pass_entry` except a `redo`-targeted
# non-post-condition body. The endless-loop exit narrows to its break arms.

# Top-level: the body's first pass joins x = 1 with the continue edge's nil,
# so `x.succ` is a possible-nil receiver rather than an undefined-method on
# nil alone.
x = 1
begin
  x.succ
  x = nil
end while x.nil?

# Top-level: a body-first local from $1 keeps its nil first-pass reading.
line = "ab"
begin
  key = $1
  key.upcase
end until line !~ /(a)/

# Top-level: the first pass reads x = 1, so `x.upcase` is undefined for 1.
x = 1
begin
  x.upcase
  x = "s"
end while x.nil?

# Method-body forms of the same two first-pass reads.
def h
  x = 1
  begin
    x.succ
    x = nil
  end while x.nil?
end

def k(line)
  begin
    key = $1
    key.upcase
  end until line !~ /(a)/
end

# Control: the guarded `$1` read is nil-safe and stays silent.
def c1(line)
  line =~ /(a)/ or return
  begin
    key = $1
    key.upcase
  end while (line = line.sub("a", "")) =~ /(a)/
end

# Control: the endless loop narrows x to its break arm, so `upcase` is safe.
x = nil
while true
  x = "s"
  break
end
x.upcase

# Control: the narrowed break arm still fires on a missing method.
x = nil
while true
  x = "s"
  break
end
x.frob_endless
