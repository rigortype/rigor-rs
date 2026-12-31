# oracle-id: edge-matrix/rescue/slot
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_slot(t = true)
    h = {}
    h[:k] ||= "a"
    begin
    h[:k] = 2
    Integer('x')
    rescue ArgumentError
    dump_type(h[:k])
    end
  end

end

cells = Cells.new
cells.rescue_slot
puts "MATRIX_DONE"
