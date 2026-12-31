# oracle-id: edge-matrix/rescue_exiting_branch/cvar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_exiting_branch_cvar(t = true)
    @@x_rescue_exiting_branch_cvar = "a"
    begin
    if t
    @@x_rescue_exiting_branch_cvar = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(@@x_rescue_exiting_branch_cvar)
    end
  end

end

cells = Cells.new
cells.rescue_exiting_branch_cvar
puts "MATRIX_DONE"
