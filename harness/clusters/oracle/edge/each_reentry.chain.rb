# oracle-id: edge-matrix/each_reentry/chain
# oracle-state: stale(#3789)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_reentry_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    [1, 2].each do
    dump_type(o.r)
    o.r = 2
    end
  end

end

cells = Cells.new
cells.each_reentry_chain
puts "MATRIX_DONE"
