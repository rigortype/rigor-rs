# oracle-id: mut-soundness-matrix/d4-erb-binding
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 3578
# oracle-group: defect
require "rigor/testing"
include Rigor::Testing
require "erb"
def via_erb
  b = [1]
  ERB.new("<% b << 's' %>").result(binding)
  b.last.bytesize
  dump_type(b.dup)
end
p via_erb
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
