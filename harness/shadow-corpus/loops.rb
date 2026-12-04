while flag
  y = 1
end
y

d = 1
while flag
  d += 2
end
d

w = 0
while flag
  if other
    w = 1
    next
  end
end
w

v = while true
  break 3
end
v

x = flag ? "s" : nil
while x.nil?
end
x

xb = flag ? "s" : nil
while xb.nil?
  break
end
xb

for item in [1, "s"]
  item
end
item

flag2 = false
while cond
  flag2 = true
  break
end
flag2

u = 0
until flag
  u += 1
end
u

bm = 0
begin
  bm = 1
end while flag
bm

lv = loop do
  break 3
end
lv

lb = loop do
  block_local = 1
end
lb

ld = 1
loop do
  ld = 2
  break
end
ld

ba = false
while flag
  if other
    break(ba = true)
  end
end
ba

na = :none
while flag
  if other
    next(na = :odd)
  end
end
na

fw = 0
for fi in [1, 2]
  if other
    fw = fi
    next
  end
end
fw
