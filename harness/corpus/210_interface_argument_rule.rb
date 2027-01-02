# Issue #1522 (upstream #3597): a project-authored interface parameter
# (`_Closable` in the sibling `210_interface_argument_rule.sig/iface.rbs`)
# refuses a non-nil argument whose class lacks the interface's method, exactly
# where `call.undefined-method` reports that method on the argument. Pure `nil`
# stays on the nil channel; aliases and core interfaces stay silent; the
# multi-overload channel applies the same `reports_call?` gate.

# Gaps closed: reference `call.argument-type-mismatch`, port was silent.
Window.new.shut(1)
Window.new.shut_opt(1)
Window.new.shut_union(1)
Window.new.shut(Object.new)
Window.new.shut("s")

# Controls that must stay: silent for a satisfying class, an alias, a core
# interface, and a pure-nil `_Closable?`; firing for the multi-overload control,
# the non-interface `String` parameter, and the nil channel.
Window.new.shut(Door.new)
Window.new.shut_core(1)
Window.new.shut_alias(1)
Window.new.shut_multi(1)
Window.new.take_str(1)
Window.new.shut(nil)
Window.new.shut_opt(nil)
