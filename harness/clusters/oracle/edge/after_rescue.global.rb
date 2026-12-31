# oracle-id: edge-matrix/after_rescue/global
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: 2 | Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_global(t = true)
    $em_after_rescue_global = "a"
    begin
    $em_after_rescue_global = 2
    Integer('x')
    rescue ArgumentError
    end
    dump_type($em_after_rescue_global)
  end

end

cells = Cells.new
cells.after_rescue_global
puts "MATRIX_DONE"
