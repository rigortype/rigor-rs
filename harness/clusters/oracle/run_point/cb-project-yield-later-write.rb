# oracle-id: run-point-matrix/cb-project-yield-later-write
# oracle-state: withheld(later-write-capture)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3759
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def run_now = yield
def probe
  handler = nil
  run_now do
    dump_type(handler)
    handler.upcase
  end
  handler = "x"
end
begin
  probe
rescue NoMethodError => e
  puts "MATRIX_RAISED #{e.class}"
end
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
