# oracle-id: run-point-matrix/gb-lambda-control
# oracle-state: sound
# oracle-dumps: ["\"io\"?"]
# oracle-from: 3779
# oracle-class: global-binding
require "rigor/testing"
include Rigor::Testing
$io = "io"
def watch
  return unless $io
  -> { v = $io; dump_type(v) }
end
f = watch
$io = nil
f&.call
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
