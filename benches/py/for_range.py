# Bench: `for i in range(a, b)` over a list. A sieve of primes below 2M. Prints 148933.

def main():
    n = 2000000
    xs = []
    for _ in range(0, n):
        xs.append(True)
    i = 2
    while i * i < n:
        if xs[i]:
            for k in range(i, (n - 1) // i + 1):
                xs[k * i] = False
        i += 1
    count = 0
    for k in range(2, n):
        if xs[k]:
            count += 1
    print(count)

main()
