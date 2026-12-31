# oracle-id: run-point-matrix/cb-called-before-later-write
# oracle-state: withheld(later-write-capture)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3779
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  handler = nil
  hook = lambda do
    dump_type(handler)
    handler.upcase
  end
  hook.call
  handler = "x"
  hook
end
begin
  probe
rescue NoMethodError => e
  puts "MATRIX_RAISED #{e.class}"
end
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
