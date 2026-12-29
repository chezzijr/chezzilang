# Bench: a small function or method that gives an optional value, read at once by its caller. CPython
# counterpart of benches/chz/option_fn.chz. Prints the same number.


class Toks:
    __slots__ = ("items", "pos")

    def __init__(self, items, pos):
        self.items = items
        self.pos = pos

    def peek(self):
        if self.pos >= len(self.items):
            return None
        return self.items[self.pos]


class Upto:
    __slots__ = ("n", "end")

    def __init__(self, n, end):
        self.n = n
        self.end = end

    def step(self):
        if self.n >= self.end:
            return None
        self.n += 1
        return self.n


def at_least_0(i):
    if i < 0:
        return None
    return i


def checked(i):
    if i < 0:
        raise ValueError("negative")
    return i


def coalesce():
    t = 0
    i = 0
    while i < 1000000:
        v = at_least_0(i)
        t += 1 if v is None else v
        i += 1
    return t


def tried():
    t = 0
    i = 0
    while i < 1000000:
        v = at_least_0(i)
        if v is None:
            return None
        t += v
        i += 1
    return t


def arms():
    t = 0
    i = 0
    while i < 1000000:
        try:
            t += checked(i)
        except ValueError:
            t += 1
        i += 1
    return t


def peeks(p):
    t = 0
    i = 0
    while i < 1000000:
        v = p.peek()
        t += 0 if v is None else v
        i += 1
    return t


def drained(it):
    t = 0
    while True:
        v = it.step()
        if v is None:
            return t
        t += v


def main():
    total = coalesce() + (tried() or 0) + arms()
    total += peeks(Toks([1, 2, 3], 1)) + drained(Upto(0, 1000000))
    print(total)


main()
