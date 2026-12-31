# oracle-id: edge-matrix/for/chain
# oracle-state: stale(#3343)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    for _i in [1, 2]
    dump_type(o.r)
    o.r = 2
    end
  end

end

cells = Cells.new
cells.for_chain
puts "MATRIX_DONE"
