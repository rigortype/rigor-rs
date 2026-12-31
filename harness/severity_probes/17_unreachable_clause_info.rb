x = 1
case x
when String
  2
end
# expected-gap: flow.unreachable-clause has no port emitter; info under balanced
