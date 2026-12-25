# Bench: one of each everyday op per step, 500k steps. The twin of benches/chz/mixed_ops.chz.

class Counter:
    __slots__ = ("n",)

    def __init__(self, n):
        self.n = n

    def inc(self):
        self.n += 1


def main():
    c = Counter(0)
    xs = [0, 0, 0, 0]
    k = 3
    add = lambda x: x + k
    total = 0
    i = 0
    while i < 500000:
        if i > 5 and i < 499999:
            total += i & 7
        if not (i > 5):
            total += -i
        xs[i % 4] += i
        c.n += 1
        c.inc()
        a, b = (i, 1)
        total += a + b
        total += add(i)
        i += 1
    print(total + xs[0] + xs[1] + xs[2] + xs[3] + c.n)

main()
