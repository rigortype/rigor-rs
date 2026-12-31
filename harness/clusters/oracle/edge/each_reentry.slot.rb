# oracle-id: edge-matrix/each_reentry/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_reentry_slot(t = true)
    h = {}
    h[:k] ||= "a"
    [1, 2].each do
    dump_type(h[:k])
    h[:k] = 2
    end
  end

end

cells = Cells.new
cells.each_reentry_slot
puts "MATRIX_DONE"
