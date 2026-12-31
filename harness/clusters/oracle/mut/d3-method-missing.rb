# oracle-id: mut-soundness-matrix/d3-method-missing
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 3541
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
class Array
  def method_missing(name, *args) = name == :grow ? (self << "s") : super
  def respond_to_missing?(name, priv = false) = name == :grow || super
end
a = [1]
a.grow
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
