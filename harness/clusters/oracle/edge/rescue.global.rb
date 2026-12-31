# oracle-id: edge-matrix/rescue/global
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_global(t = true)
    $em_rescue_global = "a"
    begin
    $em_rescue_global = 2
    Integer('x')
    rescue ArgumentError
    dump_type($em_rescue_global)
    end
  end

end

cells = Cells.new
cells.rescue_global
puts "MATRIX_DONE"
