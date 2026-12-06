class Rooted
  def b; File.write("x", "y"); end
end
module App
  class Svc
    def run; ::Rooted.new.a; end
    def run2; Rooted.new.shadow; end
  end
end
