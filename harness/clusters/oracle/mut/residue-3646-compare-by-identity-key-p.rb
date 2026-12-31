# oracle-id: mut-soundness-matrix/residue-3646-compare-by-identity-key-p
# oracle-state: stale(#3646)
# oracle-fires: flow.always-truthy-condition@7
# oracle-from: 3646
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Identifier
  def by_identity(h) = h.compare_by_identity
end
def run(o)
  h = { "name" => "x" }
  o.by_identity(h)
  puts "gone" unless h.key?("name")
end
run(Identifier.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
