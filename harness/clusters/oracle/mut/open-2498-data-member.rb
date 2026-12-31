# oracle-id: mut-soundness-matrix/open-2498-data-member
# oracle-state: stale(#2498)
# oracle-fires: flow.always-truthy-condition@5, flow.always-truthy-condition@6
# oracle-from: 2498
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
A = Data.define(:items, :name)
a = A.new(items: [1], name: +"ab")
a.items << 2
a.name.upcase!
puts "one" if a.items.size == 1
puts "ab" if a.name == "ab"
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
