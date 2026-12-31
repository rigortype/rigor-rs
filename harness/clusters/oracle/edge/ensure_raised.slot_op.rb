# oracle-id: edge-matrix/ensure_raised/slot_op
# oracle-state: sound
# oracle-dump: "ab"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    begin
    begin
    g[:k] += 'b'
    Integer('x')
    ensure
    dump_type(g[:k])
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_slot_op
puts "MATRIX_DONE"
