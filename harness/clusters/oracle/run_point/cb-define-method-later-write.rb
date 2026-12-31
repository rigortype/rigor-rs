# oracle-id: run-point-matrix/cb-define-method-later-write
# oracle-state: withheld(later-write-capture)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3779
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
class Late
  flag = nil
  define_method(:shout) do
    dump_type(flag)
    flag.upcase
  end
  flag = "f"
end
p Late.new.shout
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
