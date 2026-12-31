# oracle-id: edge-matrix/control_no_write/global
# oracle-state: sound
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_global(t = true)
    $em_control_no_write_global = "a"
    dump_type($em_control_no_write_global)
  end

end

cells = Cells.new
cells.control_no_write_global
puts "MATRIX_DONE"
