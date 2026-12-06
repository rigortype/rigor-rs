# Issue: rigor-rs#961 (https://github.com/rigortype/rigor-rs/issues/961)
# Subcluster: Kd
# probe-project: 961-2
# Row provenance: the PR #1135 review finding in the issue comments (RBS-only mixin
#   from project sig/; same external-entry residual as the issue's prepend row)
# Recorded reference/port tuples from the issue:
#   reference silent (Lib::Logger reached through the external-entry arm);
#     port master and #1135 fire call.undefined-method@4:22 for Logger

require "logger"
class Foo
  include Lib
  def m = Logger.new.lib_only
end
