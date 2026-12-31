# oracle-id: edge-matrix/control_straight_line/ivar_set
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_ivar_set(t = true)
    @y_control_straight_line_ivar_set = "a"
    instance_variable_set(:@y_control_straight_line_ivar_set, 2)
    dump_type(@y_control_straight_line_ivar_set)
  end

end

cells = Cells.new
cells.control_straight_line_ivar_set
puts "MATRIX_DONE"
