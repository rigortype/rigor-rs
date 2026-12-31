# oracle-id: mut-soundness-matrix/open-3331-untyped-receiver
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["{ a: Dynamic[top] }"]
# oracle-from: 3331
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Clearer
  def foo(h) = h[:a] = nil
end
def run(o)
  h = { a: true }
  o.foo(h)
  puts 1 if h[:a]
  dump_type(h.dup)
end
run(Clearer.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
