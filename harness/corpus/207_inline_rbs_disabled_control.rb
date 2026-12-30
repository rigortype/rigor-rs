# Issue #1465 — `# rbs_inline: disabled` opts the file out of the decline.
# rbs_inline: disabled
class InlineDisabledControl
  #: () -> untyped
  def a = 1
end
InlineDisabledControl.new.a.nope
