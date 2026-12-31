# oracle-id: mut-soundness-matrix/open-3124-global-shift
# oracle-state: stale(#3124)
# oracle-fires: flow.always-truthy-condition@3
# oracle-from: 3124
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
$r = [0, 1]
[1].each { $r.shift }
puts "a" if $r.size == 1
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
