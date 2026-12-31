# oracle-id: mut-soundness-matrix/open-2704-interpolated-send
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array"]
# oracle-from: 2704
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def m(name)
  a = [1]
  a.send("#{name}", "s")
  a.last.bytesize
  dump_type(a.dup)
end
puts m("push")
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
