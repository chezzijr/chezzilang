//! `chezzi build`: a program in one file. The file is a copy of the running `chezzi`, then the program as a
//! [`Bundle`], then its length and [`MARK`]. In the copy, [`KIND`] says that it is a built program. `main` asks
//! that first: such a binary reads no command and no source file, also when its end is lost.
//!
//! The program is kept as source text and compiled at each start, so anyone who has the file can read it.

use crate::resolver::{Bundle, ModuleGraph, ResolveError};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The last bytes of a built program.
const MARK: &[u8; 16] = b"\nchezzi program\n";
/// The length of the bundle and [`MARK`].
const TAIL: usize = 8 + MARK.len();

/// This binary. The link names the running file even when another one has its path now.
const SELF: &str = "/proc/self/exe";

/// What this executable is: the last byte is 1 in a built program. It is in the loaded part of the file, so
/// `strip`, a cut end or a file that its user may not read cannot turn a program into `chezzi`.
#[repr(C, align(64))]
struct Kind([u8; 64]);

static KIND: Kind = Kind(*b"chezzi executable: the byte at the end is 1 in a built program \0");

/// [`KIND`] as the file has it. The volatile read keeps the compiler from the value in this source.
fn kind() -> [u8; 64] {
    // SAFETY: a static is valid for reads and aligned.
    unsafe { std::ptr::read_volatile(&raw const KIND.0) }
}

/// The program that this binary holds, or why it cannot be read. `None` for `chezzi` itself.
pub fn own_program() -> Option<Result<Bundle, String>> {
    (kind()[63] == 1).then(|| {
        let tail =
            tail_of(Path::new(SELF)).map_err(|e| format!("cannot read its own file: {e}"))?;
        tail.and_then(|(mut file, end, len)| read_bundle(&mut file, end, len))
            .ok_or_else(|| "this program is damaged; build it again".to_string())
    })
}

/// `path`, where its bundle ends, and the length of the bundle. `None` for a file without [`MARK`].
fn tail_of(path: &Path) -> std::io::Result<Option<(File, u64, u64)>> {
    let mut file = File::open(path)?;
    let Some(end) = file.metadata()?.len().checked_sub(TAIL as u64) else {
        return Ok(None);
    };
    let mut tail = [0; TAIL];
    file.seek(SeekFrom::Start(end))?;
    file.read_exact(&mut tail)?;
    Ok(tail.strip_suffix(MARK).map(|len| {
        let len = u64::from_le_bytes(len.try_into().expect("8 bytes before the mark"));
        (file, end, len)
    }))
}

/// Set [`KIND`] in `exe`, a copy of this executable. A section keeps its alignment in the file.
fn mark_built(exe: &mut [u8]) -> Result<(), String> {
    let plain = kind();
    let mut found = exe
        .as_chunks_mut::<64>()
        .0
        .iter_mut()
        .filter(|chunk| **chunk == plain);
    match (found.next(), found.next()) {
        (Some(chunk), None) => chunk[63] = 1,
        _ => return Err(format!("{SELF} is no executable of chezzi")),
    }
    Ok(())
}

fn read_bundle(file: &mut File, end: u64, len: u64) -> Option<Bundle> {
    file.seek(SeekFrom::Start(end.checked_sub(len)?)).ok()?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes).ok()?;
    Bundle::from_bytes(&bytes)
}

/// The graph of an installed bundle. The program was checked when it was built, by this same binary.
pub fn graph_of(bundle: &'static Bundle) -> Result<ModuleGraph, ResolveError> {
    crate::on_frontend_stack(|| {
        let (root, packages) = (PathBuf::new(), bundle.packages.clone());
        crate::macro_expand::build_graph(&bundle.entry, None, Some(root), Some(packages))
    })
}

/// Write the program `bundle` to `out`, and give the size of the file. The bundle becomes the program of this
/// process: it is resolved and compiled as the built program does it, so a file that it lacks is found here.
pub fn write(bundle: Bundle, out: &Path) -> Result<usize, String> {
    let program = bundle.to_bytes();
    let lost = |why: String| format!("the packed program does not load: {why}");
    let graph = graph_of(bundle.install()).map_err(|e| lost(e.to_string()))?;
    crate::on_frontend_stack(move || crate::compiler::compile_graph(&graph).map(drop))
        .map_err(|e| lost(e.message))?;

    let mut bytes = std::fs::read(SELF).map_err(|e| format!("cannot read {SELF}: {e}"))?;
    mark_built(&mut bytes)?;
    bytes.extend_from_slice(&program);
    bytes.extend_from_slice(&(program.len() as u64).to_le_bytes());
    bytes.extend_from_slice(MARK);
    put(&bytes, out).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    Ok(bytes.len())
}

/// An error when `out` cannot be the name of the program. Only an older build is replaced, also a damaged one:
/// `-o app.chz` must not destroy a source file.
pub fn check_target(out: &Path) -> Result<(), String> {
    let shown = out.display();
    if out.is_dir() {
        return Err(format!("{shown} is a directory; name the program with -o"));
    }
    if out.symlink_metadata().is_err() {
        return Ok(());
    }
    // An open of a named pipe would wait for its other end.
    if out.is_file() {
        let bytes = std::fs::read(out).map_err(|e| format!("cannot read {shown}: {e}"))?;
        let mut built = kind();
        built[63] = 1;
        // An archive that holds a built program has the same bytes in it, but it is no executable.
        if bytes.starts_with(b"\x7fELF") && bytes.as_chunks::<64>().0.contains(&built) {
            return Ok(());
        }
    }
    Err(format!(
        "{shown} exists and is no built program; remove it, or name the program with -o"
    ))
}

/// Write `bytes` to an executable file at `out`. An older one stays until the new one is complete.
fn put(bytes: &[u8], out: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let name = out.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    let new = out.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&new)?;
    let done = file
        .write_all(bytes)
        .and_then(|()| std::fs::rename(&new, out));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}
