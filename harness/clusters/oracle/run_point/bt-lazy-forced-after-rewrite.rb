# oracle-id: run-point-matrix/bt-lazy-forced-after-rewrite
# oracle-state: stale(#1282)
# oracle-fires: flow.always-truthy-condition@6
# oracle-from: 3752, 1282
# oracle-class: block-timing
require "rigor/testing"
include Rigor::Testing
def probe
  hit = nil
  e = [1, 2, 3].lazy.map { |_l| hit = true; 1 }
  hit = false
  e.to_a
  hit ? :yes : :no
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
