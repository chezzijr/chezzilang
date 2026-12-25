# Bench: deep recursion. The twin of benches/chz/recurse.chz.

def down(n):
    if n == 0:
        return 0
    return down(n - 1) + 1

def half(n):
    if n == 0:
        return 0.5
    return half(n - 1) + 0.5

def main():
    total = 0
    for _ in range(1000):
        total += down(900)
    ok = True
    for _ in range(9000):
        if half(100) != 50.5:
            ok = False
    print(total)
    print("true" if ok else "false")

main()
