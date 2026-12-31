# oracle-id: mut-soundness-matrix/open-2667-hook-definer
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["{ format: Dynamic[top] }"]
# oracle-from: 2667
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
module Conc
  def self.included(b) = b.class_eval { define_method(:print) { |h| h[:format] = "json" } }
end
class Job
  include Conc
  def run
    o = { format: "text" }
    print(o)
    puts "json" if o[:format] == "json"
    dump_type(o.dup)
  end
end
Job.new.run
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
