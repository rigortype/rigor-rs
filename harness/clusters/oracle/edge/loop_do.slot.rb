# oracle-id: edge-matrix/loop_do/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def loop_do_slot(t = true)
    h = {}
    h[:k] ||= "a"
    i = 0
    loop do
    dump_type(h[:k])
    h[:k] = 2
    i += 1
    break if i > 1
    end
  end

end

cells = Cells.new
cells.loop_do_slot
puts "MATRIX_DONE"
