# oracle-id: run-point-matrix/cb-hash-default-proc
# oracle-state: stale(#3779)
# oracle-fires: flow.always-truthy-condition@6
# oracle-from: 3779
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  count = 0
  h = Hash.new { |hash, k| count += 1; hash[k] = k }
  count = 0
  h[1]
  count == 0 ? :zero : :some
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
