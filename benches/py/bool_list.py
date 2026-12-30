def main():
    n = 5000000
    xs = [True] * (n + 1)
    i = 2
    while i * i <= n:
        if xs[i]:
            j = i * i
            while j <= n:
                xs[j] = False
                j += i
        i += 1
    count = 0
    i = 2
    while i <= n:
        if xs[i]:
            count += 1
        i += 1
    print(count)


main()
