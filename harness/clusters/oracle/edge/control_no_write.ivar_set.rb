# oracle-id: edge-matrix/control_no_write/ivar_set
# oracle-state: sound
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_ivar_set(t = true)
    @y_control_no_write_ivar_set = "a"
    dump_type(@y_control_no_write_ivar_set)
  end

end

cells = Cells.new
cells.control_no_write_ivar_set
puts "MATRIX_DONE"
