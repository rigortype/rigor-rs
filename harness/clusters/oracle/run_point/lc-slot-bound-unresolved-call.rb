# oracle-id: run-point-matrix/lc-slot-bound-unresolved-call
# oracle-state: stale(#3351)
# oracle-fires: flow.always-truthy-condition@11
# oracle-from: 3779
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
class Box
  attr_reader :items
  def initialize = @items = [0, 0]
  def run = @items.clear
end
def probe(other)
  xs = other.items
  return :not_array unless xs.is_a?(Array)
  return :was_empty if xs.empty?
  other.run
  return :emptied if xs.size == 0
  :kept
end
p probe(Box.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
