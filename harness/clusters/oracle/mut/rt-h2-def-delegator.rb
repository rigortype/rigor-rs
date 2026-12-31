# oracle-id: mut-soundness-matrix/rt-h2-def-delegator
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
require "forwardable"
class Store
  extend Forwardable
  def_delegator :@store, :push, :put
  def initialize = (@store = [])
  def items = @store
end
s = Store.new
a = [1]
s.put(a)
s.items.first << "s"
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
