//! Registers every `wasi_snapshot_preview1` function on a Wasmtime linker. All 46 are defined, so a module that
//! imports any of them instantiates; the ones with no meaning in a program answer with an error number.

use crate::{SliceMemory, Wasi, calls};
use std::error::Error;
use std::fmt;
use std::io::{Read, Write};
use wasmtime::{Caller, Extern, Linker};

const MODULE: &str = "wasi_snapshot_preview1";

/// The program called `proc_exit`: how a run ends other than by returning from `_start` or trapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit(pub u32);

impl fmt::Display for Exit {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "the program exited with status {}", self.0)
    }
}

impl Error for Exit {}

/// The program's memory and its world, borrowed together for one call.
fn split<'call, T, I, O, E>(
    caller: &'call mut Caller<'_, T>,
) -> wasmtime::Result<(SliceMemory<'call>, &'call mut Wasi<I, O, E>)>
where
    T: AsMut<Wasi<I, O, E>> + 'static,
{
    let memory = caller.get_export("memory").and_then(Extern::into_memory);
    let memory = memory.ok_or_else(|| wasmtime::Error::msg("the program calls preview 1 and exports no memory"))?;
    let (bytes, state) = memory.data_and_store_mut(caller);
    Ok((SliceMemory::new(bytes), state.as_mut()))
}

/// Defines each named call with the wasm signature written, passing the arguments on as the unsigned values the
/// call's own signature states.
macro_rules! serve {
    ($linker:expr, $($name:ident($($argument:ident: $shape:ty),*);)*) => {$(
        $linker.func_wrap(MODULE, stringify!($name), |mut caller: Caller<'_, T>, $($argument: $shape),*| -> wasmtime::Result<i32> {
            let (mut guest, wasi) = split::<T, I, O, E>(&mut caller)?;
            let ended = calls::$name(&mut guest, wasi, $($argument.cast_unsigned()),*);
            let errno = ended.map_or_else(|errno| errno.0, |()| 0);
            wasi.answered(stringify!($name), errno);
            Ok(i32::from(errno))
        })?;
    )*};
}

/// Defines preview 1 on `linker` for any store whose data holds a [`Wasi`].
///
/// # Errors
///
/// When the linker already defines one of the names.
pub fn link<T, I, O, E>(linker: &mut Linker<T>) -> wasmtime::Result<()>
where
    T: AsMut<Wasi<I, O, E>> + 'static,
    I: Read + 'static,
    O: Write + 'static,
    E: Write + 'static,
{
    linker.func_wrap(MODULE, "proc_exit", |_caller: Caller<'_, T>, status: i32| -> wasmtime::Result<()> {
        Err(wasmtime::Error::new(Exit(status.cast_unsigned())))
    })?;

    serve! { linker,
        args_get(pointers: i32, buffer: i32);
        args_sizes_get(count: i32, size: i32);
        environ_get(pointers: i32, buffer: i32);
        environ_sizes_get(count: i32, size: i32);
        clock_res_get(id: i32, out: i32);
        clock_time_get(id: i32, precision: i64, out: i32);
        fd_advise(fd: i32, offset: i64, len: i64, advice: i32);
        fd_allocate(fd: i32, offset: i64, len: i64);
        fd_close(fd: i32);
        fd_datasync(fd: i32);
        fd_fdstat_get(fd: i32, out: i32);
        fd_fdstat_set_flags(fd: i32, flags: i32);
        fd_fdstat_set_rights(fd: i32, base: i64, inheriting: i64);
        fd_filestat_get(fd: i32, out: i32);
        fd_filestat_set_size(fd: i32, size: i64);
        fd_filestat_set_times(fd: i32, accessed: i64, modified: i64, which: i32);
        fd_pread(fd: i32, vectors: i32, count: i32, offset: i64, out: i32);
        fd_prestat_get(fd: i32, out: i32);
        fd_prestat_dir_name(fd: i32, buffer: i32, len: i32);
        fd_pwrite(fd: i32, vectors: i32, count: i32, offset: i64, out: i32);
        fd_read(fd: i32, vectors: i32, count: i32, out: i32);
        fd_readdir(fd: i32, buffer: i32, len: i32, cookie: i64, out: i32);
        fd_renumber(from: i32, to: i32);
        fd_seek(fd: i32, offset: i64, whence: i32, out: i32);
        fd_sync(fd: i32);
        fd_tell(fd: i32, out: i32);
        fd_write(fd: i32, vectors: i32, count: i32, out: i32);
        path_create_directory(fd: i32, path: i32, len: i32);
        path_filestat_get(fd: i32, flags: i32, path: i32, len: i32, out: i32);
        path_filestat_set_times(fd: i32, flags: i32, path: i32, len: i32, accessed: i64, modified: i64, which: i32);
        path_link(from_fd: i32, flags: i32, from: i32, from_len: i32, to_fd: i32, to: i32, to_len: i32);
        path_open(fd: i32, lookup: i32, path: i32, len: i32, create: i32, rights: i64, inheriting: i64, flags: i32, out: i32);
        path_readlink(fd: i32, path: i32, len: i32, buffer: i32, buffer_len: i32, out: i32);
        path_remove_directory(fd: i32, path: i32, len: i32);
        path_rename(from_fd: i32, from: i32, from_len: i32, to_fd: i32, to: i32, to_len: i32);
        path_symlink(target: i32, target_len: i32, fd: i32, path: i32, len: i32);
        path_unlink_file(fd: i32, path: i32, len: i32);
        poll_oneoff(subscriptions: i32, events: i32, count: i32, out: i32);
        proc_raise(signal: i32);
        sched_yield();
        random_get(buffer: i32, len: i32);
        sock_accept(fd: i32, flags: i32, out: i32);
        sock_recv(fd: i32, vectors: i32, count: i32, flags: i32, out: i32, out_flags: i32);
        sock_send(fd: i32, vectors: i32, count: i32, flags: i32, out: i32);
        sock_shutdown(fd: i32, how: i32);
    }
    Ok(())
}
