# oracle-id: edge-matrix/control_no_write/cvar
# oracle-state: sound
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_cvar(t = true)
    @@x_control_no_write_cvar = "a"
    dump_type(@@x_control_no_write_cvar)
  end

end

cells = Cells.new
cells.control_no_write_cvar
puts "MATRIX_DONE"
