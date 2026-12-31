# oracle-id: edge-matrix/each_exit/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: 2 | Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_slot(t = true)
    h = {}
    h[:k] ||= "a"
    [1, 2].each do
    h[:k] = 2
    end
    dump_type(h[:k])
  end

end

cells = Cells.new
cells.each_exit_slot
puts "MATRIX_DONE"
