# oracle-id: run-point-matrix/bt-lazy-later-read
# oracle-state: withheld(later-write-capture)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3752, 3759
# oracle-class: block-timing
require "rigor/testing"
include Rigor::Testing
def probe
  handler = nil
  e = [1].lazy.map do |l|
    dump_type(handler.lambda?)
    handler.call(l)
  end
  handler = ->(x) { x + 1 }
  e.to_a
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
