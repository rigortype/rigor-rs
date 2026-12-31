# oracle-id: mut-soundness-matrix/floor-4016-non-empty-refinement
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(list) = list.map!(&:to_sym)
end
def run(o)
  xs = Dir.children("/")
  return if xs.empty?
  o.record(xs)
  puts xs.first.succ.to_proc
  dump_type(xs.dup)
end
run(Rewriter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
