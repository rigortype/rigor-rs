# oracle-id: mut-soundness-matrix/floor-4016-derived-return
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(list) = list.map!(&:to_s)
end
def pick(o)
  a = [1, 2]
  o.record(a)
  r = a.first.succ
  dump_type(a.dup)
  r
end
def run(o)
  puts pick(o).upcase
end
run(Rewriter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
