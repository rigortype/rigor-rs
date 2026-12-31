# oracle-id: edge-matrix/control_straight_line/local
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_local(t = true)
    x = "a"
    x = 2
    dump_type(x)
  end

end

cells = Cells.new
cells.control_straight_line_local
puts "MATRIX_DONE"
