# Issue #1522 (upstream #3597): the project's `Integer#close` answers the
# `_Closable` interface, so both the one-overload and the multi-overload
# interface checks stay silent (`call.undefined-method` reports nothing on the
# argument). `Object.new` and the `String` parameter are the must-still-fire
# controls.
class Integer
  def close; end
end

Window.new.shut(1)
Window.new.shut_multi(1)
Window.new.shut(Object.new)
Window.new.take_str(1)
