# oracle-id: edge-matrix/rescue_exiting_branch/chain
# oracle-state: withheld(untyped-attribute)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_exiting_branch_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    begin
    if t
    o.r = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(o.r)
    end
  end

end

cells = Cells.new
cells.rescue_exiting_branch_chain
puts "MATRIX_DONE"
