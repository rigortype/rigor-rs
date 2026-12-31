# oracle-id: mut-soundness-matrix/open-3136-cvar-map-bang
# oracle-state: stale(#3136)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: 3136
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class C2
  @@a = ["x"]
  [1].each { @@a.map! { 1 } }
  puts "a" if @@a.first == 1
end
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
