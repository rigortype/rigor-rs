# oracle-id: edge-matrix/ensure_raised_before_write/slot_op
# oracle-state: stale(#3106)
# oracle-dump: "ab"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_before_write_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    begin
    begin
    Integer('x')
    g[:k] += 'b'
    ensure
    dump_type(g[:k])
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_before_write_slot_op
puts "MATRIX_DONE"
