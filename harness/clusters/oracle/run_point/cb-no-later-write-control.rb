# oracle-id: run-point-matrix/cb-no-later-write-control
# oracle-state: sound
# oracle-fires: call.undefined-method@4
# oracle-from: 3779
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  handler = nil
  hook = proc do
    handler.upcase
  end
  hook.call
end
begin
  probe
rescue NoMethodError => e
  puts "MATRIX_RAISED #{e.class}"
end
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
