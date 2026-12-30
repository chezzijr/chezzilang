//! 10 000 CPU-bound fibers, each a bounded loop and one `Shared.update`. The program prints 10000.

pub const CPU_FIBERS: &str = "\
import Shared from std.concurrency

fn work(s: Shared[int]) {
    i := 0
    while i < 100 {
        i += 1
    }
    s.update(fn(x): x + 1)
}

fn main() {
    s := Shared(0)
    parallel {
        for _ in 0..10000 {
            spawn work(s)
        }
    }
    print(s.get())
}

main()
";
