# oracle-id: run-point-matrix/cb-later-string-lambda
# oracle-state: withheld(later-write-capture)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3759
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  handler = nil
  hook = lambda do
    dump_type(handler)
    handler.upcase
  end
  handler = "ok"
  hook.call
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
