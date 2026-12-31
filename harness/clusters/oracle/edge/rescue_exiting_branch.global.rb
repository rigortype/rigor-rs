# oracle-id: edge-matrix/rescue_exiting_branch/global
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_exiting_branch_global(t = true)
    $em_rescue_exiting_branch_global = "a"
    begin
    if t
    $em_rescue_exiting_branch_global = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type($em_rescue_exiting_branch_global)
    end
  end

end

cells = Cells.new
cells.rescue_exiting_branch_global
puts "MATRIX_DONE"
