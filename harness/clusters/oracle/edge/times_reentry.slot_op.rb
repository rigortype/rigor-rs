# oracle-id: edge-matrix/times_reentry/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def times_reentry_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    2.times do
    dump_type(g[:k])
    g[:k] += 'b'
    end
  end

end

cells = Cells.new
cells.times_reentry_slot_op
puts "MATRIX_DONE"
