# oracle-id: mut-soundness-matrix/open-2434-tuple-return
# oracle-state: stale(#2434)
# oracle-fires: def.return-type-mismatch@2
# oracle-from: 2434
# oracle-group: open-issue
# oracle-project: projects/open-2434-tuple-return
require "rigor/testing"
include Rigor::Testing
class Foo
  def r
    s = ["x"]
    s << "y"
    s.pop
    s
  end
end
p Foo.new.r
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
