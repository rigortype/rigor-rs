# oracle-id: mut-soundness-matrix/rt-k2-method-returns-constant
# oracle-state: stale(#2499)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
class Reg
  ITEMS = ["a"]
  def self.registry = ITEMS
  def self.check = (puts "one" if ITEMS.size == 1)
end
Reg.registry << "b"
Reg.check
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
