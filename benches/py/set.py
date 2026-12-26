# Bench: a set of 1000 ints. CPython counterpart of benches/chz/set.chz. Prints 3000000.

def main():
    s = set()
    total = 0
    for _ in range(1000):
        for i in range(1000):
            if i not in s:
                s.add(i)
                total += 1
        for i in range(1000):
            if s.__contains__(i):
                total += 1
        for i in range(1000):
            if i in s:
                total += 1
        for i in range(1000):
            s.discard(i)
        total += len(s)
    print(total)

main()
