# oracle-id: edge-matrix/rescue/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    begin
    g[:k] += 'b'
    Integer('x')
    rescue ArgumentError
    dump_type(g[:k])
    end
  end

end

cells = Cells.new
cells.rescue_slot_op
puts "MATRIX_DONE"
