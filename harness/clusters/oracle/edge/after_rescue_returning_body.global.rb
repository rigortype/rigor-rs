# oracle-id: edge-matrix/after_rescue_returning_body/global
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: 2 | Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_returning_body_global(t = true)
    $em_after_rescue_returning_body_global = "a"
    begin
    $em_after_rescue_returning_body_global = 2
    Integer('x')
    return
    rescue ArgumentError
    end
    dump_type($em_after_rescue_returning_body_global)
  end

end

cells = Cells.new
cells.after_rescue_returning_body_global
puts "MATRIX_DONE"
