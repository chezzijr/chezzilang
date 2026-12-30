extern "C" {
#include "lib.h"
}
#include <algorithm>
#include <cerrno>
#include <cstring>
#include <limits>
#include <numeric>
#include <string>
#include <unistd.h>
#include <vector>

template <class T> static T same(T x) { return x; }
template <class T> static constexpr T lowest = std::numeric_limits<T>::min();
template <class T> static constexpr T highest = std::numeric_limits<T>::max();
static long (*stored)(long);
using List = std::vector<int64_t>;

extern "C" {
int8_t id_int8(int8_t x) { return same(x); }
int16_t id_int16(int16_t x) { return same(x); }
int32_t id_int32(int32_t x) { return same(x); }
int64_t id_int64(int64_t x) { return same(x); }
uint8_t id_uint8(uint8_t x) { return same(x); }
uint16_t id_uint16(uint16_t x) { return same(x); }
uint32_t id_uint32(uint32_t x) { return same(x); }
uint64_t id_uint64(uint64_t x) { return same(x); }
float id_float32(float x) { return same(x); }
double id_float(double x) { return same(x); }
bool not_bool(bool x) { return !x; }
long id_int(long x) { return same(x); }
double many(int8_t a, float b, int64_t c, double d, int16_t e, int32_t f, int64_t g, int64_t h, int64_t i, float j) {
    return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h + 9 * i + 10 * j;
}

All *all_new() {
    All *a = new All{lowest<int8_t>, lowest<int16_t>, lowest<int32_t>, lowest<int64_t>,
                     highest<uint8_t>, highest<uint16_t>, highest<uint32_t>, highest<uint64_t>,
                     0.5f, 0.1, true, nullptr, "text", -7};
    a->p = a;
    return a;
}
void all_free(All *a) { delete a; }
void *all_field(All *a, int32_t i) {
    void *f[] = {&a->i8, &a->i16, &a->i32, &a->i64, &a->u8, &a->u16, &a->u32, &a->u64,
                 &a->f32, &a->f64, &a->b, &a->p, &a->s, &a->l};
    return f[i];
}
bool all_eq(const All *a, const All *b) {
    return a->i8 == b->i8 && a->i16 == b->i16 && a->i32 == b->i32 && a->i64 == b->i64 && a->u8 == b->u8
        && a->u16 == b->u16 && a->u32 == b->u32 && a->u64 == b->u64 && a->f32 == b->f32 && a->f64 == b->f64
        && a->b == b->b && a->p == b->p && a->s == b->s && a->l == b->l;
}

Vec2 vec2_add(Vec2 a, Vec2 b) { return {a.x + b.x, a.y + b.y}; }
Mixed mixed_twice(Mixed m) { return {m.id * 2, m.w * 2}; }
Big big_swap(Big b) { return {b.b, b.a, mixed_twice(b.m), static_cast<int8_t>(-b.tag)}; }

const char *str_static() { static const std::string s = "héllo"; return s.c_str(); }
const char *str_null() { return nullptr; }
char *str_owned(const char *s) { return strdup(std::string(s).c_str()); }
char *str_owned_null() { return nullptr; }
long str_len(const char *s) { return static_cast<long>(std::string(s).size()); }

void fill(uint8_t *p, long n) { std::generate(p, p + n, [v = 255]() mutable { return static_cast<uint8_t>(v--); }); }
long sum_bytes(const uint8_t *p, long n) { return std::accumulate(p, p + n, 0L); }

long apply(long x, long (*f)(long)) { return f(x) + 1; }
double apply_mixed(double (*f)(int8_t, float, bool, const char *, void *), void *p) { return f(-5, 1.5f, true, "cb", p); }
void sort_int32(int32_t *p, long n, int32_t (*cmp)(int32_t, int32_t)) {
    std::sort(p, p + n, [cmp](int32_t a, int32_t b) { return cmp(a, b) < 0; });
}
void store_callback(long (*f)(long)) { stored = f; }
long fire(long x) { return stored(x); }

int32_t fail_with(int32_t e) { errno = e; return -1; }
int32_t pipe_open(int32_t *fds) { return pipe(fds); }
int32_t pipe_send(int32_t fd, uint8_t byte) { return static_cast<int32_t>(write(fd, &byte, 1)); }
int32_t pipe_take(int32_t fd) { uint8_t b; return read(fd, &b, 1) == 1 ? b : -1; }
void pipe_close(int32_t fd) { close(fd); }

void *list_new() { return new List(); }
void list_push(void *l, int64_t x) { static_cast<List *>(l)->push_back(x); }
int64_t list_sum(const void *l) { auto &v = *static_cast<const List *>(l); return std::accumulate(v.begin(), v.end(), int64_t{0}); }
void list_free(void *l) { delete static_cast<List *>(l); }

double sum_variadic(const char *kinds, ...) {
    va_list ap;
    va_start(ap, kinds);
    double t = 0;
    for (; *kinds; kinds++) switch (*kinds) {
        case 'l': t += static_cast<double>(va_arg(ap, long)); break;
        case 'd': t += va_arg(ap, double); break;
        case 'b': t += va_arg(ap, int); break;
        case 's': t += static_cast<double>(std::strlen(va_arg(ap, const char *))); break;
        case 'p': t += va_arg(ap, void *) != nullptr; break;
    }
    va_end(ap);
    return t;
}
}
