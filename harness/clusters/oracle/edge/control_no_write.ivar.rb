# oracle-id: edge-matrix/control_no_write/ivar
# oracle-state: sound
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_ivar(t = true)
    @x_control_no_write_ivar = "a"
    dump_type(@x_control_no_write_ivar)
  end

end

cells = Cells.new
cells.control_no_write_ivar
puts "MATRIX_DONE"
