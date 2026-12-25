# Bench: `for c in s` over a 44-character string, 60k times. Prints 240000.

def main():
    s = "the quick brown fox jumps over the lazy dog "
    n = 0
    i = 0
    while i < 60000:
        for c in s:
            if c == "o":
                n += 1
        i += 1
    print(n)

main()
