# oracle-id: edge-matrix/each_exit_break/chain
# oracle-state: stale(#2923)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_break_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    [1, 2].each do
    if t
    o.r = 2
    break
    end
    end
    dump_type(o.r)
  end

end

cells = Cells.new
cells.each_exit_break_chain
puts "MATRIX_DONE"
