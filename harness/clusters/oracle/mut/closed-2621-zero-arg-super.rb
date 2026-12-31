# oracle-id: mut-soundness-matrix/closed-2621-zero-arg-super
# oracle-state: sound
# oracle-dumps: ["Array[Integer?]"]
# oracle-from: 2608, 2621
# oracle-group: closed-seam
# oracle-project: projects/closed-2621-zero-arg-super
require "rigor/testing"
include Rigor::Testing
class P
  def m(a) = a << nil
end
class Q < P
  def m(a)
    a.compact!
    super
    puts "nil" if a.last.nil?
    dump_type(a.dup)
  end
end
Q.new.m([1, nil])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
