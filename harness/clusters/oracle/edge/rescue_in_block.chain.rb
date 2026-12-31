# oracle-id: edge-matrix/rescue_in_block/chain
# oracle-state: withheld(untyped-attribute)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_in_block_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    begin
    [1].each do
    o.r = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(o.r)
    end
  end

end

cells = Cells.new
cells.rescue_in_block_chain
puts "MATRIX_DONE"
