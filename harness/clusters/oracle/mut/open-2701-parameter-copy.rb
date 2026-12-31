# oracle-id: mut-soundness-matrix/open-2701-parameter-copy
# oracle-state: stale(#2701)
# oracle-fires: call.undefined-method@6
# oracle-dumps: ["Array[Integer]"]
# oracle-from: 2701
# oracle-group: open-issue
# oracle-project: projects/open-2701-parameter-copy
require "rigor/testing"
include Rigor::Testing
class Copier
  def poke(p) = (p[0] = "x")
  def m(p)
    y = p
    poke(p)
    r = y[0].upcase
    dump_type(y.dup)
    r
  end
end
puts Copier.new.m([7])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
