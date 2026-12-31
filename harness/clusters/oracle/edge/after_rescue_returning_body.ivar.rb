# oracle-id: edge-matrix/after_rescue_returning_body/ivar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: 2 | Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_returning_body_ivar(t = true)
    @x_after_rescue_returning_body_ivar = "a"
    begin
    @x_after_rescue_returning_body_ivar = 2
    Integer('x')
    return
    rescue ArgumentError
    end
    dump_type(@x_after_rescue_returning_body_ivar)
  end

end

cells = Cells.new
cells.after_rescue_returning_body_ivar
puts "MATRIX_DONE"
