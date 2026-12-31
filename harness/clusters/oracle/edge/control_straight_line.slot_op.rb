# oracle-id: edge-matrix/control_straight_line/slot_op
# oracle-state: sound
# oracle-dump: "ab"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    g[:k] += 'b'
    dump_type(g[:k])
  end

end

cells = Cells.new
cells.control_straight_line_slot_op
puts "MATRIX_DONE"
