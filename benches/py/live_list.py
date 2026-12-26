# Bench: one small object per step beside a live list of 400k ints. Prints 79999800000.

class P:
    __slots__ = ("a",)

    def __init__(self, a):
        self.a = a

def main():
    ys = [i for i in range(400000)]
    n = 0
    for y in ys:
        p = P(y)
        n += p.a
    print(n)

main()
