# Bench: float add and multiply, 3M steps of a damped spring. Prints true.

def main():
    x = 0.0
    v = 1.0
    i = 0
    while i < 3000000:
        a = 0.0 - x * 0.5
        v = v + a * 0.001
        x = x + v * 0.001
        i += 1
    print(str(x > -100.0).lower())

main()
