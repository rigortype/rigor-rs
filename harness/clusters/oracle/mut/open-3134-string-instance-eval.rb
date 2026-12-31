# oracle-id: mut-soundness-matrix/open-3134-string-instance-eval
# oracle-state: stale(#3134)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: 3134
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class C
  @@s = [0]
  instance_eval("@@s << 5")
  puts "a" if @@s.last == 5
end
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
