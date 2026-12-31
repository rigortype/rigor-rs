# oracle-id: mut-soundness-matrix/open-3126-special-global
# oracle-state: stale(#3126)
# oracle-fires: flow.always-truthy-condition@3
# oracle-from: 3126
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
$; = +","
[1].each { $; << "y" }
puts "a" if $; == ",y"
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
