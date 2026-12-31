# oracle-id: edge-matrix/after_rescue_returning_body/cvar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: 2 | Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_returning_body_cvar(t = true)
    @@x_after_rescue_returning_body_cvar = "a"
    begin
    @@x_after_rescue_returning_body_cvar = 2
    Integer('x')
    return
    rescue ArgumentError
    end
    dump_type(@@x_after_rescue_returning_body_cvar)
  end

end

cells = Cells.new
cells.after_rescue_returning_body_cvar
puts "MATRIX_DONE"
