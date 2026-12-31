# oracle-id: run-point-matrix/ib-stored-block
# oracle-state: stale(#3779)
# oracle-dumps: ["\"io\""]
# oracle-from: 3779
# oracle-class: ivar-binding
require "rigor/testing"
include Rigor::Testing
class Bus
  def on_event(&block) = @block = block
  def fire = @block.call
end
class Conn
  def initialize = @io = "io"
  def drop = @io = nil
  def watch(bus)
    return unless @io
    bus.on_event { v = @io; dump_type(v) }
  end
end
c = Conn.new
b = Bus.new
c.watch(b)
c.drop
b.fire
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
