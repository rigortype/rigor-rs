# Upstream #3477 (v0.4.9) — a `return` in the block of `send` / `__send__` /
# `public_send` naming `define_method` by a literal exits the defined
# method, not the frame whose `ensure` is scanned, so it is not reported.
class E195
  begin
  ensure
    send(:define_method, :a) { return 1 }          # silent
    __send__(:define_method, :b) { return 1 }      # silent
    public_send(:define_method, :c) { return 1 }   # silent
    send("define_method", :d) { return 1 }         # silent
    self.class.send(:define_method, :e) { return 1 } # silent
    define_method(:f) { return 1 }                 # silent
  end
end

# Controls: a computed name, another literal name, a plain block, `proc`.
def y195(name)
  begin
  ensure
    send(name, :g) { return 2 }                    # reported
    send(:each, :h) { return 3 }                   # reported
    [1].each { return 4 }                          # reported
    proc { return 5 }                              # reported
    -> { return 6 }                                # silent
    return 7                                       # reported
  end
end

# A block-pass argument is no barrier: only a literal block is one
# (`call_node.block.is_a?(Prism::BlockNode)`).
class F195
  begin
  ensure
    send(:define_method, :a, &(proc { return 1 }))   # reported
    define_method(:b, &(proc { return 2 }))          # reported
    define_method(:c) { return 3 }                   # silent
  end
end
