x = "a"
begin
  x = "b"
  raise
rescue
  x = "t"
end
x

y = "a"
begin
  y = "b"
  raise
rescue
  y
end
y

z = "a"
begin
  z = "b"
  z = "c"
  raise
rescue
  nil
end
z

begin
  raise ArgumentError
rescue ArgumentError => e
  e
end
e

w = "a"
begin
  w = "b"
  raise
rescue
  w = "t"
else
  w = "e"
end
w

xe = "a"
ye = nil
begin
  xe = "b"
  raise
rescue
  xe = "t"
ensure
  ye = "n"
end
xe
ye

tries = 0
begin
  tries += 1
  raise
rescue
  retry
end
tries

u = "x"
v = (u = "s") rescue "f"
u
v

begin
  raise
rescue => @err
  xi = @err
end
xi

begin
  raise
rescue => $err
  xg = $err
end
xg

outer = "a"
begin
  begin
    outer = "inner"
    raise
  rescue
    retry
  end
rescue
  outer = "caught"
end
outer

m = 0
begin
  m = 1
  raise
rescue
  m = 2
  retry if m == 2
end
m
