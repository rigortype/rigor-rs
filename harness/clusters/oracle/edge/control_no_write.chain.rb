# oracle-id: edge-matrix/control_no_write/chain
# oracle-state: sound
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_no_write_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    dump_type(o.r)
  end

end

cells = Cells.new
cells.control_no_write_chain
puts "MATRIX_DONE"
