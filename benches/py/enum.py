# Bench: enum construction + match dispatch throughput. Behavior-identical to benches/chz/enum.chz: a
# variant is a class with `__slots__`, matched with a class pattern.


class Circle:
    __slots__ = ("r",)
    __match_args__ = ("r",)

    def __init__(self, r):
        self.r = r


class Rect:
    __slots__ = ("w", "h")
    __match_args__ = ("w", "h")

    def __init__(self, w, h):
        self.w = w
        self.h = h


class Dot:
    __slots__ = ()


DOT = Dot()


def area(s):
    match s:
        case Circle(r):
            return r * r
        case Rect(w, h):
            return w * h
        case Dot():
            return 0


def main():
    total = 0
    i = 0
    while i < 3000000:
        s = Circle(i)
        total += area(s)
        s2 = Rect(i, 2)
        total += area(s2)
        s3 = DOT
        total += area(s3)
        i += 1
    print(total)


main()
