# oracle-id: mut-soundness-matrix/floor-4016-nested-tuple
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(list) = list.map! { |inner| inner.map(&:to_s) }
end
def run(o)
  a = [[1, 2]]
  o.record(a)
  puts a.first.first.succ.upcase
  dump_type(a.dup)
end
run(Rewriter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
