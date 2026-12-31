# oracle-id: edge-matrix/control_straight_line/ivar
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_ivar(t = true)
    @x_control_straight_line_ivar = "a"
    @x_control_straight_line_ivar = 2
    dump_type(@x_control_straight_line_ivar)
  end

end

cells = Cells.new
cells.control_straight_line_ivar
puts "MATRIX_DONE"
