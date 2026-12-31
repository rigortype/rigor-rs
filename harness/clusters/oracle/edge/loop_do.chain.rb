# oracle-id: edge-matrix/loop_do/chain
# oracle-state: stale(#3789)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def loop_do_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    i = 0
    loop do
    dump_type(o.r)
    o.r = 2
    i += 1
    break if i > 1
    end
  end

end

cells = Cells.new
cells.loop_do_chain
puts "MATRIX_DONE"
