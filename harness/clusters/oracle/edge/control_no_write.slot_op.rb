# oracle-id: edge-matrix/control_no_write/slot_op
# oracle-state: sound
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    dump_type(g[:k])
  end

end

cells = Cells.new
cells.control_no_write_slot_op
puts "MATRIX_DONE"
