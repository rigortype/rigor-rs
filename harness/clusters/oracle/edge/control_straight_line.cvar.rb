# oracle-id: edge-matrix/control_straight_line/cvar
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_cvar(t = true)
    @@x_control_straight_line_cvar = "a"
    @@x_control_straight_line_cvar = 2
    dump_type(@@x_control_straight_line_cvar)
  end

end

cells = Cells.new
cells.control_straight_line_cvar
puts "MATRIX_DONE"
