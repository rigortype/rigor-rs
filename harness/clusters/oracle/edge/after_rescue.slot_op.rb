# oracle-id: edge-matrix/after_rescue/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    begin
    g[:k] += 'b'
    Integer('x')
    rescue ArgumentError
    end
    dump_type(g[:k])
  end

end

cells = Cells.new
cells.after_rescue_slot_op
puts "MATRIX_DONE"
