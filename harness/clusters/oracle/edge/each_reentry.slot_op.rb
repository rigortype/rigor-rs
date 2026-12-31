# oracle-id: edge-matrix/each_reentry/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_reentry_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    [1, 2].each do
    dump_type(g[:k])
    g[:k] += 'b'
    end
  end

end

cells = Cells.new
cells.each_reentry_slot_op
puts "MATRIX_DONE"
