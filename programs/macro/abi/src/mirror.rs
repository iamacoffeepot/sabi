//! Layout mirrors of the bridge's C ABI.
//!
//! `proc_macro` passes four `#[repr(C)]` types between its two copies and keeps their fields private. These are the
//! same types, field for field, so that a crate outside `proc_macro` can call a client and serve its buffers. They
//! are valid only against the `proc_macro` of the pinned tag; `provenance.toml` names the upstream lines.

use std::marker::PhantomData;
use std::mem::{self, ManuallyDrop};
use std::slice;

/// Mirror of `proc_macro::bridge::buffer::Buffer`: a `Vec<u8>` taken apart, with the functions that grow and free it.
#[repr(C)]
pub struct Buffer {
    data: *mut u8,
    len: usize,
    capacity: usize,
    reserve: extern "C" fn(Buffer, usize) -> Buffer,
    drop: extern "C" fn(Buffer),
}

impl Buffer {
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        let mut bytes = ManuallyDrop::new(bytes);

        Buffer { data: bytes.as_mut_ptr(), len: bytes.len(), capacity: bytes.capacity(), reserve, drop: release }
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `data` and `len` describe the live allocation of the `Vec` this buffer was made from, by this
        // crate or by `proc_macro`, and nothing else writes to it while `self` is borrowed.
        unsafe { slice::from_raw_parts(self.data, self.len) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let buffer = mem::replace(self, Buffer::from_vec(Vec::new()));
        let release = buffer.drop;

        release(buffer);
    }
}

/// Only for a `Buffer` made by [`Buffer::from_vec`]: its three words are a `Vec` of this allocator.
fn into_vec(buffer: Buffer) -> Vec<u8> {
    let buffer = ManuallyDrop::new(buffer);

    // SAFETY: `reserve` and `release` are only ever stored in buffers made by `from_vec`, so the three words came
    // from a `Vec<u8>` of this allocator, and the `ManuallyDrop` keeps the buffer's own destructor from running.
    unsafe { Vec::from_raw_parts(buffer.data, buffer.len, buffer.capacity) }
}

extern "C" fn reserve(buffer: Buffer, additional: usize) -> Buffer {
    let mut bytes = into_vec(buffer);
    bytes.reserve(additional);

    Buffer::from_vec(bytes)
}

extern "C" fn release(buffer: Buffer) {
    mem::drop(into_vec(buffer));
}

/// Stands for the closure's captured state, as upstream's private `Env` does.
pub struct Env;

/// Mirror of `proc_macro::bridge::closure::Closure`: `&mut dyn FnMut(Buffer) -> Buffer` with a C ABI.
#[repr(C)]
pub struct Closure<'a> {
    call: extern "C" fn(*mut Env, Buffer) -> Buffer,
    env: *mut Env,
    _marker: PhantomData<*mut &'a mut ()>,
}

impl<'a, F: FnMut(Buffer) -> Buffer> From<&'a mut F> for Closure<'a> {
    fn from(function: &'a mut F) -> Self {
        extern "C" fn call<F: FnMut(Buffer) -> Buffer>(env: *mut Env, argument: Buffer) -> Buffer {
            // SAFETY: `env` is the `&'a mut F` this closure was made from, and `'a` outlives every call.
            unsafe { (*env.cast::<F>())(argument) }
        }

        Closure { call: call::<F>, env: (function as *mut F).cast::<Env>(), _marker: PhantomData }
    }
}

impl Closure<'_> {
    pub fn call(&mut self, argument: Buffer) -> Buffer {
        (self.call)(self.env, argument)
    }
}

/// Mirror of `proc_macro::bridge::BridgeConfig`: what a client is started with.
#[repr(C)]
pub struct BridgeConfig<'a> {
    /// The input buffer: the three global spans, then the macro's one or two token streams.
    pub input: Buffer,
    /// The server-side function the client calls for every bridge call.
    pub dispatch: Closure<'a>,
    /// Whether the client's panic hook always runs the hook that was installed before it.
    pub force_show_panics: bool,
}

/// The one field of `proc_macro::bridge::client::Client`: the function a client runs.
pub type RunClient = for<'a> extern "C" fn(BridgeConfig<'a>) -> Buffer;

/// The function a client runs, taken out of the `Client` that hides it.
///
/// This crate names no `proc_macro` crate, because there are two: the sysroot's, which a macro program links, and
/// the compiler's own copy (`rustc_proc_macro`), which analyse links. The caller names its `Client` as `C`.
///
/// # Safety
///
/// `C` must be `bridge::client::Client` of a `proc_macro` built from the pinned source: `#[repr(C)]` with the
/// single field `run`, whose type has the ABI of [`RunClient`] because the mirrors here have upstream's layout.
pub unsafe fn run_of<C: Copy>(client: C) -> RunClient {
    const { assert!(size_of::<C>() == size_of::<RunClient>()) };
    const { assert!(align_of::<C>() == align_of::<RunClient>()) };

    // SAFETY: the caller's contract; the sizes are equal, checked above.
    unsafe { mem::transmute_copy::<C, RunClient>(&client) }
}

/// Our functions, seen as the `Client`s the compiler's server runs as it runs a native macro's.
///
/// # Safety
///
/// As for [`run_of`], the other way round.
pub unsafe fn clients_as<C>(table: &'static [RunClient]) -> &'static [C] {
    const { assert!(size_of::<C>() == size_of::<RunClient>()) };
    const { assert!(align_of::<C>() == align_of::<RunClient>()) };

    // SAFETY: the caller's contract; one `C` is one `RunClient`, so the slice has the same length and bounds.
    unsafe { slice::from_raw_parts(table.as_ptr().cast::<C>(), table.len()) }
}
