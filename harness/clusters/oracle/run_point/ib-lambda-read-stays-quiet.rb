# oracle-id: run-point-matrix/ib-lambda-read-stays-quiet
# oracle-state: sound
# oracle-dumps: ["\"n\""]
# oracle-from: 3779
# oracle-class: ivar-binding
require "rigor/testing"
include Rigor::Testing
class Named
  def initialize = @name = nil
  def name! = (@name = "n"; self)
  def shout
    return unless @name
    lambda do
      v = @name
      dump_type(v)
      @name.upcase
    end
  end
end
p Named.new.name!.shout&.call
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
