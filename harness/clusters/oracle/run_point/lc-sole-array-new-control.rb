# oracle-id: run-point-matrix/lc-sole-array-new-control
# oracle-state: sound
# oracle-fires: flow.always-truthy-condition@8
# oracle-from: 3779
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
class Idle
  def run = nil
end
def probe(n, other)
  xs = Array.new(n, 0)
  return :was_empty if xs.empty?
  other.run
  return :emptied if xs.size == 0
  :kept
end
p probe(2, Idle.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
