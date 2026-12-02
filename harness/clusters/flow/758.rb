# Issue: rigor-rs#758 (https://github.com/rigortype/rigor-rs/issues/758)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `flow.unreachable-branch@5:15`, `call.undefined-method@9:7`, `flow.always-truthy-condition@8:10`, `flow.dead-assignment@3:3`; port: same set minus `flow.always-truthy-condition@8:10`
#   reference: `flow.unreachable-branch@5:15`, `call.undefined-method@9:7`, `flow.always-truthy-condition@8:10`, `flow.dead-assignment@3:3`.

def f(c)
  t = 1
  pr = -> { @y = 1 }
  while c
    if false; t = nil; end
    @y = [@y]
  end
  unless t
    1.no_such_method
  end
end
