# oracle-id: edge-matrix/rescue/local
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_local(t = true)
    x = "a"
    begin
    x = 2
    Integer('x')
    rescue ArgumentError
    dump_type(x)
    end
  end

end

cells = Cells.new
cells.rescue_local
puts "MATRIX_DONE"
