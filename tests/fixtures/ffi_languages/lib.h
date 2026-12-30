// The C interface that every library of this directory exports. `lib.rs` writes the same one in Rust.
#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>

// One field of each C type, with the padding that C puts between them.
typedef struct {
    int8_t i8; int16_t i16; int32_t i32; int64_t i64;
    uint8_t u8; uint16_t u16; uint32_t u32; uint64_t u64;
    float f32; double f64; bool b; void *p; const char *s; long l;
} All;
typedef struct { float x, y; } Vec2;                        // in one register
typedef struct { int32_t id; double w; } Mixed;             // in an integer and a float register
typedef struct { Vec2 a, b; Mixed m; int8_t tag; } Big;     // in memory

int8_t id_int8(int8_t x);
int16_t id_int16(int16_t x);
int32_t id_int32(int32_t x);
int64_t id_int64(int64_t x);
uint8_t id_uint8(uint8_t x);
uint16_t id_uint16(uint16_t x);
uint32_t id_uint32(uint32_t x);
uint64_t id_uint64(uint64_t x);
float id_float32(float x);
double id_float(double x);
bool not_bool(bool x);
long id_int(long x);
double many(int8_t a, float b, int64_t c, double d, int16_t e, int32_t f, int64_t g, int64_t h, int64_t i, float j);

All *all_new(void);
void all_free(All *a);
void *all_field(All *a, int32_t i);
bool all_eq(const All *a, const All *b);

Vec2 vec2_add(Vec2 a, Vec2 b);
Mixed mixed_twice(Mixed m);
Big big_swap(Big b);

const char *str_static(void);
const char *str_null(void);
char *str_owned(const char *s);
char *str_owned_null(void);
long str_len(const char *s);

void fill(uint8_t *p, long n);
long sum_bytes(const uint8_t *p, long n);

long apply(long x, long (*f)(long));
double apply_mixed(double (*f)(int8_t, float, bool, const char *, void *), void *p);
void sort_int32(int32_t *p, long n, int32_t (*cmp)(int32_t, int32_t));
void store_callback(long (*f)(long));
long fire(long x);

int32_t fail_with(int32_t e);
int32_t pipe_open(int32_t *fds);
int32_t pipe_send(int32_t fd, uint8_t byte);
int32_t pipe_take(int32_t fd);
void pipe_close(int32_t fd);

// A growable list of the library's own language, behind a handle.
void *list_new(void);
void list_push(void *l, int64_t x);
int64_t list_sum(const void *l);
void list_free(void *l);

double sum_variadic(const char *kinds, ...);
