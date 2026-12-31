# oracle-id: edge-matrix/while_exit_break/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: 2 | Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_slot(t = true)
    h = {}
    h[:k] ||= "a"
    while t
    h[:k] = 2
    break
    end
    dump_type(h[:k])
  end

end

cells = Cells.new
cells.while_exit_break_slot
puts "MATRIX_DONE"
