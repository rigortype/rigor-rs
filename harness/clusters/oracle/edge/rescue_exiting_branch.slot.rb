# oracle-id: edge-matrix/rescue_exiting_branch/slot
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_exiting_branch_slot(t = true)
    h = {}
    h[:k] ||= "a"
    begin
    if t
    h[:k] = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(h[:k])
    end
  end

end

cells = Cells.new
cells.rescue_exiting_branch_slot
puts "MATRIX_DONE"
