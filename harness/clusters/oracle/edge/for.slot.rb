# oracle-id: edge-matrix/for/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_slot(t = true)
    h = {}
    h[:k] ||= "a"
    for _i in [1, 2]
    dump_type(h[:k])
    h[:k] = 2
    end
  end

end

cells = Cells.new
cells.for_slot
puts "MATRIX_DONE"
