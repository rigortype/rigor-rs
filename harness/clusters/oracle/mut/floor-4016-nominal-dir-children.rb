# oracle-id: mut-soundness-matrix/floor-4016-nominal-dir-children
# oracle-state: stale(#601)
# oracle-fires: call.undefined-method@7
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Rewriter
  def record(list) = list.map!(&:to_sym)
end
def run(o)
  xs = Dir.children("/")
  o.record(xs)
  puts xs.first.to_proc unless xs.empty?
end
run(Rewriter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
