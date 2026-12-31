# oracle-id: mut-soundness-matrix/rt-h1-zsuper
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
class Base
  def initialize(items) = items << "s"
end
class Sub < Base
  def initialize(items) = super
end
a = [1]
Sub.new(a)
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
