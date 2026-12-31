# oracle-id: edge-matrix/each_exit/chain
# oracle-state: stale(#2923)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    [1, 2].each do
    o.r = 2
    end
    dump_type(o.r)
  end

end

cells = Cells.new
cells.each_exit_chain
puts "MATRIX_DONE"
