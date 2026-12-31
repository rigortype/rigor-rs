# oracle-id: mut-soundness-matrix/open-3331-union
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Hash[Symbol, Dynamic[top]]"]
# oracle-from: 3331
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Clearer2
  def foo(h) = h[:a] = nil
end
def run(o, c)
  h = c ? { a: true } : { a: true, b: 1 }
  o.foo(h)
  puts 1 if h[:a]
  dump_type(h.dup)
end
run(Clearer2.new, ARGV.empty?)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
