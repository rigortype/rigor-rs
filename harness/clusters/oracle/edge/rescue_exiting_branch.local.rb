# oracle-id: edge-matrix/rescue_exiting_branch/local
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_exiting_branch_local(t = true)
    x = "a"
    begin
    if t
    x = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(x)
    end
  end

end

cells = Cells.new
cells.rescue_exiting_branch_local
puts "MATRIX_DONE"
