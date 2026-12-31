# oracle-id: edge-matrix/control_straight_line/global
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_global(t = true)
    $em_control_straight_line_global = "a"
    $em_control_straight_line_global = 2
    dump_type($em_control_straight_line_global)
  end

end

cells = Cells.new
cells.control_straight_line_global
puts "MATRIX_DONE"
