# oracle-id: edge-matrix/while/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_slot(t = true)
    h = {}
    h[:k] ||= "a"
    i = 0
    while i < 2
    dump_type(h[:k])
    h[:k] = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.while_slot
puts "MATRIX_DONE"
