# oracle-id: run-point-matrix/bt-lazy-select
# oracle-state: withheld(escaping-closure-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3752
# oracle-class: block-timing
require "rigor/testing"
include Rigor::Testing
def probe
  armed = false
  hit = false
  e = [1, 2, 3].lazy.select { |_l| hit = armed; true }
  armed = true
  e.to_a
  dump_type(hit)
  hit ? :yes : :no
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
