# Bench: an optional, an object or a tuple that is only read where it was made. CPython counterpart of
# benches/chz/virtual_obj.chz. Prints the same number.

class P:
    __slots__ = ("x", "y")

    def __init__(self, x, y):
        self.x = x
        self.y = y


def coalesce(m, k):
    t = 0
    i = 0
    while i < 1000000:
        t += m.get(k, 1)
        i += 1
    return t


def arms(m):
    t = 0
    i = 0
    while i < 1000000:
        v = m.get(1)
        if v is not None:
            t += v
        else:
            t += 1
        i += 1
    return t


def guard(m):
    t = 0
    i = 0
    while i < 1000000:
        v = m.get(1)
        if v is None:
            return 0
        t += v
        i += 1
    return t


def literal():
    t = 0
    i = 0
    while i < 1000000:
        v = i
        if v is not None:
            t += v
        else:
            t += 1
        i += 1
    return t


def local():
    t = 0
    i = 0
    while i < 1000000:
        p = P(i, 1)
        t += p.x
        i += 1
    return t


def pair():
    t = 0
    i = 0
    while i < 1000000:
        a, b = (i, 1)
        t += a + b
        i += 1
    return t


def main():
    m = {1: 10}
    # `?` has no twin of its own: `guard` runs twice.
    total = coalesce(m, 1) + coalesce(m, 2) + arms(m) + guard(m) + guard(m)
    total += literal() + local() + pair()
    print(total)


main()
