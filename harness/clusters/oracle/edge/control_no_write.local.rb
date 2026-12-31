# oracle-id: edge-matrix/control_no_write/local
# oracle-state: sound
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_local(t = true)
    x = "a"
    dump_type(x)
  end

end

cells = Cells.new
cells.control_no_write_local
puts "MATRIX_DONE"
