# oracle-id: edge-matrix/after_rescue_returning_body/ivar_set
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: 2 | Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_returning_body_ivar_set(t = true)
    @y_after_rescue_returning_body_ivar_set = "a"
    begin
    instance_variable_set(:@y_after_rescue_returning_body_ivar_set, 2)
    Integer('x')
    return
    rescue ArgumentError
    end
    dump_type(@y_after_rescue_returning_body_ivar_set)
  end

end

cells = Cells.new
cells.after_rescue_returning_body_ivar_set
puts "MATRIX_DONE"
