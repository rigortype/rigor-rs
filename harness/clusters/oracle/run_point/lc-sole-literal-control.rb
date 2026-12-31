# oracle-id: run-point-matrix/lc-sole-literal-control
# oracle-state: sound
# oracle-fires: flow.always-truthy-condition@10
# oracle-from: 3779
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
class Idle
  def run = nil
end
def probe(a, other)
  xs = []
  xs << a
  other.run
  return :was_empty if xs.empty?
  other.run
  return :emptied if xs.size == 0
  :kept
end
p probe(1, Idle.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
