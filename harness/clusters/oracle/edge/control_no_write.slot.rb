# oracle-id: edge-matrix/control_no_write/slot
# oracle-state: sound
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_slot(t = true)
    h = {}
    h[:k] ||= "a"
    dump_type(h[:k])
  end

end

cells = Cells.new
cells.control_no_write_slot
puts "MATRIX_DONE"
