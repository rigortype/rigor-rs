# oracle-id: mut-soundness-matrix/open-2700-kept-argument
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 2700
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Reg
  def initialize = (@items = [])
  def register(x) = @items << x
  def items = @items
end
def m(reg)
  a = [1]
  reg.register(a)
  reg.items.first << "s"
  dump_type(a.dup)
  a.last.bytesize
end
puts m(Reg.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
