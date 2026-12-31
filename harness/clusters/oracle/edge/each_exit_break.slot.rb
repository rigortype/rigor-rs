# oracle-id: edge-matrix/each_exit_break/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: 2 | Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_break_slot(t = true)
    h = {}
    h[:k] ||= "a"
    [1, 2].each do
    if t
    h[:k] = 2
    break
    end
    end
    dump_type(h[:k])
  end

end

cells = Cells.new
cells.each_exit_break_slot
puts "MATRIX_DONE"
