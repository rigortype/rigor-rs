# oracle-id: run-point-matrix/cb-later-callable
# oracle-state: withheld(later-write-capture)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3759
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  cb = nil
  run = proc do
    dump_type(cb.lambda?)
    cb.call
  end
  cb = -> { :ok }
  run.call
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
