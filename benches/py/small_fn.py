# Bench: calls to small functions. Behavior-identical to benches/chz/small_fn.chz.


class By:
    __slots__ = ("n",)
    __match_args__ = ("n",)

    def __init__(self, n):
        self.n = n


class Stay:
    __slots__ = ()


class Counter:
    __slots__ = ("n",)

    def __init__(self, n):
        self.n = n


def add(a, b):
    return a + b


def larger(a, b):
    if a > b:
        return a
    return b


def size(s):
    match s:
        case By(n):
            return n
        case Stay():
            return 0


def bump(c, k):
    c.n = c.n + k


def straight(steps):
    total = 0
    i = 0
    while i < steps:
        total = add(total, i)
        i += 1
    return total


def branch(steps):
    total = 0
    i = 0
    while i < steps:
        total += larger(i, 7)
        i += 1
    return total


def on_enum(steps):
    by = By(3)
    stay = Stay()
    total = 0
    i = 0
    while i < steps:
        total += size(by)
        total += size(stay)
        i += 1
    return total


def write(steps):
    c = Counter(0)
    i = 0
    while i < steps:
        bump(c, 1)
        i += 1
    return c.n


def main():
    steps = 5000000
    print(straight(steps))
    print(branch(steps))
    print(on_enum(steps))
    print(write(steps))


main()
