# Bench: fill a dict with 200000 ints, then remove them all, oldest first; 5 rounds. Prints 99999500000.

def main():
    total = 0
    for _ in range(5):
        m = {}
        i = 0
        while i < 200000:
            m[i] = i
            i += 1
        i = 0
        while i < 200000:
            total += m.pop(i)
            i += 1
        total += len(m)
    print(total)

main()
