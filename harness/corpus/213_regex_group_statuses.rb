# v0.5.1 Phase 4 (PR A): regex group statuses — RegexGroups, match edges and
# slot folding (#3741, #3935, #4052, #4054, #4057, #4059, #4063, #4066).
#
# Every row below is oracle-measured against the v0.5.1 pin: unnamed-group
# required/optional/never statuses, named-group case/when statuses through
# `$~[...]`, `Regexp.last_match(...)` and local match-call facts, match-write
# per-name statuses, and the #4063/#4066 retraction controls.

s = "abc"

# --- Unnamed groups: required String, optional String?, never nil -----------

if /(x)?(y)/ =~ s
  v = $~[1]
  v.upcase
end

if /(x)?(y)/ =~ s
  w = $~[2]
  w.nope
end

if /(?!(a))(b)/ =~ s
  $~[1].upcase
end

# --- Named groups: case/when statuses and last_match / local group reads ----

case s
when /(?<a>x)?(?<b>y)/
  $~[:b].nope
  v_named = $~[:a]
  v_named.upcase
  w_named = $~[:b]
  w_named.nope
  y_named = Regexp.last_match(:b)
  y_named.nope
  z_named = Regexp.last_match(2)
  z_named.nope
  n_named = $~[1]
  n_named.upcase
  m_named = $~[2]
  m_named.nope
  x_named = Regexp.last_match(:a)
  x_named.nope
end

# --- Match-write locals: optional, never, required --------------------------

if /(?<opt>a)?b/ =~ s
  opt.upcase
end

if /(?!(?<never>a))(b)/ =~ s
  never.nope
end

if /(?<req>a)b/ =~ s
  req.nope
end

if /(?<opt2>a)?b/ =~ s
  opt2.nope
end

# --- Local match-call group facts ------------------------------------------

m = "y".match(/(x)?(y)/)
if m
  v_local = m[2]
  v_local.nope
  m[2].nope
  w_local = m[0]
  w_local.nope
  m[1].upcase
end

# Unguarded match-call local reads: the nil-stripped receiver still folds the
# local's match-call facts (optional/out-of-range String?, required String).
m_open = "y".match(/(x)?(y)/)
v_open = m_open[1]
v_open.nope
v_open.upcase
m_open[3].nope
m_open[3].upcase
m_open[2].nope
m_open[0].nope
m_open[-1].nope
m_open[1].upcase

m_open_named = "y".match(/(?<o>x)?(?<b>y)/)
v_open_named = m_open_named[:o]
v_open_named.nope
v_open_named.upcase
m_open_named[:b].nope
m_open_named[:o].upcase

m_open_regexp = /(x)?(y)/.match("y")
m_open_regexp[1].upcase

# --- Controls and retraction controls --------------------------------------

if /(a)/ =~ s
  $1.upcase
end

if /(a)(b)/ =~ s
  Regexp.last_match(2).nope
end

if /(x)?(y)/ =~ s
  $~[1].upcase
end

if /(?<a>x)?(?<b>y)/ =~ s
  Regexp.last_match(:a).nope
end

if /(?<digits>[[:digit:]]+)/ =~ s
  puts 1 if digits.empty?
end

if /(?<t>[a-z]+)/i =~ s
  puts 1 if t == t.downcase
end

if s =~ /\A[[:digit:]]+\z/
  puts 1 if s.empty?
end
