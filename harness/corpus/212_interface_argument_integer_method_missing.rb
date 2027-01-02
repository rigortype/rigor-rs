# Issue #1522 (upstream #3597): a project `Integer#method_missing` answers the
# `_Closable` interface (`call.undefined-method` declines the argument's
# class), so both the one-overload and the multi-overload interface checks stay
# silent. `Object.new` and the `String` parameter are the must-still-fire
# controls.
class Integer
  def method_missing(name, *args); end
end

Window.new.shut(1)
Window.new.shut_multi(1)
Window.new.shut(Object.new)
Window.new.take_str(1)
