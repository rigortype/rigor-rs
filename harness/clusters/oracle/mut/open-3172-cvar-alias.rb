# oracle-id: mut-soundness-matrix/open-3172-cvar-alias
# oracle-state: stale(#3172)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: 3172
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class C3
  @@a = [0]
  [1].each { b = @@a; b << 1 }
  puts "a" if @@a.last == 1
end
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
