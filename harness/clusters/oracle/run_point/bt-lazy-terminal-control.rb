# oracle-id: run-point-matrix/bt-lazy-terminal-control
# oracle-state: sound
# oracle-fires: flow.always-truthy-condition@6
# oracle-from: 3752
# oracle-class: block-timing
require "rigor/testing"
include Rigor::Testing
def probe
  armed = false
  hit = false
  [1, 2, 3].lazy.select { |l| l > 1 }.each { |_l| hit = armed }
  armed = true
  hit ? :yes : :no
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
