// The interface of `lib.h`, in Rust.
use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{FromRawFd, IntoRawFd};
use std::ptr::null_mut;
use std::sync::Mutex;

unsafe extern "C" {
    fn strdup(s: *const c_char) -> *mut c_char;
    fn __errno_location() -> *mut c_int;
}

#[repr(C)]
#[derive(PartialEq)]
pub struct All {
    i8: i8,
    i16: i16,
    i32: i32,
    i64: i64,
    u8: u8,
    u16: u16,
    u32: u32,
    u64: u64,
    f32: f32,
    f64: f64,
    b: bool,
    p: *mut c_void,
    s: *const c_char,
    l: c_long,
}
#[repr(C)]
pub struct Vec2 {
    x: f32,
    y: f32,
}
#[repr(C)]
pub struct Mixed {
    id: i32,
    w: f64,
}
#[repr(C)]
pub struct Big {
    a: Vec2,
    b: Vec2,
    m: Mixed,
    tag: i8,
}

macro_rules! same {
    ($($name:ident $t:ty),*) => {
        $(#[unsafe(no_mangle)] pub extern "C" fn $name(x: $t) -> $t { x })*
    };
}
same!(id_int8 i8, id_int16 i16, id_int32 i32, id_int64 i64, id_uint8 u8, id_uint16 u16,
      id_uint32 u32, id_uint64 u64, id_float32 f32, id_float f64, id_int c_long);

#[unsafe(no_mangle)]
pub extern "C" fn not_bool(x: bool) -> bool {
    !x
}
#[unsafe(no_mangle)]
#[rustfmt::skip]
pub extern "C" fn many(a: i8, b: f32, c: i64, d: f64, e: i16, f: i32, g: i64, h: i64, i: i64, j: f32) -> f64 {
    let whole = a as i64 + 3 * c + 5 * e as i64 + 6 * f as i64 + 7 * g + 8 * h + 9 * i;
    whole as f64 + 2.0 * b as f64 + 4.0 * d + 10.0 * j as f64
}

#[unsafe(no_mangle)]
pub extern "C" fn all_new() -> *mut All {
    let a = Box::into_raw(Box::new(All {
        i8: i8::MIN,
        i16: i16::MIN,
        i32: i32::MIN,
        i64: i64::MIN,
        u8: u8::MAX,
        u16: u16::MAX,
        u32: u32::MAX,
        u64: u64::MAX,
        f32: 0.5,
        f64: 0.1,
        b: true,
        p: null_mut(),
        s: c"text".as_ptr(),
        l: -7,
    }));
    unsafe { (*a).p = a.cast() };
    a
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn all_free(a: *mut All) {
    drop(unsafe { Box::from_raw(a) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn all_field(a: *mut All, i: i32) -> *mut c_void {
    let a = unsafe { &mut *a };
    let fields: [*mut c_void; 14] = [
        (&raw mut a.i8).cast(),
        (&raw mut a.i16).cast(),
        (&raw mut a.i32).cast(),
        (&raw mut a.i64).cast(),
        (&raw mut a.u8).cast(),
        (&raw mut a.u16).cast(),
        (&raw mut a.u32).cast(),
        (&raw mut a.u64).cast(),
        (&raw mut a.f32).cast(),
        (&raw mut a.f64).cast(),
        (&raw mut a.b).cast(),
        (&raw mut a.p).cast(),
        (&raw mut a.s).cast(),
        (&raw mut a.l).cast(),
    ];
    fields[i as usize]
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn all_eq(a: *const All, b: *const All) -> bool {
    unsafe { *a == *b }
}

#[unsafe(no_mangle)]
pub extern "C" fn vec2_add(a: Vec2, b: Vec2) -> Vec2 {
    Vec2 {
        x: a.x + b.x,
        y: a.y + b.y,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn mixed_twice(m: Mixed) -> Mixed {
    Mixed {
        id: m.id * 2,
        w: m.w * 2.0,
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn big_swap(b: Big) -> Big {
    Big {
        a: b.b,
        b: b.a,
        m: mixed_twice(b.m),
        tag: -b.tag,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn str_static() -> *const c_char {
    c"héllo".as_ptr()
}
#[unsafe(no_mangle)]
pub extern "C" fn str_null() -> *const c_char {
    null_mut()
}
/// `strdup`, not `CString::into_raw`: Chezzi frees an `owned_str` with the `free` of libc.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn str_owned(s: *const c_char) -> *mut c_char {
    let copy = unsafe { CStr::from_ptr(s) }.to_owned();
    unsafe { strdup(copy.as_ptr()) }
}
#[unsafe(no_mangle)]
pub extern "C" fn str_owned_null() -> *mut c_char {
    null_mut()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn str_len(s: *const c_char) -> c_long {
    unsafe { CStr::from_ptr(s) }.to_str().unwrap().len() as c_long
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fill(p: *mut u8, n: c_long) {
    let bytes = unsafe { std::slice::from_raw_parts_mut(p, n as usize) };
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = 255 - i as u8;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sum_bytes(p: *const u8, n: c_long) -> c_long {
    let bytes = unsafe { std::slice::from_raw_parts(p, n as usize) };
    bytes.iter().map(|&b| b as c_long).sum()
}

static STORED: Mutex<Option<extern "C" fn(c_long) -> c_long>> = Mutex::new(None);
#[unsafe(no_mangle)]
pub extern "C" fn apply(x: c_long, f: extern "C" fn(c_long) -> c_long) -> c_long {
    f(x) + 1
}
#[unsafe(no_mangle)]
pub extern "C" fn apply_mixed(
    f: extern "C" fn(i8, f32, bool, *const c_char, *mut c_void) -> f64,
    p: *mut c_void,
) -> f64 {
    f(-5, 1.5, true, c"cb".as_ptr(), p)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sort_int32(p: *mut i32, n: c_long, cmp: extern "C" fn(i32, i32) -> i32) {
    unsafe { std::slice::from_raw_parts_mut(p, n as usize) }.sort_by(|&a, &b| cmp(a, b).cmp(&0));
}
#[unsafe(no_mangle)]
pub extern "C" fn store_callback(f: extern "C" fn(c_long) -> c_long) {
    *STORED.lock().unwrap() = Some(f);
}
#[unsafe(no_mangle)]
pub extern "C" fn fire(x: c_long) -> c_long {
    let f = STORED.lock().unwrap().unwrap();
    f(x)
}

#[unsafe(no_mangle)]
pub extern "C" fn fail_with(e: i32) -> i32 {
    unsafe { *__errno_location() = e };
    -1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pipe_open(fds: *mut i32) -> i32 {
    let Ok((r, w)) = std::io::pipe() else {
        return -1;
    };
    unsafe {
        *fds = r.into_raw_fd();
        *fds.add(1) = w.into_raw_fd();
    }
    0
}
/// The file of an fd that the caller still owns.
fn borrow(fd: i32) -> ManuallyDrop<File> {
    ManuallyDrop::new(unsafe { File::from_raw_fd(fd) })
}
#[unsafe(no_mangle)]
pub extern "C" fn pipe_send(fd: i32, byte: u8) -> i32 {
    borrow(fd).write(&[byte]).map_or(-1, |n| n as i32)
}
#[unsafe(no_mangle)]
pub extern "C" fn pipe_take(fd: i32) -> i32 {
    let mut b = [0u8];
    borrow(fd).read_exact(&mut b).map_or(-1, |()| b[0] as i32)
}
#[unsafe(no_mangle)]
pub extern "C" fn pipe_close(fd: i32) {
    drop(unsafe { File::from_raw_fd(fd) });
}

#[unsafe(no_mangle)]
pub extern "C" fn list_new() -> *mut Vec<i64> {
    Box::into_raw(Box::default())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn list_push(l: *mut Vec<i64>, x: i64) {
    unsafe { &mut *l }.push(x);
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn list_sum(l: *const Vec<i64>) -> i64 {
    unsafe { &*l }.iter().sum()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn list_free(l: *mut Vec<i64>) {
    drop(unsafe { Box::from_raw(l) });
}
