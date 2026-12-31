# oracle-id: run-point-matrix/bt-eager-map-control
# oracle-state: sound
# oracle-fires: flow.always-truthy-condition@6
# oracle-from: 3752
# oracle-class: block-timing
require "rigor/testing"
include Rigor::Testing
def probe
  armed = false
  hit = false
  [1, 2, 3].map { |_l| hit = armed; 1 }
  armed = true
  hit ? :yes : :no
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
