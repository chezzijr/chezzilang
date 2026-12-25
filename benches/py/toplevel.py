# Bench: a loop at module top level, 5M steps, whose variables are globals. Prints 14999995.

total = 0
i = 0
while i < 5000000:
    total += i % 7
    i += 1
print(total)
