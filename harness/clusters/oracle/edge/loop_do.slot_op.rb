# oracle-id: edge-matrix/loop_do/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def loop_do_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    i = 0
    loop do
    dump_type(g[:k])
    g[:k] += 'b'
    i += 1
    break if i > 1
    end
  end

end

cells = Cells.new
cells.loop_do_slot_op
puts "MATRIX_DONE"
