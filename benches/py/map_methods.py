# Bench: the dict methods with an int key, 1000 keys. CPython counterpart of
# benches/chz/map_methods.chz. Prints 501500000.

def main():
    m = {}
    total = 0
    for _ in range(1000):
        for i in range(1000):
            m[i] = i
        for i in range(1000):
            if m.__contains__(i):
                total += 1
        for i in range(1000):
            if i in m:
                total += 1
        for i in range(1000):
            total += m.get(i, 0)
        for i in range(1000):
            m.pop(i, None)
        total += len(m)
    print(total)

main()
