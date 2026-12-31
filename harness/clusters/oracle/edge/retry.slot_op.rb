# oracle-id: edge-matrix/retry/slot_op
# oracle-state: sound
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    n = 0
    begin
    dump_type(g[:k])
    g[:k] += 'b'
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_slot_op
puts "MATRIX_DONE"
