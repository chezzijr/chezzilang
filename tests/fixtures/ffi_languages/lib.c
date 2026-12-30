#include "lib.h"
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int8_t id_int8(int8_t x) { return x; }
int16_t id_int16(int16_t x) { return x; }
int32_t id_int32(int32_t x) { return x; }
int64_t id_int64(int64_t x) { return x; }
uint8_t id_uint8(uint8_t x) { return x; }
uint16_t id_uint16(uint16_t x) { return x; }
uint32_t id_uint32(uint32_t x) { return x; }
uint64_t id_uint64(uint64_t x) { return x; }
float id_float32(float x) { return x; }
double id_float(double x) { return x; }
bool not_bool(bool x) { return !x; }
long id_int(long x) { return x; }
double many(int8_t a, float b, int64_t c, double d, int16_t e, int32_t f, int64_t g, int64_t h, int64_t i, float j) {
    return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h + 9 * i + 10 * j;
}

All *all_new(void) {
    All *a = calloc(1, sizeof(All));
    *a = (All){INT8_MIN, INT16_MIN, INT32_MIN, INT64_MIN, UINT8_MAX, UINT16_MAX, UINT32_MAX, UINT64_MAX,
               0.5f, 0.1, true, a, "text", -7};
    return a;
}
void all_free(All *a) { free(a); }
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

Vec2 vec2_add(Vec2 a, Vec2 b) { return (Vec2){a.x + b.x, a.y + b.y}; }
Mixed mixed_twice(Mixed m) { return (Mixed){m.id * 2, m.w * 2}; }
Big big_swap(Big b) { return (Big){b.b, b.a, mixed_twice(b.m), (int8_t)-b.tag}; }

const char *str_static(void) { return "héllo"; }
const char *str_null(void) { return NULL; }
char *str_owned(const char *s) { return strdup(s); }
char *str_owned_null(void) { return NULL; }
long str_len(const char *s) { return (long)strlen(s); }

void fill(uint8_t *p, long n) { for (long i = 0; i < n; i++) p[i] = (uint8_t)(255 - i); }
long sum_bytes(const uint8_t *p, long n) { long t = 0; for (long i = 0; i < n; i++) t += p[i]; return t; }

static long (*stored)(long);
long apply(long x, long (*f)(long)) { return f(x) + 1; }
double apply_mixed(double (*f)(int8_t, float, bool, const char *, void *), void *p) { return f(-5, 1.5f, true, "cb", p); }
void sort_int32(int32_t *p, long n, int32_t (*cmp)(int32_t, int32_t)) {
    for (long i = 1; i < n; i++)
        for (long j = i; j > 0 && cmp(p[j - 1], p[j]) > 0; j--) { int32_t t = p[j]; p[j] = p[j - 1]; p[j - 1] = t; }
}
void store_callback(long (*f)(long)) { stored = f; }
long fire(long x) { return stored(x); }

int32_t fail_with(int32_t e) { errno = e; return -1; }
int32_t pipe_open(int32_t *fds) { return pipe(fds); }
int32_t pipe_send(int32_t fd, uint8_t byte) { return (int32_t)write(fd, &byte, 1); }
int32_t pipe_take(int32_t fd) { uint8_t b; return read(fd, &b, 1) == 1 ? b : -1; }
void pipe_close(int32_t fd) { close(fd); }

typedef struct { int64_t *at; long len; } List;
void *list_new(void) { return calloc(1, sizeof(List)); }
void list_push(void *l, int64_t x) {
    List *v = l;
    v->at = realloc(v->at, (size_t)(v->len + 1) * sizeof(int64_t));
    v->at[v->len++] = x;
}
int64_t list_sum(const void *l) { const List *v = l; int64_t t = 0; for (long i = 0; i < v->len; i++) t += v->at[i]; return t; }
void list_free(void *l) { free(((List *)l)->at); free(l); }

double sum_variadic(const char *kinds, ...) {
    va_list ap;
    va_start(ap, kinds);
    double t = 0;
    for (; *kinds; kinds++) switch (*kinds) {
        case 'l': t += (double)va_arg(ap, long); break;
        case 'd': t += va_arg(ap, double); break;
        case 'b': t += va_arg(ap, int); break;
        case 's': t += (double)strlen(va_arg(ap, const char *)); break;
        case 'p': t += va_arg(ap, void *) != NULL; break;
    }
    va_end(ap);
    return t;
}
