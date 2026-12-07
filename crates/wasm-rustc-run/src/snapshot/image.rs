//! A kept program's state with its whole memory as an image the kernel holds.
//!
//! The image is written once, when the program is kept, and mapped private and copy-on-write into the memory of
//! every instance the kept program is given to. Giving then costs a page fault for each page an instance touches
//! and a copy only for the pages it writes, however large the memory is and however many instances are given it
//! at once.
//!
//! The image is an anonymous file in memory (`memfd_create`): it has no name in any file system, and it is gone
//! when the kept program is dropped or the runner ends. Only Linux has one; elsewhere a kept program holds the
//! pages that differ from a fresh instance's and gives them by copying ([`super::Made`]).
//!
//! Where the instance's memory is itself such a file ([`crate::memory_file`]), that file is the image and keeping
//! copies nothing. The image is then good only while the instance it was kept from is not called, which the kept
//! state and every instance given it say for as long as they live ([`crate::memory_file::Lends`]).

use super::file::Kept;
use super::restore::{Restore, map_private, set_globals, sized};
use super::{fuel_burned, memory, mutable_globals};
use crate::Fault;
use crate::engine::{Limits, State};
use crate::memory_file::{self, Lent};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use wasmtime::{Instance, Module, Store};

/// The state of a program's instance, kept with its memory as an image.
pub struct Imaged {
    image: Image,
    memory_bytes: usize,
    fuel_burned: u64,
    globals: Vec<(String, Kept)>,
}

/// The whole memory of a kept program as it was, in its first `memory_bytes`.
enum Image {
    /// A file written when the program was kept.
    Copied(fs::File),
    /// The memory file of the instance the program was kept from, which is not called while this is held.
    Lent(Arc<fs::File>, Lent),
}

impl Image {
    fn file(&self) -> &fs::File {
        match self {
            Self::Copied(file) => file,
            Self::Lent(file, _) => file,
        }
    }
}

impl Imaged {
    /// Keeps the state of `instance`, whose program has returned to the runner with nothing on its stack.
    ///
    /// # Errors
    ///
    /// The runner's own [`Fault`] when the instance's state cannot be read or the image cannot be made.
    pub fn take(module: &Module, store: &mut Store<State>, instance: &Instance, limits: Limits) -> Result<Self, Fault> {
        let fuel_burned = fuel_burned(store, limits)?;
        let globals = mutable_globals(module, store, instance)?;
        let memory = memory(store, instance)?;
        let bytes = memory.data(&*store);
        let image = match memory_file::file_of(bytes.as_ptr()) {
            Some(file) => Image::Lent(file, store.data().lends.lend()),
            None => image_of(bytes)
                .map(Image::Copied)
                .map_err(|error| Fault::runner(format!("keeping a program's memory: {error}")))?,
        };
        Ok(Self { image, memory_bytes: bytes.len(), fuel_burned, globals })
    }

    /// Gives a fresh instance this state: its memory grown to the kept size and made the image, mapped where
    /// `restore` maps and read in where it does not, its globals set, and its fuel lowered by what was burned.
    ///
    /// # Errors
    ///
    /// The runner's own [`Fault`] when the instance does not take the state.
    pub fn give(
        &self,
        store: &mut Store<State>,
        instance: &Instance,
        limits: Limits,
        restore: Restore,
    ) -> Result<(), Fault> {
        let memory = sized(store, instance, limits, self.fuel_burned, self.memory_bytes as u64)?;
        let bytes = memory
            .data_mut(&mut *store)
            .get_mut(..self.memory_bytes)
            .ok_or_else(|| Fault::runner("a fresh instance's memory is smaller than the image kept"))?;
        let address = bytes.as_mut_ptr();
        if restore.maps(address as usize, self.memory_bytes, 0) {
            // SAFETY: the range is the front of the memory's accessible bytes (taken from its slice above), whose
            // pages the engine maps readable and writable, and aligned to the host's pages (checked by `maps`); it
            // is replaced by a private mapping of the same protection, so the engine's view of the memory is
            // unchanged and a write copies the page, never touching the image. The slice is not used again.
            unsafe { map_private(self.image.file(), address, self.memory_bytes, 0) }.map_err(Fault::runner)?;
            if let Image::Lent(_, lent) = &self.image {
                store.data_mut().images.push(lent.clone());
            }
        } else {
            self.image.file().read_exact_at(bytes, 0).map_err(Fault::runner)?;
        }
        set_globals(store, instance, &self.globals)
    }
}

/// An anonymous file in memory that holds `bytes`.
fn image_of(bytes: &[u8]) -> io::Result<fs::File> {
    let mut image = memory_file::anonymous_file(c"wasm-rustc-kept-program")?;
    image.write_all(bytes)?;
    Ok(image)
}
