# oracle-id: edge-matrix/begin_end_while/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def begin_end_while_slot(t = true)
    h = {}
    h[:k] ||= "a"
    i = 0
    begin
    dump_type(h[:k])
    h[:k] = 2
    i += 1
    end while i < 2
  end

end

cells = Cells.new
cells.begin_end_while_slot
puts "MATRIX_DONE"
