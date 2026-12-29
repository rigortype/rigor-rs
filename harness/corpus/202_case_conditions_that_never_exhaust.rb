# Upstream #3446 (v0.4.9), the controls of fixture 198 — PR #1406 review,
# B-1. A String literal, a Regexp and a String range do not shrink the
# subject on their falsey edge (`Narrowing.case_when_types`), so a `case`
# made only of them never exhausts its subject and keeps its `nil` arm,
# whatever the subject is: an ivar, a constant, a global, a local the port
# cannot type.
class A202
  def initialize(k) = @k = k

  def ivar_subject
    r = case @k when "a" then "i" when "b" then "s" end
    r.upcase                 # possible nil
  end

  def ivar_clause_writes
    case @k
    when "a" then z = "i"
    when "b" then z = "s"
    end
    z.upcase                 # possible nil
  end
end

os202 = case RUBY_PLATFORM when /darwin/ then "mac" when /linux/ then "linux" end
os202.upcase                 # possible nil

def ext202(p)
  x = File.extname(p)
  case x
  when ".rb" then lang = "ruby"
  when ".py" then lang = "python"
  end
  lang.upcase                # possible nil
end

def call202(o)
  x = o.kind
  case x
  when "a" then z = "i"
  when "b" then z = "s"
  end
  z.upcase                   # possible nil
end

def range202(o)
  x = o.name
  r = case x when "a".."m" then "low" when /z/ then "z" end
  r.upcase                   # possible nil
end

def global202
  r = case $PROGRAM_NAME when "irb" then "i" when /rake/ then "r" end
  r.upcase                   # possible nil
end

# The retraction stays: a class or a literal that can narrow.
def exhaust202(s)
  x = s ? 1 : "a"
  r = case x when Integer then "i" when String then "s" end
  r.upcase                   # silent
  y = s ? :a : :b
  q = case y when :a then "a" when :b then "b" end
  q.upcase                   # silent
end
