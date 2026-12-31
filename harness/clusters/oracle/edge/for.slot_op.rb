# oracle-id: edge-matrix/for/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    for _i in [1, 2]
    dump_type(g[:k])
    g[:k] += 'b'
    end
  end

end

cells = Cells.new
cells.for_slot_op
puts "MATRIX_DONE"
