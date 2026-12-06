//! `wasi_snapshot_preview1` for an interpreted macro program. Every call is answered by team harness's `wasm-rustc-wasi`,
//! the code that answers the same calls under `rp-run macro`, so the program sees the same world in both places:
//! no directories, one argument, an empty environment, a fixed clock, fixed random bytes.
//!
//! Two calls leave the program for the host, as a host error the interpreter can be resumed from:
//! `proc_exit`, and a read of standard input that found nothing, which is the program waiting for the next frame.

use std::fmt;

use wasm_rustc_wasi::{SliceMemory, Wasi, calls};
use wasmi::errors::HostError;
use wasmi::{Caller, Error, Extern, Linker};

use crate::pipes::Pipe;

const MODULE: &str = "wasi_snapshot_preview1";

/// What one instance of a macro program sees: its preview 1 world, and this side's end of its standard input.
pub struct World {
    pub wasi: Wasi,
    pub input: Pipe,
}

/// A read of standard input that found nothing, kept so that it can be answered when there is something to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitingRead {
    fd: u32,
    vectors: u32,
    count: u32,
    out: u32,
}

impl WaitingRead {
    /// Answers the read from what the world holds now: the call's error number.
    pub fn answer(self, memory: &mut [u8], world: &mut World) -> i32 {
        let ended = calls::fd_read(&mut SliceMemory::new(memory), &mut world.wasi, self.fd, self.vectors, self.count, self.out);

        i32::from(ended.map_or_else(|errno| errno.0, |()| 0))
    }
}

/// Why the program handed control to the host without trapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// It called `proc_exit` with this status.
    Exited(u32),
    /// It read standard input and nothing was there.
    Waiting(WaitingRead),
}

impl fmt::Display for Leave {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exited(status) => write!(out, "the macro program exited with status {status}"),
            Self::Waiting(_) => out.write_str("the macro program waits for its standard input"),
        }
    }
}

impl HostError for Leave {}

/// The program's memory and its world, borrowed together for one call.
fn split<'call>(caller: &'call mut Caller<'_, World>) -> Result<(&'call mut [u8], &'call mut World), Error> {
    let memory = caller.get_export("memory").and_then(Extern::into_memory);
    let memory = memory.ok_or_else(|| Error::new("the macro program calls preview 1 and exports no memory"))?;

    Ok(memory.data_and_store_mut(caller))
}

/// Defines each named call with the wasm signature written, passing the arguments on as the unsigned values the
/// call's own signature states.
macro_rules! serve {
    ($linker:expr, $($name:ident($($argument:ident: $shape:ty),*);)*) => {$(
        $linker.func_wrap(MODULE, stringify!($name), |mut caller: Caller<'_, World>, $($argument: $shape),*| -> Result<i32, Error> {
            let (memory, world) = split(&mut caller)?;
            let ended = calls::$name(&mut SliceMemory::new(memory), &mut world.wasi, $($argument.cast_unsigned()),*);

            Ok(i32::from(ended.map_or_else(|errno| errno.0, |()| 0)))
        })?;
    )*};
}

/// Preview 1 for any instance whose store holds a [`World`]. All 46 functions are defined, as under the runner.
pub fn linker(engine: &wasmi::Engine) -> Result<Linker<World>, Error> {
    let mut linker = Linker::new(engine);

    linker.func_wrap(MODULE, "proc_exit", |_caller: Caller<'_, World>, status: i32| -> Result<(), Error> {
        Err(Error::host(Leave::Exited(status.cast_unsigned())))
    })?;

    linker.func_wrap(
        MODULE,
        "fd_read",
        |mut caller: Caller<'_, World>, fd: i32, vectors: i32, count: i32, out: i32| -> Result<i32, Error> {
            let read = WaitingRead {
                fd: fd.cast_unsigned(),
                vectors: vectors.cast_unsigned(),
                count: count.cast_unsigned(),
                out: out.cast_unsigned(),
            };
            let (memory, world) = split(&mut caller)?;
            let errno = read.answer(memory, world);

            // Only standard input is read through the queue, and `wasm-rustc-wasi` reads it once per call, so a noted
            // empty read is this call's and nothing was taken: the same call is answered again on resumption.
            if world.input.take_starved() {
                return Err(Error::host(Leave::Waiting(read)));
            }
            Ok(errno)
        },
    )?;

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

    Ok(linker)
}
