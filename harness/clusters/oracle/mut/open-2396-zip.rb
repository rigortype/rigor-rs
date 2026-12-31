# oracle-id: mut-soundness-matrix/open-2396-zip
# oracle-state: stale(#2396)
# oracle-fires: flow.always-truthy-condition@3
# oracle-from: 2396
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = [[1]]
a.zip([0]).each { |x, _| x << 2 }
puts "one" if a[0].size == 1
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
